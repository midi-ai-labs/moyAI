use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use eventsource_stream::{EventStreamError, Eventsource};
use futures_util::{Stream, StreamExt};
use reqwest::StatusCode;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::config::model::{ProviderApiMode, ProviderReasoningCapability};
use crate::error::{LlmError, ProviderStreamLimit};
use crate::llm::contract::ReasoningRequest;
use crate::llm::dto::{
    OpenAiChatChunk, OpenAiChatRequest, OpenAiContent, OpenAiContentPart, OpenAiErrorPayload,
    OpenAiFunctionSchema, OpenAiImageUrl, OpenAiMessage, OpenAiMessageToolCall,
    OpenAiMessageToolCallFunction, OpenAiStreamOptions, OpenAiToolSchema, OpenAiUsage,
};
use crate::llm::provider::RetryReason;
use crate::llm::responses::{
    ResponsesRequestOptions, ResponsesStreamAccumulator, ResponsesTerminal, to_responses_request,
};
use crate::llm::{
    ChatRequest, LlmClient, LlmEvent, LlmEventSink, LlmResponseSummary, ModelMessage,
    ProviderFailure, ProviderFailureKind, ProviderPhase, ProviderPhaseEvent, ProviderRequestId,
    ProviderTerminalStatus, ProviderToolChoice, ToolSchema,
    tool_surface_scoped_parallel_tool_calls_projection,
};
use crate::session::{FinishReason, TokenUsage};
const RETRY_INITIAL_DELAY_MS: u64 = 5_000;
const RETRY_BACKOFF_FACTOR: u64 = 2;
const RETRY_MAX_DELAY_MS: u64 = 300_000;
const PROVIDER_FAILURE_BODY_LIMIT_BYTES: usize = 64 * 1024;
const PROVIDER_FAILURE_SUMMARY_LIMIT_BYTES: usize = 243;
const PROVIDER_STREAM_SUMMARY_SCAN_LIMIT_BYTES: usize = PROVIDER_FAILURE_SUMMARY_LIMIT_BYTES * 4;
const CHATML_ARTIFACT_HOLDBACK_MAX_BYTES: usize = 256;
const CHATML_BARE_START_ARTIFACT: &str = "<|im_start|>";
const CHATML_ROLE_BOUNDARY_ARTIFACTS: [&str; 6] = [
    "<|im_start|>system",
    "<|im_start|>developer",
    "<|im_start|>user",
    "<|im_start|>assistant",
    "<|im_start|>tool",
    "<|im_end|>",
];
const PROVIDER_STREAM_ERROR_MESSAGE_LIMIT_BYTES: usize = 160;
const PROVIDER_STREAM_ERROR_FIELD_LIMIT_BYTES: usize = 48;
const HTTP_FAILURE_MESSAGE_LIMIT_BYTES: usize = 1024;
const HTTP_FAILURE_SOURCE_LIMIT_BYTES: usize = 256;
const HTTP_FAILURE_SOURCE_DEPTH: usize = 8;

#[derive(Clone)]
pub struct OpenAiCompatClient {
    api_key: Option<String>,
    runtime_http: Option<reqwest::Client>,
    direct_http: Arc<Mutex<Option<(u64, reqwest::Client)>>>,
}

struct StartedResponse {
    response: reqwest::Response,
}

impl OpenAiCompatClient {
    pub fn new(api_key: Option<String>) -> Self {
        Self {
            api_key,
            runtime_http: None,
            direct_http: Arc::new(Mutex::new(None)),
        }
    }
    /// Private transport supplied by the authenticated Hub route owner. It is
    /// not a provider setting and never enters a persisted request/configuration.
    pub(crate) fn with_runtime_http(mut self, http: reqwest::Client) -> Self {
        self.runtime_http = Some(http);
        self
    }

    fn http_client(&self, connect_timeout_ms: u64) -> Result<reqwest::Client, LlmError> {
        if let Some(http) = &self.runtime_http {
            return Ok(http.clone());
        }
        let mut cached = self
            .direct_http
            .lock()
            .expect("direct HTTP client lock poisoned");
        if let Some((timeout, client)) = cached.as_ref()
            && *timeout == connect_timeout_ms
        {
            return Ok(client.clone());
        }
        let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
        if connect_timeout_ms > 0 {
            builder = builder.connect_timeout(Duration::from_millis(connect_timeout_ms));
        }
        let client = builder.build()?;
        *cached = Some((connect_timeout_ms, client.clone()));
        Ok(client)
    }
}

impl fmt::Debug for OpenAiCompatClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpenAiCompatClient")
            .field(
                "api_key",
                &self.api_key.as_ref().map(|_| "<redacted secret>"),
            )
            .finish()
    }
}

#[async_trait(?Send)]
impl LlmClient for OpenAiCompatClient {
    fn uses_direct_catalog(&self) -> bool {
        true
    }

    async fn stream_chat(
        &self,
        request: ChatRequest,
        cancel: CancellationToken,
        sink: &mut dyn LlmEventSink,
    ) -> Result<LlmResponseSummary, LlmError> {
        let mut trace = ProviderTraceSink::new(&request, sink);
        let result = self.stream_chat_traced(request, cancel, &mut trace).await;
        trace.finish(result)
    }
}

impl OpenAiCompatClient {
    async fn stream_chat_traced(
        &self,
        request: ChatRequest,
        cancel: CancellationToken,
        sink: &mut ProviderTraceSink<'_>,
    ) -> Result<LlmResponseSummary, LlmError> {
        request.validate_provider_lifecycle()?;
        let deadlines = request.provider_target().deadlines();
        let deadline = OperationDeadline::new(deadlines.request_timeout_ms);
        loop {
            let result = self
                .stream_chat_attempt(request.clone(), cancel.clone(), sink, &deadline)
                .await;
            let Err(error) = &result else {
                return result;
            };
            if sink.attempt == 0
                || sink.failure_origin.is_some()
                || sink.attempt > u16::from(deadlines.max_connect_retries)
            {
                return result;
            }
            let reason = match error {
                LlmError::Http(e) if e.is_connect() && !e.is_timeout() => RetryReason::Connect,
                error if is_disconnect(error) => RetryReason::Disconnected,
                error if !sink.rate_limit_replay_blocked && is_rate_limit_error(error) => {
                    RetryReason::RateLimit
                }
                _ => return result,
            };
            let delay = sink.retry_after.map_or_else(
                || Duration::from_millis(retry_delay_ms(sink.attempt)),
                |(received, delay)| delay.saturating_sub(received.elapsed()),
            );
            if !cancel.is_cancelled() && deadline.remaining().is_some_and(|left| left <= delay) {
                // No retry fits. A stream may have made healthy progress beyond
                // the initial request deadline. Keep its real disconnect cause.
                if reason == RetryReason::Disconnected {
                    return result;
                }
                return Err(LlmError::ProviderRequestTimeout {
                    timeout_ms: deadlines.request_timeout_ms,
                });
            }
            let delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
            sink.last_progress_elapsed_ms = None;
            sink.phase(ProviderPhase::RetryWait {
                reason,
                delay_ms,
                retry_at_ms: chrono::Utc::now()
                    .timestamp_millis()
                    .saturating_add_unsigned(delay_ms),
            })?;
            if !sleep_retry_delay_until_deadline(delay, &cancel, &deadline).await {
                if cancel.is_cancelled() {
                    return Ok(LlmResponseSummary {
                        continuation: None,
                        finish_reason: FinishReason::Cancelled,
                        usage: None,
                        response_id: None,
                    });
                }
                return Err(LlmError::ProviderRequestTimeout {
                    timeout_ms: deadlines.request_timeout_ms,
                });
            }
        }
    }

    async fn stream_chat_attempt(
        &self,
        request: ChatRequest,
        cancel: CancellationToken,
        sink: &mut ProviderTraceSink<'_>,
        deadline: &OperationDeadline,
    ) -> Result<LlmResponseSummary, LlmError> {
        match request.provider_target().api_mode() {
            ProviderApiMode::Responses => {
                return self.stream_responses(request, cancel, sink, deadline).await;
            }
            ProviderApiMode::ChatCompletions => {}
        }
        let body = to_openai_request(&request)?;
        let body = request.serialize_wire_body(&body)?;
        if sink.attempt == 0 {
            crate::llm::request_diagnostics::capture_http_request_wire_body(
                sink.request_id(),
                ProviderApiMode::ChatCompletions,
                "v1/chat/completions",
                &body,
            )?;
        }
        let body = bytes::Bytes::from(body);

        let Some(StartedResponse { response }) = self
            .send_request(
                &request,
                "v1/chat/completions",
                body,
                &cancel,
                sink,
                deadline,
            )
            .await?
        else {
            return Ok(LlmResponseSummary {
                continuation: None,
                finish_reason: FinishReason::Cancelled,
                usage: None,
                response_id: None,
            });
        };

        let stream_limits = request.provider_target().stream_limits();
        let stream_idle_timeout_ms = request.provider_target().deadlines().request_timeout_ms;
        let mut stream =
            bounded_response_bytes(response, stream_limits.max_raw_bytes).eventsource();
        let mut stream_budget = ProviderStreamBudget::new(stream_limits, stream_idle_timeout_ms);
        let mut usage = None;
        let mut saw_terminal_signal = false;
        let mut ended_by_eof = false;
        let mut accumulator = ChatStreamAccumulator::default();

        let result: Result<LlmResponseSummary, LlmError> = async {
            loop {
                let next_event = if let Some(timeout) = stream_budget.wait_timeout() {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Ok(LlmResponseSummary {
                                continuation: None,
                                finish_reason: FinishReason::Cancelled,
                                usage,
                                response_id: None,
                            });
                        }
                        result = tokio::time::timeout(timeout, stream.next()) => {
                            match result {
                                Ok(event) => event,
                                Err(_) => {
                                    return Err(stream_budget.timeout_error());
                                }
                            }
                        }
                    }
                } else {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            return Ok(LlmResponseSummary {
                                continuation: None,
                                finish_reason: FinishReason::Cancelled,
                                usage,
                                response_id: None,
                            });
                        }
                        result = stream.next() => result,
                    }
                };

                let Some(event) = next_event else {
                    ended_by_eof = true;
                    break;
                };

                let event = match event {
                    Ok(event) => event,
                    Err(EventStreamError::Transport(error)) => return Err(error),
                    Err(error) => {
                        return Err(LlmError::Message(format!("SSE stream error: {error}")));
                    }
                };
                stream_budget.record_event()?;
                sink.record_progress()?;
                if event.data == "[DONE]" {
                    saw_terminal_signal = true;
                    break;
                }

                let chunk =
                    serde_json::from_str::<OpenAiChatChunk>(&event.data).map_err(|error| {
                        LlmError::Message(format!(
                            "failed to parse openai-compatible stream chunk at line {}, column {}",
                            error.line(),
                            error.column()
                        ))
                    })?;
                // Private reasoning and usage are progress too, even when no
                // public delta has been projected yet. Never discard them by replay.
                sink.rate_limit_replay_blocked |= chunk.usage.is_some()
                    || chunk.choices.iter().any(|choice| {
                        let delta = &choice.delta;
                        delta
                            .content
                            .as_deref()
                            .is_some_and(|text| !text.is_empty())
                            || delta.reasoning_content.is_some()
                            || delta.reasoning.is_some()
                            || delta
                                .tool_calls
                                .as_ref()
                                .is_some_and(|calls| !calls.is_empty())
                            || delta.additional_fields.iter().any(|(key, value)| {
                                key != "role" || value.as_str() != Some("assistant")
                            })
                            || choice.finish_reason.is_some()
                    });
                if let Some(error) = chunk.error.as_ref() {
                    return Err(LlmError::ProviderGenerationFailed {
                        response_id: None,
                        code: chat_stream_error_code(error),
                        message: summarize_stream_error(error),
                    });
                }
                let chunk_usage = chunk.usage.as_ref().map(to_usage).transpose()?;
                if let (Some(existing), Some(candidate)) = (usage.as_ref(), chunk_usage.as_ref())
                    && !same_token_usage(existing, candidate)
                {
                    return Err(LlmError::Message(
                        "openai-compatible stream returned conflicting usage payloads across chunks"
                            .to_string(),
                    ));
                }
                let update = accumulator.apply_chunk(chunk, &mut stream_budget)?;
                if usage.is_none() {
                    usage = chunk_usage;
                }
                saw_terminal_signal |= update.saw_terminal_signal;
                for event in update.events {
                    sink.push(event)?;
                }
            }

            if ended_by_eof && !saw_terminal_signal {
                return Err(stream_budget.missing_terminal_error(
                    "openai-compatible stream ended without terminal [DONE] event or finish_reason",
                ));
            }

            let has_complete_tool_calls = validate_streamed_tool_calls(&accumulator.tool_calls)?;
            let finish_reason =
                resolve_finish_reason(accumulator.finish_reason, has_complete_tool_calls)?;

            sink.push(LlmEvent::Finished {
                finish_reason,
                usage: usage.clone(),
            })?;
            Ok(LlmResponseSummary {
                finish_reason,
                usage,
                response_id: None,
                continuation: if finish_reason == FinishReason::ToolCall {
                    accumulator.reasoning_content.take().map(|text| {
                        super::ChatToolContinuation::new(request.continuation_scope(), text)
                    })
                } else {
                    None
                },
            })
        }
        .await;

        match result {
            Ok(summary) if summary.finish_reason == FinishReason::Cancelled => {
                accumulator.flush_assistant_text_before_early_exit(sink)?;
                Ok(summary)
            }
            Ok(summary) => Ok(summary),
            Err(error)
                if sink.failure_origin == Some(ProviderTraceFailureOrigin::EventProjection) =>
            {
                Err(error)
            }
            Err(error) => {
                accumulator.flush_assistant_text_before_early_exit(sink)?;
                Err(error)
            }
        }
    }
}

impl OpenAiCompatClient {
    fn request_headers(&self, request: &ChatRequest) -> Result<HeaderMap, LlmError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(api_key) = request.api_key().or(self.api_key.as_deref()) {
            let value = HeaderValue::from_str(&format!("Bearer {api_key}"))
                .map_err(|error| LlmError::Message(format!("invalid API key header: {error}")))?;
            headers.insert(AUTHORIZATION, value);
        }
        apply_extra_headers(&mut headers, request.extra_headers())?;
        Ok(headers)
    }

    async fn stream_responses(
        &self,
        request: ChatRequest,
        cancel: CancellationToken,
        sink: &mut ProviderTraceSink<'_>,
        deadline: &OperationDeadline,
    ) -> Result<LlmResponseSummary, LlmError> {
        let body = to_responses_request(&request, ResponsesRequestOptions::from_request(&request))?;
        let body = request.serialize_wire_body(&body)?;
        if sink.attempt == 0 {
            crate::llm::request_diagnostics::capture_http_request_wire_body(
                sink.request_id(),
                ProviderApiMode::Responses,
                "v1/responses",
                &body,
            )?;
        }
        let body = bytes::Bytes::from(body);
        let Some(StartedResponse { response }) = self
            .send_request(&request, "v1/responses", body, &cancel, sink, deadline)
            .await?
        else {
            return Ok(LlmResponseSummary {
                continuation: None,
                finish_reason: FinishReason::Cancelled,
                usage: None,
                response_id: None,
            });
        };

        let stream_limits = request.provider_target().stream_limits();
        let stream_idle_timeout_ms = request.provider_target().deadlines().request_timeout_ms;
        let mut stream =
            bounded_response_bytes(response, stream_limits.max_raw_bytes).eventsource();
        let mut stream_budget = ProviderStreamBudget::new(stream_limits, stream_idle_timeout_ms);
        let mut accumulator =
            ResponsesStreamAccumulator::new(stream_limits.max_tool_call_argument_bytes);

        loop {
            let next_event = if let Some(timeout) = stream_budget.wait_timeout() {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        return Ok(LlmResponseSummary {
                            continuation: None,
                            finish_reason: FinishReason::Cancelled,
                            usage: None,
                            response_id: None,
                        });
                    }
                    result = tokio::time::timeout(timeout, stream.next()) => {
                        match result {
                            Ok(event) => event,
                            Err(_) => {
                                return Err(stream_budget.timeout_error());
                            }
                        }
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        return Ok(LlmResponseSummary {
                            continuation: None,
                            finish_reason: FinishReason::Cancelled,
                            usage: None,
                            response_id: None,
                        });
                    }
                    result = stream.next() => result,
                }
            };

            let Some(event) = next_event else {
                return Err(stream_budget
                    .missing_terminal_error("Responses stream closed before response.completed"));
            };
            let event = match event {
                Ok(event) => event,
                Err(EventStreamError::Transport(error)) => return Err(error),
                Err(error) => {
                    return Err(LlmError::Message(format!(
                        "Responses SSE stream error: {error}"
                    )));
                }
            };
            stream_budget.record_event()?;
            sink.record_progress()?;

            if event.data == "[DONE]" {
                return Err(LlmError::Message(
                    "Responses stream ended with [DONE] before response.completed".to_string(),
                ));
            }

            let update = serde_json::from_str::<Value>(&event.data)
                .map_err(LlmError::from)
                .and_then(|event| {
                    // Responses can buffer function arguments or private reasoning
                    // without an LlmEvent. Only metadata/error-only frames admit replay.
                    sink.rate_limit_replay_blocked |=
                        !responses_event_allows_rate_limit_replay(&event);
                    accumulator.push_value(&event)
                })
                .map_err(|error| match error {
                    limit @ LlmError::ProviderStreamLimitExceeded { .. } => limit,
                    error => LlmError::Message(format!(
                        "failed to parse Responses stream event: {error}. Raw event: {}",
                        summarize_stream_chunk(&event.data)
                    )),
                })?;
            stream_budget.record_projected_events(&update.events)?;
            match update.terminal {
                Some(ResponsesTerminal::Completed {
                    response_id,
                    finish_reason,
                    usage,
                }) => {
                    for event in update.events {
                        sink.push(event)?;
                    }
                    return Ok(LlmResponseSummary {
                        continuation: None,
                        finish_reason,
                        usage,
                        response_id: Some(response_id),
                    });
                }
                Some(ResponsesTerminal::Failed {
                    response_id,
                    code,
                    message,
                }) => {
                    return Err(LlmError::ProviderGenerationFailed {
                        response_id,
                        code,
                        message,
                    });
                }
                Some(ResponsesTerminal::Incomplete { reason, usage, .. }) => {
                    return Err(LlmError::IncompleteResponse { reason, usage });
                }
                None => {
                    for event in update.events {
                        sink.push(event)?;
                    }
                }
            }
        }
    }

    async fn send_request(
        &self,
        request: &ChatRequest,
        endpoint_path: &str,
        body: bytes::Bytes,
        cancel: &CancellationToken,
        trace: &mut ProviderTraceSink<'_>,
        deadline: &OperationDeadline,
    ) -> Result<Option<StartedResponse>, LlmError> {
        // Header parsing is a local request preflight. Complete it before an
        // attempt exists so invalid configuration cannot project provider lifecycle.
        let headers = self.request_headers(request)?;
        let deadlines = request.provider_target().deadlines();
        let client = self.http_client(deadlines.connect_timeout_ms)?;
        let endpoint_url = request
            .provider_target()
            .endpoint()
            .join_api_path(endpoint_path)
            .map_err(|error| LlmError::Message(error.to_string()))?;
        trace.begin_attempt(trace.attempt.saturating_add(1))?;
        let request_builder = client.post(endpoint_url).headers(headers).body(body);

        trace.phase(ProviderPhase::RequestInFlight)?;

        let result = if let Some(timeout) = deadline.remaining() {
            match tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(None),
                result = tokio::time::timeout(timeout, request_builder.send()) => result,
            } {
                Ok(result) => result,
                Err(_) => {
                    return Err(LlmError::ProviderRequestTimeout {
                        timeout_ms: deadlines.request_timeout_ms,
                    });
                }
            }
        } else {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(None),
                result = request_builder.send() => result,
            }
        };

        match result {
            Ok(response) => {
                trace.phase(ProviderPhase::HeadersReceived)?;
                if response.status().is_success() {
                    return Ok(Some(StartedResponse { response }));
                }
                if response.status() == StatusCode::TOO_MANY_REQUESTS {
                    let received = Instant::now();
                    trace.retry_after = retry_after_delay(response.headers(), SystemTime::now())
                        .map(|delay| (received, delay));
                }
                let Some(failure) =
                    parse_response_failure_until_cancelled(response, cancel, deadline).await?
                else {
                    return Ok(None);
                };
                Err(LlmError::ProviderRejected {
                    status: Some(failure.status.as_u16()),
                    code: failure.code,
                    param: failure.param,
                    message: failure.message,
                })
            }
            Err(error) => Err(LlmError::Http(error.without_url())),
        }
    }
}

struct ProviderTraceSink<'a> {
    inner: &'a mut dyn LlmEventSink,
    request_id: ProviderRequestId,
    endpoint: String,
    started_at: Instant,
    attempt: u16,
    current_phase: ProviderPhase,
    first_progress_seen: bool,
    last_progress_elapsed_ms: Option<u64>,
    failure_origin: Option<ProviderTraceFailureOrigin>,
    rate_limit_replay_blocked: bool,
    retry_after: Option<(Instant, Duration)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProviderTraceFailureOrigin {
    EventProjection,
}

impl<'a> ProviderTraceSink<'a> {
    fn new(request: &ChatRequest, inner: &'a mut dyn LlmEventSink) -> Self {
        Self {
            inner,
            request_id: ProviderRequestId::new(),
            endpoint: request.provider_target().sanitized_endpoint().to_string(),
            started_at: Instant::now(),
            attempt: 0,
            current_phase: ProviderPhase::AttemptStarted,
            first_progress_seen: false,
            last_progress_elapsed_ms: None,
            failure_origin: None,
            rate_limit_replay_blocked: false,
            retry_after: None,
        }
    }

    fn elapsed_ms(&self) -> u64 {
        self.started_at
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64
    }

    fn request_id(&self) -> &ProviderRequestId {
        &self.request_id
    }

    fn begin_attempt(&mut self, attempt: u16) -> Result<(), LlmError> {
        self.attempt = attempt;
        self.retry_after = None;
        self.rate_limit_replay_blocked = false;
        self.first_progress_seen = false;
        self.last_progress_elapsed_ms = None;
        self.phase(ProviderPhase::AttemptStarted)
    }

    fn phase(&mut self, phase: ProviderPhase) -> Result<(), LlmError> {
        self.current_phase = phase;
        self.project_provider_phase(ProviderPhaseEvent {
            request_id: self.request_id.clone(),
            endpoint: self.endpoint.clone(),
            phase,
            attempt: self.attempt,
            elapsed_ms: self.elapsed_ms(),
            terminal_status: None,
            usage: None,
            failure: None,
        })
    }

    fn project_model_event(&mut self, event: LlmEvent) -> Result<(), LlmError> {
        self.rate_limit_replay_blocked = true;
        let result = self.inner.push(event);
        self.record_projection_result(result)
    }

    fn project_provider_phase(&mut self, event: ProviderPhaseEvent) -> Result<(), LlmError> {
        let result = self.inner.provider_phase(event);
        self.record_projection_result(result)
    }

    fn record_projection_result(&mut self, result: Result<(), LlmError>) -> Result<(), LlmError> {
        if result.is_err() {
            self.failure_origin = Some(ProviderTraceFailureOrigin::EventProjection);
        }
        result
    }

    fn record_progress(&mut self) -> Result<(), LlmError> {
        if !self.first_progress_seen {
            self.first_progress_seen = true;
            self.phase(ProviderPhase::FirstProgress)?;
        }
        // A single frame can be both first and last. Keep their timestamps ordered.
        self.last_progress_elapsed_ms = Some(self.elapsed_ms());
        Ok(())
    }

    fn finish(
        &mut self,
        result: Result<LlmResponseSummary, LlmError>,
    ) -> Result<LlmResponseSummary, LlmError> {
        if self.attempt == 0 {
            return result;
        }
        let result = match result {
            Err(source)
                if self.failure_origin == Some(ProviderTraceFailureOrigin::EventProjection) =>
            {
                return Err(self.normalize_failure(source));
            }
            other => other,
        };
        let last_progress_projection_error = if let Some(elapsed_ms) = self.last_progress_elapsed_ms
        {
            self.current_phase = ProviderPhase::LastProgress;
            self.project_provider_phase(ProviderPhaseEvent {
                request_id: self.request_id.clone(),
                endpoint: self.endpoint.clone(),
                phase: ProviderPhase::LastProgress,
                attempt: self.attempt,
                elapsed_ms,
                terminal_status: None,
                usage: None,
                failure: None,
            })
            .err()
        } else {
            None
        };
        let (result, provider_failure) = match result {
            Ok(summary) => (Ok(summary), None),
            Err(source)
                if matches!(
                    &source,
                    LlmError::ProviderRequestLimitExceeded { .. }
                        | LlmError::ProviderRequestImage(_)
                        | LlmError::ProviderFailure { .. }
                ) =>
            {
                (Err(source), None)
            }
            Err(source) => {
                let failure = self.provider_failure_for(&source);
                (
                    Err(LlmError::ProviderFailure {
                        failure: failure.clone(),
                        source: Box::new(source),
                    }),
                    Some(failure),
                )
            }
        };
        if let Some(source) = last_progress_projection_error {
            return Err(self.normalize_projection_failure(source, result.err()));
        }

        match result {
            Ok(summary) => {
                let terminal_status = if summary.finish_reason == FinishReason::Cancelled {
                    ProviderTerminalStatus::Cancelled
                } else {
                    ProviderTerminalStatus::Completed
                };
                self.current_phase = ProviderPhase::ProviderTerminal;
                if let Err(source) = self.project_provider_phase(ProviderPhaseEvent {
                    request_id: self.request_id.clone(),
                    endpoint: self.endpoint.clone(),
                    phase: ProviderPhase::ProviderTerminal,
                    attempt: self.attempt,
                    elapsed_ms: self.elapsed_ms(),
                    terminal_status: Some(terminal_status),
                    usage: summary.usage.clone(),
                    failure: None,
                }) {
                    return Err(self.normalize_failure(source));
                }
                Ok(summary)
            }
            Err(source) => {
                let Some(failure) = provider_failure else {
                    return Err(source);
                };
                let usage = source.token_usage().cloned();
                self.current_phase = ProviderPhase::ProviderTerminal;
                if let Err(projection_source) = self.project_provider_phase(ProviderPhaseEvent {
                    request_id: self.request_id.clone(),
                    endpoint: self.endpoint.clone(),
                    phase: ProviderPhase::ProviderTerminal,
                    attempt: self.attempt,
                    elapsed_ms: self.elapsed_ms(),
                    terminal_status: Some(ProviderTerminalStatus::Failed),
                    usage,
                    failure: Some(failure),
                }) {
                    return Err(self.normalize_projection_failure(projection_source, Some(source)));
                }
                Err(source)
            }
        }
    }

    fn normalize_failure(&self, source: LlmError) -> LlmError {
        self.normalize_projection_failure(source, None)
    }

    fn normalize_projection_failure(
        &self,
        projection_source: LlmError,
        pending_provider_error: Option<LlmError>,
    ) -> LlmError {
        let failure = self.failure_for(&projection_source);
        LlmError::ProviderFailure {
            failure,
            source: Box::new(pending_provider_error.unwrap_or(projection_source)),
        }
    }

    fn failure_for(&self, source: &LlmError) -> ProviderFailure {
        self.failure_for_origin(source, self.failure_origin)
    }

    fn provider_failure_for(&self, source: &LlmError) -> ProviderFailure {
        self.failure_for_origin(source, None)
    }

    fn failure_for_origin(
        &self,
        source: &LlmError,
        failure_origin: Option<ProviderTraceFailureOrigin>,
    ) -> ProviderFailure {
        let projection_failed = failure_origin == Some(ProviderTraceFailureOrigin::EventProjection);
        let (kind, status, code) = if projection_failed {
            (ProviderFailureKind::EventProjection, None, None)
        } else {
            match source {
                LlmError::Http(error) if error.is_connect() => {
                    (ProviderFailureKind::Connect, None, None)
                }
                error if is_disconnect(error) => (ProviderFailureKind::Disconnected, None, None),
                // reqwest classifies bytes_stream body-receive errors as decode errors too.
                LlmError::Http(error) if error.is_decode() => {
                    (ProviderFailureKind::Decode, None, None)
                }
                LlmError::ProviderRequestTimeout { .. } => {
                    (ProviderFailureKind::RequestTimeout, None, None)
                }
                LlmError::ProviderResponseStartTimeout { .. } => {
                    (ProviderFailureKind::ResponseStartTimeout, None, None)
                }
                LlmError::ProviderStreamIdleTimeout { .. } => {
                    (ProviderFailureKind::StreamIdleTimeout, None, None)
                }
                LlmError::ProviderStreamLimitExceeded { .. } => {
                    (ProviderFailureKind::Protocol, None, None)
                }
                LlmError::ProviderRejected { status, code, .. } => {
                    (ProviderFailureKind::HttpStatus, *status, code.clone())
                }
                LlmError::ProviderGenerationFailed { code, .. } => {
                    (ProviderFailureKind::Generation, None, code.clone())
                }
                LlmError::IncompleteResponse { .. } => {
                    (ProviderFailureKind::Generation, None, None)
                }
                LlmError::Json(_) => (ProviderFailureKind::Decode, None, None),
                LlmError::Message(_)
                    if matches!(
                        self.current_phase,
                        ProviderPhase::HeadersReceived
                            | ProviderPhase::FirstProgress
                            | ProviderPhase::LastProgress
                    ) =>
                {
                    (ProviderFailureKind::Protocol, None, None)
                }
                _ => (ProviderFailureKind::Other, None, None),
            }
        };
        ProviderFailure {
            request_id: self.request_id.clone(),
            endpoint: self.endpoint.clone(),
            phase: self.current_phase,
            attempt: self.attempt,
            elapsed_ms: self.elapsed_ms(),
            kind,
            status,
            code,
            message: match source {
                LlmError::Http(error) => http_failure_message(error),
                _ => source.to_string(),
            },
        }
    }
}

