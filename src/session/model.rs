use std::collections::{BTreeMap, HashMap};
use std::fmt;

use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};

use crate::config::{
    AccessMode, ModelConfig, ProviderEndpoint, ProviderProfile, ResolvedConfig, ShellFamily,
};
use crate::protocol::{
    HistoryItem, ModelResponseId, TurnId, TurnInterruptionCause, TurnItem, TurnTerminalOutcome,
};
use crate::tool::ToolName;

use super::{ProjectId, SessionId, ToolCallId};
use crate::workspace::ReviewScope;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Running,
    Completed,
    Cancelled,
    Failed,
}

impl SessionStatus {
    pub fn key(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    Running,
    Completed,
    Declined,
    Cancelled,
    Failed,
}

impl ToolCallStatus {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Declined => "declined",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    ToolCall,
    Length,
    Cancelled,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Add,
    Update,
    Delete,
    Move,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchTransformKind {
    EnhancedPrompt,
    WorkflowCommand,
    ReviewEntrypoint,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchTransform {
    pub kind: DispatchTransformKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: SessionId,
    pub project_id: ProjectId,
    pub title: String,
    pub status: SessionStatus,
    pub cwd: Utf8PathBuf,
    pub model: String,
    pub base_url: String,
    pub access_mode: AccessMode,
    #[serde(default)]
    pub model_parameters: SessionModelParameters,
    // The durable connection can contain custom-header credentials. Public
    // SessionRecord serialization must never project that storage-only value.
    #[serde(default, skip_serializing)]
    pub provider_connection: Option<SessionProviderConnection>,
    #[serde(default)]
    pub session_settings_revision: u64,
    #[serde(default)]
    pub formal_verification: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub completed_at_ms: Option<i64>,
}

impl fmt::Debug for SessionRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionRecord")
            .field("id", &self.id)
            .field("project_id", &self.project_id)
            .field("title", &self.title)
            .field("status", &self.status)
            .field("cwd", &self.cwd)
            .field("model", &self.model)
            .field("base_url", &"<redacted provider endpoint>")
            .field("access_mode", &self.access_mode)
            .field("model_parameters", &self.model_parameters)
            .field("provider_connection", &self.provider_connection)
            .field("session_settings_revision", &self.session_settings_revision)
            .field("formal_verification", &self.formal_verification)
            .field("created_at_ms", &self.created_at_ms)
            .field("updated_at_ms", &self.updated_at_ms)
            .field("completed_at_ms", &self.completed_at_ms)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSpawnEdge {
    pub root_session_id: SessionId,
    pub parent_session_id: SessionId,
    pub child_session_id: SessionId,
    pub agent_path: String,
    pub task_name: String,
    pub spawn_order: u64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionModelParameters {
    /// Deserialize-only compatibility input. Generation policy belongs to the provider host.
    #[serde(default, skip_serializing)]
    pub temperature: Option<f64>,
    /// Deserialize-only compatibility input. Generation policy belongs to the provider host.
    #[serde(default, skip_serializing)]
    pub top_p: Option<f64>,
    /// Deserialize-only compatibility input. Generation policy belongs to the provider host.
    #[serde(default, skip_serializing)]
    pub top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    /// Deserialize-only compatibility input. Generation policy belongs to the provider host.
    #[serde(default, skip_serializing)]
    pub max_output_tokens: Option<u32>,
}

/// The credential-safe provider connection identity captured by a durable session.
///
/// `api_key_env` stores only an environment-variable name. Header values are persisted because
/// they are part of the provider request contract, but Debug output never renders them.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionProviderConnection {
    pub profile: ProviderProfile,
    pub api_key_env: Option<String>,
    pub extra_headers: BTreeMap<String, String>,
}

impl SessionProviderConnection {
    pub fn from_model_config(model: &ModelConfig) -> Self {
        Self {
            profile: model.provider_profile,
            api_key_env: model
                .api_key_env
                .as_deref()
                .map(str::trim)
                .map(ToString::to_string),
            extra_headers: model.extra_headers.clone(),
        }
    }

    pub fn apply_to_model_config(&self, model: &mut ModelConfig) {
        model.provider_profile = self.profile;
        model.api_key_env.clone_from(&self.api_key_env);
        model.extra_headers.clone_from(&self.extra_headers);
    }

    pub(crate) fn without_credentials(&self) -> Self {
        Self {
            profile: self.profile,
            api_key_env: None,
            extra_headers: BTreeMap::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let canonical_api_key_env =
            crate::config::canonical_api_key_env_name(self.api_key_env.as_deref())?;
        if canonical_api_key_env != self.api_key_env {
            return Err(
                "provider connection API-key environment variable name is not canonical"
                    .to_string(),
            );
        }
        for (name, value) in &self.extra_headers {
            reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
                format!("provider connection contains invalid header name `{name}`")
            })?;
            reqwest::header::HeaderValue::from_str(value).map_err(|_| {
                format!("provider connection contains an invalid value for header `{name}`")
            })?;
        }
        Ok(())
    }
}

impl fmt::Debug for SessionProviderConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionProviderConnection")
            .field("profile", &self.profile)
            .field("api_key_env", &self.api_key_env)
            .field("extra_header_count", &self.extra_headers.len())
            .finish()
    }
}

/// Resolves one durable session over the current global baseline without
/// forwarding credentials to an unbound legacy endpoint.
pub fn resolved_config_for_session(
    global: &ResolvedConfig,
    session: &SessionRecord,
) -> ResolvedConfig {
    let mut effective = global.clone();
    effective.model.clear_legacy_generation_settings();
    let endpoint_changed = match (
        ProviderEndpoint::parse(&effective.model.base_url),
        ProviderEndpoint::parse(&session.base_url),
    ) {
        (Ok(global), Ok(session)) => global != session,
        _ => effective.model.base_url.trim() != session.base_url.trim(),
    };
    effective.model.base_url = session.base_url.clone();
    effective.model.model = session.model.clone();
    if let Some(provider_connection) = &session.provider_connection {
        let baseline_connection = SessionProviderConnection::from_model_config(&global.model);
        if endpoint_changed || provider_connection != &baseline_connection {
            effective.model.extra_body_json = None;
        }
        provider_connection.apply_to_model_config(&mut effective.model);
    } else {
        // A migrated NULL snapshot has no durable claim over any credential-bearing
        // provider state, even if its historical URL happens to match today's default.
        effective.model.api_key_env = None;
        effective.model.extra_headers.clear();
        effective.model.extra_body_json = None;
    }
    effective.permissions.access_mode = session.access_mode;
    if let Some(value) = session.model_parameters.context_window {
        effective.model.context_window = value;
        effective.model.window_source = crate::config::ContextWindowSource::Configured;
    } else if effective.model.window_source != crate::config::ContextWindowSource::Configured
        && (endpoint_changed
            || session.model != global.model.model
            || effective.model.provider_profile != global.model.provider_profile
            || effective.model.api_key_env != global.model.api_key_env
            || effective.model.extra_headers != global.model.extra_headers)
    {
        effective
            .model
            .window_source
            .reset(&mut effective.model.context_window);
    }
    effective
}

