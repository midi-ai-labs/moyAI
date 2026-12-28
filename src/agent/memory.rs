//! Low-priority housekeeping runs outside the foreground run's Tokio runtime.
//! Tool execution and approval have no entry point in this request.
use super::*;
use crate::storage::project_memory::{Failure, Memory, Outcome, Turn};
use std::collections::VecDeque;
use std::sync::{Condvar, LazyLock};

const IDLE: Duration = Duration::from_secs(600);
static IDLE_WORK: LazyLock<(Mutex<IdleWork>, Condvar)> =
    LazyLock::new(|| (Mutex::new(IdleWork::default()), Condvar::new()));

#[derive(Default)]
struct IdleWork {
    active: usize,
    last_use: Option<Instant>,
    queued: VecDeque<Job>,
    working: Option<CancellationToken>,
    worker: bool,
}

struct Job {
    memory: Memory,
    turn: Turn,
    last: i64,
    client: Arc<dyn LlmClient>,
    request: ChatRequest,
    key_env: Option<String>,
}

pub(crate) fn disable() {
    let mut state = IDLE_WORK.0.lock().unwrap_or_else(|e| e.into_inner());
    state.queued.clear();
    if let Some(cancel) = &state.working {
        cancel.cancel();
    }
    IDLE_WORK.1.notify_one();
}

pub(crate) struct Foreground;
pub(crate) fn foreground() -> Foreground {
    let mut state = IDLE_WORK.0.lock().unwrap_or_else(|e| e.into_inner());
    state.active += 1;
    if let Some(cancel) = &state.working {
        cancel.cancel();
    }
    Foreground
}
impl Drop for Foreground {
    fn drop(&mut self) {
        let mut state = IDLE_WORK.0.lock().unwrap_or_else(|e| e.into_inner());
        state.active -= 1;
        state.last_use = Some(Instant::now());
        IDLE_WORK.1.notify_one();
    }
}

impl AgentLoop {
    pub(super) fn project_memory(&self, request: &AgentRunRequest) -> Option<Turn> {
        if self.shared_run.is_some()
            || self.hub_route.is_some()
            || request
                .agent_context
                .as_ref()
                .is_some_and(crate::app::AgentRunContext::is_sub_agent)
        {
            return None;
        }
        let session = &request.session.session;
        Memory::new(&self.store)
            .begin(
                session.project_id,
                session.id,
                request.initial_user_history_item_id,
            )
            .ok()
            .flatten()
    }

    // Restore the account and endpoint captured by the originating conversation,
    // not the defaults of the project that happened to open at startup.
    #[cfg(feature = "tauri-desktop")]
    pub(crate) async fn resume_memory(&self, config: &crate::config::ResolvedConfig) {
        use crate::session::SessionRepository;
        let memory = Memory::new(&self.store);
        let Ok(pending) = memory.pending() else {
            return;
        };
        for (turn, last) in pending {
            let Ok(session) = self.store.session_repo().get_session(turn.session).await else {
                memory.record(
                    &turn,
                    Outcome::Failed {
                        reason: Failure::Read,
                    },
                );
                continue;
            };
            if session.project_id != turn.project || session.provider_connection.is_none() {
                memory.record(
                    &turn,
                    Outcome::Failed {
                        reason: Failure::ConnectionSettings,
                    },
                );
                continue;
            }
            let effective = crate::session::resolved_config_for_session(config, &session);
            let Ok(target) = crate::config::ProviderTarget::from_resolved_config(&effective) else {
                memory.record(
                    &turn,
                    Outcome::Failed {
                        reason: Failure::ConnectionSettings,
                    },
                );
                continue;
            };
            let profile = crate::llm::model_policy::ModelPolicy::from_config(&effective)
                .transport_profile(target.profile());
            self.queue_memory(turn, last, target, profile, &effective);
        }
    }