fn http_failure_message(error: &(dyn std::error::Error + 'static)) -> String {
    use std::fmt::Write as _;

    let mut message = BoundedDiagnostic::new(HTTP_FAILURE_MESSAGE_LIMIT_BYTES);
    let _ = write!(message, "llm http error: {}", safe_http_error_source(error));
    let mut source = error.source();
    for depth in 1..=HTTP_FAILURE_SOURCE_DEPTH {
        let Some(current) = source else {
            return message.finish();
        };
        if write!(
            message,
            "; source[{depth}]={}",
            safe_http_error_source(current)
        )
        .is_err()
        {
            return message.finish();
        }
        source = current.source();
    }
    if source.is_some() {
        let _ = message.write_str("; source[...]=<depth limit>");
    }
    message.finish()
}

fn safe_http_error_source(error: &(dyn std::error::Error + 'static)) -> String {
    use std::fmt::Write as _;

    let mut text = BoundedDiagnostic::new(HTTP_FAILURE_SOURCE_LIMIT_BYTES);
    if let Some(error) = error.downcast_ref::<reqwest::Error>() {
        // A nested reqwest error may still own a URL even after the outer error was scrubbed.
        let category = if error.is_decode() {
            "error decoding response body"
        } else if error.is_connect() {
            "connection failed"
        } else if error.is_timeout() {
            "request timed out"
        } else if error.is_body() {
            "request or response body error"
        } else if error.is_builder() {
            "builder error"
        } else if error.is_request() {
            "error sending request"
        } else {
            "HTTP transport error"
        };
        let _ = text.write_str(category);
    } else if let Some(error) = error.downcast_ref::<std::io::Error>() {
        // Custom I/O messages can contain caller data; retain typed OS facts instead.
        let _ = write!(
            text,
            "io kind={:?}, os_code={:?}",
            error.kind(),
            error.raw_os_error()
        );
    } else {
        let _ = write!(text, "{error}");
    }
    let text = text.finish();
    let lower = text.to_ascii_lowercase();
    if [
        "://",
        "authorization",
        "bearer ",
        "api_key",
        "api-key",
        "apikey",
        "password",
        "secret",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        "<redacted transport detail>".to_string()
    } else {
        text
    }
}

struct BoundedDiagnostic {
    text: String,
    maximum: usize,
    truncated: bool,
}

impl BoundedDiagnostic {
    fn new(maximum: usize) -> Self {
        Self {
            text: String::with_capacity(maximum),
            maximum,
            truncated: false,
        }
    }

    fn finish(mut self) -> String {
        if self.truncated {
            let mut end = self.text.len().min(self.maximum.saturating_sub(3));
            while !self.text.is_char_boundary(end) {
                end -= 1;
            }
            self.text.truncate(end);
            self.text.push_str("...");
        }
        self.text
    }
}

impl fmt::Write for BoundedDiagnostic {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let remaining = self.maximum.saturating_sub(self.text.len());
        if value.len() <= remaining {
            self.text.push_str(value);
            return Ok(());
        }
        let mut end = remaining;
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        self.text.push_str(&value[..end]);
        self.truncated = true;
        Err(fmt::Error)
    }
}

impl LlmEventSink for ProviderTraceSink<'_> {
    fn push(&mut self, event: LlmEvent) -> Result<(), LlmError> {
        self.project_model_event(event)
    }

    fn provider_phase(&mut self, event: ProviderPhaseEvent) -> Result<(), LlmError> {
        self.current_phase = event.phase;
        self.project_provider_phase(event)
    }
}

#[derive(Debug, Clone, Copy)]
struct OperationDeadline {
    started_at: Instant,
    timeout: Option<Duration>,
    timeout_ms: u64,
}

impl OperationDeadline {
    fn new(timeout_ms: u64) -> Self {
        let started_at = Instant::now();
        Self {
            started_at,
            timeout: (timeout_ms > 0).then(|| Duration::from_millis(timeout_ms)),
            timeout_ms,
        }
    }

    fn remaining(self) -> Option<Duration> {
        self.timeout
            .map(|timeout| timeout.saturating_sub(self.started_at.elapsed()))
    }
}

#[derive(Debug)]
struct ResponseFailure {
    status: StatusCode,
    code: Option<String>,
    param: Option<String>,
    message: String,
}

fn parse_response_failure_body(
    status: StatusCode,
    body: &[u8],
    body_was_truncated: bool,
) -> ResponseFailure {
    let body = String::from_utf8_lossy(body);
    let parsed = serde_json::from_str::<Value>(&body).ok();
    let error = parsed.as_ref().and_then(|value| value.get("error"));
    let code = error
        .and_then(|value| value.get("code").or_else(|| value.get("type")))
        .and_then(Value::as_str)
        .map(str::to_string);
    let param = error
        .and_then(|value| value.get("param"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let message = error
        .and_then(|value| value.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| summarize_failure_body(&body, body_was_truncated));
    ResponseFailure {
        status,
        code,
        param,
        message,
    }
}

async fn read_provider_failure_body_bounded(
    response: reqwest::Response,
    cancel: &CancellationToken,
    deadline: &OperationDeadline,
) -> Result<Option<(Vec<u8>, bool)>, LlmError> {
    let declared_length = response
        .content_length()
        .and_then(|length| usize::try_from(length).ok());
    let mut stream = response.bytes_stream();
    let mut body = Vec::with_capacity(PROVIDER_FAILURE_BODY_LIMIT_BYTES.min(8 * 1024));
    loop {
        let next = if let Some(timeout) = deadline.remaining() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(None),
                result = tokio::time::timeout(timeout, stream.next()) => match result {
                    Ok(next) => next,
                    Err(_) => {
                        return Err(LlmError::ProviderRequestTimeout {
                            timeout_ms: deadline.timeout_ms,
                        });
                    }
                },
            }
        } else {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Ok(None),
                next = stream.next() => next,
            }
        };
        let Some(chunk) = next else {
            return Ok(Some((body, false)));
        };
        let Ok(chunk) = chunk else {
            return Ok(Some((body, true)));
        };
        let remaining = PROVIDER_FAILURE_BODY_LIMIT_BYTES.saturating_sub(body.len());
        if remaining == 0 {
            return Ok(Some((body, true)));
        }
        let retained = remaining.min(chunk.len());
        body.extend_from_slice(&chunk[..retained]);
        if retained < chunk.len() {
            return Ok(Some((body, true)));
        }
        if declared_length == Some(body.len()) {
            return Ok(Some((body, false)));
        }
        if body.len() == PROVIDER_FAILURE_BODY_LIMIT_BYTES {
            return Ok(Some((body, true)));
        }
    }
}

async fn parse_response_failure_until_cancelled(
    response: reqwest::Response,
    cancel: &CancellationToken,
    deadline: &OperationDeadline,
) -> Result<Option<ResponseFailure>, LlmError> {
    let status = response.status();
    let Some((body, body_was_truncated)) =
        read_provider_failure_body_bounded(response, cancel, deadline).await?
    else {
        return Ok(None);
    };
    Ok(Some(parse_response_failure_body(
        status,
        &body,
        body_was_truncated,
    )))
}

fn bounded_response_bytes(
    response: reqwest::Response,
    maximum: u64,
) -> impl Stream<Item = Result<bytes::Bytes, LlmError>> {
    let mut observed = 0_u64;
    response.bytes_stream().map(move |chunk| {
        let chunk = chunk.map_err(|error| LlmError::Http(error.without_url()))?;
        observed = observed.saturating_add(chunk.len() as u64);
        if observed > maximum {
            return Err(LlmError::ProviderStreamLimitExceeded {
                surface: ProviderStreamLimit::RawBytes,
                actual: observed,
                maximum,
            });
        }
        Ok(chunk)
    })
}

struct ProviderStreamBudget {
    limits: crate::config::ProviderStreamLimits,
    idle_timeout_ms: u64,
    idle_deadline: OperationDeadline,
    event_count: u64,
    tool_calls: HashSet<String>,
    tool_argument_bytes: HashMap<String, u64>,
}

impl ProviderStreamBudget {
    fn new(limits: crate::config::ProviderStreamLimits, idle_timeout_ms: u64) -> Self {
        Self {
            limits,
            idle_timeout_ms,
            idle_deadline: OperationDeadline::new(idle_timeout_ms),
            event_count: 0,
            tool_calls: HashSet::new(),
            tool_argument_bytes: HashMap::new(),
        }
    }

    fn wait_timeout(&self) -> Option<Duration> {
        self.idle_deadline.remaining()
    }

    fn timeout_error(&self) -> LlmError {
        LlmError::ProviderStreamIdleTimeout {
            timeout_ms: self.idle_timeout_ms,
        }
    }

    fn missing_terminal_error(&self, message: &'static str) -> LlmError {
        // A clean EOF without an SSE event can be a successful HTTP response
        // from the wrong endpoint. Transport errors are handled separately.
        if self.event_count == 0 {
            LlmError::Message(message.to_owned())
        } else {
            LlmError::ProviderStreamClosed(message)
        }
    }

    fn record_event(&mut self) -> Result<(), LlmError> {
        self.idle_deadline = OperationDeadline::new(self.idle_timeout_ms);
        self.event_count = self.event_count.saturating_add(1);
        ensure_stream_limit(
            ProviderStreamLimit::EventCount,
            self.event_count,
            self.limits.max_events,
        )
    }

    fn record_tool_call(&mut self, key: impl Into<String>) -> Result<(), LlmError> {
        let key = key.into();
        if self.tool_calls.insert(key) {
            ensure_stream_limit(
                ProviderStreamLimit::ToolCallCount,
                self.tool_calls.len() as u64,
                self.limits.max_tool_calls,
            )?;
        }
        Ok(())
    }

