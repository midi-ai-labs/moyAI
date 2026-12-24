use super::*;
use serde::de::DeserializeOwned;

pub(super) struct Context<'a> {
    pub agent: &'a AgentLoop,
    pub req: &'a AgentRunRequest,
    pub tally: &'a mut TurnTally,
    pub sink: &'a mut dyn RunEventSink,
}

#[derive(Default)]
pub(super) struct Requests {
    pub requests: Vec<Value>,
}
impl Requests {
    pub async fn ask<T: DeserializeOwned>(
        &mut self,
        ctx: &mut Context<'_>,
        purpose: &str,
        format: &str,
        input: ModelMessage,
    ) -> Result<Option<T>, AgentError> {
        if ctx.req.run_control.is_cancelled() {
            return Ok(None);
        }
        let (agent, request) = (ctx.agent, ctx.req);
        let config = request.turn.resolved_config().runtime_config();
        let mut chat = ChatRequest::new(
            request.turn.provider_target().clone(),
            request.model_profile(),
            format!(
                "{}\n{}",
                include_str!("../../../assets/prompts/verification.md"),
                format
            ),
            vec![input],
            vec![],
            None,
            crate::config::ProviderReasoningCapability::Unsupported,
            config.model.extra_headers.clone(),
        );
        chat.pending_system_prompt_tokens = agent.llm.pending_system_prompt_tokens();
        chat.validate_provider_lifecycle()?;
        let margin = config.session.overflow_margin_tokens;
        let status = ContextWindowTokenStatus::for_request(&chat, margin);
        if status.token_limit_reached {
            return Ok(None);
        }
        if chat.pending_system_prompt_tokens.is_none() {
            ctx.sink.emit(RunEvent::ModelRequestPrepared {
                session_id: request.session.session.id,
                diagnostics: request_diagnostics(&chat, margin, Some(status)),
            })?;
        }
        renew_admission_lease(&agent.store, request).await?;
        ctx.tally.model_request_count += 1;
        let start = Instant::now();
        let result = agent
            .execute_model_request(request, chat, ModelResponseId::new(), ctx.sink, true)
            .await;
        self.requests
            .push(json!({"purpose":purpose,"usage":null,"elapsed_ms":start.elapsed().as_millis()}));
        let Some((summary, collector)) = result? else {
            return Ok(None);
        };
        ensure_admission_active(&agent.store, request).await?;
        let usage = match &summary {
            Ok(s) => s.usage.as_ref(),
            Err(e) => e.token_usage(),
        };
        ctx.tally.cumulative_token_usage.record_response(usage);
        self.requests.last_mut().unwrap()["usage"] = json!(usage);
        if !matches!(summary, Ok(s) if s.finish_reason==FinishReason::Stop)
            || !collector.tool_calls.is_empty()
            || collector.text.len() > MAX_BYTES
            || request.run_control.is_cancelled()
        {
            return Ok(None);
        }
        let raw = collector.text.trim();
        let body = raw
            .strip_prefix("```json")
            .and_then(|s| s.strip_suffix("```"))
            .unwrap_or(raw);
        let parsed = serde_json::from_str(body).ok();
        self.requests.last_mut().unwrap()["parsed"] = json!(parsed.is_some());
        Ok(parsed)
    }
}