    pub(super) fn schedule_memory(&self, request: &AgentRunRequest, turn: Turn) {
        let memory = Memory::new(&self.store);
        match memory.finished(&turn, crate::runtime::SystemClock::now_ms()) {
            Ok(Some(last)) => self.queue_memory(
                turn,
                last,
                request.turn.provider_target().clone(),
                request.model_profile(),
                request.turn.resolved_config().runtime_config(),
            ),
            Ok(None) => {}
            Err(_) => memory.record(
                &turn,
                Outcome::Failed {
                    reason: Failure::Read,
                },
            ),
        }
    }
    fn queue_memory(
        &self,
        turn: Turn,
        last: i64,
        target: crate::config::ProviderTarget,
        profile: ModelProfile,
        config: &crate::config::ResolvedConfig,
    ) {
        let memory = Memory::new(&self.store);
        let model = &config.model;
        let chat = ChatRequest::new(
            target,
            profile,
            include_str!("../../assets/prompts/project-memory.md")
                .trim()
                .into(),
            Vec::new(),
            Vec::new(),
            None,
            crate::config::ProviderReasoningCapability::Unsupported,
            model.extra_headers.clone(),
        );
        let mut state = IDLE_WORK.0.lock().unwrap_or_else(|e| e.into_inner());
        state.queued.retain(|j| j.turn.session != turn.session);
        state.queued.push_back(Job {
            memory,
            turn,
            last,
            client: self.llm.clone(),
            request: chat,
            key_env: model.api_key_env.clone(),
        });
        state.last_use = Some(Instant::now());
        if !state.worker {
            state.worker = std::thread::Builder::new()
                .name("project-memory".into())
                .spawn(work)
                .is_ok();
        }
        IDLE_WORK.1.notify_one();
    }
}

fn work() {
    loop {
        let (job, cancel) = {
            let (lock, wakeup) = &*IDLE_WORK;
            let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
            state.working = None;
            if state.queued.is_empty() {
                state.worker = false;
                return;
            }
            let wait = IDLE.saturating_sub(state.last_use.map_or(Duration::ZERO, |t| t.elapsed()));
            if state.active != 0 || !wait.is_zero() {
                let pause = if state.active != 0 { IDLE } else { wait };
                drop(wakeup.wait_timeout(state, pause));
                continue;
            }
            let token = CancellationToken::new();
            state.working = Some(token.clone());
            (state.queued.pop_front().unwrap(), token)
        };
        if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            runtime.block_on(job.organize(cancel.clone()));
        }
        // Yield promptly. A newer completion for this session owns the range.
        if cancel.is_cancelled() && job.memory.generation().ok().flatten().is_some() {
            let mut state = IDLE_WORK.0.lock().unwrap_or_else(|e| e.into_inner());
            if !state
                .queued
                .iter()
                .any(|pending| pending.turn.session == job.turn.session)
            {
                state.queued.push_back(job);
            }
        }
    }
}

impl Job {
    async fn organize(&self, cancel: CancellationToken) {
        if cancel.is_cancelled() {
            return;
        }
        let Ok(_lease) = self.memory.lease(&self.turn) else {
            return;
        };
        let fail = |reason| {
            if !cancel.is_cancelled() {
                self.memory.record(&self.turn, Outcome::Failed { reason });
            }
        };
        let batch = match self.memory.prepare(&self.turn, self.last) {
            Ok(Some(b)) => b,
            Ok(None) => return,
            Err(_) => return fail(Failure::Read),
        };
        let mut request = self.request.clone();
        request.messages = vec![ModelMessage::User {
            content: batch.prompt(),
        }];
        let Ok(key) = crate::llm::resolve_api_key_from_env(self.key_env.as_deref()) else {
            return fail(Failure::Credentials);
        };
        request.replace_api_key(key);
        if request.validate_provider_lifecycle().is_err() {
            return fail(Failure::ConnectionSettings);
        }
        match collect(&*self.client, request, cancel.clone()).await {
            Ok(Some(text)) if !cancel.is_cancelled() => {
                let _ = self.memory.finish(&batch, &text);
            }
            Err(reason) => fail(reason),
            _ => {}
        }
    }
}

