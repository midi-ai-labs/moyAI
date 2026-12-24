use camino::Utf8PathBuf;

use crate::cli::OutputMode;
use crate::config::AccessMode;
use crate::error::StorageError;
use crate::protocol::{HistoryItemId, TurnId};
use crate::runtime::{SessionRuntimeEventHub, SessionRuntimeEventSubscription};
use crate::session::{
    ActiveTurnExpectation, EditorContext, PromptDispatchPart, SessionId, ThreadGoalStatus,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunAdmissionKind {
    NewUserRun,
    /// Receiver-owned root execution, bound to a durable authenticated job receipt.
    RemoteTask {
        job_id: ulid::Ulid,
    },
    RootContinuation {
        predecessor_turn_id: TurnId,
        predecessor_revision: u64,
    },
    AgentTrigger {
        history_item_id: HistoryItemId,
    },
    OwnerResume {
        request_id: crate::storage::session_repo::OwnerResumeRequestId,
    },
}

/// Process-lifetime owner for runtime state that must survive workspace/view replacement.
///
/// A workspace rebuild changes configuration, tools and the root `RunService`, but it must not
/// replace the store's process-local leases, agent scheduler, session event bus, or session
/// service while detached child tasks still own durable work. Each admitted execution captures
/// its exact `RunService`; this host therefore does not keep an ever-growing service registry.
#[derive(Clone)]
pub(crate) struct AppProcessRuntime {
    inner: std::sync::Arc<AppProcessRuntimeInner>,
}

struct AppProcessRuntimeInner {
    store: crate::storage::StoreBundle,
    session_service: crate::session::SessionService,
    session_event_hub: SessionRuntimeEventHub,
    agent_runtime: std::sync::Arc<crate::app::AgentRuntime>,
    managed_shells: crate::tool::shell::ManagedShells,
}

impl AppProcessRuntime {
    pub(crate) fn new(
        store: crate::storage::StoreBundle,
        session_service: crate::session::SessionService,
        session_event_hub: SessionRuntimeEventHub,
        agent_runtime: std::sync::Arc<crate::app::AgentRuntime>,
    ) -> Self {
        Self {
            inner: std::sync::Arc::new(AppProcessRuntimeInner {
                store,
                session_service,
                session_event_hub,
                agent_runtime,
                managed_shells: Default::default(),
            }),
        }
    }

    pub(crate) fn store(&self) -> crate::storage::StoreBundle {
        self.inner.store.clone()
    }

    pub(crate) fn session_service(&self) -> crate::session::SessionService {
        self.inner.session_service.clone()
    }

    pub(crate) fn session_event_hub(&self) -> SessionRuntimeEventHub {
        self.inner.session_event_hub.clone()
    }

    pub(crate) fn agent_runtime(&self) -> std::sync::Arc<crate::app::AgentRuntime> {
        std::sync::Arc::clone(&self.inner.agent_runtime)
    }

    pub(crate) fn managed_shells(&self) -> crate::tool::shell::ManagedShells {
        self.inner.managed_shells.clone()
    }

    #[cfg(test)]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.inner, &other.inner)
    }
}

#[derive(Debug, Clone)]
pub enum ReviewRequest {
    Uncommitted,
    Branch { base_ref: String },
}

#[derive(Clone)]
pub struct App {
    pub config: crate::config::ResolvedConfig,
    pub workspace: crate::workspace::Workspace,
    pub store: crate::storage::StoreBundle,
    pub session_service: crate::session::SessionService,
    pub run_service: std::sync::Arc<crate::app::RunService>,
    pub session_event_hub: SessionRuntimeEventHub,
    pub(crate) resolved_run_session_id: Option<SessionId>,
    pub(crate) process_runtime: AppProcessRuntime,
    /// Keeps the process's approved device connection alive for CLI, TUI, and Desktop agents.
    pub(crate) device_network: Option<crate::device_network::DeviceNetworkService>,
}

impl App {
    /// Only a user-facing entry point consumes the one-time upgrade notice.
    pub fn take_access_mode_notice(&self) -> Result<Option<&'static str>, StorageError> {
        Ok(self.store.take_access_mode_notice()?.then_some("「承認を求める」は「代理で承認」に変わりました。次の依頼から作業フォルダー内の編集や検算は自動で進み、必要な操作は別のAIが審査します。見送った操作は一覧で確認できます。"))
    }

    pub fn resolved_run_session_id(&self) -> Option<SessionId> {
        self.resolved_run_session_id
    }

    /// Drain process-owned commands before the application's runtime exits.
    pub async fn shutdown_managed_shells(&self) {
        self.process_runtime.managed_shells().shutdown().await;
    }

    pub fn subscribe_session_runtime_events(
        &self,
        session_id: SessionId,
    ) -> SessionRuntimeEventSubscription {
        self.session_event_hub.subscribe(session_id)
    }

    pub fn subscribe_session_runtime_events_with_backfill(
        &self,
        session_id: SessionId,
    ) -> Result<SessionRuntimeEventSubscription, StorageError> {
        let subscriber = self.session_event_hub.subscribe(session_id);
        let backfill = self
            .store
            .protocol_event_store()
            .latest_runtime_event_page_for_session(
                session_id,
                crate::protocol::MAX_PROTOCOL_PAGE_LIMIT,
            )?;
        Ok(subscriber.with_bounded_backfill_page(backfill.items, backfill.offset))
    }
}