impl SessionModelParameters {
    pub fn is_empty(&self) -> bool {
        self.context_window.is_none()
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionSettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Utf8PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_mode: Option<AccessMode>,
    #[serde(default, skip_serializing)]
    pub provider_connection: Option<SessionProviderConnection>,
    #[serde(default)]
    pub reset_model_parameters: bool,
    /// Deserialize-only compatibility input. Generation policy belongs to the provider host.
    #[serde(default, skip_serializing)]
    pub temperature: Option<f64>,
    /// Deserialize-only compatibility input. Generation policy belongs to the provider host.
    #[serde(default, skip_serializing)]
    pub top_p: Option<f64>,
    /// Deserialize-only compatibility input. Generation policy belongs to the provider host.
    #[serde(default, skip_serializing)]
    pub top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    /// Deserialize-only compatibility input. Generation policy belongs to the provider host.
    #[serde(default, skip_serializing)]
    pub max_output_tokens: Option<u32>,
}

impl fmt::Debug for SessionSettingsPatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionSettingsPatch")
            .field("cwd", &self.cwd)
            .field("model", &self.model)
            .field(
                "base_url",
                &self
                    .base_url
                    .as_ref()
                    .map(|_| "<redacted provider endpoint>"),
            )
            .field("access_mode", &self.access_mode)
            .field("provider_connection", &self.provider_connection)
            .field("reset_model_parameters", &self.reset_model_parameters)
            .field("temperature", &self.temperature)
            .field("top_p", &self.top_p)
            .field("top_k", &self.top_k)
            .field("context_window", &self.context_window)
            .field("max_output_tokens", &self.max_output_tokens)
            .finish()
    }
}

impl SessionSettingsPatch {
    pub fn is_empty(&self) -> bool {
        self.cwd.is_none()
            && self.model.is_none()
            && self.base_url.is_none()
            && self.access_mode.is_none()
            && self.provider_connection.is_none()
            && !self.reset_model_parameters
            && self.context_window.is_none()
    }