    fn record_projected_events(&mut self, events: &[LlmEvent]) -> Result<(), LlmError> {
        for event in events {
            match event {
                LlmEvent::ToolCallStart { call_id, .. } => {
                    self.record_tool_call(format!("responses:{call_id}"))?;
                }
                // Responses arguments are admitted by the accumulator before its
                // canonical per-call argument value is mutated. Recounting the
                // projected full value here would create a second budget owner.
                LlmEvent::ToolCallArgsDelta { .. } => {}
                LlmEvent::TextDelta(_)
                | LlmEvent::ReasoningSummaryDelta(_)
                | LlmEvent::Finished { .. } => {}
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct ProviderStreamBudgetStage {
    new_tool_calls: HashSet<String>,
    tool_argument_bytes: HashMap<String, u64>,
}

impl ProviderStreamBudgetStage {
    fn record_tool_call(
        &mut self,
        budget: &ProviderStreamBudget,
        key: String,
    ) -> Result<(), LlmError> {
        if budget.tool_calls.contains(&key) || self.new_tool_calls.contains(&key) {
            return Ok(());
        }
        let actual = (budget.tool_calls.len() as u64)
            .saturating_add(self.new_tool_calls.len() as u64)
            .saturating_add(1);
        ensure_stream_limit(
            ProviderStreamLimit::ToolCallCount,
            actual,
            budget.limits.max_tool_calls,
        )?;
        self.new_tool_calls.insert(key);
        Ok(())
    }

    fn record_tool_arguments(
        &mut self,
        budget: &ProviderStreamBudget,
        key: &str,
        delta_bytes: u64,
    ) -> Result<(), LlmError> {
        let prior = budget
            .tool_argument_bytes
            .get(key)
            .copied()
            .unwrap_or_default();
        let staged = self
            .tool_argument_bytes
            .get(key)
            .copied()
            .unwrap_or_default();
        let actual = prior.saturating_add(staged).saturating_add(delta_bytes);
        ensure_stream_limit(
            ProviderStreamLimit::ToolCallArgumentBytes,
            actual,
            budget.limits.max_tool_call_argument_bytes,
        )?;
        let total = self.tool_argument_bytes.entry(key.to_string()).or_default();
        *total = total.saturating_add(delta_bytes);
        Ok(())
    }

    fn commit(self, budget: &mut ProviderStreamBudget) {
        budget.tool_calls.extend(self.new_tool_calls);
        for (key, delta_bytes) in self.tool_argument_bytes {
            let total = budget.tool_argument_bytes.entry(key).or_default();
            *total = total.saturating_add(delta_bytes);
        }
    }
}

fn ensure_stream_limit(
    surface: ProviderStreamLimit,
    actual: u64,
    maximum: u64,
) -> Result<(), LlmError> {
    if actual > maximum {
        return Err(LlmError::ProviderStreamLimitExceeded {
            surface,
            actual,
            maximum,
        });
    }
    Ok(())
}

fn resolve_finish_reason(
    finish_reason: Option<FinishReason>,
    has_tool_calls: bool,
) -> Result<FinishReason, LlmError> {
    match (finish_reason, has_tool_calls) {
        (None, _) => Err(LlmError::Message(
            "openai-compatible stream ended without a finish_reason".to_string(),
        )),
        (Some(FinishReason::ToolCall), false) => Err(LlmError::Message(
            "openai-compatible stream ended with finish_reason=tool_calls but no complete tool call"
                .to_string(),
        )),
        (Some(FinishReason::ToolCall), true) => Ok(FinishReason::ToolCall),
        (Some(finish_reason), true) => Err(LlmError::Message(format!(
            "openai-compatible stream ended with finish_reason={finish_reason:?} and a tool-call payload"
        ))),
        (Some(finish_reason), _) => Ok(finish_reason),
    }
}

fn validate_streamed_tool_calls(
    tool_calls: &HashMap<usize, PartialToolCall>,
) -> Result<bool, LlmError> {
    if tool_calls.is_empty() {
        return Ok(false);
    }
    for (delta_index, entry) in tool_calls {
        if entry
            .call_id
            .as_deref()
            .is_none_or(|call_id| call_id.trim().is_empty())
        {
            return Err(LlmError::Message(format!(
                "openai-compatible stream ended with a tool call that has no call id at delta index {delta_index}"
            )));
        }
        let Some(tool_name) = entry
            .tool_name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
        else {
            return Err(stream_missing_tool_name_error(*delta_index));
        };
        if !entry.saw_arguments_field {
            return Err(LlmError::Message(format!(
                "openai-compatible stream ended without an arguments field for tool `{tool_name}` at delta index {delta_index}"
            )));
        }
    }
    Ok(true)
}

fn stream_missing_tool_name_error(delta_index: usize) -> LlmError {
    LlmError::Message(format!(
        "openai-compatible stream ended with tool-call arguments but no function.name for delta index {delta_index}"
    ))
}

async fn sleep_retry_delay_until_deadline(
    delay: Duration,
    cancel: &CancellationToken,
    deadline: &OperationDeadline,
) -> bool {
    let sleep_for = deadline
        .remaining()
        .map_or(delay, |remaining| remaining.min(delay));
    if sleep_for.is_zero() {
        return !cancel.is_cancelled() && deadline.remaining().is_none_or(|left| !left.is_zero());
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => false,
        _ = tokio::time::sleep(sleep_for) => deadline
            .remaining()
            .is_none_or(|remaining| !remaining.is_zero()),
    }
}

fn summarize_failure_body(body: &str, source_was_truncated: bool) -> String {
    let content_limit = PROVIDER_FAILURE_SUMMARY_LIMIT_BYTES.saturating_sub(3);
    let mut compact = String::with_capacity(PROVIDER_FAILURE_SUMMARY_LIMIT_BYTES);
    let mut was_truncated = source_was_truncated;
    for segment in body.split_whitespace() {
        let separator_len = usize::from(!compact.is_empty());
        let remaining = content_limit.saturating_sub(compact.len());
        if remaining <= separator_len {
            was_truncated = true;
            break;
        }
        if separator_len > 0 {
            compact.push(' ');
        }
        let remaining = content_limit.saturating_sub(compact.len());
        if segment.len() <= remaining {
            compact.push_str(segment);
            continue;
        }
        let mut end = remaining;
        while end > 0 && !segment.is_char_boundary(end) {
            end -= 1;
        }
        compact.push_str(&segment[..end]);
        was_truncated = true;
        break;
    }
    if compact.is_empty() {
        "request failed without a response body".to_string()
    } else {
        if was_truncated {
            compact.push_str("...");
        }
        compact
    }
}

fn is_disconnect(error: &LlmError) -> bool {
    use std::error::Error;
    use std::io::ErrorKind;

    let http = match error {
        LlmError::ProviderStreamClosed(_) => return true,
        LlmError::Http(e) if !e.is_timeout() && !e.is_connect() => e,
        _ => return false,
    };
    // reqwest wraps a truncated body as Decode. Match the transport cause,
    // never an arbitrary provider message, JSON failure or SSE parse error.
    let mut source = http.source();
    while let Some(cause) = source {
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            if matches!(
                io.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::NotConnected
            ) {
                return true;
            }
        } else if cause.to_string() == "connection closed before message completed" {
            // HTTP/1 peer closed before headers. reqwest exposes no typed flag for it.
            return true;
        }
        source = cause.source();
    }
    false
}

fn is_rate_limit_error(error: &LlmError) -> bool {
    match error {
        LlmError::ProviderRejected {
            status: Some(429), ..
        } => true,
        LlmError::ProviderGenerationFailed { code, .. } => {
            matches!(code.as_deref(), Some("429" | "rate_limit_exceeded"))
        }
        _ => false,
    }
}

fn responses_event_allows_rate_limit_replay(event: &Value) -> bool {
    let metadata_or_error = matches!(
        event.get("type").and_then(Value::as_str),
        Some(
            "response.created"
                | "response.queued"
                | "response.in_progress"
                | "response.failed"
                | "error"
        )
    );
    metadata_or_error
        && !responses_frame_has_model_data(event)
        && event
            .get("response")
            .is_none_or(|response| !responses_frame_has_model_data(response))
}

fn responses_frame_has_model_data(frame: &Value) -> bool {
    frame.get("usage").is_some_and(|usage| !usage.is_null())
        || [
            "output",
            "delta",
            "arguments",
            "content",
            "reasoning",
            "reasoning_content",
            "tool_calls",
        ]
        .iter()
        .any(|key| {
            frame.get(key).is_some_and(|value| match value {
                Value::Null => false,
                Value::String(text) => !text.is_empty(),
                Value::Array(items) => !items.is_empty(),
                _ => true,
            })
        })
}

fn retry_after_delay(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let mut values = headers.get_all(reqwest::header::RETRY_AFTER).iter();
    let value = values.next()?.to_str().ok()?.trim();
    if values.next().is_some() {
        return None;
    }
    if value.bytes().all(|byte| byte.is_ascii_digit()) {
        return value.parse().ok().map(Duration::from_secs);
    }
    let date = httpdate::parse_http_date(value).ok()?;
    Some(date.duration_since(now).unwrap_or_default())
}

fn retry_delay_ms(attempt: u16) -> u64 {
    let pow = RETRY_BACKOFF_FACTOR.saturating_pow(u32::from(attempt.saturating_sub(1)));
    (RETRY_INITIAL_DELAY_MS.saturating_mul(pow)).min(RETRY_MAX_DELAY_MS)
}

#[derive(Default)]
struct ChatStreamAccumulator {
    finish_reason: Option<FinishReason>,
    tool_calls: HashMap<usize, PartialToolCall>,
    call_id_to_delta_index: HashMap<String, usize>,
    assistant_text: ChatAssistantTextHoldback,
    reasoning_content: Option<String>,
}

struct ChatChunkUpdate {
    events: Vec<LlmEvent>,
    saw_terminal_signal: bool,
}

impl ChatStreamAccumulator {
    fn flush_assistant_text_before_early_exit(
        &mut self,
        sink: &mut dyn LlmEventSink,
    ) -> Result<(), LlmError> {
        let mut events = Vec::with_capacity(1);
        self.assistant_text.flush_before_early_exit(&mut events);
        for event in events {
            sink.push(event)?;
        }
        Ok(())
    }

    fn apply_chunk(
        &mut self,
        chunk: OpenAiChatChunk,
        stream_budget: &mut ProviderStreamBudget,
    ) -> Result<ChatChunkUpdate, LlmError> {
        let mut journal = ChatChunkJournal::new(self);
        let mut budget_stage = ProviderStreamBudgetStage::default();
        let result =
            self.apply_chunk_transaction(chunk, stream_budget, &mut budget_stage, &mut journal);
        match result {
            Ok(update) => {
                budget_stage.commit(stream_budget);
                Ok(update)
            }
            Err(error) => {
                journal.rollback(self);
                Err(error)
            }
        }
    }

    fn apply_chunk_transaction(
        &mut self,
        chunk: OpenAiChatChunk,
        stream_budget: &ProviderStreamBudget,
        budget_stage: &mut ProviderStreamBudgetStage,
        journal: &mut ChatChunkJournal,
    ) -> Result<ChatChunkUpdate, LlmError> {
        let mut events = Vec::new();
        let mut saw_terminal_signal = false;
        if chunk.choices.len() > 1 {
            return Err(LlmError::Message(format!(
                "openai-compatible stream returned {} choice entries in one chunk; moyAI admits at most one choice entry for index `0`",
                chunk.choices.len()
            )));
        }
        if !chunk.choices.is_empty() && self.finish_reason.is_some() {
            let choice = &chunk.choices[0];
            let delta = &choice.delta;
            // Some providers repeat the terminal choice alongside final usage.
            // Accept metadata only; do not append output or finish it again.
            if chunk.usage.is_some()
                && choice.index == 0
                && choice
                    .finish_reason
                    .as_deref()
                    .and_then(|value| parse_finish_reason(value).ok())
                    == self.finish_reason
                && delta.content.as_deref().is_none_or(str::is_empty)
                && delta.tool_calls.is_none()
                && delta.reasoning_content.is_none()
                && delta.reasoning.is_none()
                && delta
                    .additional_fields
                    .iter()
                    .all(|(key, value)| key == "role" && value.as_str() == Some("assistant"))
            {
                return Ok(ChatChunkUpdate {
                    events,
                    saw_terminal_signal,
                });
            }
            return Err(LlmError::Message(
                "openai-compatible stream returned a non-empty choices chunk after choice index `0` was terminal"
                    .to_string(),
            ));
        }
        for choice in chunk.choices {
            if choice.index != 0 {
                return Err(LlmError::Message(format!(
                    "openai-compatible stream returned unsupported choice index `{}`; moyAI admits exactly choice index `0`",
                    choice.index
                )));
            }
            let reasoning = match (choice.delta.reasoning_content, choice.delta.reasoning) {
                (Some(left), Some(right)) => {
                    let left = left.into_string();
                    if left != right.into_string() {
                        return Err(LlmError::Message(
                            "openai-compatible stream returned conflicting private reasoning aliases".into(),
                        ));
                    }
                    Some(left)
                }
                (Some(value), None) | (None, Some(value)) => Some(value.into_string()),
                (None, None) => None,
            };
            if let Some(reasoning) = reasoning {
                self.reasoning_content
                    .get_or_insert_with(String::new)
                    .push_str(&reasoning);
            }
            if let Some(value) = choice.delta.content {
                self.assistant_text.push_delta(value, &mut events);
            }
            if let Some(deltas) = choice.delta.tool_calls {
                for delta in deltas {
                    journal.checkpoint_tool_call(self, delta.index);
                    self.apply_tool_call_delta(
                        delta,
                        stream_budget,
                        budget_stage,
                        journal,
                        &mut events,
                    )?;
                }
            }
            if let Some(value) = choice.finish_reason {
                let finish_reason = parse_finish_reason(&value)?;
                self.record_finish_reason(finish_reason)?;
                saw_terminal_signal = true;
            }
        }
        if saw_terminal_signal {
            let has_complete_tool_calls = validate_streamed_tool_calls(&self.tool_calls)?;
            let finish_reason = resolve_finish_reason(self.finish_reason, has_complete_tool_calls)?;
            self.assistant_text
                .finish(finish_reason, has_complete_tool_calls, &mut events);
        }
        Ok(ChatChunkUpdate {
            events,
            saw_terminal_signal,
        })
    }

    fn apply_tool_call_delta(
        &mut self,
        delta: crate::llm::dto::OpenAiToolCallDelta,
        stream_budget: &ProviderStreamBudget,
        budget_stage: &mut ProviderStreamBudgetStage,
        journal: &mut ChatChunkJournal,
        events: &mut Vec<LlmEvent>,
    ) -> Result<(), LlmError> {
        let delta_index = delta.index;
        let budget_key = format!("chat:{delta_index}");
        budget_stage.record_tool_call(stream_budget, budget_key.clone())?;
        if let Some(call_id) = delta.id {
            if let Some(inserted_alias) = self.bind_call_id(delta_index, call_id)? {
                journal.inserted_call_id_aliases.push(inserted_alias);
            }
        }
        let entry = self.tool_calls.entry(delta_index).or_default();
        if let Some(function) = delta.function {
            if let Some(name) = function.name {
                entry.record_tool_name(name, delta_index)?;
            }
            if let Some(arguments) = function.arguments {
                entry.saw_arguments_field = true;
                budget_stage.record_tool_arguments(
                    stream_budget,
                    &budget_key,
                    arguments.len() as u64,
                )?;
                entry.arguments.push_str(&arguments);
            }
        }
        if !entry.started {
            if let Some((call_id, tool_name)) = entry.identity() {
                events.push(LlmEvent::ToolCallStart { call_id, tool_name });
                entry.started = true;
            }
        }
        if entry.started && entry.emitted_len < entry.arguments.len() {
            events.push(LlmEvent::ToolCallArgsDelta {
                call_id: entry.call_id.clone().unwrap_or_default(),
                delta: entry.arguments_delta(),
            });
        }
        Ok(())
    }

    fn bind_call_id(
        &mut self,
        delta_index: usize,
        call_id: String,
    ) -> Result<Option<String>, LlmError> {
        if let Some(existing_index) = self.call_id_to_delta_index.get(&call_id)
            && *existing_index != delta_index
        {
            return Err(LlmError::Message(format!(
                "openai-compatible stream associated provider call id `{call_id}` with multiple tool delta indices (`{existing_index}` and `{delta_index}`)"
            )));
        }
        let alias_is_new = !self.call_id_to_delta_index.contains_key(&call_id);
        self.tool_calls
            .entry(delta_index)
            .or_default()
            .record_call_id(call_id.clone(), delta_index)?;
        if alias_is_new {
            self.call_id_to_delta_index
                .insert(call_id.clone(), delta_index);
            Ok(Some(call_id))
        } else {
            Ok(None)
        }
    }

    fn record_finish_reason(&mut self, finish_reason: FinishReason) -> Result<(), LlmError> {
        if let Some(existing) = self.finish_reason {
            if existing != finish_reason {
                return Err(LlmError::Message(format!(
                    "openai-compatible stream returned conflicting finish reasons `{existing:?}` and `{finish_reason:?}` for choice index `0`"
                )));
            }
            return Ok(());
        }
        self.finish_reason = Some(finish_reason);
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ChatAssistantTextHoldback {
    pending: String,
    passthrough: bool,
}

impl ChatAssistantTextHoldback {
    fn push_delta(&mut self, delta: String, events: &mut Vec<LlmEvent>) {
        if self.passthrough {
            events.push(LlmEvent::TextDelta(delta));
            return;
        }

        if self.pending.len().saturating_add(delta.len()) > CHATML_ARTIFACT_HOLDBACK_MAX_BYTES {
            self.flush_pending(events);
            if !delta.is_empty() {
                events.push(LlmEvent::TextDelta(delta));
            }
            self.passthrough = true;
            return;
        }

        self.pending.push_str(&delta);
        if classify_chatml_artifact_candidate(&self.pending) == ChatmlArtifactCandidate::No
            && !is_complete_chatml_artifact_sequence(&self.pending)
        {
            self.flush_pending(events);
            self.passthrough = true;
        }
    }

    fn finish(
        &mut self,
        finish_reason: FinishReason,
        has_complete_tool_calls: bool,
        events: &mut Vec<LlmEvent>,
    ) {
        if self.passthrough {
            return;
        }

        let suppress = finish_reason == FinishReason::ToolCall
            && has_complete_tool_calls
            && is_complete_chatml_artifact_sequence(&self.pending);
        if suppress {
            self.pending.clear();
        } else {
            self.flush_pending(events);
        }
        self.passthrough = true;
    }

    fn flush_before_early_exit(&mut self, events: &mut Vec<LlmEvent>) {
        if self.passthrough {
            return;
        }
        self.flush_pending(events);
        self.passthrough = true;
    }

    fn flush_pending(&mut self, events: &mut Vec<LlmEvent>) {
        if !self.pending.is_empty() {
            events.push(LlmEvent::TextDelta(std::mem::take(&mut self.pending)));
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChatmlArtifactCandidate {
    Complete,
    Prefix,
    No,
}

fn classify_chatml_artifact_candidate(mut value: &str) -> ChatmlArtifactCandidate {
    loop {
        value = value.trim_start_matches(char::is_whitespace);
        if value.is_empty() {
            return ChatmlArtifactCandidate::Complete;
        }

        if let Some(artifact) = CHATML_ROLE_BOUNDARY_ARTIFACTS
            .iter()
            .find(|artifact| value.starts_with(**artifact))
        {
            value = &value[artifact.len()..];
            continue;
        }

        return if CHATML_ROLE_BOUNDARY_ARTIFACTS
            .iter()
            .any(|artifact| artifact.starts_with(value))
        {
            ChatmlArtifactCandidate::Prefix
        } else {
            ChatmlArtifactCandidate::No
        };
    }
}

fn is_complete_chatml_artifact_sequence(mut value: &str) -> bool {
    // A bare start token is complete structural content at a tool terminal, but it is also the
    // prefix of every role-qualified marker while chunks are still arriving. Keep this terminal
    // grammar separate from the prefix classifier so `<|im_start|>us` remains held for `user`.
    loop {
        value = value.trim_start_matches(char::is_whitespace);
        if value.is_empty() {
            return true;
        }

        if let Some(artifact) = CHATML_ROLE_BOUNDARY_ARTIFACTS
            .iter()
            .find(|artifact| value.starts_with(**artifact))
        {
            value = &value[artifact.len()..];
            continue;
        }
        if let Some(remaining) = value.strip_prefix(CHATML_BARE_START_ARTIFACT) {
            value = remaining;
            continue;
        }
        return false;
    }
}

struct ChatChunkJournal {
    original_finish_reason: Option<FinishReason>,
    tool_call_checkpoints: Vec<PartialToolCallCheckpoint>,
    inserted_call_id_aliases: Vec<String>,
    original_assistant_text: ChatAssistantTextHoldback,
    original_reasoning_len: Option<usize>,
}

impl ChatChunkJournal {
    fn new(accumulator: &ChatStreamAccumulator) -> Self {
        Self {
            original_finish_reason: accumulator.finish_reason,
            tool_call_checkpoints: Vec::new(),
            inserted_call_id_aliases: Vec::new(),
            original_assistant_text: accumulator.assistant_text.clone(),
            original_reasoning_len: accumulator.reasoning_content.as_ref().map(String::len),
        }
    }

    fn checkpoint_tool_call(&mut self, accumulator: &ChatStreamAccumulator, delta_index: usize) {
        self.tool_call_checkpoints
            .push(PartialToolCallCheckpoint::capture(accumulator, delta_index));
    }

    fn rollback(self, accumulator: &mut ChatStreamAccumulator) {
        for alias in self.inserted_call_id_aliases.into_iter().rev() {
            accumulator.call_id_to_delta_index.remove(&alias);
        }
        for checkpoint in self.tool_call_checkpoints.into_iter().rev() {
            checkpoint.rollback(accumulator);
        }
        accumulator.finish_reason = self.original_finish_reason;
        accumulator.assistant_text = self.original_assistant_text;
        match self.original_reasoning_len {
            Some(length) => {
                if let Some(reasoning) = accumulator.reasoning_content.as_mut() {
                    reasoning.truncate(length);
                }
            }
            None => accumulator.reasoning_content = None,
        }
    }
}

struct PartialToolCallCheckpoint {
    delta_index: usize,
    existed: bool,
    call_id_was_none: bool,
    tool_name_was_none: bool,
    arguments_len: usize,
    saw_arguments_field: bool,
    emitted_len: usize,
    started: bool,
}

impl PartialToolCallCheckpoint {
    fn capture(accumulator: &ChatStreamAccumulator, delta_index: usize) -> Self {
        let Some(entry) = accumulator.tool_calls.get(&delta_index) else {
            return Self {
                delta_index,
                existed: false,
                call_id_was_none: true,
                tool_name_was_none: true,
                arguments_len: 0,
                saw_arguments_field: false,
                emitted_len: 0,
                started: false,
            };
        };
        Self {
            delta_index,
            existed: true,
            call_id_was_none: entry.call_id.is_none(),
            tool_name_was_none: entry.tool_name.is_none(),
            arguments_len: entry.arguments.len(),
            saw_arguments_field: entry.saw_arguments_field,
            emitted_len: entry.emitted_len,
            started: entry.started,
        }
    }

    fn rollback(self, accumulator: &mut ChatStreamAccumulator) {
        if !self.existed {
            accumulator.tool_calls.remove(&self.delta_index);
            return;
        }
        let Some(entry) = accumulator.tool_calls.get_mut(&self.delta_index) else {
            return;
        };
        if self.call_id_was_none {
            entry.call_id = None;
        }
        if self.tool_name_was_none {
            entry.tool_name = None;
        }
        entry.arguments.truncate(self.arguments_len);
        entry.saw_arguments_field = self.saw_arguments_field;
        entry.emitted_len = self.emitted_len;
        entry.started = self.started;
    }
}

#[derive(Default)]
struct PartialToolCall {
    call_id: Option<String>,
    tool_name: Option<String>,
    arguments: String,
    saw_arguments_field: bool,
    emitted_len: usize,
    started: bool,
}

impl PartialToolCall {
    fn record_call_id(&mut self, call_id: String, delta_index: usize) -> Result<(), LlmError> {
        if self
            .call_id
            .as_ref()
            .is_some_and(|existing| existing != &call_id)
        {
            return Err(LlmError::Message(format!(
                "openai-compatible stream changed the call id for tool delta index {delta_index}"
            )));
        }
        self.call_id = Some(call_id);
        Ok(())
    }

    fn record_tool_name(&mut self, tool_name: String, delta_index: usize) -> Result<(), LlmError> {
        if self
            .tool_name
            .as_ref()
            .is_some_and(|existing| existing != &tool_name)
        {
            return Err(LlmError::Message(format!(
                "openai-compatible stream changed the tool name for delta index {delta_index}"
            )));
        }
        self.tool_name = Some(tool_name);
        Ok(())
    }

    fn identity(&self) -> Option<(String, String)> {
        let call_id = self.call_id.as_ref()?;
        let tool_name = self.tool_name.as_ref()?;
        if call_id.trim().is_empty() || tool_name.trim().is_empty() {
            return None;
        }
        Some((call_id.clone(), tool_name.clone()))
    }

    fn arguments_delta(&mut self) -> String {
        let delta = self.arguments[self.emitted_len..].to_string();
        self.emitted_len = self.arguments.len();
        delta
    }
}

pub fn streaming_tool_call_late_name_preserves_typed_tool_identity_fixture_passes() -> bool {
    let mut call = PartialToolCall::default();
    call.arguments.push_str("{\"path\":\"src/main.rs\"}");
    call.saw_arguments_field = true;
    let no_identity_before_provider_id = call.identity().is_none();
    call.record_call_id("provider_call_0".to_string(), 0)
        .expect("first provider call id");
    let no_identity_before_name_delta = call.identity().is_none();
    let buffered_without_emission = call.emitted_len == 0;
    call.record_tool_name("write".to_string(), 0)
        .expect("first provider tool name");
    let identity = call.identity();
    let flushed_delta = call.arguments_delta();

    no_identity_before_provider_id
        && no_identity_before_name_delta
        && buffered_without_emission
        && identity == Some(("provider_call_0".to_string(), "write".to_string()))
        && flushed_delta == "{\"path\":\"src/main.rs\"}"
        && stream_missing_tool_name_error(0)
            .to_string()
            .contains("tool-call arguments but no function.name")
}

fn to_openai_request(request: &ChatRequest) -> Result<Value, LlmError> {
    if request.provider_target().api_mode() != ProviderApiMode::ChatCompletions {
        return Err(LlmError::Message(
            "Chat Completions request serialization requires provider_api_mode=chat_completions"
                .to_string(),
        ));
    }
    to_openai_request_with_reasoning(
        request,
        request.reasoning.as_ref(),
        request.reasoning_capability,
    )
}

pub(crate) fn to_openai_request_with_reasoning(
    request: &ChatRequest,
    _reasoning_request: Option<&ReasoningRequest>,
    _reasoning_capability: ProviderReasoningCapability,
) -> Result<Value, LlmError> {
    request.validate_provider_lifecycle()?;
    let mut messages = Vec::with_capacity(request.messages.len() + 1);
    let mut system_segments = vec![request.system_prompt.clone()];
    let mut non_system_messages = Vec::with_capacity(request.messages.len());
    for message in &request.messages {
        match message {
            ModelMessage::System { content } | ModelMessage::Developer { content } => {
                let trimmed = content.trim();
                if !trimmed.is_empty() {
                    system_segments.push(trimmed.to_string());
                }
            }
            other => non_system_messages.push(other),
        }
    }
    messages.push(OpenAiMessage {
        role: "system".to_string(),
        content: Some(OpenAiContent::Text(system_segments.join("\n\n"))),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
    });
    messages.extend(non_system_messages.into_iter().map(|message| {
        match message {
            ModelMessage::Agent { content } => OpenAiMessage {
                role: "user".to_string(),
                content: Some(OpenAiContent::Text(content.clone())),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            },
            ModelMessage::User { content } => OpenAiMessage {
                role: "user".to_string(),
                content: Some(OpenAiContent::Text(content.clone())),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            },
            ModelMessage::UserParts { parts } => OpenAiMessage {
                role: "user".to_string(),
                content: Some(OpenAiContent::Parts(
                    parts
                        .iter()
                        .map(|part| match part {
                            crate::llm::ModelContentPart::Text { text } => {
                                OpenAiContentPart::Text { text: text.clone() }
                            }
                            crate::llm::ModelContentPart::Image {
                                mime_type,
                                data_base64,
                            } => OpenAiContentPart::ImageUrl {
                                image_url: OpenAiImageUrl {
                                    url: format!("data:{mime_type};base64,{data_base64}"),
                                },
                            },
                        })
                        .collect(),
                )),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            },
            ModelMessage::Assistant { content } => OpenAiMessage {
                role: "assistant".to_string(),
                content: Some(OpenAiContent::Text(content.clone())),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
            },
            ModelMessage::AssistantToolCalls {
                content,
                tool_calls,
                continuation,
            } => OpenAiMessage {
                role: "assistant".to_string(),
                content: content
                    .as_ref()
                    .filter(|text| !text.trim().is_empty())
                    .cloned()
                    .map(OpenAiContent::Text),
                tool_calls: Some(
                    tool_calls
                        .iter()
                        .map(|tool_call| OpenAiMessageToolCall {
                            id: tool_call.call_id.clone(),
                            call_type: "function".to_string(),
                            function: OpenAiMessageToolCallFunction {
                                name: tool_call.tool_name.clone(),
                                arguments: tool_call.arguments_json.clone(),
                            },
                        })
                        .collect(),
                ),
                tool_call_id: None,
                reasoning_content: continuation
                    .as_ref()
                    .filter(|state| state.scope() == &request.continuation_scope())
                    .map(|state| state.reasoning_content().to_string()),
            },
            ModelMessage::Tool {
                call_id, result, ..
            } => OpenAiMessage {
                role: "tool".to_string(),
                content: Some(OpenAiContent::Text(result.clone())),
                tool_calls: None,
                tool_call_id: Some(call_id.clone()),
                reasoning_content: None,
            },
            ModelMessage::System { .. } | ModelMessage::Developer { .. } => {
                unreachable!("instruction messages are merged above")
            }
        }
    }));
    let base = OpenAiChatRequest {
        model: request.provider_target().model().to_string(),
        stream: true,
        stream_options: OpenAiStreamOptions {
            include_usage: true,
        },
        n: 1,
        messages,
        max_tokens: None,
        temperature: None,
        top_p: None,
        top_k: None,
        presence_penalty: None,
        frequency_penalty: None,
        seed: None,
        stop_sequences: Vec::new(),
        tools: request.tools.iter().map(openai_tool_schema).collect(),
        parallel_tool_calls: tool_surface_scoped_parallel_tool_calls_projection(
            request.tools.len(),
            request.parallel_tool_calls,
        ),
    };
    let mut body = serde_json::to_value(base)?;
    // Normal generation intentionally inherits the provider host's generation policy. Legacy
    // sampling, reasoning, and extra-body config remains readable, but the provider wire boundary
    // owns a stable structural request and never projects those generation overrides.
    if let Some(tool_choice) = request.tool_choice.as_ref().map(provider_tool_choice_json)
        && let Value::Object(base_map) = &mut body
    {
        base_map.insert("tool_choice".to_string(), tool_choice);
    }
    Ok(body)
}

pub(crate) fn provider_tool_choice_json(tool_choice: &ProviderToolChoice) -> Value {
    match tool_choice {
        ProviderToolChoice::Required => serde_json::json!("required"),
        ProviderToolChoice::Named { name } => serde_json::json!({
            "type": "function",
            "function": {
                "name": name
            }
        }),
    }
}

fn openai_tool_schema(tool: &ToolSchema) -> OpenAiToolSchema {
    OpenAiToolSchema {
        schema_type: "function".to_string(),
        function: OpenAiFunctionSchema {
            name: tool.name.clone(),
            description: tool.description.clone(),
            parameters: tool.input_schema.clone(),
        },
    }
}

fn apply_extra_headers(
    headers: &mut HeaderMap,
    extra_headers: &std::collections::BTreeMap<String, String>,
) -> Result<(), LlmError> {
    for (name, value) in extra_headers {
        let header_name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|error| LlmError::Message(format!("invalid header name `{name}`: {error}")))?;
        let header_value = HeaderValue::from_str(value).map_err(|error| {
            LlmError::Message(format!("invalid header value for `{name}`: {error}"))
        })?;
        headers.insert(header_name, header_value);
    }
    Ok(())
}

fn parse_finish_reason(value: &str) -> Result<FinishReason, LlmError> {
    match value {
        "stop" => Ok(FinishReason::Stop),
        "tool_calls" | "function_call" => Ok(FinishReason::ToolCall),
        "length" => Ok(FinishReason::Length),
        "cancelled" | "canceled" => Ok(FinishReason::Cancelled),
        "error" | "content_filter" => Ok(FinishReason::Error),
        unknown => Err(LlmError::Message(format!(
            "openai-compatible provider returned unknown finish_reason `{unknown}`"
        ))),
    }
}

fn to_usage(value: &OpenAiUsage) -> Result<TokenUsage, LlmError> {
    let nested_reasoning_tokens = value
        .completion_tokens_details
        .as_ref()
        .and_then(|details| details.reasoning_tokens);
    let reasoning_tokens = match (value.reasoning_tokens, nested_reasoning_tokens) {
        (Some(legacy), Some(nested)) if legacy != nested => {
            return Err(LlmError::Message(format!(
                "openai-compatible usage contains conflicting reasoning token counts: reasoning_tokens={legacy}, completion_tokens_details.reasoning_tokens={nested}"
            )));
        }
        (Some(value), _) | (_, Some(value)) => Some(value),
        (None, None) => None,
    };
    Ok(TokenUsage {
        prompt_tokens: value.prompt_tokens,
        completion_tokens: value.completion_tokens,
        total_tokens: value.total_tokens,
        reasoning_tokens,
    })
}

fn same_token_usage(left: &TokenUsage, right: &TokenUsage) -> bool {
    left.prompt_tokens == right.prompt_tokens
        && left.completion_tokens == right.completion_tokens
        && left.total_tokens == right.total_tokens
        && left.reasoning_tokens == right.reasoning_tokens
}

fn summarize_stream_chunk(chunk: &str) -> String {
    compact_provider_text_bounded(
        chunk,
        PROVIDER_FAILURE_SUMMARY_LIMIT_BYTES,
        PROVIDER_STREAM_SUMMARY_SCAN_LIMIT_BYTES,
    )
}

fn summarize_stream_error(error: &OpenAiErrorPayload) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some(message) = error.message.as_ref() {
        let summary = compact_provider_text_bounded(
            message,
            PROVIDER_STREAM_ERROR_MESSAGE_LIMIT_BYTES,
            PROVIDER_STREAM_SUMMARY_SCAN_LIMIT_BYTES,
        );
        if !summary.is_empty() {
            parts.push(summary);
        }
    }
    if let Some(error_type) = error.error_type.as_ref() {
        let summary = compact_provider_text_bounded(
            error_type,
            PROVIDER_STREAM_ERROR_FIELD_LIMIT_BYTES,
            PROVIDER_STREAM_SUMMARY_SCAN_LIMIT_BYTES,
        );
        if !summary.is_empty() {
            parts.push(format!("type={summary}"));
        }
    }
    if let Some(code) = error.code.as_ref() {
        parts.push(summarize_stream_error_code(code));
    }
    if parts.is_empty() {
        "provider returned an unspecified stream error".to_string()
    } else {
        compact_provider_text_bounded(
            &parts.join(" | "),
            PROVIDER_FAILURE_SUMMARY_LIMIT_BYTES,
            PROVIDER_STREAM_SUMMARY_SCAN_LIMIT_BYTES,
        )
    }
}

fn chat_stream_error_code(error: &OpenAiErrorPayload) -> Option<String> {
    error
        .code
        .as_ref()
        .and_then(|code| match code {
            Value::String(value) => compact_stream_error_field(value),
            Value::Number(value) if value.is_i64() || value.is_u64() => Some(value.to_string()),
            _ => None,
        })
        .or_else(|| {
            error
                .error_type
                .as_deref()
                .and_then(compact_stream_error_field)
        })
}

fn compact_stream_error_field(value: &str) -> Option<String> {
    let value = compact_provider_text_bounded(
        value,
        PROVIDER_STREAM_ERROR_FIELD_LIMIT_BYTES,
        PROVIDER_STREAM_SUMMARY_SCAN_LIMIT_BYTES,
    );
    (!value.is_empty()).then_some(value)
}

fn summarize_stream_error_code(code: &Value) -> String {
    match code {
        Value::String(value) => format!(
            "code={}",
            compact_provider_text_bounded(
                value,
                PROVIDER_STREAM_ERROR_FIELD_LIMIT_BYTES,
                PROVIDER_STREAM_SUMMARY_SCAN_LIMIT_BYTES,
            )
        ),
        Value::Null => "code=null".to_string(),
        Value::Bool(value) => format!("code={value}"),
        Value::Number(value) => format!("code={value}"),
        Value::Array(_) => "code=<array>".to_string(),
        Value::Object(_) => "code=<object>".to_string(),
    }
}

fn compact_provider_text_bounded(text: &str, max_bytes: usize, max_scan_bytes: usize) -> String {
    if max_bytes == 0 {
        return String::new();
    }

    const ELLIPSIS: &str = "...";
    let content_limit = max_bytes.saturating_sub(ELLIPSIS.len());
    let mut compact = String::with_capacity(max_bytes);
    let mut pending_space = false;
    let mut scanned_end = 0usize;
    let mut was_truncated = false;

    for (offset, character) in text.char_indices() {
        let character_end = offset.saturating_add(character.len_utf8());
        if character_end > max_scan_bytes {
            was_truncated = true;
            break;
        }
        scanned_end = character_end;
        if character.is_whitespace() {
            pending_space = !compact.is_empty();
            continue;
        }

        let separator_len = usize::from(pending_space && !compact.is_empty());
        let required = separator_len.saturating_add(character.len_utf8());
        if compact.len().saturating_add(required) > content_limit {
            was_truncated = true;
            break;
        }
        if separator_len > 0 {
            compact.push(' ');
        }
        compact.push(character);
        pending_space = false;
    }

    was_truncated |= scanned_end < text.len();
    if was_truncated {
        if max_bytes < ELLIPSIS.len() {
            return ".".repeat(max_bytes);
        }
        compact.push_str(ELLIPSIS);
    }
    compact
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, SystemTime};

    use axum::body::{Body, Bytes};
    use axum::extract::State;
    use axum::http::{StatusCode, header::CONTENT_TYPE};
    use axum::response::Response;
    use axum::routing::post;
    use axum::{Json, Router};
    use futures_util::StreamExt;
    use reqwest::header::{HeaderMap, HeaderValue};
    use serde_json::{Value, json};
    use tokio_util::sync::CancellationToken;

    use super::{
        ChatStreamAccumulator, OpenAiCompatClient, PartialToolCall, ProviderStreamBudget,
        ProviderStreamBudgetStage, is_complete_chatml_artifact_sequence, parse_finish_reason,
        resolve_finish_reason, retry_after_delay, retry_delay_ms, to_openai_request,
        to_openai_request_with_reasoning, to_usage, validate_streamed_tool_calls,
    };
    use crate::config::model::{
        ChatCompletionsReasoningParameters, ProviderApiMode, ProviderReasoningCapability,
        ReasoningEffort, ReasoningSummary,
    };
    use crate::config::{
        ProviderDeadlines, ProviderProfile, ProviderRequestLimits, ProviderStreamLimits,
        ProviderTarget, ResolvedConfig, ResolvedTurnConfig,
    };
    use crate::error::{LlmError, ProviderRequestLimit, ProviderStreamLimit};
    use crate::llm::contract::ReasoningRequest;
    use crate::llm::{
        ChatRequest, LlmClient, LlmEvent, LlmEventSink, ModelCapabilities, ModelMessage,
        ModelProfile, ModelToolCall, ProviderFailureKind, ProviderPhase, ProviderPhaseEvent,
        ProviderTerminalStatus, ProviderToolChoice, ToolSchema,
    };
    use crate::session::{FinishReason, TokenUsage};

    fn provider_target(
        endpoint: &str,
        model: &str,
        profile: ProviderProfile,
        deadlines: ProviderDeadlines,
    ) -> ProviderTarget {
        ProviderTarget::new(endpoint, model, profile, deadlines).expect("provider target")
    }

    fn fresh_stream_budget(limits: ProviderStreamLimits) -> ProviderStreamBudget {
        ProviderStreamBudget::new(limits, 30_000)
    }

    fn concatenated_text(events: &[LlmEvent]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                LlmEvent::TextDelta(delta) => Some(delta.as_str()),
                _ => None,
            })
            .collect()
    }

    fn replace_provider_endpoint(request: &mut ChatRequest, endpoint: &str) {
        let model = request.provider_target().model().to_string();
        let profile = request.provider_target().profile();
        let deadlines = request.provider_target().deadlines();
        request.replace_provider_target(provider_target(endpoint, &model, profile, deadlines));
    }

    fn replace_provider_deadlines(request: &mut ChatRequest, deadlines: ProviderDeadlines) {
        let endpoint = request.provider_target().sanitized_endpoint().to_string();
        let model = request.provider_target().model().to_string();
        let profile = request.provider_target().profile();
        request.replace_provider_target(provider_target(&endpoint, &model, profile, deadlines));
    }

    #[test]
    fn transport_preserves_the_caller_owned_system_prompt() {
        let model = ModelProfile {
            name: "openai-compatible-fixture-model".to_string(),
            context_window: 131_072,
            max_output_tokens: 8_192,
            provider_profile: ProviderProfile::OpenAiCompatible,
            capabilities: ModelCapabilities {
                supports_tools: true,
                supports_reasoning: false,
                supports_images: false,
            },
        };
        let provider = provider_target(
            "http://openai-compatible.fixture.invalid",
            &model.name,
            model.provider_profile,
            ProviderDeadlines {
                request_timeout_ms: 30_000,
                connect_timeout_ms: 1_000,
                max_connect_retries: 0,
            },
        );
        let request = ChatRequest::new(
            provider,
            model,
            "Base coding prompt".to_string(),
            Vec::new(),
            Vec::new(),
            None,
            ProviderReasoningCapability::Unsupported,
            BTreeMap::new(),
        );

        let body = to_openai_request(&request).expect("request serialization succeeds");
        let system_prompt = first_system_prompt(&body);

        assert_eq!(system_prompt, "Base coding prompt");
    }

    #[test]
    fn chat_wire_keeps_the_real_user_anchor_before_the_latest_summary() {
        let model = ModelProfile {
            name: "openai-compatible-fixture-model".to_string(),
            context_window: 131_072,
            max_output_tokens: 8_192,
            provider_profile: ProviderProfile::OpenAiCompatible,
            capabilities: ModelCapabilities {
                supports_tools: true,
                supports_reasoning: false,
                supports_images: false,
            },
        };
        let provider = provider_target(
            "http://openai-compatible.fixture.invalid",
            &model.name,
            model.provider_profile,
            ProviderDeadlines {
                request_timeout_ms: 30_000,
                connect_timeout_ms: 1_000,
                max_connect_retries: 0,
            },
        );
        let summary = format!(
            "{}\nThe tests were inspected and the implementation remains pending.",
            include_str!("../../assets/prompts/compaction_summary_prefix.md").trim()
        );
        let request = ChatRequest::new(
            provider,
            model,
            "Base coding prompt".to_string(),
            vec![
                ModelMessage::Developer {
                    content: "<multi_agent_mode>proactive</multi_agent_mode>".to_string(),
                },
                ModelMessage::Developer {
                    content: "<sub_agent>Return verified evidence.</sub_agent>".to_string(),
                },
                ModelMessage::Agent {
                    content: "Message Type: NEW_TASK\nPayload:\nInspect the calculator."
                        .to_string(),
                },
                ModelMessage::Agent {
                    content: "Message Type: MESSAGE\nPayload:\nUse the current branch.".to_string(),
                },
                ModelMessage::Agent {
                    content: "Message Type: FINAL_ANSWER\nPayload:\nInspection complete."
                        .to_string(),
                },
                ModelMessage::User {
                    content: "Continue the calculator task.".to_string(),
                },
                ModelMessage::User {
                    content: summary.clone(),
                },
            ],
            Vec::new(),
            None,
            ProviderReasoningCapability::Unsupported,
            BTreeMap::new(),
        );

        let body = to_openai_request(&request).expect("compacted Chat wire");
        let messages = body["messages"].as_array().expect("messages array");

        assert_eq!(messages.len(), 6);
        assert_eq!(messages[0]["role"], json!("system"));
        assert_eq!(
            messages[0]["content"],
            json!(
                "Base coding prompt\n\n<multi_agent_mode>proactive</multi_agent_mode>\n\n<sub_agent>Return verified evidence.</sub_agent>"
            )
        );
        assert_eq!(messages[1]["role"], json!("user"));
        assert_eq!(
            messages[1]["content"],
            json!("Message Type: NEW_TASK\nPayload:\nInspect the calculator.")
        );
        assert_eq!(messages[2]["role"], json!("user"));
        assert_eq!(
            messages[2]["content"],
            json!("Message Type: MESSAGE\nPayload:\nUse the current branch.")
        );
        assert_eq!(messages[3]["role"], json!("user"));
        assert_eq!(
            messages[3]["content"],
            json!("Message Type: FINAL_ANSWER\nPayload:\nInspection complete.")
        );
        assert_eq!(messages[4]["role"], json!("user"));
        assert_eq!(
            messages[4]["content"],
            json!("Continue the calculator task.")
        );
        assert_eq!(messages[5]["role"], json!("user"));
        assert_eq!(messages[5]["content"], json!(summary));
        assert!(
            !messages
                .iter()
                .any(|message| message["role"] == json!("developer"))
        );
    }

    #[test]
    fn chat_wire_omits_absent_or_whitespace_tool_call_content_and_preserves_prose_exactly() {
        let mut request = reasoning_fixture_request();
        request.messages = vec![
            ModelMessage::AssistantToolCalls {
                continuation: None,
                content: None,
                tool_calls: vec![ModelToolCall {
                    call_id: "call_without_content".to_string(),
                    tool_name: "read".to_string(),
                    arguments_json: r#"{"path":"README.md"}"#.to_string(),
                }],
            },
            ModelMessage::Tool {
                call_id: "call_without_content".to_string(),
                tool_name: "read".to_string(),
                result: "README contents".to_string(),
                metadata: Value::Null,
            },
            ModelMessage::AssistantToolCalls {
                continuation: None,
                content: Some("\n \t\n".to_string()),
                tool_calls: vec![ModelToolCall {
                    call_id: "call_with_whitespace".to_string(),
                    tool_name: "list".to_string(),
                    arguments_json: r#"{"path":"."}"#.to_string(),
                }],
            },
            ModelMessage::AssistantToolCalls {
                continuation: None,
                content: Some("  I will inspect another file.  ".to_string()),
                tool_calls: vec![ModelToolCall {
                    call_id: "call_with_prose".to_string(),
                    tool_name: "read".to_string(),
                    arguments_json: r#"{"path":"Cargo.toml"}"#.to_string(),
                }],
            },
        ];

        let body = to_openai_request(&request).expect("Chat request serialization");
        let messages = body["messages"].as_array().expect("messages array");

        assert_eq!(messages[1]["role"], json!("assistant"));
        assert!(messages[1].get("content").is_none());
        assert_eq!(messages[3]["role"], json!("assistant"));
        assert!(messages[3].get("content").is_none());
        assert_eq!(messages[4]["role"], json!("assistant"));
        assert_eq!(
            messages[4]["content"],
            json!("  I will inspect another file.  ")
        );
    }

    #[test]
    fn canonical_turn_model_identity_reaches_chat_wire_unchanged() {
        let mut config = ResolvedConfig::default();
        config.model.model = "  canonical-wire-model  ".to_string();
        config.model.provider_profile = ProviderProfile::LmStudioChatCompletions;
        let turn = ResolvedTurnConfig::capture(config).expect("canonical turn config");
        let profile = crate::llm::model_policy::ModelPolicy::from_config(turn.runtime_config())
            .transport_profile(turn.provider().profile());
        let request = ChatRequest::new(
            turn.provider().clone(),
            profile,
            "Canonical model fixture".to_string(),
            Vec::new(),
            Vec::new(),
            None,
            ProviderReasoningCapability::Unsupported,
            BTreeMap::new(),
        );

        let body = to_openai_request(&request).expect("canonical Chat wire");

        assert_eq!(turn.runtime_config().model.model, "canonical-wire-model");
        assert_eq!(turn.provider().model(), "canonical-wire-model");
        assert_eq!(request.model.name, "canonical-wire-model");
        assert_eq!(body["model"], json!("canonical-wire-model"));
    }

    #[test]
    fn chat_wire_omits_configured_output_budget_for_tool_and_toolless_requests() {
        let model = ModelProfile {
            name: "openai-compatible-fixture-model".to_string(),
            context_window: 131_072,
            max_output_tokens: 131_072,
            provider_profile: ProviderProfile::OpenAiCompatible,
            capabilities: ModelCapabilities {
                supports_tools: true,
                supports_reasoning: false,
                supports_images: false,
            },
        };
        let provider = provider_target(
            "http://openai-compatible.fixture.invalid",
            &model.name,
            model.provider_profile,
            ProviderDeadlines {
                request_timeout_ms: 30_000,
                connect_timeout_ms: 1_000,
                max_connect_retries: 0,
            },
        );
        let mut request = ChatRequest::new(
            provider,
            model,
            "Base coding prompt".to_string(),
            vec![ModelMessage::User {
                content: "Create src/workflow.rs".to_string(),
            }],
            vec![ToolSchema {
                name: "write".to_string(),
                description: "write a file".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "required": ["path", "content"],
                    "properties": {
                        "path": {"type": "string"},
                        "content": {"type": "string"}
                    }
                }),
            }],
            None,
            ProviderReasoningCapability::Unsupported,
            BTreeMap::new(),
        );
        request.tool_choice = Some(ProviderToolChoice::Required);
        request.parallel_tool_calls = true;

        let tool_body = to_openai_request(&request).expect("request serialization succeeds");
        request.tools.clear();
        request.tool_choice = None;
        request.parallel_tool_calls = false;
        request.extra_body = None;
        let no_tool_body = to_openai_request(&request).expect("request serialization succeeds");

        assert!(tool_body.get("max_tokens").is_none());
        assert!(no_tool_body.get("max_tokens").is_none());
        assert!(
            tool_body["tools"][0]["function"].get("strict").is_none(),
            "Chat Completions tool schemas must not contain an unsupported strict field"
        );
    }

    #[test]
    fn chat_request_omits_legacy_generation_overrides_and_keeps_structural_fields() {
        let mut request = reasoning_fixture_request();
        request.temperature = Some(0.2);
        request.top_p = Some(0.8);
        request.top_k = Some(40);
        request.presence_penalty = Some(0.1);
        request.frequency_penalty = Some(0.3);
        request.seed = Some(7);
        request.stop_sequences = vec!["DONE".to_string(), "STOP".to_string()];
        request.reasoning = Some(ReasoningRequest {
            effort: Some(ReasoningEffort::High),
            summary: ReasoningSummary::Detailed,
        });
        request.extra_body = Some(serde_json::json!({
            "temperature": 1.9,
            "top_p": 0.95,
            "top_k": 80,
            "presence_penalty": 1.0,
            "frequency_penalty": 1.0,
            "seed": 99,
            "stop": ["overridden"],
            "reasoning_effort": "ultra",
            "reasoning_summary": "detailed",
            "chat_template_kwargs": { "enable_thinking": true },
            "num_ctx": 8192,
            "min_p": 0.05,
            "n": 2,
            "stream_options": { "include_usage": false }
        }));

        let body = to_openai_request_with_reasoning(
            &request,
            Some(&ReasoningRequest {
                effort: Some(ReasoningEffort::Medium),
                summary: ReasoningSummary::Concise,
            }),
            ProviderReasoningCapability::ChatCompletions {
                parameters: ChatCompletionsReasoningParameters::EffortAndSummary,
            },
        )
        .expect("legacy generation overrides must not affect serialization");

        assert_eq!(body["n"], 1);
        assert_eq!(body["stream_options"], json!({ "include_usage": true }));
        assert!(body.get("max_tokens").is_none());
        assert_eq!(body["messages"][0]["role"], json!("system"));
        assert_eq!(body["messages"][1]["role"], json!("user"));
        for key in [
            "max_output_tokens",
            "max_tokens",
            "temperature",
            "top_p",
            "top_k",
            "presence_penalty",
            "frequency_penalty",
            "seed",
            "stop",
            "reasoning",
            "reasoning_effort",
            "reasoning_summary",
            "chat_template_kwargs",
            "num_ctx",
            "min_p",
            "extra_body_json",
        ] {
            assert!(
                body.get(key).is_none(),
                "legacy generation key `{key}` leaked to Chat Completions wire"
            );
        }
    }

    #[test]
    fn finish_reason_parser_is_typed_and_unknown_values_fail_closed() {
        assert_eq!(
            parse_finish_reason("stop").expect("stop"),
            crate::session::FinishReason::Stop
        );
        assert_eq!(
            parse_finish_reason("tool_calls").expect("tools"),
            crate::session::FinishReason::ToolCall
        );
        assert_eq!(
            parse_finish_reason("content_filter").expect("provider error"),
            crate::session::FinishReason::Error
        );
        assert!(parse_finish_reason("provider_specific_success").is_err());
        assert!(resolve_finish_reason(None, true).is_err());
        assert!(resolve_finish_reason(None, false).is_err());
        assert_eq!(
            resolve_finish_reason(Some(FinishReason::ToolCall), true)
                .expect("typed tool-call terminal"),
            crate::session::FinishReason::ToolCall
        );
        assert_eq!(
            resolve_finish_reason(Some(FinishReason::Stop), false).expect("typed stop terminal"),
            crate::session::FinishReason::Stop
        );
        assert!(resolve_finish_reason(Some(FinishReason::ToolCall), false).is_err());
        assert!(resolve_finish_reason(Some(FinishReason::Stop), true).is_err());
        assert!(resolve_finish_reason(Some(FinishReason::Length), true).is_err());
    }

    #[test]
    fn tool_call_terminal_suppresses_chunked_chatml_role_boundary_artifact() {
        let mut accumulator = ChatStreamAccumulator::default();
        let mut budget = fresh_stream_budget(ProviderStreamLimits::product_default());

        for content in ["\n\n<|im_", "start|>us"] {
            let chunk = serde_json::from_value(json!({
                "choices": [{
                    "index": 0,
                    "delta": { "content": content },
                    "finish_reason": null
                }]
            }))
            .expect("split ChatML artifact chunk");
            let update = accumulator
                .apply_chunk(chunk, &mut budget)
                .expect("candidate prefix remains held back");
            assert!(update.events.is_empty());
            assert!(!update.saw_terminal_signal);
        }

        let terminal = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "er",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_list",
                        "function": { "name": "list", "arguments": "{\"path\":\".\"}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("terminal ChatML artifact tool chunk");
        let update = accumulator
            .apply_chunk(terminal, &mut budget)
            .expect("complete tool-call terminal");

        assert!(update.saw_terminal_signal);
        assert_eq!(concatenated_text(&update.events), "");
        assert!(matches!(
            update.events.as_slice(),
            [
                LlmEvent::ToolCallStart { call_id, tool_name },
                LlmEvent::ToolCallArgsDelta { call_id: args_id, delta },
            ] if call_id == "call_list"
                && tool_name == "list"
                && args_id == "call_list"
                && delta == r#"{"path":"."}"#
        ));
        assert_eq!(
            accumulator
                .tool_calls
                .get(&0)
                .map(|call| call.arguments.as_str()),
            Some(r#"{"path":"."}"#)
        );
    }

    #[test]
    fn tool_call_terminal_suppresses_chunked_bare_chatml_start_artifact() {
        let mut accumulator = ChatStreamAccumulator::default();
        let mut budget = fresh_stream_budget(ProviderStreamLimits::product_default());

        let prefix = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": { "content": "\n\n<|im_" },
                "finish_reason": null
            }]
        }))
        .expect("bare ChatML artifact prefix");
        assert!(
            accumulator
                .apply_chunk(prefix, &mut budget)
                .expect("bare artifact prefix remains held back")
                .events
                .is_empty()
        );

        let terminal = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "start|>",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_read",
                        "function": { "name": "read", "arguments": "{}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("bare ChatML artifact tool terminal");
        let update = accumulator
            .apply_chunk(terminal, &mut budget)
            .expect("complete bare artifact with a valid tool call");

        assert!(update.saw_terminal_signal);
        assert_eq!(concatenated_text(&update.events), "");
        assert!(matches!(
            update.events.as_slice(),
            [
                LlmEvent::ToolCallStart { call_id, tool_name },
                LlmEvent::ToolCallArgsDelta { call_id: args_id, delta },
            ] if call_id == "call_read"
                && tool_name == "read"
                && args_id == "call_read"
                && delta == "{}"
        ));

        let mut single_chunk_accumulator = ChatStreamAccumulator::default();
        let mut single_chunk_budget = fresh_stream_budget(ProviderStreamLimits::product_default());
        let single_chunk_terminal = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "\n\n<|im_start|>",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_read_single",
                        "function": { "name": "read", "arguments": "{}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("single-chunk bare ChatML artifact tool terminal");
        let single_chunk_update = single_chunk_accumulator
            .apply_chunk(single_chunk_terminal, &mut single_chunk_budget)
            .expect("single-chunk bare artifact with a valid tool call");
        assert!(single_chunk_update.saw_terminal_signal);
        assert_eq!(concatenated_text(&single_chunk_update.events), "");
        assert!(matches!(
            single_chunk_update.events.as_slice(),
            [
                LlmEvent::ToolCallStart { call_id, tool_name },
                LlmEvent::ToolCallArgsDelta { call_id: args_id, delta },
            ] if call_id == "call_read_single"
                && tool_name == "read"
                && args_id == "call_read_single"
                && delta == "{}"
        ));
    }

    #[test]
    fn tool_call_terminal_preserves_a_truncated_chatml_prefix() {
        let mut accumulator = ChatStreamAccumulator::default();
        let mut budget = fresh_stream_budget(ProviderStreamLimits::product_default());
        let terminal = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "\n<|im_sta",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_read",
                        "function": { "name": "read", "arguments": "{}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("truncated ChatML prefix tool terminal");
        let update = accumulator
            .apply_chunk(terminal, &mut budget)
            .expect("truncated control-token text remains provider content");

        assert_eq!(concatenated_text(&update.events), "\n<|im_sta");
        assert!(matches!(
            update.events.as_slice(),
            [
                LlmEvent::ToolCallStart { call_id, tool_name },
                LlmEvent::ToolCallArgsDelta { call_id: args_id, delta },
                LlmEvent::TextDelta(text),
            ] if call_id == "call_read"
                && tool_name == "read"
                && args_id == "call_read"
                && delta == "{}"
                && text == "\n<|im_sta"
        ));
    }

    #[test]
    fn tool_terminal_artifact_completion_distinguishes_bare_tokens_from_partial_or_semantic_text() {
        assert!(is_complete_chatml_artifact_sequence("\n\n<|im_start|>"));
        assert!(is_complete_chatml_artifact_sequence(
            "<|im_start|>user\n<|im_end|>"
        ));
        assert!(is_complete_chatml_artifact_sequence(
            "<|im_start|> <|im_start|>"
        ));
        assert!(!is_complete_chatml_artifact_sequence("<|im_sta"));
        assert!(!is_complete_chatml_artifact_sequence("<|im_start|>us"));
        assert!(!is_complete_chatml_artifact_sequence(
            "I observed <|im_start|>"
        ));
    }

    #[test]
    fn normal_stop_flushes_chatml_literal_and_candidate_bytes_exactly() {
        let explanation = "The literal <|im_start|>user names a ChatML boundary.";
        let mut explanation_accumulator = ChatStreamAccumulator::default();
        let mut explanation_budget = fresh_stream_budget(ProviderStreamLimits::product_default());
        let explanation_chunk = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": { "content": explanation },
                "finish_reason": "stop"
            }]
        }))
        .expect("ordinary explanation chunk");
        let explanation_update = explanation_accumulator
            .apply_chunk(explanation_chunk, &mut explanation_budget)
            .expect("ordinary stop response");
        assert_eq!(concatenated_text(&explanation_update.events), explanation);

        let mut literal_accumulator = ChatStreamAccumulator::default();
        let mut literal_budget = fresh_stream_budget(ProviderStreamLimits::product_default());
        let prefix = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": { "content": "\n<|im_start|>" },
                "finish_reason": null
            }]
        }))
        .expect("literal prefix chunk");
        assert!(
            literal_accumulator
                .apply_chunk(prefix, &mut literal_budget)
                .expect("literal candidate prefix")
                .events
                .is_empty()
        );
        let literal_terminal = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": { "content": "user" },
                "finish_reason": "stop"
            }]
        }))
        .expect("literal stop terminal");
        let literal_update = literal_accumulator
            .apply_chunk(literal_terminal, &mut literal_budget)
            .expect("literal stop must remain visible");
        assert_eq!(
            concatenated_text(&literal_update.events),
            "\n<|im_start|>user"
        );

        let mut bare_accumulator = ChatStreamAccumulator::default();
        let mut bare_budget = fresh_stream_budget(ProviderStreamLimits::product_default());
        let bare_terminal = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": { "content": "\n<|im_start|>" },
                "finish_reason": "stop"
            }]
        }))
        .expect("bare ChatML literal stop terminal");
        let bare_update = bare_accumulator
            .apply_chunk(bare_terminal, &mut bare_budget)
            .expect("normal stop must preserve a bare ChatML literal");
        assert_eq!(concatenated_text(&bare_update.events), "\n<|im_start|>");
    }

    #[test]
    fn semantic_tool_call_text_containing_chatml_literal_is_preserved_exactly() {
        let content = "\nI observed <|im_start|>user and will inspect the file.";
        let mut accumulator = ChatStreamAccumulator::default();
        let mut budget = fresh_stream_budget(ProviderStreamLimits::product_default());
        let chunk = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": content,
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_read",
                        "function": { "name": "read", "arguments": "{}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("semantic tool-call chunk");

        let update = accumulator
            .apply_chunk(chunk, &mut budget)
            .expect("semantic tool-call response");

        assert_eq!(concatenated_text(&update.events), content);
        assert!(matches!(
            update.events.as_slice(),
            [
                LlmEvent::TextDelta(text),
                LlmEvent::ToolCallStart { call_id, tool_name },
                LlmEvent::ToolCallArgsDelta { call_id: args_id, delta },
            ] if text == content
                && call_id == "call_read"
                && tool_name == "read"
                && args_id == "call_read"
                && delta == "{}"
        ));
    }

    #[test]
    fn unknown_control_token_is_flushed_byte_exact_with_tool_call() {
        let mut accumulator = ChatStreamAccumulator::default();
        let mut budget = fresh_stream_budget(ProviderStreamLimits::product_default());
        let prefix = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": { "content": "\n<|im_" },
                "finish_reason": null
            }]
        }))
        .expect("unknown token prefix");
        assert!(
            accumulator
                .apply_chunk(prefix, &mut budget)
                .expect("shared prefix stays bounded")
                .events
                .is_empty()
        );
        let terminal = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "mystery|>",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_read",
                        "function": { "name": "read", "arguments": "{}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("unknown token terminal");
        let update = accumulator
            .apply_chunk(terminal, &mut budget)
            .expect("unknown token is ordinary content");

        assert_eq!(concatenated_text(&update.events), "\n<|im_mystery|>");
        assert!(matches!(
            &update.events[1..],
            [
                LlmEvent::ToolCallStart { call_id, tool_name },
                LlmEvent::ToolCallArgsDelta { call_id: args_id, delta },
            ] if call_id == "call_read"
                && tool_name == "read"
                && args_id == "call_read"
                && delta == "{}"
        ));
    }

    #[test]
    fn artifact_holdback_is_bounded_and_overflow_flushes_without_rechunking_delta() {
        let mut accumulator = ChatStreamAccumulator::default();
        let mut budget = fresh_stream_budget(ProviderStreamLimits::product_default());
        let oversized_whitespace = " ".repeat(super::CHATML_ARTIFACT_HOLDBACK_MAX_BYTES + 1);
        let chunk = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": { "content": oversized_whitespace },
                "finish_reason": null
            }]
        }))
        .expect("oversized whitespace chunk");

        let update = accumulator
            .apply_chunk(chunk, &mut budget)
            .expect("holdback overflow becomes passthrough");

        assert_eq!(concatenated_text(&update.events), oversized_whitespace);
        assert!(matches!(
            update.events.as_slice(),
            [LlmEvent::TextDelta(delta)] if delta == &oversized_whitespace
        ));
    }

    #[test]
    fn invalid_terminal_chat_chunks_restore_accumulator_and_budget_state() {
        let mut accumulator = ChatStreamAccumulator::default();
        let mut budget = fresh_stream_budget(ProviderStreamLimits::product_default());
        let initial = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_0",
                        "function": { "name": "read_file", "arguments": "{}" }
                    }]
                },
                "finish_reason": null
            }]
        }))
        .expect("initial Chat tool chunk");
        accumulator
            .apply_chunk(initial, &mut budget)
            .expect("non-terminal tool delta");

        let invalid_stop = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "must not escape",
                    "tool_calls": [{
                        "index": 0,
                        "function": { "arguments": "x" }
                    }]
                },
                "finish_reason": "stop"
            }]
        }))
        .expect("invalid stop terminal chunk");
        let Err(error) = accumulator.apply_chunk(invalid_stop, &mut budget) else {
            panic!("stop plus a tool payload must fail before commit");
        };
        assert!(error.to_string().contains("tool-call payload"));
        assert_eq!(accumulator.finish_reason, None);
        assert_eq!(accumulator.call_id_to_delta_index.get("call_0"), Some(&0));
        let entry = accumulator.tool_calls.get(&0).expect("prior tool call");
        assert_eq!(entry.call_id.as_deref(), Some("call_0"));
        assert_eq!(entry.tool_name.as_deref(), Some("read_file"));
        assert_eq!(entry.arguments, "{}");
        assert!(entry.saw_arguments_field);
        assert_eq!(entry.emitted_len, 2);
        assert!(entry.started);
        assert_eq!(accumulator.assistant_text, Default::default());
        assert_eq!(budget.tool_calls.len(), 1);
        assert_eq!(budget.tool_argument_bytes.get("chat:0"), Some(&2));

        let mut incomplete_accumulator = ChatStreamAccumulator::default();
        let mut incomplete_budget = fresh_stream_budget(ProviderStreamLimits::product_default());
        let invalid_tool_terminal = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "must also stay staged",
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_incomplete",
                        "function": { "name": "read_file" }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("incomplete tool terminal chunk");
        let Err(error) =
            incomplete_accumulator.apply_chunk(invalid_tool_terminal, &mut incomplete_budget)
        else {
            panic!("incomplete terminal tool call must fail before commit");
        };
        assert!(error.to_string().contains("without an arguments field"));
        assert_eq!(incomplete_accumulator.finish_reason, None);
        assert!(incomplete_accumulator.tool_calls.is_empty());
        assert!(incomplete_accumulator.call_id_to_delta_index.is_empty());
        assert_eq!(incomplete_accumulator.assistant_text, Default::default());
        assert!(incomplete_budget.tool_calls.is_empty());
        assert!(incomplete_budget.tool_argument_bytes.is_empty());
    }

    #[test]
    fn many_small_chat_argument_deltas_preserve_exact_events_arguments_and_budget() {
        const DELTA_COUNT: usize = 1_024;
        let mut limits = ProviderStreamLimits::product_default();
        limits.max_tool_call_argument_bytes = DELTA_COUNT as u64;
        let mut budget = fresh_stream_budget(limits);
        let mut accumulator = ChatStreamAccumulator::default();
        let initial = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "tool_calls": [{
                        "index": 0,
                        "id": "call_0",
                        "function": { "name": "write", "arguments": "" }
                    }]
                },
                "finish_reason": null
            }]
        }))
        .expect("initial Chat tool delta");
        let initial_update = accumulator
            .apply_chunk(initial, &mut budget)
            .expect("initial tool identity and empty arguments");
        assert!(matches!(
            initial_update.events.as_slice(),
            [LlmEvent::ToolCallStart { call_id, tool_name }]
                if call_id == "call_0" && tool_name == "write"
        ));

        let mut projected_arguments = String::with_capacity(DELTA_COUNT);
        for _ in 0..DELTA_COUNT {
            let chunk = serde_json::from_value(json!({
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [{
                            "index": 0,
                            "function": { "arguments": "x" }
                        }]
                    },
                    "finish_reason": null
                }]
            }))
            .expect("small Chat argument delta");
            let update = accumulator
                .apply_chunk(chunk, &mut budget)
                .expect("small argument delta remains admitted");
            assert!(matches!(
                update.events.as_slice(),
                [LlmEvent::ToolCallArgsDelta { call_id, delta }]
                    if call_id == "call_0" && delta == "x"
            ));
            projected_arguments.push('x');
        }

        let terminal = serde_json::from_value(json!({
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": "tool_calls"
            }]
        }))
        .expect("terminal Chat tool chunk");
        let terminal_update = accumulator
            .apply_chunk(terminal, &mut budget)
            .expect("complete tool-call terminal");
        assert!(terminal_update.events.is_empty());
        assert!(terminal_update.saw_terminal_signal);

        let entry = accumulator
            .tool_calls
            .get(&0)
            .expect("accumulated tool call");
        assert_eq!(projected_arguments, "x".repeat(DELTA_COUNT));
        assert_eq!(entry.arguments, projected_arguments);
        assert_eq!(entry.emitted_len, DELTA_COUNT);
        assert_eq!(
            budget.tool_argument_bytes.get("chat:0"),
            Some(&(DELTA_COUNT as u64))
        );
        assert_eq!(budget.tool_calls.len(), 1);
    }

    #[test]
    fn chat_usage_reads_nested_reasoning_tokens_and_reconciles_legacy_exactly() {
        for usage_json in [
            json!({
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15,
                "completion_tokens_details": { "reasoning_tokens": 3 }
            }),
            json!({
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15,
                "reasoning_tokens": 3,
                "completion_tokens_details": { "reasoning_tokens": 3 }
            }),
        ] {
            let chunk = serde_json::from_value::<crate::llm::dto::OpenAiChatChunk>(json!({
                "choices": [],
                "usage": usage_json
            }))
            .expect("typed Chat usage");
            let usage = to_usage(chunk.usage.as_ref().expect("usage payload"))
                .expect("matching reasoning usage");
            assert_eq!(usage.reasoning_tokens, Some(3));
        }

        let conflicting = serde_json::from_value::<crate::llm::dto::OpenAiChatChunk>(json!({
            "choices": [],
            "usage": {
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15,
                "reasoning_tokens": 2,
                "completion_tokens_details": { "reasoning_tokens": 3 }
            }
        }))
        .expect("individually typed conflicting usage values");
        let error = to_usage(conflicting.usage.as_ref().expect("usage payload"))
            .expect_err("legacy and nested reasoning usage must not diverge");
        assert!(error.to_string().contains("conflicting reasoning token"));
    }

    #[test]
    fn chat_usage_rejects_malformed_nested_completion_details() {
        for completion_tokens_details in [
            Value::Null,
            json!([]),
            json!({ "reasoning_tokens": "3" }),
            json!({ "reasoning_tokens": -1 }),
        ] {
            let result = serde_json::from_value::<crate::llm::dto::OpenAiChatChunk>(json!({
                "choices": [],
                "usage": {
                    "prompt_tokens": 10,
                    "completion_tokens": 5,
                    "total_tokens": 15,
                    "completion_tokens_details": completion_tokens_details
                }
            }));
            assert!(
                result.is_err(),
                "malformed completion_tokens_details must fail closed"
            );
        }
    }

    #[test]
    fn tool_calls_require_provider_identity_and_preserve_raw_arguments() {
        let complete = std::collections::HashMap::from([(
            0,
            PartialToolCall {
                call_id: Some("call_0".to_string()),
                tool_name: Some("read".to_string()),
                arguments: "{\"path\":".to_string(),
                saw_arguments_field: true,
                ..PartialToolCall::default()
            },
        )]);
        assert!(
            validate_streamed_tool_calls(&complete)
                .expect("transport preserves malformed provider arguments for runtime parsing")
        );
        assert_eq!(
            resolve_finish_reason(
                Some(FinishReason::ToolCall),
                validate_streamed_tool_calls(&complete).expect("complete call")
            )
            .expect("typed terminal"),
            crate::session::FinishReason::ToolCall
        );

        for partial in [
            PartialToolCall {
                call_id: Some("id_only".to_string()),
                saw_arguments_field: true,
                ..PartialToolCall::default()
            },
            PartialToolCall {
                tool_name: Some("read".to_string()),
                saw_arguments_field: true,
                ..PartialToolCall::default()
            },
            PartialToolCall {
                call_id: Some("call_without_arguments".to_string()),
                tool_name: Some("read".to_string()),
                ..PartialToolCall::default()
            },
        ] {
            let calls = std::collections::HashMap::from([(0, partial)]);
            assert!(validate_streamed_tool_calls(&calls).is_err());
        }
    }

    #[test]
    fn chat_tool_identity_preserves_exact_provider_strings_and_only_trims_for_emptiness() {
        let exact = PartialToolCall {
            call_id: Some(" call_raw ".to_string()),
            tool_name: Some("\tread_file\n".to_string()),
            ..PartialToolCall::default()
        };
        assert_eq!(
            exact.identity(),
            Some((" call_raw ".to_string(), "\tread_file\n".to_string()))
        );

        for blank in [
            PartialToolCall {
                call_id: Some(" \t".to_string()),
                tool_name: Some("read_file".to_string()),
                ..PartialToolCall::default()
            },
            PartialToolCall {
                call_id: Some("call_raw".to_string()),
                tool_name: Some("\r\n".to_string()),
                ..PartialToolCall::default()
            },
        ] {
            assert!(blank.identity().is_none());
        }
    }

    #[test]
    fn connect_retry_backoff_is_bounded() {
        for (attempt, delay_ms) in [
            (1, 5_000),
            (2, 10_000),
            (3, 20_000),
            (4, 40_000),
            (5, 80_000),
            (6, 160_000),
            (7, 300_000),
        ] {
            assert_eq!(retry_delay_ms(attempt), delay_ms);
        }
        for attempt in 7..=u8::MAX {
            assert_eq!(retry_delay_ms(attempt.into()), 300_000);
        }
    }

    #[test]
    fn http_retry_after_parses_delta_and_absolute_time() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let cases = [
            ("0".into(), Some(0)),
            ("3600".into(), Some(3600)),
            (
                httpdate::fmt_http_date(now + Duration::from_secs(41)),
                Some(41),
            ),
            (
                httpdate::fmt_http_date(now - Duration::from_secs(1)),
                Some(0),
            ),
            ("-1".into(), None),
            ("0.5".into(), None),
            ("later".into(), None),
        ];
        let mut headers = HeaderMap::new();
        for (value, expected) in cases {
            headers.insert("retry-after", HeaderValue::from_str(&value).unwrap());
            assert_eq!(
                retry_after_delay(&headers, now),
                expected.map(Duration::from_secs)
            );
        }
        headers.insert("retry-after", HeaderValue::from_static("0"));
        headers.append("retry-after", HeaderValue::from_static("2"));
        assert_eq!(retry_after_delay(&headers, now), None);
    }

    #[test]
    fn client_debug_redacts_the_api_key() {
        let client = OpenAiCompatClient::new(Some("provider-api-key-secret".to_string()));

        let debug = format!("{client:?}");

        assert!(!debug.contains("provider-api-key-secret"));
        assert!(debug.contains("redacted"));
    }

    #[test]
    fn admitted_request_api_key_overrides_the_client_fallback() {
        let mut request = responses_fixture_request(
            "http://provider.fixture.invalid/v1",
            vec![ModelMessage::User {
                content: "request-scoped auth".to_string(),
            }],
        );
        request.replace_api_key(Some("admitted-turn-key".to_string()));
        let client = OpenAiCompatClient::new(Some("stale-process-key".to_string()));

        let headers = client.request_headers(&request).expect("request headers");
        let authorization = headers
            .get("authorization")
            .expect("authorization header")
            .to_str()
            .expect("header text");

        assert_eq!(authorization, "Bearer admitted-turn-key");
    }

    #[test]
    fn lm_studio_v1_base_url_is_joined_without_a_duplicate_version_segment() {
        for base_url in [
            "http://127.0.0.1:1234",
            "http://127.0.0.1:1234/",
            "http://127.0.0.1:1234/v1",
            "http://127.0.0.1:1234/v1/",
        ] {
            let endpoint = crate::config::ProviderEndpoint::parse(base_url)
                .expect("LM Studio provider endpoint");
            let responses = endpoint
                .join_api_path("v1/responses")
                .expect("LM Studio Responses endpoint");
            let chat_completions = endpoint
                .join_api_path("v1/chat/completions")
                .expect("LM Studio Chat Completions endpoint");

            assert_eq!(responses.path(), "/v1/responses");
            assert_eq!(chat_completions.path(), "/v1/chat/completions");
        }

        let proxied =
            crate::config::ProviderEndpoint::parse("https://provider.example/proxy/openai/v1")
                .expect("proxied provider endpoint")
                .join_api_path("v1/responses")
                .expect("proxied LM Studio endpoint");
        assert_eq!(proxied.path(), "/proxy/openai/v1/responses");
        assert_eq!(proxied.query(), None);
    }

    #[test]
    fn provider_failure_summary_is_bounded_without_materializing_split_segments() {
        let body = format!(
            "provider failure {}",
            "oversized-segment".repeat(super::PROVIDER_FAILURE_BODY_LIMIT_BYTES)
        );

        let summary = super::summarize_failure_body(&body, true);

        assert!(summary.len() <= super::PROVIDER_FAILURE_SUMMARY_LIMIT_BYTES);
        assert!(summary.ends_with("..."));
    }

    #[test]
    fn stream_error_summaries_bound_scan_and_allocation() {
        let late_marker = "must-not-be-scanned";
        let whitespace_prefix = " ".repeat(super::PROVIDER_STREAM_SUMMARY_SCAN_LIMIT_BYTES + 32);
        let chunk = format!("{whitespace_prefix}{late_marker}");

        let chunk_summary = super::summarize_stream_chunk(&chunk);

        assert_eq!(chunk_summary, "...");
        assert!(!chunk_summary.contains(late_marker));
        assert!(chunk_summary.len() <= super::PROVIDER_FAILURE_SUMMARY_LIMIT_BYTES);

        let error = crate::llm::dto::OpenAiErrorPayload {
            message: Some(format!(
                "provider message {} {late_marker}",
                "x".repeat(super::PROVIDER_STREAM_SUMMARY_SCAN_LIMIT_BYTES + 32)
            )),
            error_type: Some("y".repeat(super::PROVIDER_STREAM_SUMMARY_SCAN_LIMIT_BYTES + 32)),
            code: Some(json!({ "large": "z".repeat(4_096) })),
        };

        let error_summary = super::summarize_stream_error(&error);

        assert!(error_summary.len() <= super::PROVIDER_FAILURE_SUMMARY_LIMIT_BYTES);
        assert!(error_summary.contains("provider message"));
        assert!(!error_summary.contains(late_marker));
        assert!(error_summary.contains("code=<object>"));
    }

    #[tokio::test]
    async fn direct_http_reuses_connections_until_the_connect_timeout_changes() {
        use axum::extract::ConnectInfo;
        use std::net::SocketAddr;

        let peers = Arc::new(Mutex::new(Vec::new()));
        let observed = peers.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let router = Router::new().route(
            "/v1/responses",
            post(
                move |ConnectInfo(peer): ConnectInfo<SocketAddr>, _: Bytes| {
                    observed.lock().unwrap().push(peer);
                    async { (StatusCode::BAD_REQUEST, "fixture") }
                },
            ),
        );
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = OpenAiCompatClient::new(None);
        for connect_ms in [1000, 1000, 2000] {
            let mut request = responses_fixture_request(
                &endpoint,
                vec![ModelMessage::User {
                    content: "ping".into(),
                }],
            );
            replace_provider_deadlines(
                &mut request,
                ProviderDeadlines {
                    request_timeout_ms: 5000,
                    connect_timeout_ms: connect_ms,
                    max_connect_retries: 0,
                },
            );
            client
                .stream_chat(
                    request,
                    CancellationToken::new(),
                    &mut RecordingLlmEventSink::default(),
                )
                .await
                .unwrap_err();
        }
        server.abort();
        let peers = peers.lock().unwrap();
        assert_eq!(peers.len(), 3);
        assert_eq!(peers[0], peers[1]);
        assert_ne!(peers[1], peers[2]);
    }

    #[tokio::test]
    async fn connection_failure_does_not_project_header_or_client_secrets() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("reserve closed fixture address");
        let address = listener.local_addr().expect("fixture address");
        drop(listener);

        let mut request = responses_fixture_request(
            &format!("http://{address}/v1"),
            vec![ModelMessage::User {
                content: "Exercise a redacted connection failure".to_string(),
            }],
        );
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: 500,
                connect_timeout_ms: 200,
                max_connect_retries: 0,
            },
        );
        request.replace_extra_headers(BTreeMap::from([(
            "x-provider-key".to_string(),
            "header-secret".to_string(),
        )]));
        let client = OpenAiCompatClient::new(Some("client-api-key-secret".to_string()));
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("closed endpoint must fail");
        let rendered = format!("{error:?}\n{error}");

        for secret in ["header-secret", "client-api-key-secret"] {
            assert!(!rendered.contains(secret));
        }
    }

    #[test]
    fn http_failure_diagnostic_bounds_unicode_formatting_and_source_depth() {
        #[derive(Debug)]
        struct Cause {
            label: &'static str,
            repeat: usize,
            rendered: Arc<AtomicUsize>,
            next: Option<Box<Cause>>,
        }

        impl std::fmt::Display for Cause {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                for _ in 0..self.repeat {
                    self.rendered.fetch_add(1, Ordering::SeqCst);
                    formatter.write_str(self.label)?;
                }
                Ok(())
            }
        }

        impl std::error::Error for Cause {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                self.next
                    .as_deref()
                    .map(|next| next as &dyn std::error::Error)
            }
        }

        let rendered = Arc::new(AtomicUsize::new(0));
        let unicode = Cause {
            label: "界",
            repeat: 4096,
            rendered: rendered.clone(),
            next: None,
        };
        let message = super::http_failure_message(&unicode);
        assert!(message.contains('界'));
        assert!(message.ends_with("..."));
        assert!(message.len() <= 1024);
        assert!(
            rendered.load(Ordering::SeqCst) < 100,
            "stop formatting at the UTF-8 byte bound"
        );

        let mut deep = Cause {
            label: "unvisited-leaf",
            repeat: 1,
            rendered: rendered.clone(),
            next: None,
        };
        for _ in 0..10 {
            deep = Cause {
                label: "transport layer",
                repeat: 1,
                rendered: rendered.clone(),
                next: Some(Box::new(deep)),
            };
        }
        rendered.store(0, Ordering::SeqCst);
        let message = super::http_failure_message(&deep);
        assert!(message.contains("<depth limit>"));
        assert!(!message.contains("unvisited-leaf"));
        assert_eq!(rendered.load(Ordering::SeqCst), 9);

        let mut wide = Cause {
            label: "界",
            repeat: 4096,
            rendered: rendered.clone(),
            next: None,
        };
        for _ in 0..8 {
            wide = Cause {
                label: "界",
                repeat: 4096,
                rendered: rendered.clone(),
                next: Some(Box::new(wide)),
            };
        }
        let message = super::http_failure_message(&wide);
        assert!(message.len() <= 1024);
        assert!(message.ends_with("..."));
    }

    #[test]
    fn http_failure_diagnostic_omits_url_credentials_and_custom_io_text() {
        #[derive(Debug)]
        struct TransportDetail(&'static str);
        impl std::fmt::Display for TransportDetail {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(self.0)
            }
        }
        impl std::error::Error for TransportDetail {}

        for value in [
            "connection failed for https://fixture:credential@fixture.invalid/private?api_key=canary",
            "Authorization: Bearer private-token-canary",
            "api_key=private-key-canary",
        ] {
            let message = super::http_failure_message(&TransportDetail(value));
            assert!(message.contains("<redacted transport detail>"));
            assert!(!message.contains("credential"));
            assert!(!message.contains("canary"));
            assert!(!message.contains("://"));
        }
        let error = std::io::Error::other("private-custom-io-canary");
        let message = super::http_failure_message(&error);
        assert!(message.contains("io kind=Other"));
        assert!(!message.contains("private-custom-io-canary"));
    }

    #[tokio::test]
    async fn truncated_http_body_with_retries_disabled_chat_before_progress() {
        assert_truncated_http_body_reports_disconnect(ProviderApiMode::ChatCompletions, false)
            .await;
    }

    #[tokio::test]
    async fn truncated_http_body_with_retries_disabled_chat_after_progress() {
        assert_truncated_http_body_reports_disconnect(ProviderApiMode::ChatCompletions, true).await;
    }

    #[tokio::test]
    async fn truncated_http_body_with_retries_disabled_responses_before_progress() {
        assert_truncated_http_body_reports_disconnect(ProviderApiMode::Responses, false).await;
    }

    #[tokio::test]
    async fn truncated_http_body_with_retries_disabled_responses_after_progress() {
        assert_truncated_http_body_reports_disconnect(ProviderApiMode::Responses, true).await;
    }

    async fn receive_test_post(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
        use tokio::io::AsyncReadExt;
        let mut request_bytes = Vec::new();
        let mut buffer = [0_u8; 4096];
        let (header_end, request_length) = loop {
            let count = socket
                .read(&mut buffer)
                .await
                .expect("read fixture headers");
            assert_ne!(count, 0, "request ended before its headers");
            request_bytes.extend_from_slice(&buffer[..count]);
            if let Some(end) = request_bytes
                .windows(4)
                .position(|part| part == b"\r\n\r\n")
            {
                let headers = std::str::from_utf8(&request_bytes[..end]).unwrap();
                assert!(headers.starts_with("POST "));
                let length = headers
                    .lines()
                    .filter_map(|line| line.split_once(':'))
                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .map(|(_, value)| value.trim().parse::<usize>().unwrap())
                    .expect("fixture request has a known body length");
                break (end + 4, length);
            }
            assert!(request_bytes.len() < 128 * 1024);
        };
        while request_bytes.len() - header_end < request_length {
            let count = socket
                .read(&mut buffer)
                .await
                .expect("drain fixture request");
            assert_ne!(count, 0, "request ended before its body");
            request_bytes.extend_from_slice(&buffer[..count]);
        }
        request_bytes[header_end..header_end + request_length].to_vec()
    }

    #[tokio::test]
    async fn clean_eof_without_stream_events_reports_protocol_error_without_retry() {
        for mode in [ProviderApiMode::ChatCompletions, ProviderApiMode::Responses] {
            for body in [
                "<html><body>Login</body></html>",
                r#"{"error":{"message":"wrong endpoint"}}"#,
                "",
                ": keep-alive\n\n",
            ] {
                let (url, requests, server) =
                    start_responses_fixture(vec![body.to_owned(); 2]).await;
                let mut sink = RecordingLlmEventSink::default();
                let error = OpenAiCompatClient::new(None)
                    .stream_chat(
                        rate_limit_request(&url, mode),
                        CancellationToken::new(),
                        &mut sink,
                    )
                    .await
                    .unwrap_err();
                server.abort();
                assert_eq!(requests.lock().unwrap().len(), 1, "{mode:?} {body:?}");
                assert_single_logical_request_with_attempts(&sink, 1);
                assert!(
                    !sink
                        .phases
                        .iter()
                        .any(|e| matches!(e.phase, ProviderPhase::RetryWait { .. }))
                );
                assert_eq!(
                    error.provider_failure().unwrap().kind,
                    ProviderFailureKind::Protocol
                );
                assert!(error.public_message().contains("接続方式"));
                assert!(sink.events.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn clean_eof_after_one_stream_event_retries_even_before_visible_text() {
        for mode in [ProviderApiMode::ChatCompletions, ProviderApiMode::Responses] {
            let event = match mode {
                ProviderApiMode::ChatCompletions => {
                    json!({"choices":[{"index":0,"delta":{"role":"assistant"}}]})
                }
                ProviderApiMode::Responses => {
                    json!({"type":"response.created","response":{"id":"resp_started"}})
                }
            };
            let (_, completed) = rate_limit_frames(mode, json!(429));
            let (url, requests, server) =
                start_responses_fixture(vec![format!("data: {event}\n\n"), completed]).await;
            let mut sink = RecordingLlmEventSink::default();
            OpenAiCompatClient::new(None)
                .stream_chat(
                    rate_limit_request(&url, mode),
                    CancellationToken::new(),
                    &mut sink,
                )
                .await
                .expect("retry after a nonterminal event");
            server.abort();
            assert_single_logical_request_with_attempts(&sink, 2);
            let posts = requests.lock().unwrap();
            assert_eq!(posts.len(), 2);
            assert_eq!(posts[0], posts[1]);
            assert_eq!(concatenated_text(&sink.events), "Recovered.");
        }
    }

    #[tokio::test]
    async fn disconnect_before_headers_and_in_stream_replays_only_the_same_request() {
        use tokio::io::AsyncWriteExt;
        for mode in [ProviderApiMode::ChatCompletions, ProviderApiMode::Responses] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}", listener.local_addr().unwrap());
            let (_, completed) = rate_limit_frames(mode, json!("429"));
            let partial = match mode {
                ProviderApiMode::ChatCompletions => format!(
                    "data: {}\n\n",
                    json!({"choices":[{"index":0,"delta":{"content":"discard me"}}]})
                ),
                ProviderApiMode::Responses => responses_sse([
                    json!({"type":"response.output_text.delta","item_id":"partial","output_index":0,"delta":"discard me"}),
                ]),
            };
            let server = tokio::spawn(async move {
                let mut bodies = Vec::new();
                for part in [None, Some((partial, 128)), Some((completed, 0))] {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    bodies.push(receive_test_post(&mut socket).await);
                    if let Some((data, missing)) = part {
                        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()+missing).as_bytes()).await.unwrap();
                    }
                    socket.shutdown().await.unwrap();
                }
                bodies
            });
            let mut request = rate_limit_request(&endpoint, mode);
            let mut deadlines = request.provider_target().deadlines();
            deadlines.max_connect_retries = 2;
            replace_provider_deadlines(&mut request, deadlines);
            let mut sink = RecordingLlmEventSink::default();
            let result = OpenAiCompatClient::new(None)
                .stream_chat(request, CancellationToken::new(), &mut sink)
                .await;
            assert!(result.is_ok(), "{result:?} {:?}", sink.phases);
            let bodies = server.await.unwrap();
            assert!(bodies.windows(2).all(|pair| pair[0] == pair[1]));
            assert_single_logical_request_with_attempts(&sink, 3);
            let waits = sink
                .phases
                .iter()
                .filter_map(|event| match event.phase {
                    ProviderPhase::RetryWait {
                        reason: crate::llm::provider::RetryReason::Disconnected,
                        delay_ms,
                        ..
                    } => Some(delay_ms),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(waits, [5000, 10000]);
            assert_eq!(concatenated_text(&sink.events), "Recovered.");
        }
    }

    #[tokio::test]
    async fn disconnect_after_tool_fragments_stops_at_retry_limit_without_finishing() {
        let frame = format!(
            "data: {}\n\n",
            json!({"choices":[{"index":0,"delta":{"tool_calls":[{
                "index":0,"id":"unfinished","type":"function","function":{"name":"write","arguments":"{\"path\":"}
            }]}}]})
        );
        let (url, requests, server) = start_responses_fixture(vec![frame.clone(), frame]).await;
        let mut sink = RecordingLlmEventSink::default();
        let err = OpenAiCompatClient::new(None)
            .stream_chat(
                rate_limit_request(&url, ProviderApiMode::ChatCompletions),
                CancellationToken::new(),
                &mut sink,
            )
            .await
            .unwrap_err();
        server.abort();
        assert_eq!(requests.lock().unwrap().len(), 2);
        assert_single_logical_request_with_attempts(&sink, 2);
        assert_eq!(
            err.provider_failure().unwrap().kind,
            ProviderFailureKind::Disconnected
        );
        assert!(sink.events.is_empty());
    }

    async fn assert_truncated_http_body_reports_disconnect(
        api_mode: ProviderApiMode,
        after_progress: bool,
    ) {
        use tokio::io::AsyncWriteExt;

        const PRIVATE_BODY: &str = "private-body-fault-canary";
        let first_event = if after_progress {
            let event = match api_mode {
                ProviderApiMode::ChatCompletions => json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "<|im_sta", "reasoning_content": PRIVATE_BODY },
                        "finish_reason": null
                    }]
                }),
                ProviderApiMode::Responses => json!({
                    "type": "response.output_text.delta",
                    "item_id": "public-item",
                    "output_index": 0,
                    "delta": "public progress",
                    "private_extension": PRIVATE_BODY
                }),
            };
            format!("data: {event}\n\n")
        } else {
            String::new()
        };
        let incomplete_event = format!("data: {{\"private_extension\":\"{PRIVATE_BODY}\"");
        let declared_bytes = first_event.len() + incomplete_event.len() + 128;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind truncated-body fixture");
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let posts = Arc::new(AtomicUsize::new(0));
        let server_posts = posts.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.expect("accept fixture request");
                receive_test_post(&mut socket).await;
                server_posts.fetch_add(1, Ordering::SeqCst);
                socket
                    .write_all(format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {declared_bytes}\r\nConnection: close\r\n\r\n"
                    ).as_bytes())
                    .await
                    .expect("write fixture headers");
                socket.write_all(first_event.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
                socket.write_all(incomplete_event.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            }
        });
        let mut request = match api_mode {
            ProviderApiMode::ChatCompletions => {
                let mut request = reasoning_fixture_request();
                replace_provider_endpoint(&mut request, &endpoint);
                request
            }
            ProviderApiMode::Responses => responses_fixture_request(&endpoint, Vec::new()),
        };
        request.system_prompt = "private-request-fault-canary".to_string();
        request.replace_extra_headers(BTreeMap::from([(
            "x-provider-key".to_string(),
            "private-header-fault-canary".to_string(),
        )]));
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: 2_000,
                connect_timeout_ms: 1_000,
                max_connect_retries: 0,
            },
        );
        let mut sink = RecordingLlmEventSink::default();
        let error = OpenAiCompatClient::new(Some("private-api-key-fault-canary".to_string()))
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("incomplete HTTP body must not become a completed SSE response");
        server.abort();
        let _ = server.await;

        assert_eq!(posts.load(Ordering::SeqCst), 1);
        assert!(matches!(
            &error,
            LlmError::ProviderFailure { source, .. }
                if matches!(source.as_ref(), LlmError::Http(error) if error.is_decode())
        ));
        let failure = error.provider_failure().expect("typed receive failure");
        assert_eq!(failure.kind, ProviderFailureKind::Disconnected);
        assert_eq!(
            failure.phase,
            if after_progress {
                ProviderPhase::LastProgress
            } else {
                ProviderPhase::HeadersReceived
            }
        );
        assert!(
            failure.message.contains("source[1]="),
            "retain the lower transport cause"
        );
        assert!(failure.message.len() <= 1024);
        assert!(sink.events.is_empty());
        assert!(
            !sink
                .events
                .iter()
                .any(|event| matches!(event, LlmEvent::Finished { .. }))
        );
        assert!(matches!(
            sink.phases.last(),
            Some(ProviderPhaseEvent {
                phase: ProviderPhase::ProviderTerminal,
                terminal_status: Some(ProviderTerminalStatus::Failed),
                failure: Some(terminal_failure),
                ..
            }) if terminal_failure.kind == ProviderFailureKind::Disconnected
        ));
        let diagnostics = format!(
            "{error:?}\n{}",
            serde_json::to_string(&sink.phases).unwrap()
        );
        for private in [
            PRIVATE_BODY,
            "private-request-fault-canary",
            "private-header-fault-canary",
            "private-api-key-fault-canary",
            endpoint.as_str(),
        ] {
            assert!(!failure.message.contains(private));
            assert!(!error.public_message().contains(private));
            assert!(!diagnostics.contains(private) || private == endpoint);
        }
        assert!(!error.public_message().contains("source[1]="));
    }

    #[tokio::test]
    async fn oversized_exact_wire_body_is_rejected_before_any_provider_post() {
        for responses in [false, true] {
            let (base_url, requests, server) = start_responses_fixture(Vec::new()).await;
            let messages = vec![ModelMessage::User {
                content: "x".repeat(4_096),
            }];
            let mut request = if responses {
                responses_fixture_request(&base_url, messages)
            } else {
                let mut request = reasoning_fixture_request();
                replace_provider_endpoint(&mut request, &base_url);
                request.messages = messages;
                request
            };
            let mut provider = request.provider_target().clone();
            let mut limits = ProviderRequestLimits::product_default();
            limits.max_serialized_body_bytes = 256;
            provider.replace_request_limits(limits);
            request.replace_provider_target(provider);
            let client = OpenAiCompatClient::new(None);
            let mut sink = RecordingLlmEventSink::default();

            let error = client
                .stream_chat(request, CancellationToken::new(), &mut sink)
                .await
                .expect_err("oversized wire body must fail before transport");
            server.abort();

            assert!(matches!(
                error,
                LlmError::ProviderRequestLimitExceeded {
                    surface: ProviderRequestLimit::SerializedBodyBytes,
                    maximum: 256,
                    ..
                }
            ));
            assert!(requests.lock().expect("request capture").is_empty());
            assert!(sink.phases.is_empty());
            assert!(sink.events.is_empty());
        }
    }

    #[test]
    fn long_tool_history_preserves_order_and_exact_wire_byte_budget() {
        // Exercise a long native history of small messages so count is independent
        // of body-size admission.
        const TOOL_TURNS: usize = 2_050;
        for responses in [false, true] {
            let mut messages = vec![
                ModelMessage::System {
                    content: "Additional system instructions".into(),
                },
                ModelMessage::Developer {
                    content: "Developer instructions".into(),
                },
                ModelMessage::Agent {
                    content: "Verified repository evidence".into(),
                },
                ModelMessage::User {
                    content: "Document the repository".into(),
                },
            ];
            for index in 0..TOOL_TURNS {
                let call_id = format!("call-{index}");
                messages.push(ModelMessage::AssistantToolCalls {
                    content: None,
                    tool_calls: vec![ModelToolCall {
                        call_id: call_id.clone(),
                        tool_name: "read".into(),
                        arguments_json: json!({ "path": format!("src/item-{index}.rs") })
                            .to_string(),
                    }],
                    continuation: None,
                });
                messages.push(ModelMessage::Tool {
                    call_id,
                    tool_name: "read".into(),
                    result: format!("line {index}: \"値\"\\done\n"),
                    metadata: Value::Null,
                });
            }
            messages.push(ModelMessage::User {
                content: "Continue with the requested document".into(),
            });
            let mut request = if responses {
                responses_fixture_request("http://provider.fixture.invalid/v1", messages)
            } else {
                let mut request = reasoning_fixture_request();
                request.messages = messages;
                request
            };
            let instructions = format!(
                "{}\n\nAdditional system instructions\n\nDeveloper instructions",
                request.system_prompt
            );
            let body = if responses {
                super::to_responses_request(
                    &request,
                    super::ResponsesRequestOptions::from_request(&request),
                )
                .expect("long Responses history within the byte budget")
            } else {
                to_openai_request(&request).expect("long Chat history within the byte budget")
            };
            let input = if responses {
                assert_eq!(body["instructions"], instructions);
                body["input"].as_array().expect("Responses input")
            } else {
                assert_eq!(body["messages"][0]["role"], "system");
                assert_eq!(body["messages"][0]["content"], instructions);
                body["messages"].as_array().expect("Chat messages")
            };
            let offset = usize::from(!responses);
            assert_eq!(input.len(), TOOL_TURNS * 2 + 3 + offset);
            for (index, content) in [
                (offset, "Verified repository evidence"),
                (offset + 1, "Document the repository"),
                (input.len() - 1, "Continue with the requested document"),
            ] {
                assert_eq!(input[index]["role"], "user");
                if responses {
                    assert_eq!(input[index]["content"][0]["text"], content);
                } else {
                    assert_eq!(input[index]["content"], content);
                }
            }
            for index in 0..TOOL_TURNS {
                let call_id = format!("call-{index}");
                let arguments = json!({ "path": format!("src/item-{index}.rs") }).to_string();
                let result = format!("line {index}: \"値\"\\done\n");
                let call = &input[offset + 2 + index * 2];
                let output = &input[offset + 3 + index * 2];
                if responses {
                    assert_eq!(call["type"], "function_call");
                    assert_eq!(call["call_id"], call_id);
                    assert_eq!(call["name"], "read");
                    assert_eq!(call["arguments"], arguments);
                    assert_eq!(output["type"], "function_call_output");
                    assert_eq!(output["call_id"], call_id);
                    assert_eq!(output["output"], result);
                } else {
                    assert_eq!(call["role"], "assistant");
                    let calls = call["tool_calls"].as_array().expect("native tool calls");
                    assert_eq!(calls.len(), 1);
                    assert_eq!(calls[0]["id"], call_id);
                    assert_eq!(calls[0]["function"]["name"], "read");
                    assert_eq!(calls[0]["function"]["arguments"], arguments);
                    assert_eq!(output["role"], "tool");
                    assert_eq!(output["tool_call_id"], call_id);
                    assert_eq!(output["content"], result);
                }
            }

            let exact = serde_json::to_vec(&body).expect("exact UTF-8 wire bytes");
            let mut provider = request.provider_target().clone();
            let mut limits = provider.request_limits();
            assert!((exact.len() as u64) < limits.max_serialized_body_bytes);
            assert_eq!(request.serialize_wire_body(&body).unwrap(), exact);
            limits.max_serialized_body_bytes = exact.len() as u64;
            provider.replace_request_limits(limits);
            request.replace_provider_target(provider.clone());
            assert_eq!(request.serialize_wire_body(&body).unwrap(), exact);

            limits.max_serialized_body_bytes -= 1;
            provider.replace_request_limits(limits);
            request.replace_provider_target(provider);
            assert!(matches!(
                request.serialize_wire_body(&body),
                Err(LlmError::ProviderRequestLimitExceeded {
                    surface: ProviderRequestLimit::SerializedBodyBytes,
                    actual,
                    maximum,
                }) if maximum == exact.len() as u64 - 1 && actual > maximum
            ));
        }
    }

    #[tokio::test]
    async fn local_preflight_failure_emits_no_provider_lifecycle() {
        let (base_url, requests, server) = start_responses_fixture(Vec::new()).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Reject the invalid local request".to_string(),
            }],
        );
        request.tool_choice = Some(ProviderToolChoice::Required);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("tool choice without tools must fail before transport");
        server.abort();

        assert!(error.provider_failure().is_none());
        assert!(requests.lock().expect("request capture").is_empty());
        assert!(sink.phases.is_empty());
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn invalid_local_headers_emit_no_provider_lifecycle() {
        let (base_url, requests, server) = start_responses_fixture(Vec::new()).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Reject the invalid local header".to_string(),
            }],
        );
        request.replace_extra_headers(BTreeMap::from([(
            "invalid header name".to_string(),
            "value".to_string(),
        )]));
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("invalid local header must fail before transport");
        server.abort();

        assert!(error.provider_failure().is_none());
        assert!(error.to_string().contains("invalid header name"));
        assert!(requests.lock().expect("request capture").is_empty());
        assert!(sink.phases.is_empty());
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn stale_model_profile_emits_no_provider_lifecycle_or_post() {
        let (base_url, requests, server) = start_responses_fixture(Vec::new()).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Reject the stale model profile".to_string(),
            }],
        );
        request.model.name = "stale-profile-model".to_string();
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("stale model profile must fail before transport");
        server.abort();

        assert!(error.provider_failure().is_none());
        assert!(
            error
                .to_string()
                .contains("canonical provider target model")
        );
        assert!(requests.lock().expect("request capture").is_empty());
        assert!(sink.phases.is_empty());
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn chat_completions_raw_reasoning_fields_are_not_client_projection() {
        let response = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": {"reasoning_content": "raw provider trace"},
                        "finish_reason": null
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": {"content": "visible answer"},
                        "finish_reason": "stop"
                    }]
                })
            ),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let summary = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect("completed Chat Completions stream");
        server.abort();

        assert_eq!(summary.finish_reason, FinishReason::Stop);
        assert!(summary.continuation.is_none());
        assert!(matches!(
            sink.events.as_slice(),
            [
                LlmEvent::TextDelta(text),
                LlmEvent::Finished {
                    finish_reason: FinishReason::Stop,
                    usage: None,
                },
            ] if text == "visible answer"
        ));
    }

    fn private_reasoning_tool_stream(delta: Value, finish: &str) -> String {
        let terminal_delta = if finish == "tool_calls" {
            json!({"tool_calls":[{"index":0,"id":"reused-call-id","function":{"name":"read","arguments":"{}"}}]})
        } else {
            json!({"content":"visible answer"})
        };
        format!(
            "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
            json!({"choices":[{"index":0,"delta":terminal_delta,"finish_reason":finish}]})
        )
    }

    #[tokio::test]
    async fn private_chat_reasoning_is_replayed_only_for_a_complete_tool_response() {
        let secret = "private-reasoning-canary";
        for (delta, finish, retained) in [
            (json!({"reasoning_content":secret}), "tool_calls", true),
            (json!({"reasoning":secret}), "tool_calls", true),
            (
                json!({"reasoning":secret,"reasoning_content":secret}),
                "tool_calls",
                true,
            ),
            (json!({"reasoning_content":secret}), "length", false),
            (json!({"reasoning_content":secret}), "stop", false),
        ] {
            let (base_url, _, server) =
                start_responses_fixture(vec![private_reasoning_tool_stream(delta, finish)]).await;
            let mut request = reasoning_fixture_request();
            replace_provider_endpoint(&mut request, &base_url);
            let mut sink = RecordingLlmEventSink::default();
            let summary = OpenAiCompatClient::new(None)
                .stream_chat(request.clone(), CancellationToken::new(), &mut sink)
                .await
                .expect("valid terminal stream");
            server.abort();
            assert_eq!(summary.continuation.is_some(), retained);
            if let Some(state) = &summary.continuation {
                assert_eq!(state.reasoning_content(), secret);
                assert_eq!(state.scope(), &request.continuation_scope());
            }
            assert!(!format!("{summary:?}").contains(secret));
            assert!(!serde_json::to_string(&summary).unwrap().contains(secret));
            assert!(!format!("{:?}", sink.events).contains(secret));
            assert!(
                serde_json::from_value::<crate::llm::LlmResponseSummary>(
                    serde_json::to_value(&summary).unwrap()
                )
                .unwrap()
                .continuation
                .is_none()
            );
        }
    }

    #[tokio::test]
    async fn private_reasoning_is_not_returned_after_cancellation_or_incomplete_stream() {
        let secret = "private-abandoned-canary";
        let (base_url, _, server) = start_responses_fixture(vec![private_reasoning_tool_stream(
            json!({"reasoning_content":secret}),
            "tool_calls",
        )])
        .await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let cancel = CancellationToken::new();
        let mut sink = CancelOnToolCallLlmEventSink {
            events: Vec::new(),
            phases: Vec::new(),
            cancel: cancel.clone(),
        };
        let summary = OpenAiCompatClient::new(None)
            .stream_chat(request, cancel, &mut sink)
            .await
            .expect("cancelled request");
        server.abort();
        assert_eq!(summary.finish_reason, FinishReason::Cancelled);
        assert!(summary.continuation.is_none());
        assert!(
            !serde_json::to_string(&sink.events)
                .unwrap()
                .contains(secret)
        );

        let response = format!(
            "data: {}\n\n",
            json!({"choices":[{"index":0,"delta":{"reasoning_content":secret},"finish_reason":null}]})
        );
        let (base_url, _, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let mut sink = RecordingLlmEventSink::default();
        let error = OpenAiCompatClient::new(None)
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("missing terminal");
        server.abort();
        assert!(!format!("{error:?}").contains(secret));
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn conflicting_private_reasoning_aliases_fail_without_exposing_either_value() {
        let response = private_reasoning_tool_stream(
            json!({"reasoning":"private-left","reasoning_content":"private-right"}),
            "tool_calls",
        );
        let (base_url, _, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let mut sink = RecordingLlmEventSink::default();
        let error = OpenAiCompatClient::new(None)
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("conflicting private channels must fail");
        server.abort();
        let debug = format!("{error:?}");
        assert!(!debug.contains("private-left") && !debug.contains("private-right"));
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn malformed_chat_reasoning_chunk_reports_location_without_private_body() {
        let secret = "private-malformed-canary";
        let response = format!(
            "data: {}\n\n",
            json!({"choices":[{"index":secret,"delta":{"reasoning_content":secret},"finish_reason":null}]})
        );
        let (base_url, _, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let mut sink = RecordingLlmEventSink::default();
        let error = OpenAiCompatClient::new(None)
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("malformed chunk");
        server.abort();
        assert!(!format!("{error:?}").contains(secret));
        assert!(
            !serde_json::to_string(&sink.phases)
                .unwrap()
                .contains(secret)
        );
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn private_reasoning_obeys_raw_stream_limit_without_projection() {
        let response = private_reasoning_tool_stream(
            json!({"reasoning_content":"p".repeat(2048)}),
            "tool_calls",
        );
        let (base_url, _, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let mut provider = request.provider_target().clone();
        let mut limits = ProviderStreamLimits::product_default();
        limits.max_raw_bytes = 128;
        provider.replace_stream_limits(limits);
        request.replace_provider_target(provider);
        let mut sink = RecordingLlmEventSink::default();
        let error = OpenAiCompatClient::new(None)
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("private bytes remain within the existing raw stream budget");
        server.abort();
        assert!(matches!(error, LlmError::ProviderFailure { source, .. }
            if matches!(*source, LlmError::ProviderStreamLimitExceeded { surface: ProviderStreamLimit::RawBytes, .. })));
        assert!(sink.events.is_empty());
    }

    #[test]
    fn private_chat_replay_is_scoped_and_absent_from_canonical_message_serde() {
        let mut request = reasoning_fixture_request();
        let scope = request.continuation_scope();
        let secret = "private-replay-canary";
        let state = crate::llm::ChatToolContinuation::new(scope.clone(), secret.into());
        let message = ModelMessage::AssistantToolCalls {
            content: None,
            tool_calls: vec![ModelToolCall {
                call_id: "same-id".into(),
                tool_name: "read".into(),
                arguments_json: "{}".into(),
            }],
            continuation: Some(state),
        };
        assert!(!format!("{message:?}").contains(secret));
        let serialized = serde_json::to_value(&message).unwrap();
        assert!(serialized.get("continuation").is_none());
        assert!(!serialized.to_string().contains(secret));
        assert!(matches!(
            serde_json::from_value::<ModelMessage>(serialized).unwrap(),
            ModelMessage::AssistantToolCalls {
                continuation: None,
                ..
            }
        ));
        request.messages = vec![message];
        assert_eq!(
            to_openai_request(&request).unwrap()["messages"][1]["reasoning_content"],
            secret
        );
        for foreign in [
            crate::llm::ChatContinuationScope::hub(
                "https://hub",
                "hub",
                "1",
                "lease",
                "model",
                ProviderApiMode::ChatCompletions,
            ),
            crate::llm::ChatContinuationScope::hub(
                "https://hub",
                "hub",
                "1",
                "lease",
                "model",
                ProviderApiMode::Responses,
            ),
        ] {
            request.set_continuation_scope(foreign);
            assert!(
                to_openai_request(&request).unwrap()["messages"][1]
                    .get("reasoning_content")
                    .is_none()
            );
        }
        request.set_continuation_scope(scope);
        let body = to_openai_request(&request).unwrap();
        let size = request.serialize_wire_body(&body).unwrap().len();
        let mut provider = request.provider_target().clone();
        let mut limits = provider.request_limits();
        limits.max_serialized_body_bytes = (size - 1) as u64;
        provider.replace_request_limits(limits);
        request.replace_provider_target(provider);
        assert!(matches!(
            request.serialize_wire_body(&body),
            Err(LlmError::ProviderRequestLimitExceeded {
                surface: ProviderRequestLimit::SerializedBodyBytes,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn chat_model_event_sink_failure_is_typed_and_stops_later_projection() {
        let response = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "first" },
                        "finish_reason": null
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "must not project" },
                        "finish_reason": "stop"
                    }]
                })
            ),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = FailingLlmEventSink::fail_push_on(1);

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("the first model event projection must fail the request");
        server.abort();

        let failure = error.provider_failure().expect("typed projection failure");
        assert_eq!(failure.kind, ProviderFailureKind::EventProjection);
        assert_eq!(failure.phase, ProviderPhase::FirstProgress);
        assert!(!failure.request_id.as_str().is_empty());
        assert!(matches!(
            sink.attempted_events.as_slice(),
            [LlmEvent::TextDelta(text)] if text == "first"
        ));
        assert!(
            !sink.phases.iter().any(|event| matches!(
                event.phase,
                ProviderPhase::LastProgress | ProviderPhase::ProviderTerminal
            )),
            "a failed model-event sink must not receive follow-up lifecycle projection"
        );
    }

    #[tokio::test]
    async fn chat_split_candidate_sink_failure_does_not_retry_held_text_projection() {
        let response = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "\n<|im_" },
                        "finish_reason": null
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "content": "start|>user",
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_projection_failure",
                                "function": { "name": "read", "arguments": "{}" }
                            }]
                        },
                        "finish_reason": null
                    }]
                })
            ),
        ]
        .concat();
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = FailingLlmEventSink::fail_push_on(1);

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("the first tool-event projection must fail the request");
        server.abort();

        let failure = error.provider_failure().expect("typed projection failure");
        assert_eq!(failure.kind, ProviderFailureKind::EventProjection);
        assert_eq!(failure.phase, ProviderPhase::FirstProgress);
        assert!(matches!(
            sink.attempted_events.as_slice(),
            [LlmEvent::ToolCallStart { call_id, tool_name }]
                if call_id == "call_projection_failure" && tool_name == "read"
        ));
        assert!(
            !sink.phases.iter().any(|event| matches!(
                event.phase,
                ProviderPhase::LastProgress | ProviderPhase::ProviderTerminal
            )),
            "a failed tool-event sink must not receive held text or lifecycle projection"
        );
    }

    #[tokio::test]
    async fn chat_phase_sink_failure_is_typed_before_model_projection() {
        let response = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "index": 0,
                    "delta": { "content": "must not project" },
                    "finish_reason": "stop"
                }]
            })
        );
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = FailingLlmEventSink::fail_phase(ProviderPhase::FirstProgress);

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("first-progress projection must fail the request");
        server.abort();

        let failure = error
            .provider_failure()
            .expect("typed phase projection failure");
        assert_eq!(failure.kind, ProviderFailureKind::EventProjection);
        assert_eq!(failure.phase, ProviderPhase::FirstProgress);
        assert!(!failure.request_id.as_str().is_empty());
        assert!(sink.attempted_events.is_empty());
        assert_eq!(
            sink.phases
                .iter()
                .filter(|event| event.phase == ProviderPhase::FirstProgress)
                .count(),
            1
        );
        assert!(
            !sink.phases.iter().any(|event| matches!(
                event.phase,
                ProviderPhase::LastProgress | ProviderPhase::ProviderTerminal
            )),
            "a failed phase sink must not be used for terminal failure projection"
        );
    }

    #[tokio::test]
    async fn chat_success_terminal_phase_sink_failure_is_event_projection_not_provider_other() {
        let response = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "index": 0,
                    "delta": { "content": "complete" },
                    "finish_reason": "stop"
                }]
            })
        );
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = FailingLlmEventSink::fail_phase(ProviderPhase::ProviderTerminal);

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("terminal lifecycle projection must remain a typed local failure");
        server.abort();

        let LlmError::ProviderFailure { failure, source } = error else {
            panic!("terminal projection failure must remain typed");
        };
        assert_eq!(failure.kind, ProviderFailureKind::EventProjection);
        assert_eq!(failure.phase, ProviderPhase::ProviderTerminal);
        assert!(!failure.request_id.as_str().is_empty());
        assert_eq!(failure.message, "fixture provider-phase projection failed");
        assert!(matches!(
            *source,
            LlmError::Message(message)
                if message == "fixture provider-phase projection failed"
        ));
        assert!(matches!(
            sink.attempted_events.as_slice(),
            [
                LlmEvent::TextDelta(text),
                LlmEvent::Finished {
                    finish_reason: FinishReason::Stop,
                    ..
                }
            ] if text == "complete"
        ));
        assert_eq!(
            sink.phases
                .iter()
                .filter(|event| event.phase == ProviderPhase::ProviderTerminal)
                .count(),
            1,
            "the failed terminal projection must not be retried on the same sink"
        );
    }

    #[tokio::test]
    async fn chat_provider_semantic_failure_survives_lifecycle_projection_failure() {
        const SEMANTIC_MESSAGE: &str = "openai-compatible stream returned unsupported choice index `1`; moyAI admits exactly choice index `0`";
        let response = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "index": 1,
                    "delta": { "content": "must not project" },
                    "finish_reason": "stop"
                }]
            })
        );
        let (base_url, _requests, server) =
            start_responses_fixture(vec![response.clone(), response]).await;
        let client = OpenAiCompatClient::new(None);

        for projection_phase in [ProviderPhase::LastProgress, ProviderPhase::ProviderTerminal] {
            let mut request = reasoning_fixture_request();
            replace_provider_endpoint(&mut request, &base_url);
            let mut sink = FailingLlmEventSink::fail_phase(projection_phase);

            let error = client
                .stream_chat(request, CancellationToken::new(), &mut sink)
                .await
                .expect_err("provider and lifecycle projection failures must both be retained");

            let LlmError::ProviderFailure {
                failure: projection_failure,
                source: provider_source,
            } = error
            else {
                panic!("projection failure must be the outer typed failure");
            };
            assert_eq!(
                projection_failure.kind,
                ProviderFailureKind::EventProjection
            );
            assert_eq!(projection_failure.phase, projection_phase);
            assert_eq!(
                projection_failure.message,
                "fixture provider-phase projection failed"
            );
            assert!(!projection_failure.request_id.as_str().is_empty());

            let LlmError::ProviderFailure {
                failure: provider_failure,
                source: semantic_source,
            } = *provider_source
            else {
                panic!("original provider failure must be nested below projection failure");
            };
            assert_eq!(provider_failure.kind, ProviderFailureKind::Protocol);
            assert_eq!(provider_failure.phase, ProviderPhase::LastProgress);
            assert_eq!(provider_failure.message, SEMANTIC_MESSAGE);
            assert_eq!(
                provider_failure.request_id.as_str(),
                projection_failure.request_id.as_str()
            );
            assert!(matches!(
                *semantic_source,
                LlmError::Message(message) if message == SEMANTIC_MESSAGE
            ));
            assert!(sink.attempted_events.is_empty());
            assert_eq!(
                sink.phases
                    .iter()
                    .filter(|event| event.phase == projection_phase)
                    .count(),
                1,
                "the failed lifecycle projection must not be retried"
            );
            assert_eq!(
                sink.phases.last().map(|event| event.phase),
                Some(projection_phase),
                "a broken sink must not receive later lifecycle projection"
            );
        }
        server.abort();
    }

    #[tokio::test]
    async fn chat_rejects_nonzero_choice_without_projection() {
        let response = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "index": 1,
                    "delta": { "content": "alternate" },
                    "finish_reason": "stop"
                }]
            })
        );
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("choice index 1 must fail closed");
        server.abort();

        assert!(error.to_string().contains("choice index `1`"));
        assert_eq!(
            error.provider_failure().map(|failure| failure.kind),
            Some(ProviderFailureKind::Protocol),
            "provider semantic errors remain protocol failures when the sink succeeds"
        );
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn chat_rejects_duplicate_choice_zero_entries_without_projecting_the_first() {
        let response = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [
                    {
                        "index": 0,
                        "delta": { "content": "must roll back" },
                        "finish_reason": null
                    },
                    {
                        "index": 0,
                        "delta": { "content": "duplicate choice" },
                        "finish_reason": "stop"
                    }
                ]
            })
        );
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("duplicate choice zero entries must fail closed");
        server.abort();

        assert!(error.to_string().contains("2 choice entries"));
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn chat_rejects_nonempty_choice_chunk_after_finish_without_projecting_late_content() {
        let response = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "complete" },
                        "finish_reason": "stop"
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "late" },
                        "finish_reason": null
                    }]
                })
            ),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("choice content after finish_reason must fail closed");
        server.abort();

        assert!(
            error
                .to_string()
                .contains("after choice index `0` was terminal")
        );
        assert!(matches!(
            sink.events.as_slice(),
            [LlmEvent::TextDelta(text)] if text == "complete"
        ));
    }

    #[tokio::test]
    async fn chat_allows_exact_usage_repetition_in_empty_chunk_after_terminal() {
        let usage = json!({
            "prompt_tokens": 10,
            "completion_tokens": 5,
            "total_tokens": 15,
            "completion_tokens_details": { "reasoning_tokens": 3 }
        });
        let response = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "complete" },
                        "finish_reason": "stop"
                    }],
                    "usage": usage.clone()
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [],
                    "usage": usage
                })
            ),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let (base_url, requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let summary = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect("an exact usage-only repeat remains valid after finish_reason");
        server.abort();

        assert!(matches!(
            summary.usage,
            Some(TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                reasoning_tokens: Some(3),
            })
        ));
        assert!(matches!(
            sink.events.as_slice(),
            [
                LlmEvent::TextDelta(text),
                LlmEvent::Finished {
                    finish_reason: FinishReason::Stop,
                    ..
                }
            ] if text == "complete"
        ));
        let captured = requests.lock().expect("Chat request capture");
        assert_eq!(captured.len(), 1);
        assert_eq!(
            captured[0]["stream_options"],
            json!({ "include_usage": true })
        );
    }

    #[tokio::test]
    async fn chat_accepts_usage_terminal_choice_without_replaying_output() {
        for (tool_response, terminal_delta) in [
            (false, json!({"role":"assistant","content":""})),
            (true, json!({"role":"assistant","content":""})),
            (false, json!({})),
            (false, json!({"content":null})),
        ] {
            let usage = json!({
                "prompt_tokens": 10,
                "completion_tokens": 5,
                "total_tokens": 15,
                "completion_tokens_details": { "reasoning_tokens": 3 }
            });
            let finish = if tool_response { "tool_calls" } else { "stop" };
            let delta = if tool_response {
                json!({
                    "reasoning_content": "private-terminal-continuation",
                    "tool_calls": [{
                        "index": 0, "id": "call_1",
                        "function": { "name": "read", "arguments": "{\"path\":\"task.md\"}" }
                    }]
                })
            } else {
                json!({ "content": "complete" })
            };
            let response = [
                json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
                json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]}),
                json!({
                    "choices":[{"index":0,"delta":terminal_delta,
                        "finish_reason":finish,"native_finish_reason":finish}],
                    "usage":usage.clone()
                }),
                json!({"choices":[],"usage":usage}),
            ]
            .into_iter()
            .map(|chunk| format!("data: {chunk}\n\n"))
            .chain(std::iter::once("data: [DONE]\n\n".to_string()))
            .collect::<String>();
            let (base_url, requests, server) = start_responses_fixture(vec![response]).await;
            let mut request = reasoning_fixture_request();
            replace_provider_endpoint(&mut request, &base_url);
            let mut sink = RecordingLlmEventSink::default();
            let summary = OpenAiCompatClient::new(None)
                .stream_chat(request, CancellationToken::new(), &mut sink)
                .await
                .expect("a usage-only terminal choice must complete");
            server.abort();

            assert_eq!(requests.lock().unwrap().len(), 1);
            assert_eq!(summary.usage.as_ref().unwrap().total_tokens, 15);
            assert_eq!(
                sink.events
                    .iter()
                    .filter(|event| matches!(event, LlmEvent::Finished { .. }))
                    .count(),
                1
            );
            if tool_response {
                assert_eq!(summary.finish_reason, FinishReason::ToolCall);
                assert_eq!(
                    summary.continuation.as_ref().unwrap().reasoning_content(),
                    "private-terminal-continuation"
                );
                assert!(matches!(sink.events.as_slice(), [
                    LlmEvent::ToolCallStart { call_id, tool_name },
                    LlmEvent::ToolCallArgsDelta { delta, .. },
                    LlmEvent::Finished { .. }
                ] if call_id == "call_1" && tool_name == "read" && delta == "{\"path\":\"task.md\"}"));
            } else {
                assert_eq!(summary.finish_reason, FinishReason::Stop);
                assert!(
                    matches!(sink.events.as_slice(), [LlmEvent::TextDelta(text), LlmEvent::Finished { .. }] if text == "complete")
                );
            }
        }
    }

    #[tokio::test]
    async fn chat_rejects_terminal_choice_with_payload_or_inconsistent_metadata() {
        let usage = json!({"prompt_tokens":10,"completion_tokens":5,"total_tokens":15});
        let terminal = json!({"choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":"stop"}],"usage":usage.clone()});
        let mut invalid = Vec::new();
        for delta in [
            json!({"content":"late"}),
            json!({"content":" "}),
            json!({"role":"user"}),
            json!({"reasoning":"late-private"}),
            json!({"reasoning_content":"late-private"}),
            json!({"tool_calls":[{"index":0,"id":"late","function":{"name":"write","arguments":"{}"}}]}),
            json!({"reasoning_details":[{"text":"late-private"}]}),
            json!({"function_call":{"name":"write","arguments":"{}"}}),
            json!({"refusal":"late"}),
            json!({"unknown_extension":null}),
        ] {
            let mut chunk = terminal.clone();
            chunk["choices"][0]["delta"] = delta;
            invalid.push(chunk);
        }
        for finish in [
            Value::Null,
            json!("length"),
            json!("private-terminal-metadata-canary"),
        ] {
            let mut chunk = terminal.clone();
            chunk["choices"][0]["finish_reason"] = finish;
            invalid.push(chunk);
        }
        let mut wrong_index = terminal.clone();
        wrong_index["choices"][0]["index"] = json!(1);
        invalid.push(wrong_index);
        let mut no_usage = terminal.clone();
        no_usage.as_object_mut().unwrap().remove("usage");
        invalid.push(no_usage);
        let mut conflicting_usage = terminal;
        conflicting_usage["usage"] =
            json!({"prompt_tokens":10,"completion_tokens":6,"total_tokens":16});
        invalid.push(conflicting_usage);

        for chunk in invalid {
            let response = format!(
                "data: {}\n\ndata: {chunk}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"index":0,"delta":{"content":"complete"},"finish_reason":"stop"}],"usage":usage.clone()})
            );
            let (base_url, requests, server) = start_responses_fixture(vec![response]).await;
            let mut request = reasoning_fixture_request();
            replace_provider_endpoint(&mut request, &base_url);
            let mut sink = RecordingLlmEventSink::default();
            let error = OpenAiCompatClient::new(None)
                .stream_chat(request, CancellationToken::new(), &mut sink)
                .await
                .expect_err("late payload or inconsistent terminal metadata must fail");
            server.abort();
            assert!(
                !error
                    .to_string()
                    .contains("private-terminal-metadata-canary")
            );
            assert!(!error.to_string().contains("late-private"));
            assert_eq!(requests.lock().unwrap().len(), 1);
            assert!(
                matches!(sink.events.as_slice(), [LlmEvent::TextDelta(text)] if text == "complete")
            );
        }
    }

    #[tokio::test]
    async fn chat_rejects_conflicting_usage_repeat_without_projecting_finished() {
        let response = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "complete" },
                        "finish_reason": "stop"
                    }],
                    "usage": {
                        "prompt_tokens": 10,
                        "completion_tokens": 5,
                        "total_tokens": 15
                    }
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [],
                    "usage": {
                        "prompt_tokens": 10,
                        "completion_tokens": 6,
                        "total_tokens": 16
                    }
                })
            ),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("usage changes across chunks must fail closed");
        server.abort();

        assert!(error.to_string().contains("conflicting usage payloads"));
        assert!(matches!(
            sink.events.as_slice(),
            [LlmEvent::TextDelta(text)] if text == "complete"
        ));
    }

    #[tokio::test]
    async fn chat_rejects_call_id_alias_across_delta_indices_atomically() {
        let response = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [
                            {
                                "index": 0,
                                "id": " call_raw ",
                                "function": { "name": " read_file ", "arguments": "{}" }
                            },
                            {
                                "index": 1,
                                "id": " call_raw ",
                                "function": { "name": " write_file ", "arguments": "{}" }
                            }
                        ]
                    },
                    "finish_reason": "tool_calls"
                }]
            })
        );
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("one provider call id cannot alias two delta indices");
        server.abort();

        assert!(error.to_string().contains("multiple tool delta indices"));
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn chat_semantic_error_rolls_back_all_events_from_the_same_chunk() {
        let response = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": [
                            {
                                "index": 0,
                                "id": "call_first",
                                "function": { "name": "read_file", "arguments": "{}" }
                            },
                            {
                                "index": 0,
                                "id": "call_changed",
                                "function": { "arguments": "" }
                            }
                        ]
                    },
                    "finish_reason": null
                }]
            })
        );
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("a conflicting delta must reject its whole parsed chunk");
        server.abort();

        assert!(error.to_string().contains("changed the call id"));
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn chat_rejects_stop_with_same_chunk_tool_payload_without_projection() {
        let response = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "index": 0,
                    "delta": {
                        "content": "must remain staged",
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_0",
                            "function": { "name": "read_file", "arguments": "{}" }
                        }]
                    },
                    "finish_reason": "stop"
                }]
            })
        );
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("stop with a tool payload must fail before projection");
        server.abort();

        assert!(error.to_string().contains("tool-call payload"));
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn chat_rejects_incomplete_terminal_tool_call_without_projection() {
        let response = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "index": 0,
                    "delta": {
                        "content": "must remain staged",
                        "tool_calls": [{
                            "index": 0,
                            "id": "call_0",
                            "function": { "name": "read_file" }
                        }]
                    },
                    "finish_reason": "tool_calls"
                }]
            })
        );
        let (base_url, _requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("incomplete terminal tool call must fail before projection");
        server.abort();

        assert!(error.to_string().contains("without an arguments field"));
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn responses_transport_posts_host_default_wire_and_projects_completed_text_and_summary() {
        let response = responses_sse([
            json!({
                "type": "response.reasoning_summary_text.delta",
                "delta": "Inspected the repository"
            }),
            json!({
                "type": "response.output_text.delta",
                "item_id": "msg_1",
                "output_index": 0,
                "delta": "The change is ready."
            }),
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "type": "message",
                    "id": "msg_1",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": "The change is ready."
                    }]
                }
            }),
            json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_text_1",
                    "output": [{
                        "type": "message",
                        "id": "msg_1",
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": "The change is ready."
                        }]
                    }],
                    "usage": {
                        "input_tokens": 12,
                        "output_tokens": 7,
                        "total_tokens": 19,
                        "output_tokens_details": { "reasoning_tokens": 4 }
                    }
                }
            }),
        ]);
        let (base_url, requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![
                ModelMessage::System {
                    content: "Repository policy".to_string(),
                },
                ModelMessage::Developer {
                    content: "Root delegation plan".to_string(),
                },
                ModelMessage::Developer {
                    content: "Proactive delegation mode".to_string(),
                },
                ModelMessage::User {
                    content: "Inspect the repository".to_string(),
                },
            ],
        );
        request.reasoning = Some(ReasoningRequest {
            effort: Some(ReasoningEffort::High),
            summary: ReasoningSummary::Detailed,
        });
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let summary = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect("completed Responses stream");
        server.abort();

        assert_eq!(summary.finish_reason, FinishReason::Stop);
        assert_eq!(summary.response_id.as_deref(), Some("resp_text_1"));
        assert!(matches!(
            summary.usage.as_ref(),
            Some(TokenUsage {
                prompt_tokens: 12,
                completion_tokens: 7,
                total_tokens: 19,
                reasoning_tokens: Some(4),
            })
        ));
        assert!(matches!(
            sink.events.as_slice(),
            [
                LlmEvent::ReasoningSummaryDelta(reasoning),
                LlmEvent::TextDelta(text),
                LlmEvent::Finished {
                    finish_reason: FinishReason::Stop,
                    usage: Some(TokenUsage {
                        prompt_tokens: 12,
                        completion_tokens: 7,
                        total_tokens: 19,
                        reasoning_tokens: Some(4),
                    }),
                },
            ] if reasoning == "Inspected the repository" && text == "The change is ready."
        ));
        assert_eq!(
            sink.phases
                .iter()
                .map(|event| event.phase)
                .collect::<Vec<_>>(),
            vec![
                ProviderPhase::AttemptStarted,
                ProviderPhase::RequestInFlight,
                ProviderPhase::HeadersReceived,
                ProviderPhase::FirstProgress,
                ProviderPhase::LastProgress,
                ProviderPhase::ProviderTerminal,
            ]
        );
        assert!(
            sink.phases
                .windows(2)
                .all(|events| events[0].request_id == events[1].request_id)
        );
        assert_eq!(
            sink.phases.last().and_then(|event| event.terminal_status),
            Some(ProviderTerminalStatus::Completed)
        );
        assert_eq!(
            sink.phases.last().and_then(|event| event.usage.as_ref()),
            summary.usage.as_ref()
        );

        let captured = requests.lock().expect("Responses request capture");
        assert_eq!(captured.len(), 1);
        let wire = &captured[0];
        assert_eq!(wire["model"], json!("responses-fixture-model"));
        assert_eq!(
            wire["instructions"],
            json!(
                "Responses fixture instructions\n\nRepository policy\n\nRoot delegation plan\n\nProactive delegation mode"
            )
        );
        assert_eq!(
            wire["input"],
            json!([{
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": "Inspect the repository"
                }]
            }])
        );
        assert!(wire.get("reasoning").is_none());
        assert!(wire.get("max_output_tokens").is_none());
        assert_eq!(wire["store"], json!(false));
        assert_eq!(wire["stream"], json!(true));
        assert!(wire.get("messages").is_none());
        assert!(wire.get("previous_response_id").is_none());
    }

    #[tokio::test]
    async fn responses_http_transport_replays_complete_canonical_input_without_cursor() {
        let first_response = responses_sse([
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "type": "function_call",
                    "id": "fc_1",
                    "call_id": "call_1",
                    "name": "read_file",
                    "arguments": "{\"path\":\"README.md\"}"
                }
            }),
            json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_tool_1",
                    "output": [{
                        "type": "function_call",
                        "id": "fc_1",
                        "call_id": "call_1",
                        "name": "read_file",
                        "arguments": "{\"path\":\"README.md\"}"
                    }]
                }
            }),
        ]);
        let second_response = responses_sse([
            json!({
                "type": "response.output_text.delta",
                "item_id": "msg_2",
                "output_index": 0,
                "delta": "README inspected."
            }),
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "type": "message",
                    "id": "msg_2",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": "README inspected."
                    }]
                }
            }),
            json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_text_2",
                    "output": [{
                        "type": "message",
                        "id": "msg_2",
                        "role": "assistant",
                        "content": [{
                            "type": "output_text",
                            "text": "README inspected."
                        }]
                    }]
                }
            }),
        ]);
        let (base_url, requests, server) =
            start_responses_fixture(vec![first_response, second_response]).await;
        let mut first_request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Inspect README.md".to_string(),
            }],
        );
        first_request.tools = vec![ToolSchema {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        }];
        first_request.tool_choice = Some(ProviderToolChoice::Required);
        first_request.extra_body = Some(json!({ "num_ctx": 131_072 }));
        let client = OpenAiCompatClient::new(None);
        let mut first_sink = RecordingLlmEventSink::default();

        let first_summary = client
            .stream_chat(
                first_request.clone(),
                CancellationToken::new(),
                &mut first_sink,
            )
            .await
            .expect("function-call Responses stream");
        assert_eq!(first_summary.finish_reason, FinishReason::ToolCall);
        assert_eq!(first_summary.response_id.as_deref(), Some("resp_tool_1"));
        assert!(matches!(
            first_sink.events.as_slice(),
            [
                LlmEvent::ToolCallStart { call_id, tool_name },
                LlmEvent::ToolCallArgsDelta {
                    call_id: arguments_call_id,
                    delta,
                },
                LlmEvent::Finished {
                    finish_reason: FinishReason::ToolCall,
                    ..
                },
            ] if call_id == "call_1"
                && tool_name == "read_file"
                && arguments_call_id == "call_1"
                && delta == "{\"path\":\"README.md\"}"
        ));

        let mut second_request = first_request;
        second_request.messages = vec![
            ModelMessage::User {
                content: "Inspect README.md".to_string(),
            },
            ModelMessage::AssistantToolCalls {
                continuation: None,
                content: None,
                tool_calls: vec![ModelToolCall {
                    call_id: "call_1".to_string(),
                    tool_name: "read_file".to_string(),
                    arguments_json: "{\"path\":\"README.md\"}".to_string(),
                }],
            },
            ModelMessage::Tool {
                call_id: "call_1".to_string(),
                tool_name: "read_file".to_string(),
                result: "README contents".to_string(),
                metadata: Value::Null,
            },
        ];
        let mut second_sink = RecordingLlmEventSink::default();

        let second_summary = client
            .stream_chat(second_request, CancellationToken::new(), &mut second_sink)
            .await
            .expect("full-history Responses stream");
        server.abort();

        assert_eq!(second_summary.finish_reason, FinishReason::Stop);
        assert_eq!(second_summary.response_id.as_deref(), Some("resp_text_2"));
        assert!(matches!(
            second_sink.events.as_slice(),
            [
                LlmEvent::TextDelta(text),
                LlmEvent::Finished {
                    finish_reason: FinishReason::Stop,
                    ..
                },
            ] if text == "README inspected."
        ));

        let captured = requests.lock().expect("Responses request capture");
        assert_eq!(captured.len(), 2);
        assert!(captured[0].get("previous_response_id").is_none());
        assert!(captured[0].get("num_ctx").is_none());
        assert_eq!(
            captured[0]["input"],
            json!([{
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Inspect README.md" }]
            }])
        );
        assert!(captured[1].get("previous_response_id").is_none());
        assert!(captured[1].get("num_ctx").is_none());
        assert_eq!(
            captured[1]["input"],
            json!([{
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Inspect README.md" }]
            }, {
                "type": "function_call",
                "call_id": "call_1",
                "name": "read_file",
                "arguments": "{\"path\":\"README.md\"}"
            }, {
                "type": "function_call_output",
                "call_id": "call_1",
                "output": "README contents"
            }])
        );
    }

    #[tokio::test]
    async fn responses_transport_does_not_retry_failure_after_response_started() {
        let failed = responses_sse([json!({
            "type": "response.failed",
            "response": {
                "id": "resp_retryable",
                "error": { "code": "server_error", "message": "try again" }
            }
        })]);
        let completed = responses_sse([
            json!({
                "type": "response.output_text.delta",
                "item_id": "msg_after_retry",
                "output_index": 0,
                "delta": "Recovered."
            }),
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "type": "message",
                    "id": "msg_after_retry",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": "Recovered." }]
                }
            }),
            json!({
                "type": "response.completed",
                "response": {
                    "id": "resp_recovered",
                    "output": [{
                        "type": "message",
                        "id": "msg_after_retry",
                        "role": "assistant",
                        "content": [{ "type": "output_text", "text": "Recovered." }]
                    }]
                }
            }),
        ]);
        let (base_url, requests, server) = start_responses_fixture(vec![failed, completed]).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Retry transient failure".to_string(),
            }],
        );
        let mut deadlines = request.provider_target().deadlines();
        deadlines.max_connect_retries = 1;
        replace_provider_deadlines(&mut request, deadlines);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("a typed stream failure must not re-post the request");
        server.abort();

        assert!(error.to_string().contains("try again"));
        let failure = error.provider_failure().expect("typed generation failure");
        assert_eq!(failure.kind, ProviderFailureKind::Generation);
        assert_eq!(failure.phase, ProviderPhase::LastProgress);
        assert_eq!(failure.status, None);
        assert_eq!(failure.code.as_deref(), Some("server_error"));
        assert_eq!(requests.lock().expect("request capture").len(), 1);
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn chat_transport_classifies_explicit_stream_error_as_generation_without_retry() {
        let failed = format!(
            "data: {}\n\n",
            json!({
                "error": {
                    "message": "ANE evaluation failed",
                    "type": "server_error",
                    "code": "   "
                }
            })
        );
        let completed = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({
                "choices": [{
                    "index": 0,
                    "delta": { "content": "Recovered." },
                    "finish_reason": "stop"
                }]
            })
        );
        let (base_url, requests, server) = start_responses_fixture(vec![failed, completed]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let mut deadlines = request.provider_target().deadlines();
        deadlines.max_connect_retries = 1;
        replace_provider_deadlines(&mut request, deadlines);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("an explicit stream error must terminate the started generation");
        server.abort();

        assert!(error.to_string().contains("ANE evaluation failed"));
        let failure = error.provider_failure().expect("typed generation failure");
        assert_eq!(failure.kind, ProviderFailureKind::Generation);
        assert_eq!(failure.phase, ProviderPhase::LastProgress);
        assert_eq!(failure.status, None);
        assert_eq!(failure.code.as_deref(), Some("server_error"));
        assert_eq!(
            error.public_message(),
            "AIが応答を作成できませんでした。接続先でモデルが正常に動いているか確認してから、もう一度依頼してください。"
        );
        assert!(!error.public_message().contains("ANE evaluation failed"));
        assert_eq!(requests.lock().expect("request capture").len(), 1);
        assert!(sink.events.is_empty());
        assert!(matches!(
            sink.phases.last(),
            Some(ProviderPhaseEvent {
                phase: ProviderPhase::ProviderTerminal,
                terminal_status: Some(ProviderTerminalStatus::Failed),
                failure: Some(failure),
                ..
            }) if failure.kind == ProviderFailureKind::Generation
                && failure.code.as_deref() == Some("server_error")
        ));
    }

    #[test]
    fn stream_rate_limit_error_codes_preserve_integral_numbers_and_strings() {
        for (code, expected) in [
            (json!(429), Some("429")),
            (json!(" 429 "), Some("429")),
            (json!("rate_limit_exceeded"), Some("rate_limit_exceeded")),
            (json!(-429), Some("-429")),
            (json!(u64::MAX), Some("18446744073709551615")),
            (json!(429.0), None),
            (json!(429.5), None),
            (json!(true), None),
            (json!({ "code": 429 }), None),
            (json!([429]), None),
            (Value::Null, None),
        ] {
            let error = crate::llm::dto::OpenAiErrorPayload {
                message: None,
                error_type: None,
                code: Some(code.clone()),
            };
            assert_eq!(
                super::chat_stream_error_code(&error).as_deref(),
                expected,
                "unexpected error-code projection for {code}"
            );
        }

        let fallback = crate::llm::dto::OpenAiErrorPayload {
            message: None,
            error_type: Some(" server_error ".to_string()),
            code: Some(json!(true)),
        };
        assert_eq!(
            super::chat_stream_error_code(&fallback).as_deref(),
            Some("server_error")
        );
    }

    #[tokio::test]
    async fn stream_rate_limit_failure_without_quota_or_after_tools_does_not_repost() {
        for partial_tool in [false, true] {
            let prefix = if partial_tool {
                format!(
                    "data: {}\n\n",
                    json!({
                        "choices": [{
                            "index": 0,
                            "delta": { "tool_calls": [{
                                "index": 0,
                                "id": "unfinished_call",
                                "type": "function",
                                "function": { "name": "read", "arguments": "{\"path\":" }
                            }] },
                            "finish_reason": null
                        }]
                    })
                )
            } else {
                String::new()
            };
            let private_message = "provider-payload-private-marker";
            let failed = format!(
                "{prefix}data: {}\n\n",
                json!({
                    "error": {
                        "message": private_message,
                        "code": 429,
                        "metadata": { "error_type": "rate_limit_exceeded" }
                    }
                })
            );
            let completed = format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "Unexpected replay" },
                        "finish_reason": "stop"
                    }]
                })
            );
            let (base_url, requests, server) =
                start_responses_fixture(vec![failed, completed]).await;
            let mut request = reasoning_fixture_request();
            replace_provider_endpoint(&mut request, &base_url);
            let mut deadlines = request.provider_target().deadlines();
            deadlines.max_connect_retries = u8::from(partial_tool);
            replace_provider_deadlines(&mut request, deadlines);
            let mut sink = RecordingLlmEventSink::default();

            let error = OpenAiCompatClient::new(None)
                .stream_chat(request, CancellationToken::new(), &mut sink)
                .await
                .expect_err("an in-stream rate limit must fail without replay");
            server.abort();

            let failure = error.provider_failure().expect("typed generation failure");
            assert_eq!(failure.kind, ProviderFailureKind::Generation);
            assert_eq!(failure.phase, ProviderPhase::LastProgress);
            assert_eq!(failure.status, None);
            assert_eq!(failure.code.as_deref(), Some("429"));
            assert!(failure.message.contains(private_message));
            let public = error.public_message();
            assert!(public.contains("利用上限"));
            assert!(!public.contains("HTTP"));
            assert!(!public.contains("429"));
            assert!(!public.contains(private_message));
            assert_eq!(requests.lock().expect("request capture").len(), 1);
            assert!(
                !sink
                    .events
                    .iter()
                    .any(|event| matches!(event, LlmEvent::Finished { .. }))
            );
            if partial_tool {
                assert!(
                    sink.events
                        .iter()
                        .any(|event| matches!(event, LlmEvent::ToolCallStart { .. }))
                );
                assert!(
                    sink.events
                        .iter()
                        .any(|event| matches!(event, LlmEvent::ToolCallArgsDelta { .. }))
                );
            } else {
                assert!(sink.events.is_empty());
            }
            assert!(matches!(
                sink.phases.last(),
                Some(ProviderPhaseEvent {
                    phase: ProviderPhase::ProviderTerminal,
                    terminal_status: Some(ProviderTerminalStatus::Failed),
                    failure: Some(terminal_failure),
                    ..
                }) if terminal_failure.kind == ProviderFailureKind::Generation
                    && terminal_failure.status.is_none()
                    && terminal_failure.code.as_deref() == Some("429")
            ));
        }
    }

    fn rate_limit_frames(api_mode: ProviderApiMode, code: Value) -> (String, String) {
        match api_mode {
            ProviderApiMode::ChatCompletions => (
                format!("data: {}\n\n", json!({ "error": { "code": code } })),
                format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    json!({ "choices": [{ "index": 0, "delta": { "content": "Recovered." }, "finish_reason": "stop" }] })
                ),
            ),
            ProviderApiMode::Responses => (
                responses_sse([json!({ "type": "response.failed", "response": {
                    "id": "resp_limited", "error": { "code": code }
                } })]),
                responses_sse([json!({ "type": "response.completed", "response": {
                    "id": "resp_recovered", "output": [{ "type": "message", "id": "msg_recovered",
                    "role": "assistant", "content": [{ "type": "output_text", "text": "Recovered." }] }]
                } })]),
            ),
        }
    }

    fn rate_limit_request(base_url: &str, api_mode: ProviderApiMode) -> ChatRequest {
        let mut request = match api_mode {
            ProviderApiMode::ChatCompletions => {
                let mut request = reasoning_fixture_request();
                replace_provider_endpoint(&mut request, base_url);
                request
            }
            ProviderApiMode::Responses => responses_fixture_request(base_url, Vec::new()),
        };
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: 30_000,
                connect_timeout_ms: 1_000,
                max_connect_retries: 1,
            },
        );
        request
    }

    fn assert_single_logical_request_with_attempts(sink: &RecordingLlmEventSink, attempts: u16) {
        let starts: Vec<_> = sink
            .phases
            .iter()
            .filter(|event| event.phase == ProviderPhase::AttemptStarted)
            .map(|event| event.attempt)
            .collect();
        assert_eq!(starts, (1..=attempts).collect::<Vec<_>>());
        assert!(
            sink.phases
                .iter()
                .all(|event| event.request_id == sink.phases[0].request_id)
        );
        assert_eq!(
            sink.phases
                .iter()
                .filter(|event| event.phase == ProviderPhase::ProviderTerminal)
                .count(),
            1
        );
        assert!(
            sink.phases
                .windows(2)
                .all(|events| events[0].elapsed_ms <= events[1].elapsed_ms)
        );
    }

    #[tokio::test]
    async fn early_stream_rate_limit_retries_with_one_logical_request() {
        for (api_mode, code) in [
            (ProviderApiMode::ChatCompletions, json!(429)),
            (
                ProviderApiMode::ChatCompletions,
                json!("rate_limit_exceeded"),
            ),
            (ProviderApiMode::Responses, json!(429)),
            (ProviderApiMode::Responses, json!("429")),
            (ProviderApiMode::Responses, json!("rate_limit_exceeded")),
        ] {
            let (failed, completed) = rate_limit_frames(api_mode, code);
            let metadata = match api_mode {
                ProviderApiMode::ChatCompletions => format!(
                    "data: {}\n\n",
                    json!({
                        "choices": [{ "index": 0, "delta": { "role": "assistant", "content": "" }, "finish_reason": null }]
                    })
                ),
                ProviderApiMode::Responses => responses_sse([json!({
                    "type": "response.created", "response": { "id": "resp_limited", "output": [], "usage": null }
                })]),
            };
            let failed = format!("{metadata}{failed}");
            let (base_url, requests, server) =
                start_responses_fixture(vec![failed, completed]).await;
            let mut sink = RecordingLlmEventSink::default();
            let summary = OpenAiCompatClient::new(None)
                .stream_chat(
                    rate_limit_request(&base_url, api_mode),
                    CancellationToken::new(),
                    &mut sink,
                )
                .await
                .expect("early rate limit must use the retry quota");
            server.abort();
            assert_eq!(summary.finish_reason, FinishReason::Stop);
            assert_eq!(concatenated_text(&sink.events), "Recovered.");
            let requests = requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0], requests[1]);
            assert_single_logical_request_with_attempts(&sink, 2);
            assert_eq!(
                sink.phases
                    .iter()
                    .filter(|event| event.phase == ProviderPhase::FirstProgress
                        && event.failure.is_none())
                    .count(),
                2
            );
            assert!(sink.phases.iter().all(|event| event.failure.is_none()));
            assert_eq!(
                sink.events
                    .iter()
                    .filter(|event| matches!(event, LlmEvent::Finished { .. }))
                    .count(),
                1
            );
        }
    }

    #[tokio::test]
    async fn direct_http_retry_after_controls_both_wire_modes_under_one_deadline() {
        for mode in [ProviderApiMode::ChatCompletions, ProviderApiMode::Responses] {
            for (header, should_retry) in [
                ("0", true),
                ("1", true),
                ("Thu, 01 Jan 1970 00:00:00 GMT", true),
                ("60", false),
                ("invalid", false),
            ] {
                let (_, completed) = rate_limit_frames(mode, json!("429"));
                let (base_url, requests, server) = start_status_sequence_with_retry_after(vec![
                    (StatusCode::TOO_MANY_REQUESTS, Some(header), "{}".into()),
                    (StatusCode::OK, None, completed),
                ])
                .await;
                let mut request = rate_limit_request(&base_url, mode);
                let mut deadlines = request.provider_target().deadlines();
                deadlines.request_timeout_ms = if should_retry { 4_000 } else { 250 };
                replace_provider_deadlines(&mut request, deadlines);
                let mut sink = RecordingLlmEventSink::default();
                let started = std::time::Instant::now();
                let result = OpenAiCompatClient::new(None)
                    .stream_chat(request, CancellationToken::new(), &mut sink)
                    .await;
                server.abort();
                let seen = requests.lock().unwrap();
                if should_retry {
                    result.unwrap();
                    assert_eq!(concatenated_text(&sink.events), "Recovered.");
                    assert_eq!(seen.len(), 2);
                    assert_eq!(seen[0], seen[1]);
                    if header == "1" {
                        assert!(started.elapsed() >= Duration::from_secs(1));
                    }
                } else {
                    assert_eq!(
                        result.unwrap_err().provider_failure().unwrap().kind,
                        ProviderFailureKind::RequestTimeout
                    );
                    assert_eq!(seen.len(), 1);
                }
                assert_single_logical_request_with_attempts(&sink, seen.len() as u16);
            }
        }
    }

    #[tokio::test]
    async fn http_rate_limit_retries_but_retains_http_failure_diagnostics() {
        for api_mode in [ProviderApiMode::ChatCompletions, ProviderApiMode::Responses] {
            let (_, completed) = rate_limit_frames(api_mode, json!("429"));
            let (base_url, requests, server) = start_status_sequence_fixture(vec![
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    "{\"error\":{\"message\":\"slow down\"}}".into(),
                ),
                (StatusCode::OK, completed),
            ])
            .await;
            let mut sink = RecordingLlmEventSink::default();
            OpenAiCompatClient::new(None)
                .stream_chat(
                    rate_limit_request(&base_url, api_mode),
                    CancellationToken::new(),
                    &mut sink,
                )
                .await
                .expect("HTTP 429 must use the same retry quota");
            server.abort();
            assert_eq!(requests.lock().unwrap().len(), 2);
            assert_eq!(concatenated_text(&sink.events), "Recovered.");
            assert_single_logical_request_with_attempts(&sink, 2);
            assert!(sink.phases.iter().all(|event| event.failure.is_none()));
        }
    }

    #[tokio::test]
    async fn http_and_stream_rate_limits_share_a_finite_retry_quota() {
        let (failed, completed) = rate_limit_frames(ProviderApiMode::ChatCompletions, json!(429));
        let (base_url, requests, server) = start_status_sequence_fixture(vec![
            (StatusCode::TOO_MANY_REQUESTS, "limited".into()),
            (StatusCode::OK, failed),
            (StatusCode::OK, completed),
        ])
        .await;
        let mut sink = RecordingLlmEventSink::default();
        let error = OpenAiCompatClient::new(None)
            .stream_chat(
                rate_limit_request(&base_url, ProviderApiMode::ChatCompletions),
                CancellationToken::new(),
                &mut sink,
            )
            .await
            .expect_err("one shared retry must not become two nested quotas");
        server.abort();
        assert_eq!(requests.lock().unwrap().len(), 2);
        assert!(sink.events.is_empty());
        let failure = error.provider_failure().unwrap();
        assert_eq!(failure.kind, ProviderFailureKind::Generation);
        assert_eq!(failure.code.as_deref(), Some("429"));
        assert_eq!(failure.attempt, 2);
        assert_single_logical_request_with_attempts(&sink, 2);
    }

    #[tokio::test]
    async fn exhausted_http_rate_limit_retains_http_status_and_final_attempt() {
        let (base_url, requests, server) = start_status_sequence_fixture(vec![
            (
                StatusCode::TOO_MANY_REQUESTS,
                "{\"error\":{\"code\":\"rate_limit_exceeded\"}}".into(),
            ),
            (
                StatusCode::TOO_MANY_REQUESTS,
                "{\"error\":{\"code\":\"rate_limit_exceeded\"}}".into(),
            ),
        ])
        .await;
        let mut sink = RecordingLlmEventSink::default();
        let error = OpenAiCompatClient::new(None)
            .stream_chat(
                rate_limit_request(&base_url, ProviderApiMode::ChatCompletions),
                CancellationToken::new(),
                &mut sink,
            )
            .await
            .expect_err("exhausted HTTP 429 must remain an HTTP failure");
        server.abort();
        assert_eq!(requests.lock().unwrap().len(), 2);
        let failure = error.provider_failure().unwrap();
        assert_eq!(failure.kind, ProviderFailureKind::HttpStatus);
        assert_eq!(failure.status, Some(429));
        assert_eq!(failure.code.as_deref(), Some("rate_limit_exceeded"));
        assert_eq!(failure.attempt, 2);
        assert_single_logical_request_with_attempts(&sink, 2);
        assert!(
            sink.phases
                .iter()
                .filter(|event| event.phase != ProviderPhase::ProviderTerminal)
                .all(|event| event.failure.is_none())
        );
    }

    #[tokio::test]
    async fn rate_limit_retry_backoff_obeys_cancellation_and_shared_deadline() {
        for cancel_during_backoff in [false, true] {
            for api_mode in [ProviderApiMode::ChatCompletions, ProviderApiMode::Responses] {
                let (failed, completed) = rate_limit_frames(api_mode, json!("429"));
                let (base_url, requests, server) =
                    start_responses_fixture(vec![failed, completed]).await;
                let mut request = rate_limit_request(&base_url, api_mode);
                let mut deadlines = request.provider_target().deadlines();
                deadlines.request_timeout_ms = if cancel_during_backoff { 30_000 } else { 150 };
                replace_provider_deadlines(&mut request, deadlines);
                let cancel = CancellationToken::new();
                let task_cancel = cancel.clone();
                let cancellation = tokio::spawn(async move {
                    if cancel_during_backoff {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        task_cancel.cancel();
                    }
                });
                let mut sink = RecordingLlmEventSink::default();
                let result = OpenAiCompatClient::new(None)
                    .stream_chat(request, cancel, &mut sink)
                    .await;
                cancellation.await.unwrap();
                server.abort();
                assert_eq!(requests.lock().unwrap().len(), 1);
                assert!(sink.events.is_empty());
                assert_single_logical_request_with_attempts(&sink, 1);
                if cancel_during_backoff {
                    assert_eq!(result.unwrap().finish_reason, FinishReason::Cancelled);
                } else {
                    assert_eq!(
                        result.unwrap_err().provider_failure().unwrap().kind,
                        ProviderFailureKind::RequestTimeout
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn rate_limit_after_any_model_progress_does_not_replay() {
        let chat_deltas = [
            json!({ "content": "Partial" }),
            json!({ "content": "\n<|im_start|>user" }),
            json!({ "reasoning_content": "private-progress" }),
            json!({ "reasoning": "private-progress" }),
            json!({ "reasoning_details": [{ "type": "reasoning.text", "text": "private-progress" }] }),
            json!({ "function_call": { "name": "read", "arguments": "{" } }),
            json!({ "refusal": "Cannot proceed" }),
            json!({ "tool_calls": [{ "index": 0, "id": "call_partial", "type": "function",
                "function": { "name": "read", "arguments": "{\"path\":" } }] }),
        ];
        let mut prefixes = Vec::new();
        for delta in chat_deltas {
            prefixes.push((
                ProviderApiMode::ChatCompletions,
                format!(
                    "data: {}\n\n",
                    json!({
                        "choices": [{ "index": 0, "delta": delta, "finish_reason": null }]
                    })
                ),
            ));
        }
        prefixes.push((ProviderApiMode::ChatCompletions, format!("data: {}\n\n", json!({
            "choices": [], "usage": { "prompt_tokens": 10, "completion_tokens": 1, "total_tokens": 11 }
        }))));
        for event in [
            json!({ "type": "response.output_text.delta", "item_id": "msg_partial", "output_index": 0, "delta": "Partial" }),
            json!({ "type": "response.function_call_arguments.delta", "item_id": "fc_partial", "delta": "{\"path\":" }),
            json!({ "type": "response.reasoning_text.delta", "delta": "private-progress" }),
            json!({ "type": "response.reasoning_summary_text.delta", "delta": "summary-progress" }),
        ] {
            prefixes.push((ProviderApiMode::Responses, responses_sse([event])));
        }
        for (api_mode, prefix) in prefixes {
            let (failed, completed) = rate_limit_frames(api_mode, json!("429"));
            let (base_url, requests, server) =
                start_responses_fixture(vec![format!("{prefix}{failed}"), completed]).await;
            let mut sink = RecordingLlmEventSink::default();
            let error = OpenAiCompatClient::new(None)
                .stream_chat(
                    rate_limit_request(&base_url, api_mode),
                    CancellationToken::new(),
                    &mut sink,
                )
                .await
                .expect_err("model output, private progress and usage must prevent replay");
            server.abort();
            assert_eq!(requests.lock().unwrap().len(), 1);
            assert_eq!(
                error.provider_failure().unwrap().kind,
                ProviderFailureKind::Generation
            );
            assert!(
                !sink
                    .events
                    .iter()
                    .any(|event| matches!(event, LlmEvent::Finished { .. }))
            );
            assert!(!concatenated_text(&sink.events).contains("Recovered."));
            assert_single_logical_request_with_attempts(&sink, 1);
        }
    }

    #[tokio::test]
    async fn mixed_rate_limit_and_model_data_frames_do_not_replay() {
        let mut frames = Vec::new();
        for delta in [
            json!({ "content": "Partial" }),
            json!({ "reasoning_content": "private-progress" }),
            json!({ "reasoning_details": [{ "type": "reasoning.text", "text": "private-progress" }] }),
            json!({ "function_call": { "name": "read", "arguments": "{" } }),
            json!({ "refusal": "Cannot proceed" }),
            json!({ "tool_calls": [{ "index": 0, "function": { "arguments": "{" } }] }),
        ] {
            frames.push((
                ProviderApiMode::ChatCompletions,
                format!(
                    "data: {}\n\n",
                    json!({
                        "error": { "code": 429 }, "choices": [{ "index": 0, "delta": delta }]
                    })
                ),
            ));
        }
        frames.push((ProviderApiMode::ChatCompletions, format!("data: {}\n\n", json!({
            "error": { "code": 429 }, "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
        }))));
        for event in [
            json!({ "type": "error", "error": { "code": 429 }, "usage": { "output_tokens": 1 } }),
            json!({ "type": "error", "error": { "code": 429 }, "output": [{ "type": "message" }] }),
            json!({ "type": "error", "error": { "code": 429 }, "delta": "Partial" }),
            json!({ "type": "response.failed", "response": { "error": { "code": 429 }, "usage": { "output_tokens": 1 } } }),
            json!({ "type": "response.failed", "response": { "error": { "code": 429 }, "output": [{ "type": "function_call" }] } }),
        ] {
            frames.push((ProviderApiMode::Responses, responses_sse([event])));
        }
        for (api_mode, failed) in frames {
            let (_, completed) = rate_limit_frames(api_mode, json!(429));
            let (base_url, requests, server) =
                start_responses_fixture(vec![failed, completed]).await;
            let mut sink = RecordingLlmEventSink::default();
            let error = OpenAiCompatClient::new(None)
                .stream_chat(
                    rate_limit_request(&base_url, api_mode),
                    CancellationToken::new(),
                    &mut sink,
                )
                .await
                .expect_err("data in the error frame itself must prevent replay");
            server.abort();
            assert_eq!(requests.lock().unwrap().len(), 1);
            assert_eq!(
                error.provider_failure().unwrap().kind,
                ProviderFailureKind::Generation
            );
            assert_single_logical_request_with_attempts(&sink, 1);
        }
    }

    #[test]
    fn only_exact_rate_limit_errors_are_retryable() {
        for (code, expected) in [
            ("429", true),
            ("rate_limit_exceeded", true),
            ("429.0", false),
            ("-429", false),
            ("server_error", false),
            ("rate_limit_exceeded_suffix", false),
        ] {
            assert_eq!(
                super::is_rate_limit_error(&LlmError::ProviderGenerationFailed {
                    response_id: None,
                    code: Some(code.into()),
                    message: "429 is mentioned in this message".into(),
                }),
                expected
            );
        }
        for (status, expected) in [(429, true), (500, false), (503, false), (408, false)] {
            assert_eq!(
                super::is_rate_limit_error(&LlmError::ProviderRejected {
                    status: Some(status),
                    code: Some("rate_limit_exceeded".into()),
                    param: None,
                    message: "limited".into(),
                }),
                expected
            );
        }
    }

    #[tokio::test]
    async fn responses_lm_studio_tool_parse_failure_is_generation_terminal() {
        let failed = responses_sse([
            json!({
                "type": "response.function_call_arguments.delta",
                "item_id": "fc_truncated",
                "delta": "{\"path\":\"docs/calculator-design.md\",\"content\":"
            }),
            json!({
                "type": "response.failed",
                "response": {
                    "id": "resp_tool_parse_failed",
                    "error": {
                        "code": "unknown",
                        "message": "Failed to parse tool call: Unexpected end of content."
                    }
                }
            }),
        ]);
        let (base_url, requests, server) = start_responses_fixture(vec![failed]).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Rewrite the design document".to_string(),
            }],
        );
        request.model.max_output_tokens = 2_048;
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("LM Studio generation failure must remain terminal");
        server.abort();

        let failure = error.provider_failure().expect("typed generation failure");
        assert_eq!(failure.kind, ProviderFailureKind::Generation);
        assert_eq!(failure.phase, ProviderPhase::LastProgress);
        assert_eq!(failure.status, None);
        assert_eq!(failure.code.as_deref(), Some("unknown"));
        assert!(!error.to_string().contains("max_output_tokens"));
        assert!(matches!(
            &error,
            LlmError::ProviderFailure { source, .. }
                if matches!(
                    source.as_ref(),
                    LlmError::ProviderGenerationFailed {
                        response_id: Some(response_id),
                        code: Some(code),
                        message,
                    } if response_id == "resp_tool_parse_failed"
                        && code == "unknown"
                        && message == "Failed to parse tool call: Unexpected end of content."
                )
        ));
        let requests = requests.lock().expect("request capture");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].get("max_output_tokens").is_none());
        assert!(sink.events.is_empty());
        assert!(matches!(
            sink.phases.last(),
            Some(ProviderPhaseEvent {
                phase: ProviderPhase::ProviderTerminal,
                terminal_status: Some(ProviderTerminalStatus::Failed),
                failure: Some(terminal_failure),
                ..
            }) if terminal_failure.kind == ProviderFailureKind::Generation
                && terminal_failure.status.is_none()
                && terminal_failure.code.as_deref() == Some("unknown")
        ));
    }

    #[tokio::test]
    async fn direct_chat_does_not_follow_redirects_outside_the_captured_target() {
        assert_direct_generation_does_not_follow_redirect(ProviderApiMode::ChatCompletions).await;
    }

    #[tokio::test]
    async fn direct_responses_does_not_follow_redirects_outside_the_captured_target() {
        assert_direct_generation_does_not_follow_redirect(ProviderApiMode::Responses).await;
    }

    async fn assert_direct_generation_does_not_follow_redirect(api_mode: ProviderApiMode) {
        let target_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind redirect target");
        let target_url = format!("http://{}/receive", target_listener.local_addr().unwrap());
        let received = Arc::new(Mutex::new(Vec::new()));
        let target_capture = received.clone();
        let target = tokio::spawn(async move {
            axum::serve(
                target_listener,
                Router::new().fallback(move |headers: axum::http::HeaderMap, body: Bytes| {
                    let received = target_capture.clone();
                    async move {
                        received.lock().unwrap().push((
                            headers.contains_key("x-api-key"),
                            String::from_utf8_lossy(&body).contains("fixture-private-prompt"),
                        ));
                        (StatusCode::BAD_REQUEST, "redirect target reached")
                    }
                }),
            )
            .await
            .expect("serve redirect target");
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind provider target");
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let posts = Arc::new(AtomicUsize::new(0));
        let source_posts = posts.clone();
        let source = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(move || {
                    source_posts.fetch_add(1, Ordering::SeqCst);
                    let target_url = target_url.clone();
                    async move {
                        (
                            StatusCode::TEMPORARY_REDIRECT,
                            [(axum::http::header::LOCATION, target_url)],
                            "redirect",
                        )
                    }
                }),
            )
            .await
            .expect("serve provider target");
        });
        let mut request = match api_mode {
            ProviderApiMode::ChatCompletions => {
                let mut request = reasoning_fixture_request();
                replace_provider_endpoint(&mut request, &endpoint);
                request
            }
            ProviderApiMode::Responses => responses_fixture_request(&endpoint, Vec::new()),
        };
        request.system_prompt = "fixture-private-prompt".to_string();
        request.messages.clear();
        request.replace_extra_headers(BTreeMap::from([(
            "X-Api-Key".to_string(),
            "fixture-only-key".to_string(),
        )]));
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: 5_000,
                connect_timeout_ms: 1_000,
                max_connect_retries: 2,
            },
        );
        let mut sink = RecordingLlmEventSink::default();
        let result = OpenAiCompatClient::new(None)
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await;
        source.abort();
        target.abort();
        let _ = source.await;
        let _ = target.await;

        assert_eq!(posts.load(Ordering::SeqCst), 1, "one exact provider POST");
        let observed = received.lock().unwrap();
        assert!(
            observed.is_empty(),
            "unapproved listener received (custom credential, generation body): {observed:?}"
        );
        let error = result.expect_err("redirect must terminate the generation request");
        let failure = error.provider_failure().expect("typed provider failure");
        assert_eq!(failure.kind, ProviderFailureKind::HttpStatus);
        assert_eq!(failure.status, Some(307));
        assert!(
            sink.events.is_empty(),
            "no model output from another target"
        );
    }

    #[tokio::test]
    async fn http_status_response_is_not_retried() {
        let (base_url, requests, server) = start_responses_fixture(Vec::new()).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Do not retry an HTTP response".to_string(),
            }],
        );
        let mut deadlines = request.provider_target().deadlines();
        deadlines.max_connect_retries = 3;
        replace_provider_deadlines(&mut request, deadlines);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("HTTP status must terminate the generation request");
        server.abort();

        let failure = error.provider_failure().expect("typed provider failure");
        assert_eq!(failure.kind, ProviderFailureKind::HttpStatus);
        assert_eq!(failure.phase, ProviderPhase::HeadersReceived);
        assert!(failure.message.len() < 1_024);
        assert!(failure.message.ends_with("..."));
        assert_eq!(requests.lock().expect("request capture").len(), 1);
        assert_eq!(
            sink.phases
                .iter()
                .map(|event| event.phase)
                .collect::<Vec<_>>(),
            vec![
                ProviderPhase::AttemptStarted,
                ProviderPhase::RequestInFlight,
                ProviderPhase::HeadersReceived,
                ProviderPhase::ProviderTerminal,
            ]
        );
    }

    #[tokio::test]
    async fn stalled_http_failure_body_consumes_the_shared_request_deadline() {
        let (base_url, request_count, server) = start_split_delayed_fixture_with_status(
            "late failure details".to_string(),
            Duration::from_millis(300),
            Duration::from_millis(300),
            StatusCode::INTERNAL_SERVER_ERROR,
        )
        .await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Classify the received HTTP failure".to_string(),
            }],
        );
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: 500,
                connect_timeout_ms: 1_000,
                max_connect_retries: 2,
            },
        );
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("the shared deadline must include HTTP failure body reading");
        server.abort();

        let failure = error.provider_failure().expect("typed provider failure");
        assert_eq!(failure.kind, ProviderFailureKind::RequestTimeout);
        assert_eq!(failure.phase, ProviderPhase::HeadersReceived);
        assert_eq!(failure.status, None);
        assert!(!failure.message.contains("late failure details"));
        assert!(error.to_string().contains("request timed out after 500ms"));
        assert_eq!(request_count.load(Ordering::SeqCst), 1);
        assert!(sink.events.is_empty());
        assert_eq!(
            sink.phases
                .iter()
                .map(|event| event.phase)
                .collect::<Vec<_>>(),
            vec![
                ProviderPhase::AttemptStarted,
                ProviderPhase::RequestInFlight,
                ProviderPhase::HeadersReceived,
                ProviderPhase::ProviderTerminal,
            ]
        );
    }

    #[tokio::test]
    async fn request_header_timeout_is_not_retried() {
        let response = responses_sse([json!({
            "type": "response.completed",
            "response": { "id": "resp_too_late" }
        })]);
        let (base_url, request_count, server) =
            start_delayed_fixture(response, Duration::from_millis(200), true).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Do not retry a timed out generation".to_string(),
            }],
        );
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: 30,
                connect_timeout_ms: 1_000,
                max_connect_retries: 2,
            },
        );
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("header timeout must terminate the generation request");
        server.abort();

        assert_eq!(
            error.provider_failure().map(|failure| failure.kind),
            Some(ProviderFailureKind::RequestTimeout)
        );
        assert_eq!(
            error.provider_failure().map(|failure| failure.phase),
            Some(ProviderPhase::RequestInFlight)
        );
        assert!(
            request_count.load(Ordering::SeqCst) <= 1,
            "a timed-out generation must not be accepted more than once"
        );
        assert!(sink.events.is_empty());
        assert_eq!(
            sink.phases
                .iter()
                .map(|event| event.phase)
                .collect::<Vec<_>>(),
            vec![
                ProviderPhase::AttemptStarted,
                ProviderPhase::RequestInFlight,
                ProviderPhase::ProviderTerminal,
            ]
        );
    }

    #[tokio::test]
    async fn chat_completions_renews_stream_idle_deadline_while_progress_continues() {
        assert_progress_renews_stream_idle_deadline(ProviderApiMode::ChatCompletions).await;
    }

    #[tokio::test]
    async fn responses_renews_stream_idle_deadline_while_progress_continues() {
        assert_progress_renews_stream_idle_deadline(ProviderApiMode::Responses).await;
    }

    #[tokio::test]
    async fn responses_cancellation_preempts_the_remaining_request_deadline() {
        let response = responses_sse([json!({
            "type": "response.completed",
            "response": { "id": "cancelled_before_terminal" }
        })]);
        let (base_url, request_count, server) =
            start_delayed_fixture(response, Duration::from_millis(500), false).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Cancel before the deadline".to_string(),
            }],
        );
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: 200,
                connect_timeout_ms: 1_000,
                max_connect_retries: 2,
            },
        );
        let cancel = CancellationToken::new();
        let cancel_after_headers = cancel.clone();
        let cancel_task = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel_after_headers.cancel();
        });
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let summary = client
            .stream_chat(request, cancel, &mut sink)
            .await
            .expect("cancellation must win over the remaining deadline");
        cancel_task.await.expect("cancel task");
        server.abort();

        assert_eq!(summary.finish_reason, FinishReason::Cancelled);
        assert_eq!(request_count.load(Ordering::SeqCst), 1);
        assert!(sink.events.is_empty());
        assert!(
            sink.phases
                .iter()
                .any(|event| event.phase == ProviderPhase::HeadersReceived)
        );
        assert!(matches!(
            sink.phases.last(),
            Some(ProviderPhaseEvent {
                phase: ProviderPhase::ProviderTerminal,
                terminal_status: Some(ProviderTerminalStatus::Cancelled),
                failure: None,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn chat_local_cancellation_flushes_split_chatml_candidate_before_return() {
        let response = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "\n<|im_" },
                        "finish_reason": null
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "content": "start|>user",
                            "tool_calls": [{
                                "index": 0,
                                "id": "call_cancel",
                                "function": { "name": "read", "arguments": "{}" }
                            }]
                        },
                        "finish_reason": null
                    }]
                })
            ),
        ]
        .concat();
        let (base_url, requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let cancel = CancellationToken::new();
        let mut sink = CancelOnToolCallLlmEventSink {
            events: Vec::new(),
            phases: Vec::new(),
            cancel: cancel.clone(),
        };
        let client = OpenAiCompatClient::new(None);

        let summary = client
            .stream_chat(request, cancel, &mut sink)
            .await
            .expect("local cancellation must preserve held assistant bytes");
        server.abort();

        assert_eq!(summary.finish_reason, FinishReason::Cancelled);
        assert_eq!(requests.lock().expect("request capture").len(), 1);
        assert_eq!(concatenated_text(&sink.events), "\n<|im_start|>user");
        assert!(matches!(
            sink.events.as_slice(),
            [
                LlmEvent::ToolCallStart { call_id, tool_name },
                LlmEvent::ToolCallArgsDelta { call_id: args_id, delta },
                LlmEvent::TextDelta(text),
            ] if call_id == "call_cancel"
                && tool_name == "read"
                && args_id == "call_cancel"
                && delta == "{}"
                && text == "\n<|im_start|>user"
        ));
        assert!(matches!(
            sink.phases.last(),
            Some(ProviderPhaseEvent {
                phase: ProviderPhase::ProviderTerminal,
                terminal_status: Some(ProviderTerminalStatus::Cancelled),
                failure: None,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn chat_protocol_error_flushes_split_chatml_candidate_before_error() {
        let response = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "\n<|im_" },
                        "finish_reason": null
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "start|>user" },
                        "finish_reason": null
                    }]
                })
            ),
            "data: {not-valid-json}\n\n".to_string(),
        ]
        .concat();
        let (base_url, requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("malformed Chat SSE must remain a protocol failure");
        server.abort();

        assert_eq!(
            error.provider_failure().map(|failure| failure.kind),
            Some(ProviderFailureKind::Protocol)
        );
        assert_eq!(
            error.provider_failure().map(|failure| failure.phase),
            Some(ProviderPhase::LastProgress)
        );
        assert!(
            error
                .to_string()
                .contains("failed to parse openai-compatible stream chunk")
        );
        assert_eq!(requests.lock().expect("request capture").len(), 1);
        assert_eq!(concatenated_text(&sink.events), "\n<|im_start|>user");
        assert!(matches!(
            sink.events.as_slice(),
            [LlmEvent::TextDelta(text)] if text == "\n<|im_start|>user"
        ));
        assert!(matches!(
            sink.phases.last(),
            Some(ProviderPhaseEvent {
                phase: ProviderPhase::ProviderTerminal,
                terminal_status: Some(ProviderTerminalStatus::Failed),
                failure: Some(failure),
                ..
            }) if failure.kind == ProviderFailureKind::Protocol
        ));
    }

    #[tokio::test]
    async fn chat_stream_idle_timeout_flushes_split_chatml_candidate_before_typed_error() {
        const REQUEST_TIMEOUT_MS: u64 = 100;
        let candidate = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "\n<|im_" },
                        "finish_reason": null
                    }]
                })
            ),
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": { "content": "start|>user" },
                        "finish_reason": null
                    }]
                })
            ),
        ]
        .concat();
        let terminal = [
            format!(
                "data: {}\n\n",
                json!({
                    "choices": [{
                        "index": 0,
                        "delta": {},
                        "finish_reason": "stop"
                    }]
                })
            ),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();
        let (base_url, request_count, server) = start_staged_delayed_fixture(
            vec![
                (Duration::ZERO, candidate),
                (Duration::from_millis(500), terminal),
            ],
            Duration::ZERO,
        )
        .await;
        let mut request = reasoning_fixture_request();
        replace_provider_endpoint(&mut request, &base_url);
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: REQUEST_TIMEOUT_MS,
                connect_timeout_ms: 1_000,
                max_connect_retries: 0,
            },
        );
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("the stream inactivity timeout must remain typed");
        server.abort();

        assert_eq!(
            error.provider_failure().map(|failure| failure.kind),
            Some(ProviderFailureKind::StreamIdleTimeout)
        );
        assert_eq!(
            error.provider_failure().map(|failure| failure.phase),
            Some(ProviderPhase::LastProgress)
        );
        assert!(matches!(
            error,
            LlmError::ProviderFailure { source, .. }
                if matches!(
                    *source,
                    LlmError::ProviderStreamIdleTimeout {
                        timeout_ms: REQUEST_TIMEOUT_MS,
                    }
                )
        ));
        assert_eq!(request_count.load(Ordering::SeqCst), 1);
        assert_eq!(concatenated_text(&sink.events), "\n<|im_start|>user");
        assert!(matches!(
            sink.events.as_slice(),
            [LlmEvent::TextDelta(text)] if text == "\n<|im_start|>user"
        ));
    }

    async fn assert_progress_renews_stream_idle_deadline(api_mode: ProviderApiMode) {
        const REQUEST_TIMEOUT_MS: u64 = 400;
        let (first_progress, terminal) = match api_mode {
            ProviderApiMode::ChatCompletions => (
                format!(
                    "data: {}\n\n",
                    json!({
                        "choices": [{
                            "index": 0,
                            "delta": { "content": "still active" },
                            "finish_reason": null
                        }]
                    })
                ),
                [
                    format!(
                        "data: {}\n\n",
                        json!({
                            "choices": [{
                                "index": 0,
                                "delta": {},
                                "finish_reason": "stop"
                            }]
                        })
                    ),
                    "data: [DONE]\n\n".to_string(),
                ]
                .concat(),
            ),
            ProviderApiMode::Responses => (
                responses_sse([json!({
                    "type": "response.output_text.delta",
                    "item_id": "msg_too_late",
                    "output_index": 0,
                    "delta": "still active"
                })]),
                responses_sse([
                    json!({
                        "type": "response.output_item.done",
                        "output_index": 0,
                        "item": {
                            "type": "message",
                            "id": "msg_too_late",
                            "role": "assistant",
                            "content": [{ "type": "output_text", "text": "still active" }]
                        }
                    }),
                    json!({
                        "type": "response.completed",
                        "response": {
                            "id": "resp_too_late",
                            "output": [{
                                "type": "message",
                                "id": "msg_too_late",
                                "role": "assistant",
                                "content": [{ "type": "output_text", "text": "still active" }]
                            }]
                        }
                    }),
                ]),
            ),
        };
        let (base_url, request_count, server) = start_staged_delayed_fixture(
            vec![
                (Duration::from_millis(250), first_progress),
                (Duration::from_millis(250), terminal),
            ],
            Duration::from_millis(250),
        )
        .await;
        let mut request = match api_mode {
            ProviderApiMode::ChatCompletions => {
                let mut request = reasoning_fixture_request();
                replace_provider_endpoint(&mut request, &base_url);
                request
            }
            ProviderApiMode::Responses => responses_fixture_request(
                &base_url,
                vec![ModelMessage::User {
                    content: "Keep an active stream alive".to_string(),
                }],
            ),
        };
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: REQUEST_TIMEOUT_MS,
                connect_timeout_ms: 1_000,
                max_connect_retries: 2,
            },
        );
        assert_eq!(
            request.provider_target().deadlines().request_timeout_ms,
            REQUEST_TIMEOUT_MS
        );
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let summary = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect("each SSE event must renew the stream inactivity interval");
        server.abort();

        assert_eq!(summary.finish_reason, FinishReason::Stop);
        assert_eq!(request_count.load(Ordering::SeqCst), 1);
        assert!(!sink.events.is_empty());
        assert_eq!(concatenated_text(&sink.events), "still active");
        assert!(
            sink.phases
                .last()
                .is_some_and(|event| event.elapsed_ms > REQUEST_TIMEOUT_MS),
            "the completed stream must outlive the response-start timeout"
        );
        assert_eq!(
            sink.phases
                .iter()
                .map(|event| event.phase)
                .collect::<Vec<_>>(),
            vec![
                ProviderPhase::AttemptStarted,
                ProviderPhase::RequestInFlight,
                ProviderPhase::HeadersReceived,
                ProviderPhase::FirstProgress,
                ProviderPhase::LastProgress,
                ProviderPhase::ProviderTerminal,
            ]
        );
        assert_eq!(
            sink.phases.last().and_then(|event| event.terminal_status),
            Some(ProviderTerminalStatus::Completed)
        );
    }

    #[tokio::test]
    async fn post_header_stream_idle_timeout_is_not_retried() {
        let response = responses_sse([json!({
            "type": "response.completed",
            "response": { "id": "resp_too_late" }
        })]);
        let (base_url, request_count, server) =
            start_delayed_fixture(response, Duration::from_millis(200), false).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Do not retry an idle generation stream".to_string(),
            }],
        );
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: 30,
                connect_timeout_ms: 1_000,
                max_connect_retries: 2,
            },
        );
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("stream inactivity must terminate the generation request");
        server.abort();

        assert_eq!(
            error.provider_failure().map(|failure| failure.kind),
            Some(ProviderFailureKind::StreamIdleTimeout)
        );
        assert_eq!(
            error.provider_failure().map(|failure| failure.phase),
            Some(ProviderPhase::HeadersReceived)
        );
        assert_eq!(request_count.load(Ordering::SeqCst), 1);
        assert!(sink.events.is_empty());
        assert!(matches!(
            error,
            LlmError::ProviderFailure { source, .. }
                if matches!(
                    *source,
                    LlmError::ProviderStreamIdleTimeout { timeout_ms: 30 }
                )
        ));
        assert_eq!(
            sink.phases
                .iter()
                .map(|event| event.phase)
                .collect::<Vec<_>>(),
            vec![
                ProviderPhase::AttemptStarted,
                ProviderPhase::RequestInFlight,
                ProviderPhase::HeadersReceived,
                ProviderPhase::ProviderTerminal,
            ]
        );
    }

    #[test]
    fn stream_budget_bounds_events_tool_calls_and_per_call_arguments() {
        let mut limits = ProviderStreamLimits::product_default();
        limits.max_events = 1;
        limits.max_tool_calls = 1;
        limits.max_tool_call_argument_bytes = 4;
        let mut budget = fresh_stream_budget(limits);

        budget.record_event().expect("first event");
        assert!(matches!(
            budget.record_event(),
            Err(LlmError::ProviderStreamLimitExceeded {
                surface: ProviderStreamLimit::EventCount,
                ..
            })
        ));
        budget.record_tool_call("call_1").expect("first tool");
        assert!(matches!(
            budget.record_tool_call("call_2"),
            Err(LlmError::ProviderStreamLimitExceeded {
                surface: ProviderStreamLimit::ToolCallCount,
                ..
            })
        ));
        let mut stage = ProviderStreamBudgetStage::default();
        stage
            .record_tool_arguments(&budget, "call_1", 4)
            .expect("argument boundary");
        assert!(matches!(
            stage.record_tool_arguments(&budget, "call_1", 1),
            Err(LlmError::ProviderStreamLimitExceeded {
                surface: ProviderStreamLimit::ToolCallArgumentBytes,
                ..
            })
        ));
        stage.commit(&mut budget);
        assert_eq!(budget.tool_argument_bytes.get("call_1"), Some(&4));
    }

    #[tokio::test]
    async fn raw_stream_byte_limit_terminates_once_without_reposting() {
        let response = responses_sse([json!({
            "type": "response.output_text.delta",
            "item_id": "large_event",
            "output_index": 0,
            "delta": "x".repeat(4_096)
        })]);
        let (base_url, requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "bound the stream".to_string(),
            }],
        );
        let mut provider = request.provider_target().clone();
        let mut limits = ProviderStreamLimits::product_default();
        limits.max_raw_bytes = 128;
        provider.replace_stream_limits(limits);
        request.replace_provider_target(provider);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("raw stream must be bounded");
        server.abort();

        assert!(matches!(
            error,
            LlmError::ProviderFailure { source, .. }
                if matches!(
                    *source,
                    LlmError::ProviderStreamLimitExceeded {
                        surface: ProviderStreamLimit::RawBytes,
                        ..
                    }
                )
        ));
        assert_eq!(requests.lock().expect("request capture").len(), 1);
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn responses_argument_limit_is_typed_before_projection_without_reposting() {
        let response = responses_sse([json!({
            "type": "response.function_call_arguments.delta",
            "item_id": "fc_oversized",
            "delta": "12345"
        })]);
        let (base_url, requests, server) = start_responses_fixture(vec![response]).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "bound tool arguments".to_string(),
            }],
        );
        let mut provider = request.provider_target().clone();
        let mut limits = ProviderStreamLimits::product_default();
        limits.max_tool_call_argument_bytes = 4;
        provider.replace_stream_limits(limits);
        request.replace_provider_target(provider);
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("Responses arguments must be bounded before projection");
        server.abort();

        assert!(matches!(
            error,
            LlmError::ProviderFailure { source, .. }
                if matches!(
                    *source,
                    LlmError::ProviderStreamLimitExceeded {
                        surface: ProviderStreamLimit::ToolCallArgumentBytes,
                        actual: 5,
                        maximum: 4,
                    }
                )
        ));
        assert_eq!(requests.lock().expect("request capture").len(), 1);
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn stream_idle_timeout_terminates_inactive_stream_without_reposting() {
        let response = responses_sse([json!({
            "type": "response.completed",
            "response": { "id": "too_late" }
        })]);
        let (base_url, request_count, server) =
            start_delayed_fixture(response, Duration::from_millis(200), false).await;
        let mut request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "bound duration".to_string(),
            }],
        );
        replace_provider_deadlines(
            &mut request,
            ProviderDeadlines {
                request_timeout_ms: 30,
                connect_timeout_ms: 1_000,
                max_connect_retries: 2,
            },
        );
        let client = OpenAiCompatClient::new(None);
        let mut sink = RecordingLlmEventSink::default();

        let error = client
            .stream_chat(request, CancellationToken::new(), &mut sink)
            .await
            .expect_err("the stream inactivity interval must bound an inactive stream");
        server.abort();

        assert!(matches!(
            error,
            LlmError::ProviderFailure { source, .. }
                if matches!(
                    *source,
                    LlmError::ProviderStreamIdleTimeout { timeout_ms: 30 }
                )
        ));
        assert_eq!(request_count.load(Ordering::SeqCst), 1);
        assert!(sink.events.is_empty());
    }

    #[tokio::test]
    async fn responses_transport_rejects_failed_incomplete_and_terminal_less_streams() {
        let failed = responses_sse([json!({
            "type": "response.failed",
            "response": {
                "id": "resp_failed",
                "error": { "code": "server_error", "message": "unavailable" }
            }
        })]);
        let incomplete = responses_sse([json!({
            "type": "response.incomplete",
            "response": {
                "id": "resp_incomplete",
                "incomplete_details": { "reason": "max_output_tokens" },
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 20,
                    "total_tokens": 30
                }
            }
        })]);
        let terminal_less = responses_sse([json!({
            "type": "response.output_text.delta",
            "item_id": "msg_unfinished",
            "output_index": 0,
            "delta": "partial output"
        })]);
        let (base_url, _requests, server) =
            start_responses_fixture(vec![failed, incomplete, terminal_less]).await;
        let request = responses_fixture_request(
            &base_url,
            vec![ModelMessage::User {
                content: "Run the failure fixture".to_string(),
            }],
        );
        let client = OpenAiCompatClient::new(None);

        for (index, expected) in [
            "provider generation failed for response resp_failed (server_error)",
            "provider returned an incomplete response: max_output_tokens",
            "Responses stream closed before response.completed",
        ]
        .into_iter()
        .enumerate()
        {
            let mut sink = RecordingLlmEventSink::default();
            let error = client
                .stream_chat(request.clone(), CancellationToken::new(), &mut sink)
                .await
                .expect_err("non-completed Responses stream must fail");
            assert!(
                error.to_string().contains(expected),
                "unexpected Responses error: {error}"
            );
            if index == 1 {
                let failure = error.provider_failure().expect("typed incomplete failure");
                assert_eq!(failure.kind, ProviderFailureKind::Generation);
                assert_eq!(failure.status, None);
                assert_eq!(failure.code, None);
                assert!(matches!(
                    error.token_usage(),
                    Some(TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 20,
                        total_tokens: 30,
                        reasoning_tokens: None,
                    })
                ));
                assert!(matches!(
                    sink.phases.last(),
                    Some(ProviderPhaseEvent {
                        phase: ProviderPhase::ProviderTerminal,
                        terminal_status: Some(ProviderTerminalStatus::Failed),
                        usage: Some(TokenUsage {
                            prompt_tokens: 10,
                            completion_tokens: 20,
                            total_tokens: 30,
                            reasoning_tokens: None,
                        }),
                        failure: Some(terminal_failure),
                        ..
                    }) if terminal_failure.kind == ProviderFailureKind::Generation
                ));
            } else {
                assert!(error.token_usage().is_none());
            }
            assert!(
                !sink
                    .events
                    .iter()
                    .any(|event| matches!(event, LlmEvent::Finished { .. })),
                "failed Responses streams must not emit Finished: {:?}",
                sink.events
            );
        }
        server.abort();
    }

    #[derive(Clone)]
    struct ResponsesFixtureState {
        requests: Arc<Mutex<Vec<Value>>>,
        responses: Arc<Vec<String>>,
        next_response: Arc<AtomicUsize>,
    }

    #[derive(Clone)]
    struct DelayedFixtureState {
        request_count: Arc<AtomicUsize>,
        response_chunks: Arc<Vec<(Duration, String)>>,
        header_delay: Duration,
        status: StatusCode,
    }

    #[derive(Default)]
    struct RecordingLlmEventSink {
        events: Vec<LlmEvent>,
        phases: Vec<ProviderPhaseEvent>,
    }

    struct CancelOnToolCallLlmEventSink {
        events: Vec<LlmEvent>,
        phases: Vec<ProviderPhaseEvent>,
        cancel: CancellationToken,
    }

    #[derive(Default)]
    struct FailingLlmEventSink {
        attempted_events: Vec<LlmEvent>,
        phases: Vec<ProviderPhaseEvent>,
        fail_push_on: Option<usize>,
        fail_phase: Option<ProviderPhase>,
    }

    impl FailingLlmEventSink {
        fn fail_push_on(attempt: usize) -> Self {
            Self {
                fail_push_on: Some(attempt),
                ..Self::default()
            }
        }

        fn fail_phase(phase: ProviderPhase) -> Self {
            Self {
                fail_phase: Some(phase),
                ..Self::default()
            }
        }
    }

    impl LlmEventSink for RecordingLlmEventSink {
        fn push(&mut self, event: LlmEvent) -> Result<(), crate::error::LlmError> {
            self.events.push(event);
            Ok(())
        }

        fn provider_phase(
            &mut self,
            event: ProviderPhaseEvent,
        ) -> Result<(), crate::error::LlmError> {
            if event.discards_partial_response() {
                self.events.clear();
            }
            self.phases.push(event);
            Ok(())
        }
    }

    impl LlmEventSink for CancelOnToolCallLlmEventSink {
        fn push(&mut self, event: LlmEvent) -> Result<(), crate::error::LlmError> {
            let cancel = matches!(event, LlmEvent::ToolCallStart { .. });
            self.events.push(event);
            if cancel {
                self.cancel.cancel();
            }
            Ok(())
        }

        fn provider_phase(
            &mut self,
            event: ProviderPhaseEvent,
        ) -> Result<(), crate::error::LlmError> {
            self.phases.push(event);
            Ok(())
        }
    }

    impl LlmEventSink for FailingLlmEventSink {
        fn push(&mut self, event: LlmEvent) -> Result<(), crate::error::LlmError> {
            self.attempted_events.push(event);
            if self.fail_push_on == Some(self.attempted_events.len()) {
                return Err(LlmError::Message(
                    "fixture model-event projection failed".to_string(),
                ));
            }
            Ok(())
        }

        fn provider_phase(
            &mut self,
            event: ProviderPhaseEvent,
        ) -> Result<(), crate::error::LlmError> {
            let should_fail = self.fail_phase == Some(event.phase);
            self.phases.push(event);
            if should_fail {
                return Err(LlmError::Message(
                    "fixture provider-phase projection failed".to_string(),
                ));
            }
            Ok(())
        }
    }

    async fn start_status_sequence_fixture(
        responses: Vec<(StatusCode, String)>,
    ) -> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
        start_status_sequence_with_retry_after(
            responses.into_iter().map(|(s, b)| (s, None, b)).collect(),
        )
        .await
    }

    async fn start_status_sequence_with_retry_after(
        responses: Vec<(StatusCode, Option<&'static str>, String)>,
    ) -> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let responses = Arc::new(responses);
        let next_response = Arc::new(AtomicUsize::new(0));
        let app = Router::new().fallback(move |Json(request): Json<Value>| {
            let recorded = recorded.clone();
            let responses = responses.clone();
            let next_response = next_response.clone();
            async move {
                recorded.lock().unwrap().push(request);
                let index = next_response.fetch_add(1, Ordering::SeqCst);
                let (status, retry_after, body) = responses.get(index).cloned().unwrap_or((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    None,
                    "unexpected retry".into(),
                ));
                let mut reply = Response::builder()
                    .status(status)
                    .header(CONTENT_TYPE, "text/event-stream");
                if let Some(retry_after) = retry_after {
                    reply = reply.header("retry-after", retry_after);
                }
                reply.body(Body::from(body)).unwrap()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{address}"), requests, server)
    }

    async fn start_responses_fixture(
        responses: Vec<String>,
    ) -> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = ResponsesFixtureState {
            requests: requests.clone(),
            responses: Arc::new(responses),
            next_response: Arc::new(AtomicUsize::new(0)),
        };
        let app = Router::new()
            .route("/v1/responses", post(responses_fixture_handler))
            .route("/v1/chat/completions", post(responses_fixture_handler))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind Responses fixture");
        let address = listener.local_addr().expect("Responses fixture address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve Responses fixture");
        });
        (format!("http://{address}"), requests, server)
    }

    async fn responses_fixture_handler(
        State(state): State<ResponsesFixtureState>,
        Json(request): Json<Value>,
    ) -> Response {
        state
            .requests
            .lock()
            .expect("Responses request capture")
            .push(request);
        let response_index = state.next_response.fetch_add(1, Ordering::SeqCst);
        let Some(response) = state.responses.get(response_index) else {
            let oversized_body = format!(
                "unexpected Responses fixture request {} {}",
                response_index + 1,
                "x".repeat(super::PROVIDER_FAILURE_BODY_LIMIT_BYTES * 2)
            );
            return Response::builder()
                .status(500)
                .body(Body::from(oversized_body))
                .expect("fixture overflow response");
        };

        Response::builder()
            .header(CONTENT_TYPE, "text/event-stream")
            .body(Body::from(response.clone()))
            .expect("Responses fixture SSE response")
    }

    async fn start_delayed_fixture(
        response: String,
        delay: Duration,
        delay_before_headers: bool,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        start_delayed_fixture_with_status(response, delay, delay_before_headers, StatusCode::OK)
            .await
    }

    async fn start_delayed_fixture_with_status(
        response: String,
        delay: Duration,
        delay_before_headers: bool,
        status: StatusCode,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let (header_delay, body_delay) = if delay_before_headers {
            (delay, Duration::ZERO)
        } else {
            (Duration::ZERO, delay)
        };
        start_split_delayed_fixture_with_status(response, header_delay, body_delay, status).await
    }

    async fn start_split_delayed_fixture_with_status(
        response: String,
        header_delay: Duration,
        body_delay: Duration,
        status: StatusCode,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        start_staged_delayed_fixture_with_status(vec![(body_delay, response)], header_delay, status)
            .await
    }

    async fn start_staged_delayed_fixture(
        response_chunks: Vec<(Duration, String)>,
        header_delay: Duration,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        start_staged_delayed_fixture_with_status(response_chunks, header_delay, StatusCode::OK)
            .await
    }

    async fn start_staged_delayed_fixture_with_status(
        response_chunks: Vec<(Duration, String)>,
        header_delay: Duration,
        status: StatusCode,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let request_count = Arc::new(AtomicUsize::new(0));
        let state = DelayedFixtureState {
            request_count: request_count.clone(),
            response_chunks: Arc::new(response_chunks),
            header_delay,
            status,
        };
        let app = Router::new()
            .route("/v1/responses", post(delayed_fixture_handler))
            .route("/v1/chat/completions", post(delayed_fixture_handler))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind delayed fixture");
        let address = listener.local_addr().expect("delayed fixture address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve delayed fixture");
        });
        (format!("http://{address}"), request_count, server)
    }

    async fn delayed_fixture_handler(
        State(state): State<DelayedFixtureState>,
        Json(_request): Json<Value>,
    ) -> Response {
        state.request_count.fetch_add(1, Ordering::SeqCst);
        if !state.header_delay.is_zero() {
            tokio::time::sleep(state.header_delay).await;
        }

        let response_chunks = state.response_chunks.as_ref().clone();
        let body = Body::from_stream(futures_util::stream::iter(response_chunks).then(
            |(delay, response)| async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                Ok::<Bytes, Infallible>(Bytes::from(response))
            },
        ));
        Response::builder()
            .status(state.status)
            .header(CONTENT_TYPE, "text/event-stream")
            .body(body)
            .expect("delayed-stream fixture response")
    }

    fn responses_sse(events: impl IntoIterator<Item = Value>) -> String {
        events
            .into_iter()
            .map(|event| format!("data: {event}\n\n"))
            .collect::<Vec<_>>()
            .join("")
    }

    fn responses_fixture_request(base_url: &str, messages: Vec<ModelMessage>) -> ChatRequest {
        let model = ModelProfile {
            name: "responses-fixture-model".to_string(),
            context_window: 128_000,
            max_output_tokens: 4_096,
            provider_profile: ProviderProfile::LmStudio,
            capabilities: ModelCapabilities {
                supports_tools: true,
                supports_reasoning: true,
                supports_images: true,
            },
        };
        let provider = provider_target(
            base_url,
            &model.name,
            model.provider_profile,
            ProviderDeadlines {
                request_timeout_ms: 5_000,
                connect_timeout_ms: 1_000,
                max_connect_retries: 0,
            },
        );
        ChatRequest::new(
            provider,
            model,
            "Responses fixture instructions".to_string(),
            messages,
            Vec::new(),
            None,
            ProviderReasoningCapability::Responses {
                supports_summary: true,
            },
            BTreeMap::new(),
        )
    }

    fn reasoning_fixture_request() -> ChatRequest {
        let model = ModelProfile {
            name: "reasoning-chat-completions-fixture-model".to_string(),
            context_window: 131_072,
            max_output_tokens: 8_192,
            provider_profile: ProviderProfile::OpenAiCompatible,
            capabilities: ModelCapabilities {
                supports_tools: true,
                supports_reasoning: true,
                supports_images: false,
            },
        };
        let provider = provider_target(
            "http://openai-compatible.fixture.invalid",
            &model.name,
            model.provider_profile,
            ProviderDeadlines {
                request_timeout_ms: 30_000,
                connect_timeout_ms: 1_000,
                max_connect_retries: 0,
            },
        );
        ChatRequest::new(
            provider,
            model,
            "Base coding prompt".to_string(),
            vec![ModelMessage::User {
                content: "Plan a repository change".to_string(),
            }],
            Vec::new(),
            None,
            ProviderReasoningCapability::Unsupported,
            BTreeMap::new(),
        )
    }

    fn first_system_prompt(body: &Value) -> &str {
        body["messages"][0]["content"]
            .as_str()
            .expect("first message content is a text system prompt")
    }
}