#[async_trait::async_trait(?Send)]
pub trait RunSessionAccessModeAdoption: Send + Sync {
    async fn adopt(
        &self,
        session_id: SessionId,
        admitted_access_mode: AccessMode,
    ) -> Result<(), String>;
}

#[derive(Clone)]
pub enum RunConfigInput {
    Layered {
        model: String,
        base_url: String,
        config_override: Option<crate::config::model::PartialResolvedConfig>,
    },
    Resolved(crate::config::ResolvedConfig),
}

impl std::fmt::Debug for RunConfigInput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Layered {
                model,
                config_override,
                ..
            } => formatter
                .debug_struct("LayeredRunConfig")
                .field("model", model)
                .field("base_url", &"<redacted provider endpoint>")
                .field("config_override", config_override)
                .finish(),
            Self::Resolved(config) => formatter
                .debug_struct("ResolvedRunConfig")
                .field("model", &config.model.model)
                .field("base_url", &"<redacted provider endpoint>")
                .finish_non_exhaustive(),
        }
    }
}

#[derive(Clone)]
pub struct RunRequest {
    pub prompt: String,
    pub session_id: Option<SessionId>,
    pub continue_last: bool,
    pub title: Option<String>,
    pub cwd: Utf8PathBuf,
    pub config: RunConfigInput,
    pub output_mode: OutputMode,
    pub show_reasoning_summary: bool,
    pub prompt_dispatch: Option<PromptDispatchPart>,
    pub editor_context: Option<EditorContext>,
    pub review_request: Option<ReviewRequest>,
    pub image_paths: Vec<Utf8PathBuf>,
    pub run_control: crate::runtime::RunControl,
    /// Optional surface-owned handoff that commits a permission-mode change made while a new
    /// root session is still being admitted. The durable session remains the decision owner.
    pub session_access_mode_adoption: Option<std::sync::Arc<dyn RunSessionAccessModeAdoption>>,
    /// Cloneable permission channel inherited by child agent sessions.
    pub agent_confirmation: Option<crate::cli::SharedConfirmationPrompt>,
    /// Internal identity for a child turn. User-owned surface requests always leave this unset.
    pub agent_context: Option<crate::app::AgentRunContext>,
    /// Exact semantic admission route. This cannot be inferred from goal state or a later
    /// runtime snapshot because root continuations and new user runs have different durable
    /// predecessor/tree-Stop fences.
    pub admission_kind: RunAdmissionKind,
    /// Surface-captured durable turn fence. A Run is admitted only from `Idle`; callers must use
    /// `SessionSteerRequest` for an explicitly captured running turn.
    pub expected_active_turn: ActiveTurnExpectation,
}

#[derive(Debug, Clone)]
pub struct SessionListRequest {
    pub project_id: crate::session::ProjectId,
    pub limit: usize,
}

#[derive(Debug, Clone)]
pub struct SessionLoadedRequest {
    pub project_id: crate::session::ProjectId,
    pub limit: usize,
    pub include_archived: bool,
}

#[derive(Debug, Clone)]
pub struct SessionSearchRequest {
    pub project_id: crate::session::ProjectId,
    pub query: String,
    pub limit: usize,
    pub include_archived: bool,
}

#[derive(Debug, Clone)]
pub struct SessionArchiveRequest {
    pub session_id: SessionId,
    pub archived: bool,
}

#[derive(Clone)]
pub struct SessionSettingsUpdateRequest {
    pub session_id: SessionId,
    pub cwd: Option<Utf8PathBuf>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub provider_connection: Option<crate::session::SessionProviderConnection>,
    pub access_mode: Option<AccessMode>,
    pub reset_model_parameters: bool,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u32>,
    pub max_output_tokens: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct SessionTitleUpdateRequest {
    pub session_id: SessionId,
    pub title: String,
}

#[derive(Debug, Clone)]
pub struct SessionInterruptRequest {
    pub session_id: SessionId,
    pub expected_turn_id: crate::protocol::TurnId,
    pub expected_admission_revision: u64,
}

#[derive(Debug, Clone)]
pub struct SessionGoalGetRequest {
    pub session_id: SessionId,
}

#[derive(Debug, Clone)]
pub struct SessionGoalSetRequest {
    pub session_id: SessionId,
    pub expected_active_turn: crate::session::ActiveTurnExpectation,
    pub objective: Option<String>,
    pub status: Option<ThreadGoalStatus>,
    pub token_budget: Option<Option<i64>>,
}

#[derive(Debug, Clone)]
pub struct SessionGoalClearRequest {
    pub session_id: SessionId,
    pub expected_active_turn: crate::session::ActiveTurnExpectation,
}

#[derive(Debug, Clone)]
pub struct SessionIdleAdmissionRequest {
    pub session_id: SessionId,
    pub pending_trigger_turn: bool,
}

impl std::fmt::Debug for SessionSettingsUpdateRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionSettingsUpdateRequest")
            .field("session_id", &self.session_id)
            .field("cwd", &self.cwd)
            .field("model", &self.model)
            .field(
                "base_url",
                &self
                    .base_url
                    .as_ref()
                    .map(|_| "<redacted provider endpoint>"),
            )
            .field("provider_connection", &self.provider_connection)
            .field("access_mode", &self.access_mode)
            .field("reset_model_parameters", &self.reset_model_parameters)
            .field("temperature", &self.temperature)
            .field("top_p", &self.top_p)
            .field("top_k", &self.top_k)
            .field("max_output_tokens", &self.max_output_tokens)
            .finish()
    }
}