    pub fn apply_to_model_parameters(
        &self,
        current: &SessionModelParameters,
    ) -> SessionModelParameters {
        let mut next = SessionModelParameters {
            context_window: (!self.reset_model_parameters)
                .then_some(current.context_window)
                .flatten(),
            ..SessionModelParameters::default()
        };
        if let Some(value) = self.context_window {
            next.context_window = Some(value);
        }
        next
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSettingsUpdate {
    pub session: SessionRecord,
    pub changed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTitleUpdate {
    pub session: SessionRecord,
    pub changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleTurnRejectionReason {
    PendingTriggerTurn,
    Busy,
}

impl IdleTurnRejectionReason {
    pub fn key(self) -> &'static str {
        match self {
            Self::PendingTriggerTurn => "pending_trigger_turn",
            Self::Busy => "busy",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdleTurnAdmission {
    pub session: SessionRecord,
    pub admitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection_reason: Option<IdleTurnRejectionReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadGoalStatus {
    Active,
    Paused,
    Blocked,
    UsageLimited,
    BudgetLimited,
    Complete,
}

impl ThreadGoalStatus {
    pub fn as_db_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::UsageLimited => "usage_limited",
            Self::BudgetLimited => "budget_limited",
            Self::Complete => "complete",
        }
    }

    pub fn parse_db(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "blocked" => Some(Self::Blocked),
            "usage_limited" => Some(Self::UsageLimited),
            "budget_limited" => Some(Self::BudgetLimited),
            "complete" => Some(Self::Complete),
            _ => None,
        }
    }

    pub fn key(self) -> &'static str {
        self.as_db_str()
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::BudgetLimited | Self::Complete)
    }

    pub fn is_unfinished(self) -> bool {
        !matches!(self, Self::Complete)
    }
}

pub const MAX_THREAD_GOAL_OBJECTIVE_CHARS: usize = 4_000;

pub fn validate_thread_goal_objective(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("goal objective must not be empty".to_string());
    }
    if value.chars().count() > MAX_THREAD_GOAL_OBJECTIVE_CHARS {
        return Err(format!(
            "goal objective must be at most {MAX_THREAD_GOAL_OBJECTIVE_CHARS} characters"
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoal {
    pub thread_id: SessionId,
    pub objective: String,
    pub status: ThreadGoalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<i64>,
    pub tokens_used: i64,
    pub time_used_seconds: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoalSetResult {
    pub goal: ThreadGoal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoalGetResult {
    pub goal: Option<ThreadGoal>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoalClearResult {
    pub thread_id: SessionId,
    pub cleared: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRollbackResult {
    pub session: SessionRecord,
    pub dropped_turn_ids: Vec<TurnId>,
    pub remaining_history_items: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionForkResult {
    pub source_session: SessionRecord,
    pub forked_session: SessionRecord,
    pub copied_history_items: usize,
    pub copied_turn_items: usize,
    pub interrupted_live_snapshot: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEditForkResult {
    pub source_session: SessionRecord,
    pub forked_session: SessionRecord,
    pub edited_turn_id: TurnId,
    pub editable_text: String,
    pub retained_images: Vec<ImagePart>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub id: ProjectId,
    pub root_path: Utf8PathBuf,
    pub display_name: String,
    pub vcs_kind: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorContext {
    pub active_file: Option<Utf8PathBuf>,
    #[serde(default)]
    pub visible_files: Vec<Utf8PathBuf>,
    #[serde(default)]
    pub open_tabs: Vec<Utf8PathBuf>,
    pub shell_family: ShellFamily,
    pub current_time_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImagePart {
    pub source_path: Option<Utf8PathBuf>,
    pub mime_type: String,
    pub data_base64: String,
    pub byte_len: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptDispatchPart {
    pub raw_prompt_text: String,
    pub dispatch_prompt_text: String,
    #[serde(default)]
    pub transforms: Vec<DispatchTransform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enhanced_draft_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform_error: Option<String>,
}

impl PromptDispatchPart {
    pub fn raw(prompt: &str) -> Self {
        Self {
            raw_prompt_text: prompt.to_string(),
            dispatch_prompt_text: prompt.to_string(),
            transforms: Vec::new(),
            enhanced_draft_text: None,
            transform_error: None,
        }
    }

    pub fn reviewed(
        raw_prompt_text: &str,
        current_draft_text: &str,
        initial_draft_text: &str,
        send_enhanced: bool,
    ) -> Self {
        let label = match (send_enhanced, current_draft_text == initial_draft_text) {
            (true, true) => "sent_enhanced",
            (true, false) => "sent_enhanced_after_edit",
            (false, true) => "sent_raw_after_enhance",
            (false, false) => "sent_raw_after_edit",
        };
        Self {
            raw_prompt_text: raw_prompt_text.to_string(),
            dispatch_prompt_text: if send_enhanced {
                current_draft_text.to_string()
            } else {
                raw_prompt_text.to_string()
            },
            transforms: vec![DispatchTransform {
                kind: DispatchTransformKind::EnhancedPrompt,
                label: Some(label.to_string()),
            }],
            enhanced_draft_text: Some(current_draft_text.to_string()),
            transform_error: None,
        }
    }

    pub fn workflow(raw_prompt_text: &str, dispatch_prompt_text: &str, workflow: &str) -> Self {
        Self::raw(raw_prompt_text).with_transform(
            dispatch_prompt_text,
            DispatchTransformKind::WorkflowCommand,
            Some(workflow.to_string()),
        )
    }

    pub fn review(
        raw_prompt_text: &str,
        dispatch_prompt_text: &str,
        review_scope: &ReviewScope,
    ) -> Self {
        Self::raw(raw_prompt_text).with_transform(
            dispatch_prompt_text,
            DispatchTransformKind::ReviewEntrypoint,
            Some(review_scope.label()),
        )
    }

    pub fn with_transform(
        mut self,
        dispatch_prompt_text: &str,
        kind: DispatchTransformKind,
        label: Option<String>,
    ) -> Self {
        self.dispatch_prompt_text = dispatch_prompt_text.to_string();
        self.transforms.push(DispatchTransform { kind, label });
        self
    }

    pub fn with_transform_error(mut self, error: impl Into<String>) -> Self {
        self.transform_error = Some(error.into());
        self
    }

    pub fn is_raw(&self) -> bool {
        self.transforms.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestToolCallDiagnostic {
    pub call_id: String,
    pub tool_name: String,
    pub arguments_chars: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestToolSchemaDiagnostic {
    pub name: String,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub description_chars: usize,
    pub input_schema: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestMessageDiagnostic {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_chars: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content_markers: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub image_count: usize,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub image_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<RequestToolCallDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

/// Redacted facts derived from the exact serialized provider request.
///
/// The body itself is deliberately not retained. `input_count` refers to the
/// transport-native collection named by `input_kind` (for example Responses
/// `input` items or Chat Completions `messages`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestWireDiagnostic {
    pub transport: String,
    pub api_mode: String,
    pub input_kind: String,
    pub input_count: usize,
    pub serialized_body_bytes: u64,
    pub continuation_present: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestDiagnosticsPart {
    pub provider: String,
    pub model_name: String,
    pub base_url: String,
    pub request_timeout_ms: u64,
    pub stream_idle_timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configured_max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_budget_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_images: Option<bool>,
    pub system_prompt_chars: usize,
    pub tool_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    pub provider_message_count: usize,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub image_count: usize,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub image_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_schemas: Vec<RequestToolSchemaDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire: Option<RequestWireDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<crate::context::ContextWindowTokenStatus>,
    pub messages: Vec<RequestMessageDiagnostic>,
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalHistoryPage {
    pub session: SessionRecord,
    pub offset: usize,
    pub limit: usize,
    pub total: usize,
    pub has_more: bool,
    pub items: Vec<HistoryItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalTurnPage {
    pub session: SessionRecord,
    pub offset: usize,
    pub limit: usize,
    pub total: usize,
    pub has_more: bool,
    pub items: Vec<TurnItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalRuntimeEventPage {
    pub session: SessionRecord,
    pub offset: usize,
    pub limit: usize,
    pub total: usize,
    pub has_more: bool,
    pub items: Vec<crate::protocol::RuntimeEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingTurnInputProjection {
    pub id: crate::protocol::HistoryItemId,
    pub turn_id: TurnId,
    pub text: String,
    pub image_count: usize,
    pub accepted_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_user_message_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalSessionRead {
    /// Last main send at this snapshot, independent of history pagination.
    #[serde(skip)]
    pub latest_main_request: Option<crate::context::context_window::MainRequestTokens>,
    pub session: SessionRecord,
    pub history: CanonicalHistoryPage,
    pub turns: CanonicalTurnPage,
    #[serde(default)]
    pub pending_turn_inputs: Vec<PendingTurnInputProjection>,
    #[serde(skip)]
    pub turn_elapsed_ms: HashMap<TurnId, u64>,
    /// Cumulative usage derived from canonical terminal events for this session.
    ///
    /// `terminal_turn_count` includes every durable terminal, while
    /// `measured_turn_count` includes only terminals with reported cumulative
    /// usage. Request counts retain gaps within a turn, and `unrecorded_turn_count`
    /// records terminals without cumulative telemetry. `reasoning_tokens` is
    /// absent until at least one provider reports it and is only a partial sum
    /// while `reasoning_reported_request_count` trails `reported_request_count`.
    /// Consumers must preserve these gaps instead of presenting missing reports as zero.
    #[serde(default)]
    pub session_token_usage: CanonicalSessionTokenUsage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_turn_id: Option<TurnId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<TurnId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_sequence_no: Option<i64>,
    #[serde(default)]
    pub admission_revision: u64,
    /// Latest turn's display progress from the same SQLite snapshot, independent
    /// of page limits. Unsuccessful completed operations count as display failures;
    /// durable terminal failure metrics retain their dispatch lifecycle meaning.
    #[serde(skip)]
    pub turn_progress: Option<CanonicalTurnProgress>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalTurnProgress {
    pub turn_id: TurnId,
    pub model_request_count: usize,
    pub tool_call_count: usize,
    pub completed_tool_count: usize,
    pub declined_tool_count: usize,
    pub cancelled_tool_count: usize,
    pub failed_tool_count: usize,
    pub compaction_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalSessionTokenUsage {
    pub terminal_turn_count: usize,
    pub measured_turn_count: usize,
    #[serde(default)]
    pub reasoning_measured_turn_count: usize,
    #[serde(default)]
    pub model_request_count: usize,
    #[serde(default)]
    pub reported_request_count: usize,
    #[serde(default)]
    pub reasoning_reported_request_count: usize,
    #[serde(default)]
    pub unrecorded_turn_count: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalSessionFence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append_position: Option<i64>,
    pub history_count: usize,
    pub turn_count: usize,
    pub runtime_event_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanonicalSessionSnapshot {
    pub read: CanonicalSessionRead,
    pub fence: CanonicalSessionFence,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadedSessionStatus {
    NotLoaded,
    Idle,
    Active,
    SystemError,
}

impl LoadedSessionStatus {
    pub fn key(self) -> &'static str {
        match self {
            Self::NotLoaded => "not_loaded",
            Self::Idle => "idle",
            Self::Active => "active",
            Self::SystemError => "system_error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedSessionSummary {
    pub session: SessionRecord,
    pub loaded_status: LoadedSessionStatus,
    #[serde(default)]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_id: Option<TurnId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_turn_sequence_no: Option<i64>,
    #[serde(default)]
    pub admission_revision: u64,
    #[serde(default)]
    pub pending_permission_requests: u32,
    #[serde(default)]
    pub pending_user_input_requests: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadedSessionList {
    pub project_id: ProjectId,
    pub include_archived: bool,
    pub sessions: Vec<LoadedSessionSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningSessionRejoin {
    pub summary: LoadedSessionSummary,
    pub read: CanonicalSessionRead,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct NewSession {
    pub project_id: ProjectId,
    pub title: String,
    pub cwd: Utf8PathBuf,
    pub model: String,
    pub base_url: String,
    pub access_mode: AccessMode,
    #[serde(default, skip_serializing)]
    pub provider_connection: Option<SessionProviderConnection>,
}

impl fmt::Debug for NewSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NewSession")
            .field("project_id", &self.project_id)
            .field("title", &self.title)
            .field("cwd", &self.cwd)
            .field("model", &self.model)
            .field("base_url", &"<redacted provider endpoint>")
            .field("access_mode", &self.access_mode)
            .field("provider_connection", &self.provider_connection)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SessionSelector {
    New,
    ById(SessionId),
    Latest,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SessionStartRequest {
    pub selector: SessionSelector,
    pub title: Option<String>,
    pub cwd: Utf8PathBuf,
    pub model: String,
    pub base_url: String,
    pub access_mode: AccessMode,
    #[serde(default, skip_serializing)]
    pub provider_connection: Option<SessionProviderConnection>,
}

impl fmt::Debug for SessionStartRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionStartRequest")
            .field("selector", &self.selector)
            .field("title", &self.title)
            .field("cwd", &self.cwd)
            .field("model", &self.model)
            .field("base_url", &"<redacted provider endpoint>")
            .field("access_mode", &self.access_mode)
            .field("provider_connection", &self.provider_connection)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionContext {
    pub session: SessionRecord,
    pub workspace: crate::workspace::Workspace,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    session_id: SessionId,
    turn_id: TurnId,
    #[serde(default)]
    admission_revision: u64,
    terminal: DurableTurnTerminal,
    // Delivery hint for the immediate idle continuation only. Durable
    // consultation state is derived from the committed history.
    #[serde(skip)]
    wait_for_user: bool,
}

impl RunSummary {
    pub(crate) fn wait_for_user(&mut self) {
        self.wait_for_user = true;
    }
    pub(crate) fn waits_for_user(&self) -> bool {
        self.wait_for_user
    }

    pub fn from_terminal(
        session_id: SessionId,
        turn_id: TurnId,
        terminal: DurableTurnTerminal,
    ) -> Self {
        Self {
            session_id,
            turn_id,
            admission_revision: 0,
            wait_for_user: false,
            terminal,
        }
    }

    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }

    pub const fn turn_id(&self) -> TurnId {
        self.turn_id
    }

    pub const fn admission_revision(&self) -> u64 {
        self.admission_revision
    }

    pub(crate) fn with_admission_revision(mut self, admission_revision: u64) -> Self {
        self.admission_revision = admission_revision;
        self
    }

    pub const fn terminal(&self) -> &DurableTurnTerminal {
        &self.terminal
    }

    pub fn into_terminal(self) -> DurableTurnTerminal {
        self.terminal
    }

    pub const fn status(&self) -> SessionStatus {
        self.terminal.session_status()
    }

    pub const fn finish_reason(&self) -> FinishReason {
        self.terminal.finish_reason()
    }

    pub const fn interruption_cause(&self) -> Option<TurnInterruptionCause> {
        self.terminal.interruption_cause()
    }

    pub const fn final_response_id(&self) -> Option<ModelResponseId> {
        self.terminal.final_response_id
    }

    pub const fn tool_call_count(&self) -> usize {
        self.terminal.tool_call_count
    }

    pub const fn failed_tool_count(&self) -> usize {
        self.terminal.failed_tool_count
    }

    pub const fn change_count(&self) -> usize {
        self.terminal.change_count
    }

    pub const fn metrics(&self) -> &RunMetrics {
        &self.terminal.metrics
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RunMetrics {
    #[serde(default)]
    pub model_request_count: usize,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    #[serde(default)]
    pub token_usage: Option<TokenUsage>,
    /// Provider usage across the requests made by this turn, including
    /// compaction and permission review. Missing reports remain countable gaps.
    /// `token_usage` retains its historical latest-response meaning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative_token_usage: Option<CumulativeTokenUsage>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_calls_by_name: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub failed_tool_calls_by_name: BTreeMap<String, usize>,
    #[serde(default)]
    pub config: Option<RunConfigSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableTurnTerminal {
    pub outcome: TurnTerminalOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_response_id: Option<ModelResponseId>,
    #[serde(default)]
    pub tool_call_count: usize,
    #[serde(default)]
    pub failed_tool_count: usize,
    #[serde(default)]
    pub change_count: usize,
    #[serde(default)]
    pub metrics: RunMetrics,
}

impl DurableTurnTerminal {
    pub const fn session_status(&self) -> SessionStatus {
        self.outcome.session_status()
    }

    pub const fn finish_reason(&self) -> FinishReason {
        self.outcome.finish_reason()
    }

    pub const fn interruption_cause(&self) -> Option<TurnInterruptionCause> {
        self.outcome.interruption_cause()
    }

    pub fn summary(&self) -> &str {
        self.outcome.summary()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RunConfigSnapshot {
    pub model: String,
    pub base_url: String,
    pub access_mode: AccessMode,
}

impl fmt::Debug for RunConfigSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RunConfigSnapshot")
            .field("model", &self.model)
            .field("base_url", &"<redacted provider endpoint>")
            .field("access_mode", &self.access_mode)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
    pub reasoning_tokens: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CumulativeTokenUsage {
    pub reported_request_count: usize,
    pub reasoning_reported_request_count: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub reasoning_tokens: Option<u64>,
}

impl CumulativeTokenUsage {
    /// Account once when a model request returns its typed response or error.
    /// Request attempts are owned by RunMetrics::model_request_count.
    pub(crate) fn record_response(&mut self, usage: Option<&TokenUsage>) {
        let Some(usage) = usage else { return };
        self.reported_request_count = self.reported_request_count.saturating_add(1);
        self.prompt_tokens = self
            .prompt_tokens
            .saturating_add(u64::from(usage.prompt_tokens));
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(u64::from(usage.completion_tokens));
        self.total_tokens = self
            .total_tokens
            .saturating_add(u64::from(usage.total_tokens));
        if let Some(reasoning_tokens) = usage.reasoning_tokens {
            self.reasoning_reported_request_count =
                self.reasoning_reported_request_count.saturating_add(1);
            let accumulated = self.reasoning_tokens.get_or_insert(0);
            *accumulated = accumulated.saturating_add(u64::from(reasoning_tokens));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunEventDurability {
    /// Ephemeral display telemetry that may be dropped under bounded backpressure.
    RuntimeOnly,
    /// A fact owned by canonical session/protocol storage.
    Committed,
}

/// Exact durable turn state observed by an interactive mutation surface.
///
/// Both variants carry the per-session admission revision. The revision advances whenever a
/// canonical turn identity is inserted or removed, so rollback cannot recreate an older
/// interactive mutation owner merely by restoring the same latest turn id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTurnExpectation {
    Idle {
        latest_turn_id: Option<TurnId>,
        revision: u64,
    },
    Turn {
        turn_id: TurnId,
        revision: u64,
    },
}

impl ActiveTurnExpectation {
    /// Explicit initial state for a session that has not yet persisted any turn identity.
    pub const fn initial_idle() -> Self {
        Self::Idle {
            latest_turn_id: None,
            revision: 0,
        }
    }

    pub const fn active_turn_id(self) -> Option<TurnId> {
        match self {
            Self::Idle { .. } => None,
            Self::Turn { turn_id, .. } => Some(turn_id),
        }
    }

    pub const fn latest_turn_id(self) -> Option<TurnId> {
        match self {
            Self::Idle { latest_turn_id, .. } => latest_turn_id,
            Self::Turn { turn_id, .. } => Some(turn_id),
        }
    }

    pub const fn revision(self) -> u64 {
        match self {
            Self::Idle { revision, .. } | Self::Turn { revision, .. } => revision,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DurableFeedbackSeverity {
    Info,
    Warning,
    Error,
}

impl DurableFeedbackSeverity {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    pub const fn public_label(self) -> &'static str {
        match self {
            Self::Info => "情報",
            Self::Warning => "警告",
            Self::Error => "エラー",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DurableFeedbackCategory {
    Transport,
    Permission,
    Provider,
    UserAction,
    Context,
    Runtime,
}

impl DurableFeedbackCategory {
    pub const fn key(self) -> &'static str {
        match self {
            Self::Transport => "transport",
            Self::Permission => "permission",
            Self::Provider => "provider",
            Self::UserAction => "user_action",
            Self::Context => "context",
            Self::Runtime => "runtime",
        }
    }

    pub const fn public_label(self) -> &'static str {
        match self {
            Self::Transport => "接続",
            Self::Permission => "権限",
            Self::Provider => "Provider",
            Self::UserAction => "ユーザー操作",
            Self::Context => "コンテキスト",
            Self::Runtime => "実行環境",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableRuntimeFeedback {
    pub severity: DurableFeedbackSeverity,
    pub category: DurableFeedbackCategory,
    pub public_message: String,
}

impl DurableRuntimeFeedback {
    const COMPACTION_UNAVAILABLE: &str = "Semantic compaction was unavailable, so the task continued with the existing history. If the context fills up, start a new task or reduce the request.";

    const VERIFICATION_FOLLOW_UP: &str =
        "形式検証で反例が見つかりました。作業AIが回答を見直しています。";

    /// Marks the answer committed just before it as complete. A later reply in
    /// the same turn only adds to that answer, so the transcript keeps both.
    pub(crate) fn verification_follow_up() -> Self {
        Self::new(
            DurableFeedbackSeverity::Info,
            DurableFeedbackCategory::Runtime,
            Self::VERIFICATION_FOLLOW_UP,
        )
    }

    pub(crate) fn is_verification_follow_up(&self) -> bool {
        *self == Self::verification_follow_up()
    }

    pub(crate) fn completion_review() -> Self {
        Self::new(
            DurableFeedbackSeverity::Info,
            DurableFeedbackCategory::Runtime,
            "元の依頼と資料に照らして成果物を見直しています。",
        )
    }

    pub(crate) fn is_answer_follow_up(&self) -> bool {
        self.is_verification_follow_up() || *self == Self::completion_review()
    }

    pub(crate) fn review_incomplete() -> Self {
        Self::new(
            DurableFeedbackSeverity::Warning,
            DurableFeedbackCategory::Runtime,
            "提出前の見直しを完了できなかったため、見直し前の報告を残しました。その後の変更は未確認です。",
        )
    }

    pub(crate) fn compaction_unavailable() -> Self {
        Self::new(
            DurableFeedbackSeverity::Warning,
            DurableFeedbackCategory::Context,
            Self::COMPACTION_UNAVAILABLE,
        )
    }

    pub fn display_message(&self) -> &str {
        match (self.severity, self.category, self.public_message.as_str()) {
            (
                DurableFeedbackSeverity::Warning,
                DurableFeedbackCategory::Context,
                Self::COMPACTION_UNAVAILABLE,
            ) => {
                "履歴を圧縮できなかったため、これまでの履歴を使って作業を続けます。文脈の上限に達したら、新しいチャットを始めるか、依頼の範囲を絞ってください。"
            }
            _ => &self.public_message,
        }
    }

    pub fn new(
        severity: DurableFeedbackSeverity,
        category: DurableFeedbackCategory,
        public_message: impl Into<String>,
    ) -> Self {
        Self {
            severity,
            category,
            public_message: public_message.into(),
        }
    }

    pub fn public_title(&self) -> String {
        format!(
            "{} · {}",
            self.severity.public_label(),
            self.category.public_label()
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunEvent {
    SessionStarted {
        session_id: SessionId,
        title: String,
    },
    SessionTitleUpdated {
        session_id: SessionId,
        title: String,
    },
    UserTurnStored {
        session_id: SessionId,
        turn: Box<crate::protocol::UserTurn>,
    },
    ModelRequestPrepared {
        session_id: SessionId,
        diagnostics: RequestDiagnosticsPart,
    },
    /// Typed, low-volume provider lifecycle telemetry. This is emitted only
    /// through the runtime event path and is never canonical conversation history.
    ProviderPhase {
        response_id: ModelResponseId,
        event: crate::llm::ProviderPhaseEvent,
    },
    WorldStateUpdated {
        session_id: SessionId,
        snapshot: crate::context::WorldStateSnapshot,
        rendered: String,
    },
    TextDelta {
        response_id: ModelResponseId,
        delta: String,
    },
    AssistantMessageCommitted {
        response_id: ModelResponseId,
        text: String,
    },
    /// Provider-confirmed reasoning summary streamed to clients only.
    ReasoningSummaryDelta {
        response_id: ModelResponseId,
        delta: String,
    },
    ToolCallPending {
        tool_call_id: ToolCallId,
        response_id: ModelResponseId,
        model_call_id: String,
        tool_name: String,
        arguments_json: String,
    },
    ToolCallCompleted {
        tool_call_id: ToolCallId,
        tool: ToolName,
        title: String,
        summary: String,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        metadata: serde_json::Value,
    },
    ToolCallDeclined {
        tool_call_id: ToolCallId,
        tool: ToolName,
        reason: String,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        metadata: serde_json::Value,
    },
    ToolCallCancelled {
        tool_call_id: ToolCallId,
        tool: ToolName,
        reason: String,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        metadata: serde_json::Value,
    },
    ToolCallFailed {
        tool_call_id: ToolCallId,
        tool: ToolName,
        error: String,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        metadata: serde_json::Value,
    },
    FileChangesRecorded {
        tool_call_id: ToolCallId,
        changes: Vec<crate::edit::ChangeSummary>,
    },
    CompactionCompleted {
        summarized_messages: usize,
        #[serde(default = "crate::protocol::CompactionLayout::completed_event_default")]
        layout: crate::protocol::CompactionLayout,
        /// Kept only by the canonical projection; event and display exports
        /// carry the short summary below, never replay contents.
        #[serde(skip)]
        clm_checkpoint: Option<crate::protocol::ClmCheckpoint>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        preserved_user_messages: Vec<String>,
        summary: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        replacement_item_ids: Vec<crate::protocol::HistoryItemId>,
    },
    PermissionRequested {
        tool_call_id: ToolCallId,
        tool: ToolName,
        summary: String,
    },
    PermissionResolved {
        tool_call_id: ToolCallId,
        tool: ToolName,
        approved: bool,
    },
    /// A low-volume user-facing advisory that must never become canonical
    /// conversation history or model input.
    RuntimeNotice {
        session_id: SessionId,
        message: String,
    },
    RecoverableRuntimeFeedback {
        session_id: SessionId,
        feedback: DurableRuntimeFeedback,
    },
    TurnTerminal {
        session_id: SessionId,
        terminal: Box<DurableTurnTerminal>,
    },
}

impl RunEvent {
    /// Classifies every event at the shared session owner so renderers and
    /// protocol projection cannot independently redefine persistence semantics.
    pub const fn durability(&self) -> RunEventDurability {
        match self {
            Self::ProviderPhase { .. }
            | Self::TextDelta { .. }
            | Self::ReasoningSummaryDelta { .. }
            | Self::RuntimeNotice { .. } => RunEventDurability::RuntimeOnly,
            Self::SessionStarted { .. }
            | Self::SessionTitleUpdated { .. }
            | Self::UserTurnStored { .. }
            | Self::ModelRequestPrepared { .. }
            | Self::WorldStateUpdated { .. }
            | Self::AssistantMessageCommitted { .. }
            | Self::ToolCallPending { .. }
            | Self::ToolCallCompleted { .. }
            | Self::ToolCallDeclined { .. }
            | Self::ToolCallCancelled { .. }
            | Self::ToolCallFailed { .. }
            | Self::FileChangesRecorded { .. }
            | Self::CompactionCompleted { .. }
            | Self::PermissionRequested { .. }
            | Self::PermissionResolved { .. }
            | Self::RecoverableRuntimeFeedback { .. }
            | Self::TurnTerminal { .. } => RunEventDurability::Committed,
        }
    }

    pub fn session_id(&self) -> Option<SessionId> {
        match self {
            Self::SessionStarted { session_id, .. }
            | Self::SessionTitleUpdated { session_id, .. }
            | Self::UserTurnStored { session_id, .. }
            | Self::ModelRequestPrepared { session_id, .. }
            | Self::WorldStateUpdated { session_id, .. }
            | Self::RuntimeNotice { session_id, .. }
            | Self::RecoverableRuntimeFeedback { session_id, .. }
            | Self::TurnTerminal { session_id, .. } => Some(*session_id),
            Self::TextDelta { .. }
            | Self::ProviderPhase { .. }
            | Self::AssistantMessageCommitted { .. }
            | Self::ReasoningSummaryDelta { .. }
            | Self::ToolCallPending { .. }
            | Self::ToolCallCompleted { .. }
            | Self::ToolCallDeclined { .. }
            | Self::ToolCallCancelled { .. }
            | Self::ToolCallFailed { .. }
            | Self::FileChangesRecorded { .. }
            | Self::CompactionCompleted { .. }
            | Self::PermissionRequested { .. }
            | Self::PermissionResolved { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cumulative_usage_preserves_missing_reports_and_exceeds_single_response_width() {
        let mut cumulative = CumulativeTokenUsage::default();
        cumulative.record_response(None);
        assert_eq!(cumulative.reported_request_count, 0);
        assert_eq!(cumulative.reasoning_tokens, None);

        let usage = TokenUsage {
            prompt_tokens: u32::MAX,
            completion_tokens: 10,
            total_tokens: u32::MAX,
            reasoning_tokens: Some(0),
        };
        cumulative.record_response(Some(&usage));
        cumulative.record_response(None);
        cumulative.record_response(Some(&usage));
        assert_eq!(cumulative.reported_request_count, 2);
        assert_eq!(cumulative.reasoning_reported_request_count, 2);
        assert_eq!(cumulative.total_tokens, 2 * u64::from(u32::MAX));
        assert_eq!(cumulative.reasoning_tokens, Some(0));
    }

    #[test]
    fn legacy_run_metrics_keep_latest_usage_without_inventing_cumulative_usage() {
        let legacy: RunMetrics = serde_json::from_value(serde_json::json!({
            "model_request_count": 3,
            "token_usage": {
                "prompt_tokens": 10, "completion_tokens": 5,
                "total_tokens": 15, "reasoning_tokens": null
            }
        }))
        .expect("legacy run metrics");
        assert_eq!(legacy.model_request_count, 3);
        assert_eq!(legacy.token_usage.as_ref().unwrap().total_tokens, 15);
        assert!(legacy.cumulative_token_usage.is_none());
        assert!(
            serde_json::to_value(&legacy)
                .unwrap()
                .get("cumulative_token_usage")
                .is_none()
        );
    }

    #[test]
    fn run_event_durability_keeps_only_display_telemetry_runtime_only() {
        let runtime_only = [
            RunEvent::ProviderPhase {
                response_id: crate::protocol::ModelResponseId::new(),
                event: crate::llm::ProviderPhaseEvent {
                    request_id: crate::llm::ProviderRequestId::new(),
                    endpoint: "http://127.0.0.1:1234/v1".to_string(),
                    phase: crate::llm::ProviderPhase::AttemptStarted,
                    attempt: 1,
                    elapsed_ms: 0,
                    terminal_status: None,
                    usage: None,
                    failure: None,
                },
            },
            RunEvent::TextDelta {
                response_id: crate::protocol::ModelResponseId::new(),
                delta: "partial".to_string(),
            },
            RunEvent::ReasoningSummaryDelta {
                response_id: crate::protocol::ModelResponseId::new(),
                delta: "summary".to_string(),
            },
            RunEvent::RuntimeNotice {
                session_id: SessionId::new(),
                message: "display only".to_string(),
            },
        ];
        assert!(
            runtime_only
                .iter()
                .all(|event| event.durability() == RunEventDurability::RuntimeOnly)
        );

        let committed = [
            RunEvent::SessionStarted {
                session_id: SessionId::new(),
                title: "session".to_string(),
            },
            RunEvent::AssistantMessageCommitted {
                response_id: crate::protocol::ModelResponseId::new(),
                text: "complete".to_string(),
            },
        ];
        assert!(
            committed
                .iter()
                .all(|event| event.durability() == RunEventDurability::Committed)
        );
    }

    #[test]
    fn request_diagnostics_keeps_legacy_records_without_wire_facts_compatible() {
        let legacy = serde_json::json!({
            "provider": "openai_compat",
            "model_name": "fixture-model",
            "base_url": "http://localhost:1234/v1",
            "request_timeout_ms": 30_000,
            "stream_idle_timeout_ms": 30_000,
            "system_prompt_chars": 10,
            "tool_count": 0,
            "provider_message_count": 2,
            "messages": []
        });

        let diagnostics: RequestDiagnosticsPart =
            serde_json::from_value(legacy).expect("legacy request diagnostics");

        assert_eq!(diagnostics.wire, None);
        let serialized = serde_json::to_value(diagnostics).expect("serialize diagnostics");
        assert!(serialized.get("wire").is_none());
    }

    #[test]
    fn request_diagnostics_round_trips_redacted_wire_facts() {
        let wire = RequestWireDiagnostic {
            transport: "http".to_string(),
            api_mode: "responses".to_string(),
            input_kind: "input_items".to_string(),
            input_count: 7,
            serialized_body_bytes: 12_345,
            continuation_present: false,
        };
        let value = serde_json::to_value(&wire).expect("serialize wire facts");

        assert_eq!(
            serde_json::from_value::<RequestWireDiagnostic>(value).expect("deserialize wire facts"),
            wire
        );
    }

    #[test]
    fn session_model_parameters_read_legacy_generation_but_only_serialize_local_context() {
        let parameters = SessionModelParameters {
            temperature: Some(0.2),
            top_p: Some(0.8),
            top_k: Some(40),
            context_window: Some(131_072),
            max_output_tokens: Some(8_192),
        };

        let encoded = serde_json::to_string(&parameters).expect("serialize session parameters");
        let decoded: SessionModelParameters =
            serde_json::from_str(&encoded).expect("deserialize session parameters");

        assert_eq!(encoded, r#"{"context_window":131072}"#);
        assert_eq!(decoded.context_window, Some(131_072));
        assert_eq!(decoded.temperature, None);
        assert_eq!(decoded.max_output_tokens, None);

        let legacy: SessionModelParameters = serde_json::from_str(
            r#"{"temperature":0.2,"top_p":0.8,"top_k":40,"context_window":65536,"max_output_tokens":4096}"#,
        )
        .expect("legacy session model parameters remain readable");
        assert_eq!(legacy.temperature, Some(0.2));
        assert_eq!(legacy.top_p, Some(0.8));
        assert_eq!(legacy.top_k, Some(40));
        assert_eq!(legacy.context_window, Some(65_536));
        assert_eq!(legacy.max_output_tokens, Some(4_096));
    }

    #[test]
    fn public_session_serialization_never_projects_provider_credentials() {
        let secret = "Bearer session-provider-super-secret";
        let session = SessionRecord {
            id: SessionId::new(),
            project_id: ProjectId::new(),
            title: "credential-safe projection".to_string(),
            status: SessionStatus::Idle,
            cwd: Utf8PathBuf::from("C:/workspace"),
            model: "model".to_string(),
            base_url: "https://provider.example/v1".to_string(),
            access_mode: AccessMode::AutoReview,
            model_parameters: SessionModelParameters::default(),
            provider_connection: Some(SessionProviderConnection {
                profile: ProviderProfile::OpenAiCompatible,
                api_key_env: Some("PROVIDER_API_KEY".to_string()),
                extra_headers: BTreeMap::from([("Authorization".to_string(), secret.to_string())]),
            }),
            formal_verification: false,
            session_settings_revision: 1,
            created_at_ms: 1,
            updated_at_ms: 1,
            completed_at_ms: None,
        };

        let value = serde_json::to_value(&session).expect("public session JSON");
        let text = serde_json::to_string(&value).expect("public session text");
        assert!(value.get("provider_connection").is_none());
        assert!(!text.contains(secret));
        assert!(!text.contains("PROVIDER_API_KEY"));
    }

    #[test]
    fn durable_session_resolution_uses_provider_snapshot_and_local_context_only() {
        let mut global = ResolvedConfig::default();
        global.model.base_url = "https://global.example/v1".to_string();
        global.model.model = "global-model".to_string();
        global.model.provider_profile = ProviderProfile::OpenAiResponses;
        global.model.api_key_env = Some("GLOBAL_API_KEY".to_string());
        global.model.extra_headers = BTreeMap::from([(
            "Authorization".to_string(),
            "Bearer global-secret".to_string(),
        )]);
        let session = SessionRecord {
            id: SessionId::new(),
            project_id: ProjectId::new(),
            title: "bound provider".to_string(),
            status: SessionStatus::Idle,
            cwd: Utf8PathBuf::from("C:/workspace"),
            model: "session-model".to_string(),
            base_url: "https://session.example/v1".to_string(),
            access_mode: AccessMode::FullAccess,
            model_parameters: SessionModelParameters {
                temperature: Some(0.2),
                top_p: Some(0.8),
                top_k: Some(40),
                context_window: Some(131_072),
                max_output_tokens: Some(8_192),
            },
            provider_connection: Some(SessionProviderConnection {
                profile: ProviderProfile::OpenAiCompatible,
                api_key_env: Some("SESSION_API_KEY".to_string()),
                extra_headers: BTreeMap::from([(
                    "X-Session-Key".to_string(),
                    "session-secret".to_string(),
                )]),
            }),
            formal_verification: false,
            session_settings_revision: 1,
            created_at_ms: 1,
            updated_at_ms: 1,
            completed_at_ms: None,
        };

        let effective = resolved_config_for_session(&global, &session);

        assert_eq!(effective.model.base_url, session.base_url);
        assert_eq!(effective.model.model, session.model);
        assert_eq!(
            effective.model.provider_profile,
            ProviderProfile::OpenAiCompatible
        );
        assert_eq!(
            effective.model.api_key_env.as_deref(),
            Some("SESSION_API_KEY")
        );
        assert_eq!(
            effective
                .model
                .extra_headers
                .get("X-Session-Key")
                .map(String::as_str),
            Some("session-secret")
        );
        assert_eq!(effective.model.context_window, 131_072);
        assert_eq!(
            effective.model.max_output_tokens,
            crate::config::DEFAULT_MODEL_MAX_OUTPUT_TOKENS
        );
        assert_eq!(effective.model.temperature, None);
        assert_eq!(effective.model.top_p, None);
        assert_eq!(effective.model.top_k, None);
        assert_eq!(effective.permissions.access_mode, AccessMode::FullAccess);
    }

    #[test]
    fn migrated_unbound_session_never_inherits_credentials_for_another_endpoint() {
        let mut global = ResolvedConfig::default();
        global.model.base_url = "https://global.example/v1".to_string();
        global.model.provider_profile = ProviderProfile::OpenAiResponses;
        global.model.api_key_env = Some("GLOBAL_API_KEY".to_string());
        global.model.extra_headers = BTreeMap::from([(
            "Authorization".to_string(),
            "Bearer global-secret".to_string(),
        )]);
        let session = SessionRecord {
            id: SessionId::new(),
            project_id: ProjectId::new(),
            title: "migrated session".to_string(),
            status: SessionStatus::Idle,
            cwd: Utf8PathBuf::from("C:/workspace"),
            model: "legacy-model".to_string(),
            base_url: "https://legacy.example/v1".to_string(),
            access_mode: AccessMode::AutoReview,
            model_parameters: SessionModelParameters::default(),
            provider_connection: None,
            formal_verification: false,
            session_settings_revision: 0,
            created_at_ms: 1,
            updated_at_ms: 1,
            completed_at_ms: None,
        };

        let effective = resolved_config_for_session(&global, &session);

        assert_eq!(effective.model.base_url, session.base_url);
        assert_eq!(
            effective.model.provider_profile,
            ProviderProfile::OpenAiResponses
        );
        assert_eq!(effective.model.api_key_env, None);
        assert!(effective.model.extra_headers.is_empty());
        assert_eq!(effective.model.extra_body_json, None);
    }

    #[test]
    fn compaction_feedback_renders_saved_warnings_without_changing_the_record() {
        let feedback = DurableRuntimeFeedback::compaction_unavailable();
        let saved = serde_json::to_string(&feedback).unwrap();
        let restored: DurableRuntimeFeedback = serde_json::from_str(&saved).unwrap();
        assert!(
            restored
                .display_message()
                .contains("履歴を圧縮できなかった")
        );
        assert_eq!(serde_json::to_string(&restored).unwrap(), saved);

        let other = DurableRuntimeFeedback::new(
            DurableFeedbackSeverity::Warning,
            DurableFeedbackCategory::Context,
            "other context warning",
        );
        assert_eq!(other.display_message(), other.public_message);
    }

    #[test]
    fn session_settings_patch_resets_and_replaces_context_window() {
        let current = SessionModelParameters {
            temperature: Some(0.4),
            context_window: Some(32_768),
            max_output_tokens: Some(4_096),
            ..SessionModelParameters::default()
        };
        let patch = SessionSettingsPatch {
            reset_model_parameters: true,
            context_window: Some(65_536),
            ..SessionSettingsPatch::default()
        };

        let next = patch.apply_to_model_parameters(&current);

        assert_eq!(next.context_window, Some(65_536));
        assert_eq!(next.temperature, None);
        assert_eq!(next.max_output_tokens, None);
    }
}