fn failure_reason(error: &crate::error::LlmError) -> Failure {
    use crate::error::LlmError;
    use crate::llm::ProviderFailureKind as Kind;
    if let Some(failure) = error.provider_failure() {
        return match failure.kind {
            Kind::Connect | Kind::Disconnected => Failure::Network,
            Kind::StreamIdleTimeout | Kind::ResponseStartTimeout | Kind::RequestTimeout => {
                Failure::Timeout
            }
            Kind::HttpStatus if matches!(failure.status, Some(401 | 403)) => Failure::Credentials,
            Kind::HttpStatus if failure.status == Some(429) => Failure::Limit,
            Kind::Protocol | Kind::Decode => Failure::Reply,
            _ => Failure::Provider,
        };
    }
    match error {
        LlmError::ProviderResponseStartTimeout { .. }
        | LlmError::ProviderStreamIdleTimeout { .. }
        | LlmError::ProviderRequestTimeout { .. } => Failure::Timeout,
        LlmError::Http(_) | LlmError::Io(_) | LlmError::ProviderStreamClosed(_) => Failure::Network,
        LlmError::Json(_) => Failure::Reply,
        _ => Failure::Provider,
    }
}

async fn collect(
    client: &dyn LlmClient,
    request: ChatRequest,
    cancel: CancellationToken,
) -> Result<Option<String>, Failure> {
    let mut collector = ResponseCollector::default();
    let response = tokio::select! {
        biased;
        _=cancel.cancelled()=>return Ok(None),
        response=client.stream_chat(request,cancel.clone(),&mut collector)=>response,
    };
    if cancel.is_cancelled() {
        return Ok(None);
    }
    let summary = response.map_err(|error| failure_reason(&error))?;
    crate::llm::validate_toolless_text_response(
        "project memory",
        &summary,
        !collector.tool_call_order.is_empty(),
    )
    .map_err(|_| Failure::Reply)?;
    Ok(Some(collector.text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::LlmError;

    struct Provider(bool);
    #[async_trait::async_trait(?Send)]
    impl LlmClient for Provider {
        async fn stream_chat(
            &self,
            request: ChatRequest,
            cancel: CancellationToken,
            sink: &mut dyn LlmEventSink,
        ) -> Result<LlmResponseSummary, LlmError> {
            assert!(request.tools.is_empty());
            sink.push(LlmEvent::TextDelta("incomplete".into()))?;
            if self.0 {
                cancel.cancel();
                std::future::pending().await
            } else {
                Err(LlmError::Message("unavailable".into()))
            }
        }
    }
    #[tokio::test]
    async fn idle_memory_discards_failed_or_interrupted_stream() {
        let config = crate::config::ResolvedConfig::default();
        let target = crate::config::ProviderTarget::from_resolved_config(&config).unwrap();
        let profile = crate::llm::model_policy::ModelPolicy::from_config(&config)
            .transport_profile(target.profile());
        let request = ChatRequest::new(
            target,
            profile,
            "organize".into(),
            vec![],
            vec![],
            None,
            crate::config::ProviderReasoningCapability::Unsupported,
            Default::default(),
        );
        for interrupted in [false, true] {
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                collect(
                    &Provider(interrupted),
                    request.clone(),
                    CancellationToken::new(),
                ),
            )
            .await
            .unwrap();
            if interrupted {
                assert_eq!(result, Ok(None));
            } else {
                assert_eq!(result, Err(Failure::Provider));
            }
        }
    }
    #[test]
    fn foreground_takes_priority_over_idle_organization() {
        let token = CancellationToken::new();
        {
            let mut state = IDLE_WORK.0.lock().unwrap();
            state.working = Some(token.clone());
        }
        let _work = foreground();
        assert!(token.is_cancelled());
        IDLE_WORK.0.lock().unwrap().working = None;
    }
}