impl std::fmt::Debug for RunRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunRequest")
            .field("prompt_chars", &self.prompt.chars().count())
            .field("session_id", &self.session_id)
            .field("continue_last", &self.continue_last)
            .field("title", &self.title)
            .field("cwd", &self.cwd)
            .field("config", &self.config)
            .field("output_mode", &self.output_mode)
            .field("show_reasoning_summary", &self.show_reasoning_summary)
            .field("prompt_dispatch_present", &self.prompt_dispatch.is_some())
            .field("editor_context_present", &self.editor_context.is_some())
            .field("review_request", &self.review_request)
            .field("image_count", &self.image_paths.len())
            .field("run_control", &self.run_control)
            .field(
                "session_access_mode_adoption_present",
                &self.session_access_mode_adoption.is_some(),
            )
            .field(
                "agent_confirmation_present",
                &self.agent_confirmation.is_some(),
            )
            .field("agent_context", &self.agent_context)
            .field("admission_kind", &self.admission_kind)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct SessionShowRequest {
    pub session_id: SessionId,
}

#[derive(Debug, Clone)]
pub struct SessionHistoryRequest {
    pub session_id: SessionId,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Debug, Clone)]
pub struct SessionReadRequest {
    pub session_id: SessionId,
    pub history_offset: usize,
    pub history_limit: usize,
    pub turn_offset: usize,
    pub turn_limit: usize,
}

#[derive(Debug, Clone)]
pub struct SessionRejoinRequest {
    pub session_id: SessionId,
    pub history_offset: usize,
    pub history_limit: usize,
    pub turn_offset: usize,
    pub turn_limit: usize,
}

#[derive(Debug, Clone)]
pub struct SessionRollbackRequest {
    pub session_id: SessionId,
    pub num_turns: usize,
    pub history_offset: usize,
    pub history_limit: usize,
    pub turn_offset: usize,
    pub turn_limit: usize,
}

#[derive(Debug, Clone)]
pub struct SessionForkRequest {
    pub source_session_id: SessionId,
    pub title: Option<String>,
    pub history_offset: usize,
    pub history_limit: usize,
    pub turn_offset: usize,
    pub turn_limit: usize,
}

#[derive(Debug, Clone)]
pub struct SessionTurnsRequest {
    pub session_id: SessionId,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Debug, Clone)]
pub struct SessionEventsRequest {
    pub session_id: SessionId,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Debug, Clone)]
pub struct SessionSteerRequest {
    pub session_id: SessionId,
    pub prompt: String,
    pub cwd: Utf8PathBuf,
    pub image_paths: Vec<Utf8PathBuf>,
    pub client_user_message_id: Option<String>,
    /// Exact surface-captured turn. Session steer never resolves a replacement target at
    /// execution time.
    pub expected_active_turn: ActiveTurnExpectation,
}

#[derive(Debug, Clone)]
pub enum AppCommand {
    Run(RunRequest),
    SessionArchive(SessionArchiveRequest),
    SessionList(SessionListRequest),
    SessionLoaded(SessionLoadedRequest),
    SessionSearch(SessionSearchRequest),
    SessionShow(SessionShowRequest),
    SessionSettingsUpdate(SessionSettingsUpdateRequest),
    SessionTitleUpdate(SessionTitleUpdateRequest),
    SessionInterrupt(SessionInterruptRequest),
    SessionGoalGet(SessionGoalGetRequest),
    SessionGoalSet(SessionGoalSetRequest),
    SessionGoalClear(SessionGoalClearRequest),
    SessionIdleAdmission(SessionIdleAdmissionRequest),
    SessionHistory(SessionHistoryRequest),
    SessionRead(SessionReadRequest),
    SessionRejoin(SessionRejoinRequest),
    SessionRollback(SessionRollbackRequest),
    SessionFork(SessionForkRequest),
    SessionTurns(SessionTurnsRequest),
    SessionEvents(SessionEventsRequest),
    SessionSteer(SessionSteerRequest),
}
