use std::collections::BTreeMap;
use std::fmt::{Display, Formatter};
use std::str::FromStr;

use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};

pub const DEFAULT_MODEL_BASE_URL: &str = "http://127.0.0.1:1234";
pub const DEFAULT_MODEL_NAME: &str = "qwen/qwen3.6-27b";
pub const DEFAULT_MODEL_CONTEXT_WINDOW: u32 = 131_072;
pub const DEFAULT_MODEL_MAX_OUTPUT_TOKENS: u32 = 32_768;
pub const DEFAULT_MODEL_REQUEST_TIMEOUT_MS: u64 = 3_600_000;
const DEFAULT_MODEL_MAX_RETRIES: u8 = 10;
pub const MAX_MODEL_REQUEST_TIMEOUT_MS: u64 = 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessMode {
    #[serde(alias = "default", alias = "normal")]
    #[serde(alias = "auto-review", alias = "autoreview", alias = "auto")]
    AutoReview,
    #[serde(alias = "full-access", alias = "full")]
    FullAccess,
}

impl AccessMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "default" | "normal" | "auto_review" | "auto-review" | "autoreview" | "auto" => {
                Some(Self::AutoReview)
            }
            "full_access" | "full-access" | "full" => Some(Self::FullAccess),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AutoReview => "auto_review",
            Self::FullAccess => "full_access",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::AutoReview => "Approve for me",
            Self::FullAccess => "Full access",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::AutoReview => Self::FullAccess,
            Self::FullAccess => Self::AutoReview,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellFamily {
    Bash,
    PowerShell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewlineStyle {
    Lf,
    Crlf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogVerbosity {
    Error,
    Warn,
    Info,
    Debug,
    Trace,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderMetadataMode {
    #[default]
    LmStudioNativeRequired,
    #[serde(rename = "openai_compatible_only")]
    OpenAiCompatibleOnly,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderApiMode {
    ChatCompletions,
    #[default]
    #[serde(alias = "auto")]
    Responses,
}

/// One atomic, user-selectable provider protocol contract.
///
/// Catalog discovery and generation remain separate transport concerns, but
/// resolved configuration owns their pairing here so settings cannot admit a
/// mismatched combination. The fourth variant preserves the complete legacy
/// configuration matrix without making split modes canonical again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderProfile {
    #[default]
    LmStudio,
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible,
    #[serde(rename = "openai_responses")]
    OpenAiResponses,
    LmStudioChatCompletions,
}

impl ProviderProfile {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LmStudio => "lm_studio",
            Self::OpenAiCompatible => "openai_compatible",
            Self::OpenAiResponses => "openai_responses",
            Self::LmStudioChatCompletions => "lm_studio_chat_completions",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "lm_studio" | "lm-studio" | "lmstudio" => Some(Self::LmStudio),
            "openai_compatible" | "openai-compatible" | "openai" => Some(Self::OpenAiCompatible),
            "openai_responses" | "openai-responses" | "responses" => Some(Self::OpenAiResponses),
            "lm_studio_chat_completions"
            | "lm-studio-chat-completions"
            | "lmstudio-chat-completions" => Some(Self::LmStudioChatCompletions),
            _ => None,
        }
    }

    pub const fn metadata_mode(self) -> ProviderMetadataMode {
        match self {
            Self::LmStudio | Self::LmStudioChatCompletions => {
                ProviderMetadataMode::LmStudioNativeRequired
            }
            Self::OpenAiCompatible | Self::OpenAiResponses => {
                ProviderMetadataMode::OpenAiCompatibleOnly
            }
        }
    }

    pub const fn api_mode(self) -> ProviderApiMode {
        match self {
            Self::LmStudio | Self::OpenAiResponses => ProviderApiMode::Responses,
            Self::OpenAiCompatible | Self::LmStudioChatCompletions => {
                ProviderApiMode::ChatCompletions
            }
        }
    }

    pub const fn from_legacy_modes(
        metadata_mode: ProviderMetadataMode,
        api_mode: ProviderApiMode,
    ) -> Self {
        match (metadata_mode, api_mode) {
            (ProviderMetadataMode::LmStudioNativeRequired, ProviderApiMode::Responses) => {
                Self::LmStudio
            }
            (ProviderMetadataMode::LmStudioNativeRequired, ProviderApiMode::ChatCompletions) => {
                Self::LmStudioChatCompletions
            }
            (ProviderMetadataMode::OpenAiCompatibleOnly, ProviderApiMode::Responses) => {
                Self::OpenAiResponses
            }
            (ProviderMetadataMode::OpenAiCompatibleOnly, ProviderApiMode::ChatCompletions) => {
                Self::OpenAiCompatible
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatCompletionsReasoningParameters {
    EffortOnly,
    EffortAndSummary,
}

impl ChatCompletionsReasoningParameters {
    pub const fn supports_summary(self) -> bool {
        matches!(self, Self::EffortAndSummary)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProviderReasoningCapability {
    #[default]
    Unsupported,
    ChatCompletions {
        parameters: ChatCompletionsReasoningParameters,
    },
    Responses {
        supports_summary: bool,
    },
}

impl ProviderReasoningCapability {
    pub const fn api_mode(self) -> Option<ProviderApiMode> {
        match self {
            Self::Unsupported => None,
            Self::ChatCompletions { .. } => Some(ProviderApiMode::ChatCompletions),
            Self::Responses { .. } => Some(ProviderApiMode::Responses),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
    Ultra,
    Custom(String),
}

impl ReasoningEffort {
    pub fn as_str(&self) -> &str {
        match self {
            Self::None => "none",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
            Self::Ultra => "ultra",
            Self::Custom(value) => value,
        }
    }
}

impl Display for ReasoningEffort {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for ReasoningEffort {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "none" => Ok(Self::None),
            "minimal" => Ok(Self::Minimal),
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::XHigh),
            "max" => Ok(Self::Max),
            "ultra" => Ok(Self::Ultra),
            "" => Err("reasoning effort must not be empty".to_string()),
            custom => Ok(Self::Custom(custom.to_string())),
        }
    }
}

impl Serialize for ReasoningEffort {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ReasoningEffort {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningSummary {
    #[default]
    None,
    Auto,
    Concise,
    Detailed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MultiAgentMode {
    #[default]
    ExplicitRequestOnly,
    Proactive,
}

impl MultiAgentMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "explicit_request_only" | "explicit" => Some(Self::ExplicitRequestOnly),
            "proactive" => Some(Self::Proactive),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitRequestOnly => "explicit_request_only",
            Self::Proactive => "proactive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatterRule {
    pub glob: String,
    pub command: Vec<String>,
}

/// Runtime provenance only. A discovered capacity must never become an editor override.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContextWindowSource {
    #[default]
    Configured,
    Unresolved,
    Host,
    Fallback,
}

impl ContextWindowSource {
    pub fn configured(self, value: u32) -> Option<u32> {
        (self == Self::Configured).then_some(value)
    }

    pub fn input(self, value: u32) -> String {
        self.configured(value)
            .map(|n| n.to_string())
            .unwrap_or_default()
    }

    pub fn resolve(&mut self, value: &mut u32, capacity: Option<u32>) {
        if *self == Self::Configured {
            return;
        }
        (*self, *value) = match capacity.filter(|n| *n > 0) {
            Some(n) => (Self::Host, n),
            None => (Self::Fallback, DEFAULT_MODEL_CONTEXT_WINDOW),
        };
    }

    pub fn reset(&mut self, value: &mut u32) {
        *self = Self::Unresolved;
        *value = DEFAULT_MODEL_CONTEXT_WINDOW;
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub system_prompt: String,
    pub provider_profile: ProviderProfile,
    pub chat_completions_reasoning_parameters: Option<ChatCompletionsReasoningParameters>,
    pub reasoning_effort: Option<ReasoningEffort>,
    pub reasoning_summary: ReasoningSummary,
    pub api_key_env: Option<String>,
    pub extra_headers: BTreeMap<String, String>,
    pub request_timeout_ms: u64,
    pub connect_timeout_ms: u64,
    pub max_retries: u8,
    pub context_window: u32,
    #[serde(skip)]
    pub window_source: ContextWindowSource,
    /// Optional automatic compaction threshold; generation limits remain host-owned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_budget_tokens: Option<u32>,
    pub max_output_tokens: u32,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u32>,
    pub presence_penalty: Option<f64>,
    pub frequency_penalty: Option<f64>,
    pub seed: Option<u64>,
    pub stop_sequences: Vec<String>,
    pub supports_tools: bool,
    pub supports_reasoning: bool,
    pub supports_images: bool,
    pub parallel_tool_calls: bool,
    pub max_parallel_predictions: u32,
    pub extra_body_json: Option<serde_json::Value>,
}

impl ModelConfig {
    /// Removes compatibility-only values that used to let moyAI override the
    /// provider host's generation policy.
    ///
    /// The fields remain on the in-memory type temporarily so older persisted
    /// inputs and internal callers can still be decoded without a schema
    /// migration. Runtime owners must only observe this canonical inert form.
    pub(crate) fn clear_legacy_generation_settings(&mut self) {
        self.chat_completions_reasoning_parameters = None;
        self.reasoning_effort = None;
        self.reasoning_summary = ReasoningSummary::None;
        self.max_output_tokens = DEFAULT_MODEL_MAX_OUTPUT_TOKENS;
        self.temperature = None;
        self.top_p = None;
        self.top_k = None;
        self.presence_penalty = None;
        self.frequency_penalty = None;
        self.seed = None;
        self.stop_sequences.clear();
        self.supports_reasoning = false;
        self.extra_body_json = None;
    }
}

impl std::fmt::Debug for ModelConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelConfig")
            .field("base_url", &"<redacted provider endpoint>")
            .field("model", &self.model)
            .field("system_prompt_chars", &self.system_prompt.chars().count())
            .field("provider_profile", &self.provider_profile)
            .field(
                "chat_completions_reasoning_parameters",
                &self.chat_completions_reasoning_parameters,
            )
            .field("reasoning_effort", &self.reasoning_effort)
            .field("reasoning_summary", &self.reasoning_summary)
            .field("api_key_env", &self.api_key_env)
            .field("extra_header_count", &self.extra_headers.len())
            .field("request_timeout_ms", &self.request_timeout_ms)
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .field("max_retries", &self.max_retries)
            .field("context_window", &self.context_window)
            .field("compaction_budget_tokens", &self.compaction_budget_tokens)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("temperature", &self.temperature)
            .field("top_p", &self.top_p)
            .field("top_k", &self.top_k)
            .field("presence_penalty", &self.presence_penalty)
            .field("frequency_penalty", &self.frequency_penalty)
            .field("seed", &self.seed)
            .field("stop_sequence_count", &self.stop_sequences.len())
            .field("supports_tools", &self.supports_tools)
            .field("supports_reasoning", &self.supports_reasoning)
            .field("supports_images", &self.supports_images)
            .field("parallel_tool_calls", &self.parallel_tool_calls)
            .field("max_parallel_predictions", &self.max_parallel_predictions)
            .field("extra_body_present", &self.extra_body_json.is_some())
            .finish()
    }
}

/// Global defaults for Side Chat provider requests.
///
/// This is deliberately independent from `ModelConfig`: changing Main's
/// provider settings does not implicitly change Side Chat. Side Chat does not
/// inherit Main credentials, headers, tool, image, or generation-policy fields.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SideChatConfig {
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub system_prompt: String,
    pub provider_profile: ProviderProfile,
    pub context_window: u32,
    #[serde(skip)]
    pub window_source: ContextWindowSource,
    pub request_timeout_ms: u64,
    pub connect_timeout_ms: u64,
    pub max_retries: u8,
}

impl Default for SideChatConfig {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_MODEL_BASE_URL.to_string(),
            model: DEFAULT_MODEL_NAME.to_string(),
            api_key_env: None,
            system_prompt: String::new(),
            provider_profile: ProviderProfile::LmStudio,
            context_window: DEFAULT_MODEL_CONTEXT_WINDOW,
            window_source: ContextWindowSource::Unresolved,
            request_timeout_ms: DEFAULT_MODEL_REQUEST_TIMEOUT_MS,
            connect_timeout_ms: 10_000,
            max_retries: DEFAULT_MODEL_MAX_RETRIES,
        }
    }
}

impl std::fmt::Debug for SideChatConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SideChatConfig")
            .field("base_url", &"<redacted provider endpoint>")
            .field("model", &self.model)
            .field("api_key_env", &self.api_key_env)
            .field("system_prompt_chars", &self.system_prompt.chars().count())
            .field("provider_profile", &self.provider_profile)
            .field("context_window", &self.context_window)
            .field("request_timeout_ms", &self.request_timeout_ms)
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

/// An explicit approval-provider connection. Absence preserves the admitted Main connection.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApproveConfig {
    pub base_url: String,
    pub model: String,
    pub provider_profile: ProviderProfile,
    pub api_key_env: Option<String>,
    pub extra_headers: BTreeMap<String, String>,
    pub context_window: u32,
    #[serde(skip)]
    pub window_source: ContextWindowSource,
    pub request_timeout_ms: u64,
    pub connect_timeout_ms: u64,
    pub max_retries: u8,
}

impl ApproveConfig {
    pub(crate) fn from_model(model: &ModelConfig) -> Self {
        Self {
            base_url: model.base_url.clone(),
            model: model.model.clone(),
            provider_profile: model.provider_profile,
            api_key_env: model.api_key_env.clone(),
            extra_headers: model.extra_headers.clone(),
            context_window: model.context_window,
            window_source: model.window_source,
            request_timeout_ms: model.request_timeout_ms,
            connect_timeout_ms: model.connect_timeout_ms,
            max_retries: model.max_retries,
        }
    }
}

impl std::fmt::Debug for ApproveConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ApproveConfig")
            .field("base_url", &"<redacted provider endpoint>")
            .field("model", &self.model)
            .field("provider_profile", &self.provider_profile)
            .field("api_key_env", &self.api_key_env)
            .field("extra_header_count", &self.extra_headers.len())
            .field("context_window", &self.context_window)
            .field("request_timeout_ms", &self.request_timeout_ms)
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartialApproveConfig {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub provider_profile: Option<ProviderProfile>,
    pub api_key_env: Option<Option<String>>,
    pub extra_headers: Option<BTreeMap<String, String>>,
    pub context_window: Option<u32>,
    pub request_timeout_ms: Option<u64>,
    pub connect_timeout_ms: Option<u64>,
    pub max_retries: Option<u8>,
}

impl std::fmt::Debug for PartialApproveConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PartialApproveConfig")
            .field("model", &self.model)
            .field("provider_profile", &self.provider_profile)
            .field("api_key_env", &self.api_key_env)
            .field(
                "extra_header_count",
                &self.extra_headers.as_ref().map(BTreeMap::len),
            )
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    pub overflow_margin_tokens: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiAgentConfig {
    pub enabled: bool,
    pub mode: MultiAgentMode,
    pub max_concurrent_agents: usize,
    pub max_concurrent_model_requests: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionsConfig {
    pub access_mode: AccessMode,
    pub additional_read_roots: Vec<Utf8PathBuf>,
    pub additional_write_roots: Vec<Utf8PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellConfig {
    pub program: Option<Utf8PathBuf>,
    pub family: Option<ShellFamily>,
    pub default_timeout_ms: u64,
    pub max_timeout_ms: u64,
    pub env_allowlist: Vec<String>,
    pub hide_windows: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormatConfig {
    pub default_newline: NewlineStyle,
    pub ensure_trailing_newline: bool,
    pub commands: Vec<FormatterRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstructionConfig {
    pub additional_files: Vec<Utf8PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    pub extra_ignore_globs: Vec<String>,
    pub protected_paths: Vec<Utf8PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectionConfig {
    pub default_max_depth: usize,
    pub default_max_entries_per_dir: usize,
    pub max_extensions_reported: usize,
    pub include_hidden_by_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileGuardConfig {
    pub max_inline_read_bytes: u64,
    pub large_file_warning_bytes: u64,
    pub blocked_read_extensions: Vec<String>,
    pub structured_document_extensions: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DoclingConfig {
    pub enabled: bool,
    pub base_url: String,
    pub timeout_ms: u64,
    pub api_key_env: Option<String>,
    pub headers: BTreeMap<String, String>,
}

impl std::fmt::Debug for DoclingConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DoclingConfig")
            .field("enabled", &self.enabled)
            .field("base_url", &"<redacted Docling endpoint>")
            .field("timeout_ms", &self.timeout_ms)
            .field("api_key_env", &self.api_key_env)
            .field("header_count", &self.headers.len())
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpTransportKind {
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpToolRouteConfig {
    pub name: String,
    pub effect: crate::tool::ToolEffectClass,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServerConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub enabled: bool,
    pub transport: McpTransportKind,
    pub base_url: String,
    pub timeout_ms: u64,
    #[serde(default)]
    pub tool_routes: Vec<McpToolRouteConfig>,
    pub headers: BTreeMap<String, String>,
    /// Explicit moyAI task delegation endpoint; credentials remain local.
    #[serde(default)]
    pub remote_agent: bool,
    /// A public certificate explicitly received from the configured peer.
    #[serde(default)]
    pub trusted_certificate_pem: Option<String>,
}

impl std::fmt::Debug for McpServerConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("McpServerConfig")
            .field("id", &self.id)
            .field("enabled", &self.enabled)
            .field("transport", &self.transport)
            .field("base_url", &"<redacted MCP endpoint>")
            .field("timeout_ms", &self.timeout_ms)
            .field("tool_routes", &self.tool_routes)
            .field("header_count", &self.headers.len())
            .field("remote_agent", &self.remote_agent)
            .field(
                "custom_certificate",
                &self.trusted_certificate_pem.is_some(),
            )
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfig {
    pub enabled: bool,
    pub servers: Vec<McpServerConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutputConfig {
    pub max_lines: usize,
    pub max_bytes: usize,
    pub max_results: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingConfig {
    pub verbosity: LogVerbosity,
    pub json_logs: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedConfig {
    pub model: ModelConfig,
    #[serde(default)]
    pub side_chat: SideChatConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approve: Option<ApproveConfig>,
    pub session: SessionConfig,
    pub multi_agent: MultiAgentConfig,
    pub permissions: PermissionsConfig,
    pub shell: ShellConfig,
    pub format: FormatConfig,
    pub instructions: InstructionConfig,
    pub workspace: WorkspaceConfig,
    pub inspection: InspectionConfig,
    pub file_guard: FileGuardConfig,
    pub docling: DoclingConfig,
    pub mcp: McpConfig,
    #[serde(default)]
    pub device_network: crate::device_network::SharedHubConfig,
    pub tool_output: ToolOutputConfig,
    pub logging: LoggingConfig,
}

impl ResolvedConfig {
    pub fn approve_model(&self) -> ModelConfig {
        let mut model = self.model.clone();
        if let Some(approve) = &self.approve {
            model.base_url = approve.base_url.clone();
            model.model = approve.model.clone();
            model.provider_profile = approve.provider_profile;
            model.api_key_env = approve.api_key_env.clone();
            model.extra_headers = approve.extra_headers.clone();
            model.context_window = approve.context_window;
            model.window_source = approve.window_source;
            model.request_timeout_ms = approve.request_timeout_ms;
            model.connect_timeout_ms = approve.connect_timeout_ms;
            model.max_retries = approve.max_retries;
        }
        model.clear_legacy_generation_settings();
        // Approval requests are tool-free and do not inherit Main's compaction threshold.
        model.compaction_budget_tokens = None;
        model.system_prompt.clear();
        model.supports_tools = false;
        model.supports_images = false;
        model.parallel_tool_calls = false;
        model
    }

    pub(crate) fn approve_runtime_config(&self) -> Self {
        let mut config = self.clone();
        config.model = self.approve_model();
        config
    }

    pub(crate) fn normalize_and_validate_provider_runtime(&mut self) -> Result<(), String> {
        self.model.clear_legacy_generation_settings();
        let model = self.model.model.trim();
        if model.is_empty() {
            return Err("config field `model.model` must not be empty".to_string());
        }
        self.model.model = model.to_string();

        self.model.system_prompt = crate::system_prompt::normalize_user_configured_system_prompt(
            Some(&self.model.system_prompt),
        )
        .map_err(|error| format!("config field `model.system_prompt` {error}"))?
        .unwrap_or_default();

        self.model.api_key_env = canonical_api_key_env_name(self.model.api_key_env.as_deref())
            .map_err(|error| format!("config field `model.api_key_env` {error}"))?;

        if !(1..=MAX_MODEL_REQUEST_TIMEOUT_MS).contains(&self.model.request_timeout_ms) {
            return Err(format!(
                "config field `model.request_timeout_ms` must be between 1 and {MAX_MODEL_REQUEST_TIMEOUT_MS} milliseconds inclusive"
            ));
        }
        if self.model.context_window == 0 {
            return Err(
                "config field `model.context_window` must be greater than zero".to_string(),
            );
        }
        if let Some(budget) = self.model.compaction_budget_tokens {
            let full_limit = crate::llm::model_policy::ContextWindowLimits::resolve(
                self.model.context_window,
                self.session.overflow_margin_tokens,
            )
            .effective_full;
            if budget == 0 || budget > full_limit {
                return Err(format!(
                    "config field `model.compaction_budget_tokens` must be between 1 and the effective input limit ({full_limit}) inclusive"
                ));
            }
        }

        self.side_chat.base_url =
            crate::config::turn::ProviderEndpoint::parse(&self.side_chat.base_url)
                .map_err(|error| format!("config field `side_chat.base_url` {error}"))?
                .as_str()
                .to_string();

        let side_chat_model = self.side_chat.model.trim();
        if side_chat_model.is_empty() {
            return Err("config field `side_chat.model` must not be empty".to_string());
        }
        self.side_chat.model = side_chat_model.to_string();
        self.side_chat.api_key_env = canonical_api_key_env_name(
            self.side_chat
                .api_key_env
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty()),
        )
        .map_err(|error| format!("config field `side_chat.api_key_env` {error}"))?;

        self.side_chat.system_prompt =
            crate::system_prompt::normalize_user_configured_system_prompt(Some(
                &self.side_chat.system_prompt,
            ))
            .map_err(|error| format!("config field `side_chat.system_prompt` {error}"))?
            .unwrap_or_default();

        if !(1..=MAX_MODEL_REQUEST_TIMEOUT_MS).contains(&self.side_chat.request_timeout_ms) {
            return Err(format!(
                "config field `side_chat.request_timeout_ms` must be between 1 and {MAX_MODEL_REQUEST_TIMEOUT_MS} milliseconds inclusive"
            ));
        }
        if self.side_chat.context_window == 0 {
            return Err(
                "config field `side_chat.context_window` must be greater than zero".to_string(),
            );
        }
        if self.side_chat.connect_timeout_ms == 0
            || self.side_chat.connect_timeout_ms > i64::MAX as u64
        {
            return Err(
                "config field `side_chat.connect_timeout_ms` must fit a positive SQLite integer"
                    .to_string(),
            );
        }
        if let Some(approve) = &mut self.approve {
            approve.base_url = crate::config::turn::ProviderEndpoint::parse(&approve.base_url)
                .map_err(|error| format!("config field `approve.base_url` {error}"))?
                .as_str()
                .to_string();
            approve.model = approve.model.trim().to_string();
            if approve.model.is_empty() {
                return Err("config field `approve.model` must not be empty".into());
            }
            approve.api_key_env = canonical_api_key_env_name(
                approve
                    .api_key_env
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty()),
            )
            .map_err(|error| format!("config field `approve.api_key_env` {error}"))?;
            if !(1..=MAX_MODEL_REQUEST_TIMEOUT_MS).contains(&approve.request_timeout_ms) {
                return Err(format!(
                    "config field `approve.request_timeout_ms` must be between 1 and {MAX_MODEL_REQUEST_TIMEOUT_MS} milliseconds inclusive"
                ));
            }
            if approve.context_window == 0 {
                return Err(
                    "config field `approve.context_window` must be greater than zero".into(),
                );
            }
            if approve.connect_timeout_ms == 0 {
                return Err(
                    "config field `approve.connect_timeout_ms` must be greater than zero".into(),
                );
            }
        }
        Ok(())
    }

    pub(crate) fn normalize_and_validate_docling_runtime(&mut self) -> Result<(), String> {
        if !self.docling.enabled {
            return Ok(());
        }
        self.docling.base_url = canonical_docling_base_url(&self.docling.base_url)?;
        Ok(())
    }

    pub(crate) fn normalize_and_validate_mcp_runtime(&mut self) -> Result<(), String> {
        if !self.mcp.enabled {
            return Ok(());
        }
        if self.mcp.servers.len() > 32 {
            return Err("at most 32 MCP connections are supported".into());
        }
        let mut server_ids = std::collections::HashSet::new();
        for (index, server) in self.mcp.servers.iter_mut().enumerate() {
            if server
                .display_name
                .as_ref()
                .is_some_and(|label| label.len() > 512 || label.chars().any(char::is_control))
            {
                return Err(format!(
                    "config field `mcp.servers[{index}].display_name` is invalid"
                ));
            }
            if server.id.trim().is_empty()
                || server.id.len() > 128
                || server.id.chars().any(char::is_control)
                || !server_ids.insert(server.id.clone())
            {
                return Err(format!(
                    "config field `mcp.servers[{index}].id` must be nonempty and unique"
                ));
            }
            if !server.enabled {
                continue;
            }
            if server.timeout_ms == 0 {
                return Err(format!(
                    "config field `mcp.servers[{index}].timeout_ms` must be greater than zero"
                ));
            }
            server.base_url = canonical_mcp_base_url(&server.base_url)
                .map_err(|error| format!("config field `mcp.servers[{index}].base_url` {error}"))?;
            if let Some(pem) = &server.trusted_certificate_pem {
                if !server.base_url.starts_with("https://")
                    || pem.len() > 65536
                    || !valid_mcp_certificate(pem)
                {
                    return Err(format!(
                        "config field `mcp.servers[{index}].trusted_certificate_pem` requires HTTPS and a valid certificate"
                    ));
                }
            }
            if server.remote_agent && !server.base_url.starts_with("https://") {
                let url = reqwest::Url::parse(&server.base_url)
                    .map_err(|_| "invalid remote agent URL")?;
                let local = url.host_str().is_some_and(|host| {
                    host == "localhost"
                        || host
                            .trim_matches(['[', ']'])
                            .parse::<std::net::IpAddr>()
                            .is_ok_and(|ip| ip.is_loopback())
                });
                if !local {
                    return Err("remote agent connections require HTTPS outside loopback".into());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn validate_workspace_boundary_roots(&self) -> Result<(), String> {
        for (field, paths) in [
            (
                "permissions.additional_read_roots",
                self.permissions.additional_read_roots.as_slice(),
            ),
            (
                "permissions.additional_write_roots",
                self.permissions.additional_write_roots.as_slice(),
            ),
            (
                "workspace.protected_paths",
                self.workspace.protected_paths.as_slice(),
            ),
        ] {
            for (index, path) in paths.iter().enumerate() {
                if !path.is_absolute() {
                    return Err(format!(
                        "config field `{field}[{index}]` must be an absolute path; relative path `{path}` has no defined safety boundary"
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Canonicalizes the optional environment-variable name used to resolve a provider API key.
///
/// The grammar intentionally preserves the process-environment subset already accepted at the
/// request boundary: ASCII letters, digits, and underscores. Leading digits remain valid because
/// process environment names are not limited to shell-identifier syntax. Values are trimmed once
/// here so persisted, resumed, and request-scoped provider connections share one identity.
pub fn canonical_api_key_env_name(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let name = raw.trim();
    if name.is_empty()
        || !name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        return Err(
            "must contain only ASCII letters, digits, or underscores and must not be empty"
                .to_string(),
        );
    }
    Ok(Some(name.to_string()))
}

pub(crate) fn canonical_docling_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "config field `docling.base_url` must not be empty when `docling.enabled` is true"
                .to_string(),
        );
    }
    let mut url = reqwest::Url::parse(trimmed)
        .map_err(|_| "config field `docling.base_url` must be a valid absolute URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("config field `docling.base_url` must use http or https".to_string());
    }
    if url.host_str().is_none() {
        return Err("config field `docling.base_url` must include a host".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "config field `docling.base_url` must not contain URL userinfo; configure credentials through `docling.api_key_env` or `docling.headers`"
                .to_string(),
        );
    }
    if url.query().is_some() {
        return Err("config field `docling.base_url` must not contain a query string".to_string());
    }
    if url.fragment().is_some() {
        return Err("config field `docling.base_url` must not contain a fragment".to_string());
    }
    let path = url.path().trim_end_matches('/').to_string();
    url.set_path(if path.is_empty() { "/" } else { &path });
    Ok(url.to_string().trim_end_matches('/').to_string())
}

fn valid_mcp_certificate(pem: &str) -> bool {
    crate::mcp_publish::tls::public_certificate(pem).is_ok()
}

pub(crate) fn canonical_mcp_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("must not be empty for an enabled MCP server".to_string());
    }
    let mut url =
        reqwest::Url::parse(trimmed).map_err(|_| "must be a valid absolute URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("must use http or https".to_string());
    }
    if url.host_str().is_none() {
        return Err("must include a host".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(
            "must not contain URL userinfo; configure credentials through MCP headers".to_string(),
        );
    }
    if url.query().is_some() {
        return Err(
            "must not contain a query string; configure credentials through MCP headers"
                .to_string(),
        );
    }
    if url.fragment().is_some() {
        return Err("must not contain a fragment".to_string());
    }

    let path = url.path().trim_end_matches('/').to_string();
    url.set_path(if path.is_empty() { "/" } else { &path });
    Ok(url.to_string().trim_end_matches('/').to_string())
}

pub(crate) fn validate_optional_provider_float(
    field: &str,
    value: Option<f64>,
) -> Result<(), String> {
    if value.is_some_and(|value| !value.is_finite()) {
        return Err(format!("config field `{field}` must be finite"));
    }
    Ok(())
}

impl Default for ResolvedConfig {
    fn default() -> Self {
        let default_shell_family = if cfg!(windows) {
            ShellFamily::PowerShell
        } else {
            ShellFamily::Bash
        };
        let default_newline = if cfg!(windows) {
            NewlineStyle::Crlf
        } else {
            NewlineStyle::Lf
        };
        let default_shell_env_allowlist = if cfg!(windows) {
            vec![
                "PATH".to_string(),
                "PATHEXT".to_string(),
                "SystemRoot".to_string(),
                "ComSpec".to_string(),
                "USERPROFILE".to_string(),
                "USERNAME".to_string(),
                "COMPUTERNAME".to_string(),
                "LOCALAPPDATA".to_string(),
                "APPDATA".to_string(),
                "HOMEDRIVE".to_string(),
                "HOMEPATH".to_string(),
                "CARGO_HOME".to_string(),
                "RUSTUP_HOME".to_string(),
                "RUSTUP_TOOLCHAIN".to_string(),
                "TMP".to_string(),
                "TEMP".to_string(),
            ]
        } else {
            vec![
                "PATH".to_string(),
                "HOME".to_string(),
                "USER".to_string(),
                "SHELL".to_string(),
                "LANG".to_string(),
                "LC_ALL".to_string(),
                "TMPDIR".to_string(),
                "TMP".to_string(),
                "TEMP".to_string(),
            ]
        };

        Self {
            model: ModelConfig {
                base_url: DEFAULT_MODEL_BASE_URL.to_string(),
                model: DEFAULT_MODEL_NAME.to_string(),
                system_prompt: String::new(),
                provider_profile: ProviderProfile::LmStudio,
                chat_completions_reasoning_parameters: None,
                reasoning_effort: None,
                reasoning_summary: ReasoningSummary::None,
                api_key_env: None,
                extra_headers: BTreeMap::new(),
                request_timeout_ms: DEFAULT_MODEL_REQUEST_TIMEOUT_MS,
                connect_timeout_ms: 10_000,
                max_retries: DEFAULT_MODEL_MAX_RETRIES,
                context_window: DEFAULT_MODEL_CONTEXT_WINDOW,
                window_source: ContextWindowSource::Unresolved,
                compaction_budget_tokens: None,
                max_output_tokens: DEFAULT_MODEL_MAX_OUTPUT_TOKENS,
                temperature: None,
                top_p: None,
                top_k: None,
                presence_penalty: None,
                frequency_penalty: None,
                seed: None,
                stop_sequences: Vec::new(),
                supports_tools: true,
                supports_reasoning: false,
                supports_images: true,
                parallel_tool_calls: true,
                max_parallel_predictions: 1,
                extra_body_json: None,
            },
            side_chat: SideChatConfig::default(),
            approve: None,
            session: SessionConfig {
                overflow_margin_tokens: 1_024,
            },
            multi_agent: MultiAgentConfig {
                enabled: true,
                mode: MultiAgentMode::ExplicitRequestOnly,
                max_concurrent_agents: 4,
                max_concurrent_model_requests: 1,
            },
            permissions: PermissionsConfig {
                access_mode: AccessMode::AutoReview,
                additional_read_roots: Vec::new(),
                additional_write_roots: Vec::new(),
            },
            shell: ShellConfig {
                program: None,
                family: Some(default_shell_family),
                default_timeout_ms: 120_000,
                max_timeout_ms: 600_000,
                env_allowlist: default_shell_env_allowlist,
                hide_windows: cfg!(windows),
            },
            format: FormatConfig {
                default_newline,
                ensure_trailing_newline: true,
                commands: Vec::new(),
            },
            instructions: InstructionConfig {
                additional_files: Vec::new(),
            },
            workspace: WorkspaceConfig {
                extra_ignore_globs: Vec::new(),
                protected_paths: Vec::new(),
            },
            inspection: InspectionConfig {
                default_max_depth: 4,
                default_max_entries_per_dir: 64,
                max_extensions_reported: 32,
                include_hidden_by_default: false,
            },
            file_guard: FileGuardConfig {
                max_inline_read_bytes: 256 * 1024,
                large_file_warning_bytes: 5 * 1024 * 1024,
                blocked_read_extensions: vec![
                    "arrow".to_string(),
                    "bin".to_string(),
                    "ckpt".to_string(),
                    "feather".to_string(),
                    "joblib".to_string(),
                    "npy".to_string(),
                    "npz".to_string(),
                    "onnx".to_string(),
                    "parquet".to_string(),
                    "pkl".to_string(),
                    "pickle".to_string(),
                    "pt".to_string(),
                    "pth".to_string(),
                    "safetensors".to_string(),
                ],
                structured_document_extensions: vec![
                    "docx".to_string(),
                    "pdf".to_string(),
                    "pptx".to_string(),
                    "xlsx".to_string(),
                ],
            },
            docling: DoclingConfig {
                enabled: false,
                base_url: "http://127.0.0.1:8123".to_string(),
                timeout_ms: 120_000,
                api_key_env: None,
                headers: BTreeMap::new(),
            },
            mcp: McpConfig {
                enabled: false,
                servers: vec![McpServerConfig {
                    display_name: None,
                    id: "docling".to_string(),
                    enabled: false,
                    transport: McpTransportKind::Http,
                    base_url: "http://127.0.0.1:8123/mcp".to_string(),
                    timeout_ms: 120_000,
                    tool_routes: Vec::new(),
                    headers: BTreeMap::new(),
                    remote_agent: false,
                    trusted_certificate_pem: None,
                }],
            },
            device_network: crate::device_network::SharedHubConfig::default(),
            tool_output: ToolOutputConfig {
                max_lines: 2_000,
                max_bytes: 50 * 1024,
                max_results: 100,
            },
            logging: LoggingConfig {
                verbosity: LogVerbosity::Info,
                json_logs: false,
            },
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialResolvedConfig {
    pub model: Option<PartialModelConfig>,
    pub side_chat: Option<PartialSideChatConfig>,
    pub approve: Option<PartialApproveConfig>,
    pub session: Option<PartialSessionConfig>,
    pub multi_agent: Option<PartialMultiAgentConfig>,
    pub permissions: Option<PartialPermissionsConfig>,
    pub shell: Option<PartialShellConfig>,
    pub format: Option<PartialFormatConfig>,
    pub instructions: Option<PartialInstructionConfig>,
    pub workspace: Option<PartialWorkspaceConfig>,
    pub inspection: Option<PartialInspectionConfig>,
    pub file_guard: Option<PartialFileGuardConfig>,
    pub docling: Option<PartialDoclingConfig>,
    pub mcp: Option<PartialMcpConfig>,
    pub device_network: Option<crate::device_network::SharedHubConfig>,
    pub tool_output: Option<PartialToolOutputConfig>,
    pub logging: Option<PartialLoggingConfig>,
}

impl PartialResolvedConfig {
    pub(crate) const CURRENT_TOP_LEVEL_SECTIONS: [&'static str; 17] = [
        "model",
        "side_chat",
        "approve",
        "session",
        "multi_agent",
        "permissions",
        "shell",
        "format",
        "instructions",
        "workspace",
        "inspection",
        "file_guard",
        "docling",
        "mcp",
        "device_network",
        "tool_output",
        "logging",
    ];
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialModelConfig {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub system_prompt: Option<String>,
    pub provider_profile: Option<ProviderProfile>,
    /// Deserialize-only compatibility input. Normalize it into `provider_profile` before merge.
    #[serde(skip_serializing)]
    pub(crate) provider_metadata_mode: Option<ProviderMetadataMode>,
    /// Deserialize-only compatibility input. Normalize it into `provider_profile` before merge.
    #[serde(skip_serializing)]
    pub(crate) provider_api_mode: Option<ProviderApiMode>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub chat_completions_reasoning_parameters: Option<ChatCompletionsReasoningParameters>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub reasoning_summary: Option<ReasoningSummary>,
    pub api_key_env: Option<Option<String>>,
    pub extra_headers: Option<BTreeMap<String, String>>,
    pub request_timeout_ms: Option<u64>,
    /// Deserialize-only compatibility input. Normalize it into `request_timeout_ms` before merge.
    #[serde(rename = "stream_idle_timeout_ms", skip_serializing)]
    pub(crate) legacy_stream_idle_timeout_ms: Option<u64>,
    pub connect_timeout_ms: Option<u64>,
    pub max_retries: Option<u8>,
    pub context_window: Option<u32>,
    pub compaction_budget_tokens: Option<u32>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub max_output_tokens: Option<u32>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub temperature: Option<f64>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub top_p: Option<f64>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub top_k: Option<u32>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub presence_penalty: Option<f64>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub frequency_penalty: Option<f64>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub seed: Option<u64>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub stop_sequences: Option<Vec<String>>,
    pub supports_tools: Option<bool>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub supports_reasoning: Option<bool>,
    pub supports_images: Option<bool>,
    pub parallel_tool_calls: Option<bool>,
    pub max_parallel_predictions: Option<u32>,
    /// Deserialize-only compatibility input; provider-host generation policy is authoritative.
    #[serde(skip_serializing)]
    pub extra_body_json: Option<serde_json::Value>,
}

impl std::fmt::Debug for PartialModelConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PartialModelConfig")
            .field(
                "base_url",
                &self
                    .base_url
                    .as_ref()
                    .map(|_| "<redacted provider endpoint>"),
            )
            .field("model", &self.model)
            .field(
                "system_prompt_chars",
                &self
                    .system_prompt
                    .as_ref()
                    .map(|prompt| prompt.chars().count()),
            )
            .field("provider_profile", &self.provider_profile)
            .field("provider_metadata_mode", &self.provider_metadata_mode)
            .field("provider_api_mode", &self.provider_api_mode)
            .field(
                "chat_completions_reasoning_parameters",
                &self.chat_completions_reasoning_parameters,
            )
            .field("reasoning_effort", &self.reasoning_effort)
            .field("reasoning_summary", &self.reasoning_summary)
            .field("api_key_env", &self.api_key_env)
            .field(
                "extra_headers",
                &self
                    .extra_headers
                    .as_ref()
                    .map(|headers| format!("<redacted; {} entries>", headers.len())),
            )
            .field("request_timeout_ms", &self.request_timeout_ms)
            .field(
                "legacy_stream_idle_timeout_ms",
                &self.legacy_stream_idle_timeout_ms,
            )
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .field("max_retries", &self.max_retries)
            .field("context_window", &self.context_window)
            .field("compaction_budget_tokens", &self.compaction_budget_tokens)
            .field("max_output_tokens", &self.max_output_tokens)
            .field("temperature", &self.temperature)
            .field("top_p", &self.top_p)
            .field("top_k", &self.top_k)
            .field("presence_penalty", &self.presence_penalty)
            .field("frequency_penalty", &self.frequency_penalty)
            .field("seed", &self.seed)
            .field(
                "stop_sequence_count",
                &self.stop_sequences.as_ref().map(Vec::len),
            )
            .field("supports_tools", &self.supports_tools)
            .field("supports_reasoning", &self.supports_reasoning)
            .field("supports_images", &self.supports_images)
            .field("parallel_tool_calls", &self.parallel_tool_calls)
            .field("max_parallel_predictions", &self.max_parallel_predictions)
            .field("extra_body_present", &self.extra_body_json.is_some())
            .finish()
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialSideChatConfig {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key_env: Option<Option<String>>,
    pub system_prompt: Option<String>,
    pub provider_profile: Option<ProviderProfile>,
    pub context_window: Option<u32>,
    pub request_timeout_ms: Option<u64>,
    pub connect_timeout_ms: Option<u64>,
    pub max_retries: Option<u8>,
}

impl std::fmt::Debug for PartialSideChatConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PartialSideChatConfig")
            .field(
                "base_url",
                &self
                    .base_url
                    .as_ref()
                    .map(|_| "<redacted provider endpoint>"),
            )
            .field("model", &self.model)
            .field("api_key_env", &self.api_key_env)
            .field(
                "system_prompt_chars",
                &self
                    .system_prompt
                    .as_ref()
                    .map(|prompt| prompt.chars().count()),
            )
            .field("provider_profile", &self.provider_profile)
            .field("context_window", &self.context_window)
            .field("request_timeout_ms", &self.request_timeout_ms)
            .field("connect_timeout_ms", &self.connect_timeout_ms)
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialSessionConfig {
    pub overflow_margin_tokens: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialMultiAgentConfig {
    pub enabled: Option<bool>,
    pub mode: Option<MultiAgentMode>,
    pub max_concurrent_agents: Option<usize>,
    pub max_concurrent_model_requests: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialPermissionsConfig {
    pub access_mode: Option<AccessMode>,
    pub additional_read_roots: Option<Vec<Utf8PathBuf>>,
    pub additional_write_roots: Option<Vec<Utf8PathBuf>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialShellConfig {
    pub program: Option<Option<Utf8PathBuf>>,
    pub family: Option<Option<ShellFamily>>,
    pub default_timeout_ms: Option<u64>,
    pub max_timeout_ms: Option<u64>,
    pub env_allowlist: Option<Vec<String>>,
    pub hide_windows: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialFormatConfig {
    pub default_newline: Option<NewlineStyle>,
    pub ensure_trailing_newline: Option<bool>,
    pub commands: Option<Vec<FormatterRule>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialInstructionConfig {
    pub additional_files: Option<Vec<Utf8PathBuf>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialWorkspaceConfig {
    pub extra_ignore_globs: Option<Vec<String>>,
    pub protected_paths: Option<Vec<Utf8PathBuf>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialInspectionConfig {
    pub default_max_depth: Option<usize>,
    pub default_max_entries_per_dir: Option<usize>,
    pub max_extensions_reported: Option<usize>,
    pub include_hidden_by_default: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialFileGuardConfig {
    pub max_inline_read_bytes: Option<u64>,
    pub large_file_warning_bytes: Option<u64>,
    pub blocked_read_extensions: Option<Vec<String>>,
    pub structured_document_extensions: Option<Vec<String>>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialDoclingConfig {
    pub enabled: Option<bool>,
    pub base_url: Option<String>,
    pub timeout_ms: Option<u64>,
    pub api_key_env: Option<Option<String>>,
    pub headers: Option<BTreeMap<String, String>>,
}

impl std::fmt::Debug for PartialDoclingConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PartialDoclingConfig")
            .field("enabled", &self.enabled)
            .field(
                "base_url",
                &self
                    .base_url
                    .as_ref()
                    .map(|_| "<redacted Docling endpoint>"),
            )
            .field("timeout_ms", &self.timeout_ms)
            .field("api_key_env", &self.api_key_env)
            .field("header_count", &self.headers.as_ref().map(BTreeMap::len))
            .finish()
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialMcpConfig {
    pub enabled: Option<bool>,
    pub servers: Option<Vec<McpServerConfig>>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialToolOutputConfig {
    pub max_lines: Option<usize>,
    pub max_bytes: Option<usize>,
    pub max_results: Option<usize>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PartialLoggingConfig {
    pub verbosity: Option<LogVerbosity>,
    pub json_logs: Option<bool>,
}

#[cfg(test)]
mod config_contract_tests {
    use super::{
        AccessMode, McpServerConfig, PartialDoclingConfig, PartialMcpConfig, PartialModelConfig,
        PartialResolvedConfig, PartialSideChatConfig, ResolvedConfig, canonical_api_key_env_name,
    };
    use crate::tool::ToolEffectClass;

    #[test]
    fn compaction_budget_validates_against_the_current_effective_input_limit() {
        for (context_window, budget, valid) in [
            (131_072, None, true),
            (131_072, Some(98_304), true),
            (131_072, Some(124_518), true),
            (131_072, Some(124_519), false),
            (131_072, Some(0), false),
            (8_192, Some(7_782), true),
            (8_192, Some(7_783), false),
        ] {
            let mut config = ResolvedConfig::default();
            config.model.context_window = context_window;
            config.model.compaction_budget_tokens = budget;
            let result = config.normalize_and_validate_provider_runtime();
            assert_eq!(result.is_ok(), valid, "{context_window}, {budget:?}");
            if let Err(error) = result {
                assert!(error.contains("model.compaction_budget_tokens"));
            }
        }

        let legacy = serde_json::to_value(ResolvedConfig::default().model).unwrap();
        assert!(legacy.get("compaction_budget_tokens").is_none());
        let decoded: super::ModelConfig = serde_json::from_value(legacy).unwrap();
        assert_eq!(decoded.compaction_budget_tokens, None);
    }

    #[test]
    fn approval_runtime_does_not_inherit_the_main_compaction_budget() {
        let mut config = ResolvedConfig::default();
        config.model.compaction_budget_tokens = Some(98_304);
        assert_eq!(config.approve_model().compaction_budget_tokens, None);
        let mut approve = super::ApproveConfig::from_model(&config.model);
        approve.context_window = 32_768;
        config.approve = Some(approve);
        let mut runtime = config.approve_runtime_config();
        runtime.normalize_and_validate_provider_runtime().unwrap();
        assert_eq!(runtime.model.context_window, 32_768);
        assert_eq!(runtime.model.compaction_budget_tokens, None);
        assert_eq!(config.model.compaction_budget_tokens, Some(98_304));
    }

    #[test]
    fn forward_compatible_top_level_section_inventory_matches_the_current_schema() {
        let complete_section_inventory = PartialResolvedConfig {
            model: Some(Default::default()),
            side_chat: Some(Default::default()),
            approve: Some(Default::default()),
            session: Some(Default::default()),
            multi_agent: Some(Default::default()),
            permissions: Some(Default::default()),
            shell: Some(Default::default()),
            format: Some(Default::default()),
            instructions: Some(Default::default()),
            workspace: Some(Default::default()),
            inspection: Some(Default::default()),
            file_guard: Some(Default::default()),
            docling: Some(Default::default()),
            mcp: Some(Default::default()),
            device_network: Some(Default::default()),
            tool_output: Some(Default::default()),
            logging: Some(Default::default()),
        };
        let serialized = toml::Value::try_from(complete_section_inventory)
            .expect("serialize complete current section inventory");
        let mut actual = serialized
            .as_table()
            .expect("config root table")
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let mut expected = PartialResolvedConfig::CURRENT_TOP_LEVEL_SECTIONS.to_vec();
        actual.sort_unstable();
        expected.sort_unstable();

        assert_eq!(actual, expected);
    }

    #[test]
    fn approval_connection_is_legacy_main_until_explicit_then_independent() {
        let mut original = ResolvedConfig::default();
        original.model.model = "main-one".into();
        original.model.base_url = "https://main.example.test/v1".into();
        original.model.provider_profile = crate::config::ProviderProfile::OpenAiResponses;
        original.model.api_key_env = Some("MAIN_KEY".into());
        assert!(original.approve.is_none());
        assert_eq!(original.approve_model().model, "main-one");
        let selected = crate::config::merge::apply_patch(
            original.clone(),
            PartialResolvedConfig {
                approve: Some(super::PartialApproveConfig {
                    model: Some("fast-review".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        let captured = selected.approve.as_ref().unwrap().clone();
        assert_eq!(captured.base_url, original.model.base_url);
        assert_eq!(captured.api_key_env, original.model.api_key_env);
        let changed = crate::config::merge::apply_patch(
            selected,
            PartialResolvedConfig {
                model: Some(super::PartialModelConfig {
                    base_url: Some("https://new-main.example.test/v1".into()),
                    model: Some("main-two".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        assert_eq!(changed.approve.as_ref(), Some(&captured));
        assert_eq!(changed.approve_model().model, "fast-review");
        assert!(!changed.approve_model().supports_tools);
        assert!(!changed.approve_model().supports_images);
    }

    #[test]
    fn approval_validation_and_debug_use_the_provider_secret_boundary() {
        let mut config = ResolvedConfig::default();
        let mut approve = super::ApproveConfig::from_model(&config.model);
        approve.model = "  fast-review  ".into();
        approve.base_url = " https://approve.example.test/v1/ ".into();
        approve.api_key_env = Some("  APPROVE_KEY  ".into());
        approve
            .extra_headers
            .insert("authorization".into(), "private-test-header".into());
        config.approve = Some(approve);
        config.normalize_and_validate_provider_runtime().unwrap();
        assert_eq!(
            config.approve.as_ref().unwrap().base_url,
            "https://approve.example.test/v1"
        );
        assert_eq!(config.approve.as_ref().unwrap().model, "fast-review");
        assert_eq!(
            config.approve.as_ref().unwrap().api_key_env.as_deref(),
            Some("APPROVE_KEY")
        );
        let debug = format!("{config:?}");
        assert!(!debug.contains("private-test-header"));
        assert!(!debug.contains("approve.example.test"));
        for field in ["model", "context", "timeout", "connect", "key", "endpoint"] {
            let mut invalid = config.clone();
            let approval = invalid.approve.as_mut().unwrap();
            match field {
                "model" => approval.model = " ".into(),
                "context" => approval.context_window = 0,
                "timeout" => approval.request_timeout_ms = 0,
                "connect" => approval.connect_timeout_ms = 0,
                "key" => approval.api_key_env = Some("INVALID-KEY".into()),
                _ => {
                    approval.base_url =
                        "https://user:private-test-password@approve.example.test/v1".into()
                }
            }
            let error = invalid
                .normalize_and_validate_provider_runtime()
                .unwrap_err();
            assert!(error.contains("approve."));
            assert!(!error.contains("private-test-password"));
        }
    }

    #[test]
    fn access_modes_keep_canonical_keys_labels_and_two_state_order() {
        let modes = [AccessMode::AutoReview, AccessMode::FullAccess];
        assert_eq!(
            modes.map(AccessMode::as_str),
            ["auto_review", "full_access"]
        );
        assert_eq!(
            modes.map(AccessMode::label),
            ["Approve for me", "Full access"]
        );
        assert_eq!(
            modes.map(AccessMode::next),
            [AccessMode::FullAccess, AccessMode::AutoReview,]
        );
        assert_eq!(
            modes.map(|mode| serde_json::to_string(&mode).expect("access mode wire key")),
            ["\"auto_review\"", "\"full_access\""]
        );
        for mode in modes {
            let config = toml::from_str::<PartialResolvedConfig>(&format!(
                "[permissions]\naccess_mode = \"{}\"\n",
                mode.as_str()
            ))
            .expect("canonical config access mode");
            assert_eq!(
                config
                    .permissions
                    .and_then(|permissions| permissions.access_mode),
                Some(mode)
            );
        }
    }

    #[test]
    fn access_mode_legacy_aliases_resolve_to_their_current_variants() {
        for (value, expected) in [
            ("default", AccessMode::AutoReview),
            ("normal", AccessMode::AutoReview),
            ("auto-review", AccessMode::AutoReview),
            ("autoreview", AccessMode::AutoReview),
            ("auto", AccessMode::AutoReview),
            ("full-access", AccessMode::FullAccess),
            ("full", AccessMode::FullAccess),
        ] {
            assert_eq!(AccessMode::parse(value), Some(expected));
            let config = toml::from_str::<PartialResolvedConfig>(&format!(
                "[permissions]\naccess_mode = \"{value}\"\n"
            ))
            .expect("legacy config alias");
            assert_eq!(
                config
                    .permissions
                    .and_then(|permissions| permissions.access_mode),
                Some(expected)
            );
        }
    }

    #[test]
    fn provider_api_key_environment_name_has_one_canonical_grammar() {
        assert_eq!(
            canonical_api_key_env_name(Some("  PROVIDER_KEY_1  ")).expect("canonical env name"),
            Some("PROVIDER_KEY_1".to_string())
        );
        assert_eq!(
            canonical_api_key_env_name(Some("1_PROVIDER_KEY")).expect("process env name"),
            Some("1_PROVIDER_KEY".to_string())
        );
        assert_eq!(
            canonical_api_key_env_name(None).expect("optional env name"),
            None
        );
        for invalid in ["", "   ", "INVALID-NAME", "KEY.NAME", "KEY NAME"] {
            assert!(
                canonical_api_key_env_name(Some(invalid)).is_err(),
                "{invalid:?}"
            );
        }

        let mut config = ResolvedConfig::default();
        config.model.api_key_env = Some("  PROVIDER_KEY_1  ".to_string());
        config
            .normalize_and_validate_provider_runtime()
            .expect("resolved provider connection");
        assert_eq!(config.model.api_key_env.as_deref(), Some("PROVIDER_KEY_1"));

        config.model.api_key_env = Some("INVALID-NAME".to_string());
        let error = config
            .normalize_and_validate_provider_runtime()
            .expect_err("invalid provider env name");
        assert!(error.contains("model.api_key_env"), "{error}");
    }

    #[test]
    fn main_system_prompt_is_trimmed_and_bounded_by_unicode_characters() {
        let mut config = ResolvedConfig::default();
        config.model.system_prompt = "  first\n  second  ".to_string();
        config
            .normalize_and_validate_provider_runtime()
            .expect("valid main system prompt");
        assert_eq!(config.model.system_prompt, "first\n  second");

        config.model.system_prompt =
            "界".repeat(crate::system_prompt::MAX_USER_CONFIGURED_SYSTEM_PROMPT_CHARS + 1);
        let error = config
            .normalize_and_validate_provider_runtime()
            .expect_err("oversized main system prompt");
        assert!(error.contains("model.system_prompt"), "{error}");
        assert!(
            error.contains(
                &crate::system_prompt::MAX_USER_CONFIGURED_SYSTEM_PROMPT_CHARS.to_string()
            ),
            "{error}"
        );
    }

    #[test]
    fn side_chat_defaults_are_independent_and_provider_inputs_are_normalized() {
        let defaults = ResolvedConfig::default();
        assert_eq!(defaults.side_chat.api_key_env, None);
        assert_eq!(defaults.side_chat.base_url, defaults.model.base_url);
        assert_eq!(defaults.side_chat.model, defaults.model.model);
        assert_eq!(
            defaults.side_chat.system_prompt,
            defaults.model.system_prompt
        );
        assert_eq!(
            defaults.side_chat.provider_profile,
            defaults.model.provider_profile
        );
        assert_eq!(
            defaults.side_chat.context_window,
            defaults.model.context_window
        );
        assert_eq!(
            defaults.side_chat.request_timeout_ms,
            defaults.model.request_timeout_ms
        );
        assert_eq!(
            defaults.side_chat.connect_timeout_ms,
            defaults.model.connect_timeout_ms
        );
        assert_eq!(defaults.side_chat.max_retries, defaults.model.max_retries);

        let mut config = defaults;
        config.model.model = "main-only-change".to_string();
        config.model.api_key_env = Some("MAIN_KEY".to_string());
        config.side_chat.base_url = " https://side.example.test/v1/ ".to_string();
        config.side_chat.model = "  side-model  ".to_string();
        config.side_chat.system_prompt = "  first\n  second  ".to_string();
        config
            .normalize_and_validate_provider_runtime()
            .expect("valid independent Side Chat config");

        assert_eq!(config.side_chat.base_url, "https://side.example.test/v1");
        assert_eq!(config.side_chat.model, "side-model");
        assert_eq!(config.side_chat.system_prompt, "first\n  second");
        assert_ne!(config.side_chat.model, config.model.model);
        assert_eq!(config.side_chat.api_key_env, None);
    }

    #[test]
    fn side_chat_api_key_reference_is_explicit_and_uses_shared_name_validation() {
        let mut config = ResolvedConfig::default();
        config.model.api_key_env = Some("PROVIDER_KEY".to_string());
        config.side_chat.api_key_env = Some("  PROVIDER_KEY  ".to_string());
        config
            .normalize_and_validate_provider_runtime()
            .expect("explicit sharing of the same environment reference");
        assert_eq!(
            config.side_chat.api_key_env.as_deref(),
            Some("PROVIDER_KEY")
        );

        config.side_chat.api_key_env = Some(" \t ".to_string());
        config
            .normalize_and_validate_provider_runtime()
            .expect("blank Side reference clears it");
        assert_eq!(config.side_chat.api_key_env, None);
        assert_eq!(config.model.api_key_env.as_deref(), Some("PROVIDER_KEY"));

        config.side_chat.api_key_env = Some("INVALID-NAME".to_string());
        let error = config
            .normalize_and_validate_provider_runtime()
            .expect_err("invalid Side environment name");
        assert!(error.contains("side_chat.api_key_env"), "{error}");
    }

    #[test]
    fn side_chat_system_prompt_uses_the_shared_unicode_character_limit() {
        let prompt_secret =
            "界".repeat(crate::system_prompt::MAX_USER_CONFIGURED_SYSTEM_PROMPT_CHARS + 1);
        let mut config = ResolvedConfig::default();
        config.side_chat.system_prompt = prompt_secret.clone();

        let error = config
            .normalize_and_validate_provider_runtime()
            .expect_err("oversized Side Chat prompt");
        assert!(error.contains("side_chat.system_prompt"), "{error}");
        assert!(
            error.contains(
                &crate::system_prompt::MAX_USER_CONFIGURED_SYSTEM_PROMPT_CHARS.to_string()
            ),
            "{error}"
        );

        let debug = format!("{:?}", config.side_chat);
        assert!(!debug.contains(&prompt_secret));
        assert!(debug.contains("system_prompt_chars"));

        let partial = PartialSideChatConfig {
            base_url: Some("https://user:endpoint-secret@side.example.test/v1".to_string()),
            system_prompt: Some(prompt_secret.clone()),
            ..PartialSideChatConfig::default()
        };
        let partial_debug = format!("{partial:?}");
        assert!(!partial_debug.contains(&prompt_secret));
        assert!(!partial_debug.contains("endpoint-secret"));
        assert!(partial_debug.contains("system_prompt_chars"));
    }

    #[test]
    fn side_chat_connect_timeout_matches_the_durable_binding_range() {
        for invalid in [0, i64::MAX as u64 + 1] {
            let mut config = ResolvedConfig::default();
            config.side_chat.connect_timeout_ms = invalid;

            let error = config
                .normalize_and_validate_provider_runtime()
                .expect_err("invalid Side Chat connect timeout");
            assert!(error.contains("side_chat.connect_timeout_ms"), "{error}");
            assert!(error.contains("positive SQLite integer"), "{error}");
        }
    }

    #[test]
    fn provider_config_debug_omits_endpoint_and_header_secrets() {
        let prompt_secret = "main-system-prompt-secret";
        let mut config = ResolvedConfig::default();
        config.model.system_prompt = prompt_secret.to_string();
        config.model.base_url =
            "https://user:endpoint-secret@provider.example/v1?api_key=query-secret".to_string();
        config.model.extra_headers.insert(
            "authorization".to_string(),
            "Bearer header-secret".to_string(),
        );
        let partial = PartialModelConfig {
            base_url: Some(config.model.base_url.clone()),
            system_prompt: Some(config.model.system_prompt.clone()),
            extra_headers: Some(config.model.extra_headers.clone()),
            ..PartialModelConfig::default()
        };

        for debug in [format!("{:?}", config.model), format!("{partial:?}")] {
            assert!(!debug.contains("endpoint-secret"));
            assert!(!debug.contains("query-secret"));
            assert!(!debug.contains("header-secret"));
            assert!(!debug.contains(prompt_secret));
            assert!(debug.contains("system_prompt_chars"));
        }
    }

    #[test]
    fn current_session_override_round_trips_strictly() {
        let session =
            toml::from_str::<PartialResolvedConfig>("[session]\noverflow_margin_tokens = 2048\n")
                .expect("current session override is accepted");
        assert_eq!(
            session
                .session
                .and_then(|session| session.overflow_margin_tokens),
            Some(2048)
        );
    }

    #[test]
    fn every_partial_config_boundary_rejects_unknown_or_retired_keys() {
        for (input, field) in [
            ("[agent]\nretired = true\n", "agent"),
            ("[model]\nprompt_profile = \"auto\"\n", "prompt_profile"),
            ("[side_chat]\nextra_headers = {}\n", "extra_headers"),
            ("[side_chat]\nsupports_tools = true\n", "supports_tools"),
            ("[side_chat]\nsupports_images = true\n", "supports_images"),
            ("[session]\nmax_steps_per_turn = 8\n", "max_steps_per_turn"),
            ("[multi_agent]\nmax_depth = 2\n", "max_depth"),
            ("[permissions]\nallow_all = true\n", "allow_all"),
            ("[shell]\ntimeout = 1\n", "timeout"),
            ("[format]\nformatter = \"rustfmt\"\n", "formatter"),
            ("[instructions]\nfiles = []\n", "files"),
            ("[workspace]\nignore = []\n", "ignore"),
            ("[inspection]\nmax_depth = 2\n", "max_depth"),
            ("[file_guard]\ninline_limit = 1\n", "inline_limit"),
            ("[docling]\nurl = \"http://invalid\"\n", "url"),
            ("[mcp]\nroute_allowlist = []\n", "route_allowlist"),
            ("[tool_output]\nmax_chars = 1\n", "max_chars"),
            ("[logging]\nlevel = \"info\"\n", "level"),
        ] {
            let error = toml::from_str::<PartialResolvedConfig>(input)
                .expect_err("unknown config key must fail closed");
            assert!(
                error.to_string().contains(field),
                "error `{error}` did not identify `{field}`"
            );
        }
    }

    #[test]
    fn mcp_routes_require_typed_effects_and_reject_retired_allowlists() {
        let server = toml::from_str::<McpServerConfig>(
            r#"
id = "fixture"
enabled = true
transport = "http"
base_url = "http://127.0.0.1:8123/mcp"
timeout_ms = 1000
headers = {}

[[tool_routes]]
name = "inspect"
effect = "read"
"#,
        )
        .expect("typed MCP route");
        assert_eq!(server.tool_routes[0].effect, ToolEffectClass::Read);

        let retired = toml::from_str::<McpServerConfig>(
            r#"
id = "fixture"
enabled = true
transport = "http"
base_url = "http://127.0.0.1:8123/mcp"
timeout_ms = 1000
tool_allowlist = ["inspect"]
headers = {}
"#,
        );
        assert!(retired.is_err());
    }

    #[test]
    fn enabled_mcp_servers_use_canonical_http_origins_and_reject_url_credentials() {
        let mut config = ResolvedConfig::default();
        config.mcp.enabled = true;
        config.mcp.servers[0].enabled = true;
        config.mcp.servers[0].base_url = "  http://127.0.0.1:8123/mcp/  ".to_string();
        config
            .normalize_and_validate_mcp_runtime()
            .expect("canonical MCP endpoint");
        assert_eq!(config.mcp.servers[0].base_url, "http://127.0.0.1:8123/mcp");

        for invalid in [
            "ftp://127.0.0.1/mcp",
            "http://user:do-not-disclose@127.0.0.1/mcp",
            "http://127.0.0.1/mcp#fragment",
            "relative/mcp",
            " ",
        ] {
            config.mcp.servers[0].base_url = invalid.to_string();
            let error = config
                .normalize_and_validate_mcp_runtime()
                .expect_err("invalid MCP endpoint must fail closed");
            assert!(error.contains("mcp.servers[0].base_url"));
            assert!(!error.contains("do-not-disclose"));
        }

        config.mcp.servers[0].base_url = "http://127.0.0.1/mcp".to_string();
        config.mcp.servers[0].timeout_ms = 0;
        let error = config
            .normalize_and_validate_mcp_runtime()
            .expect_err("zero MCP operation deadline must fail closed");
        assert!(error.contains("mcp.servers[0].timeout_ms"));
    }

    #[test]
    fn mcp_peer_identity_is_unique_even_when_one_duplicate_is_disabled() {
        let mut config = ResolvedConfig::default();
        config.mcp.enabled = true;
        let mut peer = config.mcp.servers[0].clone();
        peer.enabled = true;
        peer.base_url = "http://127.0.0.1:8123/mcp".into();
        config.mcp.servers.push(peer);
        assert!(config.normalize_and_validate_mcp_runtime().is_err());
        config.mcp.servers[1].id = "WinB".into();
        config.normalize_and_validate_mcp_runtime().unwrap();
        let second = config.mcp.servers[1].clone();
        for index in 2..33 {
            let mut peer = second.clone();
            peer.id = format!("peer-{index}");
            config.mcp.servers.push(peer);
        }
        assert!(config.normalize_and_validate_mcp_runtime().is_err());
    }

    #[test]
    fn remote_agent_lan_requires_tls_without_restricting_legacy_http_tools() {
        let mut config = ResolvedConfig::default();
        config.mcp.enabled = true;
        config.mcp.servers[0].enabled = true;
        config.mcp.servers[0].remote_agent = true;
        for url in [
            "http://127.0.0.1:8123/mcp",
            "http://[::1]:8123/mcp",
            "https://192.0.2.2:8123/mcp",
        ] {
            config.mcp.servers[0].base_url = url.into();
            config.normalize_and_validate_mcp_runtime().unwrap();
        }
        config.mcp.servers[0].base_url = "http://192.0.2.2:8123/mcp".into();
        assert!(config.normalize_and_validate_mcp_runtime().is_err());
        config.mcp.servers[0].remote_agent = false;
        config.normalize_and_validate_mcp_runtime().unwrap();
        config.mcp.servers[0].base_url = "https://192.0.2.2:8123/mcp".into();
        config.mcp.servers[0].trusted_certificate_pem = Some("not-a-certificate-secret".into());
        let error = config.normalize_and_validate_mcp_runtime().unwrap_err();
        assert!(!error.contains("not-a-certificate-secret"));
    }

    #[test]
    fn mcp_public_certificate_trust_accepts_one_certificate_without_private_material() {
        let pair = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let certificate = pair.cert.pem();
        let key = pair.signing_key.serialize_pem();
        let mut config = ResolvedConfig::default();
        config.mcp.enabled = true;
        config.mcp.servers[0].enabled = true;
        config.mcp.servers[0].base_url = "https://127.0.0.1:7332/mcp".into();
        for remote_agent in [false, true] {
            config.mcp.servers[0].remote_agent = remote_agent;
            config.mcp.servers[0].trusted_certificate_pem = Some(format!("\n{certificate}\n"));
            config.normalize_and_validate_mcp_runtime().unwrap();
            for invalid in [
                format!("{certificate}\n{key}"),
                format!("{key}\n{certificate}"),
                format!("{certificate}\n{certificate}"),
                "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----".into(),
            ] {
                config.mcp.servers[0].trusted_certificate_pem = Some(invalid);
                let error = config.normalize_and_validate_mcp_runtime().unwrap_err();
                assert!(!error.contains("PRIVATE KEY"));
                assert!(!error.contains(&key));
            }
        }
    }

    #[test]
    fn enabled_mcp_query_tokens_are_rejected_without_disclosure() {
        const QUERY_TOKEN: &str = "mcp-query-token-must-not-be-disclosed";

        let mut config = ResolvedConfig::default();
        config.mcp.enabled = true;
        config.mcp.servers[0].enabled = true;
        config.mcp.servers[0].base_url =
            format!("https://mcp.example.test/rpc?access_token={QUERY_TOKEN}");

        let error = config
            .normalize_and_validate_mcp_runtime()
            .expect_err("MCP query tokens must fail config admission");

        assert!(error.contains("mcp.servers[0].base_url"));
        assert!(error.contains("query string"));
        assert!(!error.contains(QUERY_TOKEN));
    }

    #[test]
    fn config_debug_omits_request_headers_bodies_and_disabled_endpoint_drafts() {
        let secrets = [
            "model-header-super-secret",
            "model-body-super-secret",
            "docling-header-super-secret",
            "docling-url-super-secret",
            "mcp-header-super-secret",
            "mcp-url-super-secret",
        ];
        let mut config = ResolvedConfig::default();
        config
            .model
            .extra_headers
            .insert("Authorization".to_string(), secrets[0].to_string());
        config.model.extra_body_json = Some(serde_json::json!({"token": secrets[1]}));
        config.docling.base_url = format!("https://{}@docling.invalid", secrets[3]);
        config
            .docling
            .headers
            .insert("Authorization".to_string(), secrets[2].to_string());
        config.mcp.servers[0].base_url = format!("https://{}@mcp.invalid", secrets[5]);
        config.mcp.servers[0]
            .headers
            .insert("Authorization".to_string(), secrets[4].to_string());

        let resolved_debug = format!("{config:?}");
        let partial = PartialResolvedConfig {
            model: Some(PartialModelConfig {
                extra_headers: Some(config.model.extra_headers.clone()),
                extra_body_json: config.model.extra_body_json.clone(),
                ..PartialModelConfig::default()
            }),
            docling: Some(PartialDoclingConfig {
                base_url: Some(config.docling.base_url.clone()),
                headers: Some(config.docling.headers.clone()),
                ..PartialDoclingConfig::default()
            }),
            mcp: Some(PartialMcpConfig {
                servers: Some(config.mcp.servers.clone()),
                ..PartialMcpConfig::default()
            }),
            ..PartialResolvedConfig::default()
        };
        let partial_debug = format!("{partial:?}");

        for secret in secrets {
            assert!(
                !resolved_debug.contains(secret),
                "resolved Debug leaked {secret}"
            );
            assert!(
                !partial_debug.contains(secret),
                "partial Debug leaked {secret}"
            );
        }
        assert!(resolved_debug.contains("extra_header_count"));
        assert!(resolved_debug.contains("extra_body_present"));
        assert!(resolved_debug.contains("header_count"));
    }
}

#[cfg(test)]
mod reasoning_contract_tests {
    use super::{
        ChatCompletionsReasoningParameters, ProviderApiMode, ProviderMetadataMode, ProviderProfile,
        ProviderReasoningCapability, ReasoningEffort, ReasoningSummary,
    };

    #[test]
    fn reasoning_effort_uses_provider_wire_strings_and_preserves_future_values() {
        for (wire, expected) in [
            ("none", ReasoningEffort::None),
            ("minimal", ReasoningEffort::Minimal),
            ("low", ReasoningEffort::Low),
            ("medium", ReasoningEffort::Medium),
            ("high", ReasoningEffort::High),
            ("xhigh", ReasoningEffort::XHigh),
            ("max", ReasoningEffort::Max),
            ("ultra", ReasoningEffort::Ultra),
            (
                "provider_future_effort",
                ReasoningEffort::Custom("provider_future_effort".to_string()),
            ),
        ] {
            let parsed = serde_json::from_str::<ReasoningEffort>(&format!("\"{wire}\""))
                .expect("reasoning effort");
            assert_eq!(parsed, expected);
            assert_eq!(
                serde_json::to_string(&parsed).expect("wire effort"),
                format!("\"{wire}\"")
            );
        }
        assert!(serde_json::from_str::<ReasoningEffort>("\"\"").is_err());
    }

    #[test]
    fn provider_api_mode_is_explicit_and_legacy_auto_normalizes_one_way() {
        assert_eq!(ProviderApiMode::default(), ProviderApiMode::Responses);
        assert_eq!(
            serde_json::from_str::<ProviderApiMode>("\"auto\"").expect("legacy auto normalization"),
            ProviderApiMode::Responses
        );
        assert_eq!(
            serde_json::to_string(&ProviderApiMode::Responses).expect("explicit wire mode"),
            "\"responses\""
        );
    }

    #[test]
    fn provider_profile_owns_the_complete_legacy_transport_matrix() {
        for (profile, key, metadata, api) in [
            (
                ProviderProfile::LmStudio,
                "lm_studio",
                ProviderMetadataMode::LmStudioNativeRequired,
                ProviderApiMode::Responses,
            ),
            (
                ProviderProfile::OpenAiCompatible,
                "openai_compatible",
                ProviderMetadataMode::OpenAiCompatibleOnly,
                ProviderApiMode::ChatCompletions,
            ),
            (
                ProviderProfile::OpenAiResponses,
                "openai_responses",
                ProviderMetadataMode::OpenAiCompatibleOnly,
                ProviderApiMode::Responses,
            ),
            (
                ProviderProfile::LmStudioChatCompletions,
                "lm_studio_chat_completions",
                ProviderMetadataMode::LmStudioNativeRequired,
                ProviderApiMode::ChatCompletions,
            ),
        ] {
            assert_eq!(profile.as_str(), key);
            assert_eq!(ProviderProfile::parse(key), Some(profile));
            assert_eq!(profile.metadata_mode(), metadata);
            assert_eq!(profile.api_mode(), api);
            assert_eq!(ProviderProfile::from_legacy_modes(metadata, api), profile);
            assert_eq!(
                serde_json::to_string(&profile).expect("profile wire serialization"),
                format!("\"{key}\"")
            );
            assert_eq!(
                serde_json::from_str::<ProviderProfile>(&format!("\"{key}\""))
                    .expect("profile wire key"),
                profile
            );
        }
    }

    #[test]
    fn provider_reasoning_capability_describes_responses_state_support() {
        let effort_only = ProviderReasoningCapability::ChatCompletions {
            parameters: ChatCompletionsReasoningParameters::EffortOnly,
        };
        let effort_and_summary = ProviderReasoningCapability::ChatCompletions {
            parameters: ChatCompletionsReasoningParameters::EffortAndSummary,
        };
        assert_eq!(
            effort_only.api_mode(),
            Some(ProviderApiMode::ChatCompletions)
        );
        assert_eq!(
            effort_and_summary.api_mode(),
            Some(ProviderApiMode::ChatCompletions)
        );
        assert!(!ChatCompletionsReasoningParameters::EffortOnly.supports_summary());
        assert!(ChatCompletionsReasoningParameters::EffortAndSummary.supports_summary());
        let responses = ProviderReasoningCapability::Responses {
            supports_summary: true,
        };
        assert_eq!(responses.api_mode(), Some(ProviderApiMode::Responses));
        assert!(matches!(
            responses,
            ProviderReasoningCapability::Responses {
                supports_summary: true,
            }
        ));
        assert_eq!(ProviderReasoningCapability::Unsupported.api_mode(), None);
    }

    #[test]
    fn reasoning_summary_defaults_to_no_wire_parameter() {
        assert_eq!(ReasoningSummary::default(), ReasoningSummary::None);
        assert_eq!(
            serde_json::to_string(&ReasoningSummary::Concise).expect("summary"),
            "\"concise\""
        );
    }

    #[test]
    fn model_reasoning_defaults_preserve_provider_defaults_and_output_capability() {
        let model = super::ResolvedConfig::default().model;

        assert_eq!(model.provider_profile, ProviderProfile::LmStudio);
        assert_eq!(
            model.provider_profile.api_mode(),
            ProviderApiMode::Responses
        );
        assert_eq!(model.chat_completions_reasoning_parameters, None);
        assert_eq!(model.reasoning_effort, None);
        assert_eq!(model.reasoning_summary, ReasoningSummary::None);
        assert!(!model.supports_reasoning);
        assert_eq!(model.extra_body_json, None);
    }

    #[test]
    fn multi_agent_defaults_match_codex_availability_without_proactive_delegation() {
        let multi_agent = super::ResolvedConfig::default().multi_agent;

        assert!(multi_agent.enabled);
        assert_eq!(multi_agent.mode, super::MultiAgentMode::ExplicitRequestOnly);
        assert_eq!(multi_agent.max_concurrent_agents, 4);
        assert_eq!(multi_agent.max_concurrent_model_requests, 1);
    }
}
