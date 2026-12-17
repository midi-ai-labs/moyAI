#[cfg(any(feature = "tauri-desktop", test))]
use std::collections::HashSet;

use super::merge::apply_patch as apply_config_patch;
use super::model::{
    AccessMode, MAX_MODEL_REQUEST_TIMEOUT_MS, McpServerConfig, MultiAgentMode,
    PartialApproveConfig, PartialDoclingConfig, PartialFileGuardConfig, PartialInspectionConfig,
    PartialMcpConfig, PartialModelConfig, PartialMultiAgentConfig, PartialPermissionsConfig,
    PartialResolvedConfig, PartialShellConfig, PartialSideChatConfig, ProviderProfile,
    ResolvedConfig, validate_optional_provider_float,
};
use super::turn::ProviderEndpoint;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConfigField {
    BaseUrl,
    Model,
    SystemPrompt,
    ProviderProfile,
    ApiKeyEnv,
    SideChatApiKeyEnv,
    SideChatBaseUrl,
    SideChatModel,
    SideChatSystemPrompt,
    SideChatProviderProfile,
    SideChatContextWindow,
    SideChatRequestTimeoutMs,
    SideChatConnectTimeoutMs,
    SideChatMaxRetries,
    ApproveBaseUrl,
    ApproveModel,
    ApproveProviderProfile,
    ApproveApiKeyEnv,
    ApproveContextWindow,
    ApproveRequestTimeoutMs,
    ApproveConnectTimeoutMs,
    ApproveMaxRetries,
    AccessMode,
    MultiAgentEnabled,
    MultiAgentMode,
    MultiAgentMaxAgents,
    MultiAgentMaxModelRequests,
    Temperature,
    TopP,
    TopK,
    PresencePenalty,
    FrequencyPenalty,
    Seed,
    StopSequences,
    ContextWindow,
    CompactionBudgetTokens,
    MaxOutputTokens,
    RequestTimeoutMs,
    ConnectTimeoutMs,
    MaxRetries,
    SupportsTools,
    SupportsReasoning,
    SupportsImages,
    ParallelToolCalls,
    MaxParallelPredictions,
    ExtraHeadersJson,
    ExtraBodyJson,
    ShellHideWindows,
    InspectionDefaultMaxDepth,
    InspectionDefaultMaxEntriesPerDir,
    InspectionMaxExtensionsReported,
    InspectionIncludeHiddenByDefault,
    FileGuardMaxInlineReadBytes,
    FileGuardLargeFileWarningBytes,
    FileGuardBlockedReadExtensions,
    FileGuardStructuredDocumentExtensions,
    FreEnabled,
    DoclingEnabled,
    DoclingBaseUrl,
    DoclingTimeoutMs,
    DoclingApiKeyEnv,
    DoclingHeadersJson,
    McpEnabled,
    McpServersJson,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigFieldValueType {
    String,
    Boolean,
    Integer,
    Number,
    Json,
    Enum,
}

impl ConfigFieldValueType {
    #[cfg(any(feature = "tauri-desktop", test))]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::Json => "json",
            Self::Enum => "enum",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfigFieldDescriptor {
    field: ConfigField,
    value_type: ConfigFieldValueType,
    integer_min: Option<u64>,
    integer_max: Option<u64>,
    options: &'static [&'static str],
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ConfigFieldPublicValue {
    pub(crate) value: String,
    pub(crate) sensitive: bool,
    pub(crate) configured: bool,
}

impl std::fmt::Debug for ConfigFieldPublicValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConfigFieldPublicValue")
            .field("value_chars", &self.value.chars().count())
            .field("sensitive", &self.sensitive)
            .field("configured", &self.configured)
            .finish()
    }
}

impl ConfigFieldDescriptor {
    pub(crate) fn key(self) -> &'static str {
        self.field.label()
    }

    #[cfg(any(feature = "tauri-desktop", test))]
    pub(crate) fn env_override(self) -> Option<&'static str> {
        self.field.env_override()
    }

    #[cfg(any(feature = "tauri-desktop", test))]
    pub(crate) const fn value_type(self) -> ConfigFieldValueType {
        self.value_type
    }

    pub(crate) fn required(self) -> bool {
        !self.field.allows_empty_complete_value()
    }

    pub(crate) const fn integer_min(self) -> Option<u64> {
        self.integer_min
    }

    pub(crate) const fn integer_max(self) -> Option<u64> {
        self.integer_max
    }

    #[cfg(any(feature = "tauri-desktop", test))]
    pub(crate) const fn options(self) -> &'static [&'static str] {
        self.options
    }
}

impl ConfigField {
    pub const ALL: [ConfigField; 64] = [
        ConfigField::BaseUrl,
        ConfigField::Model,
        ConfigField::SystemPrompt,
        ConfigField::ProviderProfile,
        ConfigField::ApiKeyEnv,
        ConfigField::SideChatApiKeyEnv,
        ConfigField::SideChatBaseUrl,
        ConfigField::SideChatModel,
        ConfigField::SideChatSystemPrompt,
        ConfigField::SideChatProviderProfile,
        ConfigField::SideChatContextWindow,
        ConfigField::SideChatRequestTimeoutMs,
        ConfigField::SideChatConnectTimeoutMs,
        ConfigField::SideChatMaxRetries,
        ConfigField::ApproveBaseUrl,
        ConfigField::ApproveModel,
        ConfigField::ApproveProviderProfile,
        ConfigField::ApproveApiKeyEnv,
        ConfigField::ApproveContextWindow,
        ConfigField::ApproveRequestTimeoutMs,
        ConfigField::ApproveConnectTimeoutMs,
        ConfigField::ApproveMaxRetries,
        ConfigField::AccessMode,
        ConfigField::MultiAgentEnabled,
        ConfigField::MultiAgentMode,
        ConfigField::MultiAgentMaxAgents,
        ConfigField::MultiAgentMaxModelRequests,
        ConfigField::Temperature,
        ConfigField::TopP,
        ConfigField::TopK,
        ConfigField::PresencePenalty,
        ConfigField::FrequencyPenalty,
        ConfigField::Seed,
        ConfigField::StopSequences,
        ConfigField::ContextWindow,
        ConfigField::CompactionBudgetTokens,
        ConfigField::MaxOutputTokens,
        ConfigField::RequestTimeoutMs,
        ConfigField::ConnectTimeoutMs,
        ConfigField::MaxRetries,
        ConfigField::SupportsTools,
        ConfigField::SupportsReasoning,
        ConfigField::SupportsImages,
        ConfigField::ParallelToolCalls,
        ConfigField::MaxParallelPredictions,
        ConfigField::ExtraHeadersJson,
        ConfigField::ExtraBodyJson,
        ConfigField::ShellHideWindows,
        ConfigField::InspectionDefaultMaxDepth,
        ConfigField::InspectionDefaultMaxEntriesPerDir,
        ConfigField::InspectionMaxExtensionsReported,
        ConfigField::InspectionIncludeHiddenByDefault,
        ConfigField::FileGuardMaxInlineReadBytes,
        ConfigField::FileGuardLargeFileWarningBytes,
        ConfigField::FileGuardBlockedReadExtensions,
        ConfigField::FileGuardStructuredDocumentExtensions,
        ConfigField::FreEnabled,
        ConfigField::DoclingEnabled,
        ConfigField::DoclingBaseUrl,
        ConfigField::DoclingTimeoutMs,
        ConfigField::DoclingApiKeyEnv,
        ConfigField::DoclingHeadersJson,
        ConfigField::McpEnabled,
        ConfigField::McpServersJson,
    ];

    /// Compatibility-only fields that used to let moyAI override generation
    /// behavior owned by the provider host.
    ///
    /// They stay in `ALL` so older config documents remain typed and can be
    /// consumed by the neutral parser, but current user interfaces must not
    /// project them or materialize new values for them.
    pub(crate) const fn is_host_owned_generation(self) -> bool {
        matches!(
            self,
            ConfigField::Temperature
                | ConfigField::TopP
                | ConfigField::TopK
                | ConfigField::PresencePenalty
                | ConfigField::FrequencyPenalty
                | ConfigField::Seed
                | ConfigField::StopSequences
                | ConfigField::MaxOutputTokens
                | ConfigField::SupportsReasoning
                | ConfigField::ExtraBodyJson
        )
    }

    pub const fn is_sensitive(self) -> bool {
        matches!(
            self,
            ConfigField::ExtraHeadersJson
                | ConfigField::ExtraBodyJson
                | ConfigField::DoclingHeadersJson
                | ConfigField::McpServersJson
        )
    }

    pub(crate) const fn is_connection_private_value(self) -> bool {
        matches!(
            self,
            Self::ApiKeyEnv
                | Self::SideChatApiKeyEnv
                | Self::ApproveApiKeyEnv
                | Self::ExtraHeadersJson
                | Self::ExtraBodyJson
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            ConfigField::BaseUrl => "model.base_url",
            ConfigField::Model => "model.model",
            ConfigField::SystemPrompt => "model.system_prompt",
            ConfigField::ProviderProfile => "model.provider_profile",
            ConfigField::ApiKeyEnv => "model.api_key_env",
            ConfigField::SideChatApiKeyEnv => "side_chat.api_key_env",
            ConfigField::SideChatBaseUrl => "side_chat.base_url",
            ConfigField::SideChatModel => "side_chat.model",
            ConfigField::SideChatSystemPrompt => "side_chat.system_prompt",
            ConfigField::SideChatProviderProfile => "side_chat.provider_profile",
            ConfigField::SideChatContextWindow => "side_chat.context_window",
            ConfigField::SideChatRequestTimeoutMs => "side_chat.request_timeout_ms",
            ConfigField::SideChatConnectTimeoutMs => "side_chat.connect_timeout_ms",
            ConfigField::SideChatMaxRetries => "side_chat.max_retries",
            ConfigField::ApproveBaseUrl => "approve.base_url",
            ConfigField::ApproveModel => "approve.model",
            ConfigField::ApproveProviderProfile => "approve.provider_profile",
            ConfigField::ApproveApiKeyEnv => "approve.api_key_env",
            ConfigField::ApproveContextWindow => "approve.context_window",
            ConfigField::ApproveRequestTimeoutMs => "approve.request_timeout_ms",
            ConfigField::ApproveConnectTimeoutMs => "approve.connect_timeout_ms",
            ConfigField::ApproveMaxRetries => "approve.max_retries",
            ConfigField::AccessMode => "permissions.access_mode",
            ConfigField::MultiAgentEnabled => "multi_agent.enabled",
            ConfigField::MultiAgentMode => "multi_agent.mode",
            ConfigField::MultiAgentMaxAgents => "multi_agent.max_concurrent_agents",
            ConfigField::MultiAgentMaxModelRequests => "multi_agent.max_concurrent_model_requests",
            ConfigField::Temperature => "model.temperature",
            ConfigField::TopP => "model.top_p",
            ConfigField::TopK => "model.top_k",
            ConfigField::PresencePenalty => "model.presence_penalty",
            ConfigField::FrequencyPenalty => "model.frequency_penalty",
            ConfigField::Seed => "model.seed",
            ConfigField::StopSequences => "model.stop_sequences",
            ConfigField::ContextWindow => "model.context_window",
            ConfigField::CompactionBudgetTokens => "model.compaction_budget_tokens",
            ConfigField::MaxOutputTokens => "model.max_output_tokens",
            ConfigField::RequestTimeoutMs => "model.request_timeout_ms",
            ConfigField::ConnectTimeoutMs => "model.connect_timeout_ms",
            ConfigField::MaxRetries => "model.max_retries",
            ConfigField::SupportsTools => "model.supports_tools",
            ConfigField::SupportsReasoning => "model.supports_reasoning",
            ConfigField::SupportsImages => "model.supports_images",
            ConfigField::ParallelToolCalls => "model.parallel_tool_calls",
            ConfigField::MaxParallelPredictions => "model.max_parallel_predictions",
            ConfigField::ExtraHeadersJson => "model.extra_headers_json",
            ConfigField::ExtraBodyJson => "model.extra_body_json",
            ConfigField::ShellHideWindows => "shell.hide_windows",
            ConfigField::InspectionDefaultMaxDepth => "inspection.default_max_depth",
            ConfigField::InspectionDefaultMaxEntriesPerDir => {
                "inspection.default_max_entries_per_dir"
            }
            ConfigField::InspectionMaxExtensionsReported => "inspection.max_extensions_reported",
            ConfigField::InspectionIncludeHiddenByDefault => "inspection.include_hidden_by_default",
            ConfigField::FileGuardMaxInlineReadBytes => "file_guard.max_inline_read_bytes",
            ConfigField::FileGuardLargeFileWarningBytes => "file_guard.large_file_warning_bytes",
            ConfigField::FileGuardBlockedReadExtensions => "file_guard.blocked_read_extensions",
            ConfigField::FileGuardStructuredDocumentExtensions => {
                "file_guard.structured_document_extensions"
            }
            ConfigField::FreEnabled => "session.fre_enabled",
            ConfigField::DoclingEnabled => "docling.enabled",
            ConfigField::DoclingBaseUrl => "docling.base_url",
            ConfigField::DoclingTimeoutMs => "docling.timeout_ms",
            ConfigField::DoclingApiKeyEnv => "docling.api_key_env",
            ConfigField::DoclingHeadersJson => "docling.headers_json",
            ConfigField::McpEnabled => "mcp.enabled",
            ConfigField::McpServersJson => "mcp.servers_json",
        }
    }

    pub fn env_override(self) -> Option<&'static str> {
        match self {
            ConfigField::BaseUrl => Some("MOYAI_BASE_URL"),
            ConfigField::Model => Some("MOYAI_MODEL"),
            ConfigField::SystemPrompt => None,
            ConfigField::ProviderProfile => Some("MOYAI_PROVIDER_PROFILE"),
            ConfigField::ApiKeyEnv => Some("MOYAI_API_KEY_ENV"),
            ConfigField::SideChatBaseUrl
            | ConfigField::SideChatApiKeyEnv
            | ConfigField::SideChatModel
            | ConfigField::SideChatSystemPrompt
            | ConfigField::SideChatProviderProfile
            | ConfigField::SideChatContextWindow
            | ConfigField::SideChatRequestTimeoutMs
            | ConfigField::SideChatConnectTimeoutMs
            | ConfigField::SideChatMaxRetries
            | ConfigField::ApproveBaseUrl
            | ConfigField::ApproveModel
            | ConfigField::ApproveProviderProfile
            | ConfigField::ApproveApiKeyEnv
            | ConfigField::ApproveContextWindow
            | ConfigField::ApproveRequestTimeoutMs
            | ConfigField::ApproveConnectTimeoutMs
            | ConfigField::ApproveMaxRetries => None,
            ConfigField::AccessMode => Some("MOYAI_ACCESS_MODE"),
            ConfigField::MultiAgentEnabled => Some("MOYAI_MULTI_AGENT_ENABLED"),
            ConfigField::MultiAgentMode => Some("MOYAI_MULTI_AGENT_MODE"),
            ConfigField::MultiAgentMaxAgents => Some("MOYAI_MULTI_AGENT_MAX_AGENTS"),
            ConfigField::MultiAgentMaxModelRequests => Some("MOYAI_MULTI_AGENT_MAX_MODEL_REQUESTS"),
            ConfigField::Temperature => Some("MOYAI_TEMPERATURE"),
            ConfigField::TopP => Some("MOYAI_TOP_P"),
            ConfigField::TopK => Some("MOYAI_TOP_K"),
            ConfigField::PresencePenalty => Some("MOYAI_PRESENCE_PENALTY"),
            ConfigField::FrequencyPenalty => Some("MOYAI_FREQUENCY_PENALTY"),
            ConfigField::Seed => Some("MOYAI_SEED"),
            ConfigField::StopSequences => Some("MOYAI_STOP_SEQUENCES"),
            ConfigField::ContextWindow => Some("MOYAI_CONTEXT_WINDOW"),
            ConfigField::CompactionBudgetTokens => Some("MOYAI_COMPACTION_BUDGET_TOKENS"),
            ConfigField::MaxOutputTokens => Some("MOYAI_MAX_OUTPUT_TOKENS"),
            ConfigField::RequestTimeoutMs => Some("MOYAI_REQUEST_TIMEOUT_MS"),
            ConfigField::ConnectTimeoutMs => Some("MOYAI_CONNECT_TIMEOUT_MS"),
            ConfigField::MaxRetries => Some("MOYAI_MAX_RETRIES"),
            ConfigField::SupportsTools => Some("MOYAI_SUPPORTS_TOOLS"),
            ConfigField::SupportsReasoning => Some("MOYAI_SUPPORTS_REASONING"),
            ConfigField::SupportsImages => Some("MOYAI_SUPPORTS_IMAGES"),
            ConfigField::ParallelToolCalls => Some("MOYAI_PARALLEL_TOOL_CALLS"),
            ConfigField::MaxParallelPredictions => Some("MOYAI_MAX_PARALLEL_PREDICTIONS"),
            ConfigField::ExtraHeadersJson => Some("MOYAI_EXTRA_HEADERS"),
            ConfigField::ExtraBodyJson => Some("MOYAI_EXTRA_BODY_JSON"),
            ConfigField::ShellHideWindows => Some("MOYAI_SHELL_HIDE_WINDOWS"),
            ConfigField::InspectionDefaultMaxDepth => Some("MOYAI_INSPECTION_MAX_DEPTH"),
            ConfigField::InspectionDefaultMaxEntriesPerDir => {
                Some("MOYAI_INSPECTION_MAX_ENTRIES_PER_DIR")
            }
            ConfigField::InspectionMaxExtensionsReported => {
                Some("MOYAI_INSPECTION_MAX_EXTENSIONS_REPORTED")
            }
            ConfigField::InspectionIncludeHiddenByDefault => {
                Some("MOYAI_INSPECTION_INCLUDE_HIDDEN")
            }
            ConfigField::FileGuardMaxInlineReadBytes => Some("MOYAI_MAX_INLINE_READ_BYTES"),
            ConfigField::FileGuardLargeFileWarningBytes => Some("MOYAI_LARGE_FILE_WARNING_BYTES"),
            ConfigField::FileGuardBlockedReadExtensions => Some("MOYAI_BLOCKED_READ_EXTENSIONS"),
            ConfigField::FileGuardStructuredDocumentExtensions => {
                Some("MOYAI_STRUCTURED_DOCUMENT_EXTENSIONS")
            }
            ConfigField::FreEnabled => None,
            ConfigField::DoclingEnabled => Some("MOYAI_DOCLING_ENABLED"),
            ConfigField::DoclingBaseUrl => Some("MOYAI_DOCLING_BASE_URL"),
            ConfigField::DoclingTimeoutMs => Some("MOYAI_DOCLING_TIMEOUT_MS"),
            ConfigField::DoclingApiKeyEnv => Some("MOYAI_DOCLING_API_KEY_ENV"),
            ConfigField::DoclingHeadersJson => Some("MOYAI_DOCLING_HEADERS"),
            ConfigField::McpEnabled => Some("MOYAI_MCP_ENABLED"),
            ConfigField::McpServersJson => Some("MOYAI_MCP_SERVERS_JSON"),
        }
    }

    pub(crate) fn is_approve(self) -> bool {
        matches!(
            self,
            ConfigField::ApproveBaseUrl
                | ConfigField::ApproveModel
                | ConfigField::ApproveProviderProfile
                | ConfigField::ApproveApiKeyEnv
                | ConfigField::ApproveContextWindow
                | ConfigField::ApproveRequestTimeoutMs
                | ConfigField::ApproveConnectTimeoutMs
                | ConfigField::ApproveMaxRetries
        )
    }

    pub fn display_label(self) -> &'static str {
        match self {
            ConfigField::FreEnabled => "Verify requirements (FRE)",
            ConfigField::SystemPrompt => "Main system prompt (optional)",
            ConfigField::ProviderProfile => "Connection type",
            ConfigField::ApiKeyEnv => "API key environment variable (optional)",
            ConfigField::SideChatApiKeyEnv => "Side Chat API key environment variable (optional)",
            ConfigField::RequestTimeoutMs => "LLM response inactivity timeout",
            ConfigField::CompactionBudgetTokens => "Automatic compaction threshold (optional)",
            ConfigField::SideChatBaseUrl => "Side Chat Base URL",
            ConfigField::SideChatModel => "Side Chat model",
            ConfigField::SideChatSystemPrompt => "Side Chat system prompt (optional)",
            ConfigField::SideChatProviderProfile => "Side Chat connection type",
            ConfigField::SideChatContextWindow => "Side Chat context budget",
            ConfigField::SideChatRequestTimeoutMs => "Side Chat response inactivity timeout",
            ConfigField::SideChatConnectTimeoutMs => "Side Chat connection timeout",
            ConfigField::SideChatMaxRetries => "Side Chat maximum retries",
            ConfigField::ApproveBaseUrl => "Approve Base URL",
            ConfigField::ApproveModel => "Approve model",
            ConfigField::ApproveProviderProfile => "Approve connection type",
            ConfigField::ApproveApiKeyEnv => "Approve API key environment variable (optional)",
            ConfigField::ApproveContextWindow => "Approve context budget",
            ConfigField::ApproveRequestTimeoutMs => "Approve total review timeout",
            ConfigField::ApproveConnectTimeoutMs => "Approve connection timeout",
            ConfigField::ApproveMaxRetries => "Approve maximum retries",
            _ => self.label(),
        }
    }

    pub fn help(self) -> &'static str {
        match self {
            ConfigField::CompactionBudgetTokens => {
                "自動圧縮を始める入力トークン数です。空欄では通常の作業用上限を使います。1以上かつcontext_windowから求めた実効入力上限以下で指定し、指定値と通常の作業用上限の小さい方で圧縮を始めます。出力上限はhost側で設定します。"
            }
            ConfigField::SystemPrompt => {
                "moyAI の組み込み system prompt の後へ追記します。空欄では追記せず、最大 16,384 文字です。"
            }
            ConfigField::ProviderProfile => {
                "モデル一覧の取得方式と生成APIを一つの接続方式として選びます。oMLX等の一般的なOpenAI互換serverにはOpenAI-compatible (Chat Completions)を選択します。"
            }
            ConfigField::ApiKeyEnv => {
                "API keyそのものではなく、起動環境に設定した環境変数名（例: OPENAI_API_KEY）を入力します。認証不要なら空欄にします。"
            }
            ConfigField::SideChatApiKeyEnv => {
                "Side Chat用のAPI key環境変数名です。Mainと同じキーを使う場合も同じ環境変数名を明示してください。認証不要なら空欄です。"
            }
            ConfigField::RequestTimeoutMs => {
                "応答headerまでの待機と、応答中のSSE event間の最大無進捗時間（ms）です。進捗中の総所要時間は制限せず、hostへも送信しません。"
            }
            ConfigField::SideChatSystemPrompt => {
                "Side Chat の組み込み system prompt の後へ追記します。空欄では追記せず、最大 16,384 文字です。"
            }
            ConfigField::SideChatRequestTimeoutMs => {
                "Side Chat の応答headerまでの待機と、応答中のSSE event間の最大無進捗時間（ms）です。"
            }
            ConfigField::ApproveApiKeyEnv => {
                "Approve用のAPI key環境変数名です。認証不要なら空欄にします。接続先を変更すると、明示的に再指定していない認証設定は解除されます。"
            }
            ConfigField::ApproveRequestTimeoutMs => {
                "代理で承認するときの、権限情報の読込みから最終判定までの制限時間（ms）です。hostへは送信しません。"
            }
            _ => "",
        }
    }

    pub(crate) fn toml_path(self) -> (&'static str, &'static str) {
        match self {
            ConfigField::ExtraHeadersJson => ("model", "extra_headers"),
            ConfigField::DoclingHeadersJson => ("docling", "headers"),
            ConfigField::McpServersJson => ("mcp", "servers"),
            _ => self
                .label()
                .split_once('.')
                .expect("config field labels are section-qualified"),
        }
    }

    pub(crate) fn descriptor(self) -> ConfigFieldDescriptor {
        const NONE: &[&str] = &[];
        const PROVIDER_PROFILES: &[&str] = &[
            "lm_studio",
            "openai_compatible",
            "openai_responses",
            "lm_studio_chat_completions",
        ];
        const ACCESS_MODES: &[&str] = &["default", "auto_review", "full_access"];
        const MULTI_AGENT_MODES: &[&str] = &["explicit_request_only", "proactive"];

        let (value_type, integer_min, integer_max, options) = match self {
            ConfigField::ProviderProfile
            | ConfigField::SideChatProviderProfile
            | ConfigField::ApproveProviderProfile => {
                (ConfigFieldValueType::Enum, None, None, PROVIDER_PROFILES)
            }
            ConfigField::AccessMode => (ConfigFieldValueType::Enum, None, None, ACCESS_MODES),
            ConfigField::MultiAgentMode => {
                (ConfigFieldValueType::Enum, None, None, MULTI_AGENT_MODES)
            }
            ConfigField::MultiAgentEnabled
            | ConfigField::SupportsTools
            | ConfigField::SupportsReasoning
            | ConfigField::SupportsImages
            | ConfigField::ParallelToolCalls
            | ConfigField::ShellHideWindows
            | ConfigField::InspectionIncludeHiddenByDefault
            | ConfigField::FreEnabled
            | ConfigField::DoclingEnabled
            | ConfigField::McpEnabled => (ConfigFieldValueType::Boolean, None, None, NONE),
            ConfigField::Temperature
            | ConfigField::TopP
            | ConfigField::PresencePenalty
            | ConfigField::FrequencyPenalty => (ConfigFieldValueType::Number, None, None, NONE),
            ConfigField::ExtraHeadersJson
            | ConfigField::ExtraBodyJson
            | ConfigField::DoclingHeadersJson
            | ConfigField::McpServersJson => (ConfigFieldValueType::Json, None, None, NONE),
            ConfigField::MultiAgentMaxAgents | ConfigField::MultiAgentMaxModelRequests => {
                (ConfigFieldValueType::Integer, Some(1), None, NONE)
            }
            ConfigField::ContextWindow
            | ConfigField::CompactionBudgetTokens
            | ConfigField::SideChatContextWindow
            | ConfigField::ApproveContextWindow
            | ConfigField::MaxParallelPredictions => (
                ConfigFieldValueType::Integer,
                Some(1),
                Some(u32::MAX as u64),
                NONE,
            ),
            ConfigField::TopK | ConfigField::MaxOutputTokens => (
                ConfigFieldValueType::Integer,
                Some(0),
                Some(u32::MAX as u64),
                NONE,
            ),
            ConfigField::MaxRetries
            | ConfigField::SideChatMaxRetries
            | ConfigField::ApproveMaxRetries => (
                ConfigFieldValueType::Integer,
                Some(0),
                Some(u8::MAX as u64),
                NONE,
            ),
            ConfigField::InspectionDefaultMaxDepth
            | ConfigField::InspectionDefaultMaxEntriesPerDir
            | ConfigField::InspectionMaxExtensionsReported => {
                (ConfigFieldValueType::Integer, Some(0), None, NONE)
            }
            ConfigField::RequestTimeoutMs
            | ConfigField::SideChatRequestTimeoutMs
            | ConfigField::ApproveRequestTimeoutMs => (
                ConfigFieldValueType::Integer,
                Some(1),
                Some(MAX_MODEL_REQUEST_TIMEOUT_MS),
                NONE,
            ),
            ConfigField::SideChatConnectTimeoutMs | ConfigField::ApproveConnectTimeoutMs => (
                ConfigFieldValueType::Integer,
                Some(1),
                Some(i64::MAX as u64),
                NONE,
            ),
            ConfigField::ConnectTimeoutMs
            | ConfigField::FileGuardMaxInlineReadBytes
            | ConfigField::FileGuardLargeFileWarningBytes
            | ConfigField::DoclingTimeoutMs
            | ConfigField::Seed => (ConfigFieldValueType::Integer, Some(0), None, NONE),
            ConfigField::BaseUrl
            | ConfigField::Model
            | ConfigField::SystemPrompt
            | ConfigField::SideChatBaseUrl
            | ConfigField::ApproveBaseUrl
            | ConfigField::ApproveModel
            | ConfigField::ApproveApiKeyEnv
            | ConfigField::SideChatModel
            | ConfigField::SideChatSystemPrompt
            | ConfigField::ApiKeyEnv
            | ConfigField::SideChatApiKeyEnv
            | ConfigField::StopSequences
            | ConfigField::FileGuardBlockedReadExtensions
            | ConfigField::FileGuardStructuredDocumentExtensions
            | ConfigField::DoclingBaseUrl
            | ConfigField::DoclingApiKeyEnv => (ConfigFieldValueType::String, None, None, NONE),
        };
        ConfigFieldDescriptor {
            field: self,
            value_type,
            integer_min,
            integer_max,
            options,
        }
    }

    pub(crate) fn allows_empty_complete_value(self) -> bool {
        matches!(
            self,
            ConfigField::Temperature
                | ConfigField::CompactionBudgetTokens
                | ConfigField::TopP
                | ConfigField::TopK
                | ConfigField::PresencePenalty
                | ConfigField::FrequencyPenalty
                | ConfigField::Seed
                | ConfigField::ApiKeyEnv
                | ConfigField::SideChatApiKeyEnv
                | ConfigField::ApproveApiKeyEnv
                | ConfigField::SystemPrompt
                | ConfigField::SideChatSystemPrompt
                | ConfigField::StopSequences
                | ConfigField::ExtraHeadersJson
                | ConfigField::ExtraBodyJson
                | ConfigField::FileGuardBlockedReadExtensions
                | ConfigField::FileGuardStructuredDocumentExtensions
                | ConfigField::DoclingApiKeyEnv
                | ConfigField::DoclingHeadersJson
                | ConfigField::McpServersJson
        )
    }

    pub(crate) fn editor_value(self, config: &ResolvedConfig) -> String {
        match self {
            ConfigField::BaseUrl => config.model.base_url.clone(),
            ConfigField::Model => config.model.model.clone(),
            ConfigField::SystemPrompt => config.model.system_prompt.clone(),
            ConfigField::ProviderProfile => config.model.provider_profile.as_str().to_string(),
            ConfigField::ApiKeyEnv => config.model.api_key_env.clone().unwrap_or_default(),
            ConfigField::SideChatApiKeyEnv => {
                config.side_chat.api_key_env.clone().unwrap_or_default()
            }
            ConfigField::SideChatBaseUrl => config.side_chat.base_url.clone(),
            ConfigField::SideChatModel => config.side_chat.model.clone(),
            ConfigField::SideChatSystemPrompt => config.side_chat.system_prompt.clone(),
            ConfigField::SideChatProviderProfile => {
                config.side_chat.provider_profile.as_str().to_string()
            }
            ConfigField::SideChatContextWindow => config.side_chat.context_window.to_string(),
            ConfigField::SideChatRequestTimeoutMs => {
                config.side_chat.request_timeout_ms.to_string()
            }
            ConfigField::SideChatConnectTimeoutMs => {
                config.side_chat.connect_timeout_ms.to_string()
            }
            ConfigField::SideChatMaxRetries => config.side_chat.max_retries.to_string(),
            ConfigField::ApproveBaseUrl => config.approve_model().base_url,
            ConfigField::ApproveModel => config.approve_model().model,
            ConfigField::ApproveProviderProfile => {
                config.approve_model().provider_profile.as_str().to_string()
            }
            ConfigField::ApproveApiKeyEnv => config.approve_model().api_key_env.unwrap_or_default(),
            ConfigField::ApproveContextWindow => config.approve_model().context_window.to_string(),
            ConfigField::ApproveRequestTimeoutMs => {
                config.approve_model().request_timeout_ms.to_string()
            }
            ConfigField::ApproveConnectTimeoutMs => {
                config.approve_model().connect_timeout_ms.to_string()
            }
            ConfigField::ApproveMaxRetries => config.approve_model().max_retries.to_string(),
            ConfigField::AccessMode => config.permissions.access_mode.as_str().to_string(),
            ConfigField::MultiAgentEnabled => config.multi_agent.enabled.to_string(),
            ConfigField::MultiAgentMode => config.multi_agent.mode.as_str().to_string(),
            ConfigField::MultiAgentMaxAgents => {
                config.multi_agent.max_concurrent_agents.to_string()
            }
            ConfigField::MultiAgentMaxModelRequests => {
                config.multi_agent.max_concurrent_model_requests.to_string()
            }
            ConfigField::Temperature => option_value(config.model.temperature),
            ConfigField::TopP => option_value(config.model.top_p),
            ConfigField::TopK => option_value(config.model.top_k),
            ConfigField::PresencePenalty => option_value(config.model.presence_penalty),
            ConfigField::FrequencyPenalty => option_value(config.model.frequency_penalty),
            ConfigField::Seed => option_value(config.model.seed),
            ConfigField::StopSequences => config.model.stop_sequences.join(", "),
            ConfigField::ContextWindow => config.model.context_window.to_string(),
            ConfigField::CompactionBudgetTokens => {
                option_value(config.model.compaction_budget_tokens)
            }
            ConfigField::MaxOutputTokens => config.model.max_output_tokens.to_string(),
            ConfigField::RequestTimeoutMs => config.model.request_timeout_ms.to_string(),
            ConfigField::ConnectTimeoutMs => config.model.connect_timeout_ms.to_string(),
            ConfigField::MaxRetries => config.model.max_retries.to_string(),
            ConfigField::SupportsTools => config.model.supports_tools.to_string(),
            ConfigField::SupportsReasoning => config.model.supports_reasoning.to_string(),
            ConfigField::SupportsImages => config.model.supports_images.to_string(),
            ConfigField::ParallelToolCalls => config.model.parallel_tool_calls.to_string(),
            ConfigField::MaxParallelPredictions => {
                config.model.max_parallel_predictions.to_string()
            }
            ConfigField::ExtraHeadersJson => {
                serde_json::to_string(&config.model.extra_headers).unwrap_or_default()
            }
            ConfigField::ExtraBodyJson => config
                .model
                .extra_body_json
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default(),
            ConfigField::ShellHideWindows => config.shell.hide_windows.to_string(),
            ConfigField::InspectionDefaultMaxDepth => {
                config.inspection.default_max_depth.to_string()
            }
            ConfigField::InspectionDefaultMaxEntriesPerDir => {
                config.inspection.default_max_entries_per_dir.to_string()
            }
            ConfigField::InspectionMaxExtensionsReported => {
                config.inspection.max_extensions_reported.to_string()
            }
            ConfigField::InspectionIncludeHiddenByDefault => {
                config.inspection.include_hidden_by_default.to_string()
            }
            ConfigField::FileGuardMaxInlineReadBytes => {
                config.file_guard.max_inline_read_bytes.to_string()
            }
            ConfigField::FileGuardLargeFileWarningBytes => {
                config.file_guard.large_file_warning_bytes.to_string()
            }
            ConfigField::FileGuardBlockedReadExtensions => {
                config.file_guard.blocked_read_extensions.join(", ")
            }
            ConfigField::FileGuardStructuredDocumentExtensions => {
                config.file_guard.structured_document_extensions.join(", ")
            }
            ConfigField::FreEnabled => config.session.fre_enabled.to_string(),
            ConfigField::DoclingEnabled => config.docling.enabled.to_string(),
            ConfigField::DoclingBaseUrl => config.docling.base_url.clone(),
            ConfigField::DoclingTimeoutMs => config.docling.timeout_ms.to_string(),
            ConfigField::DoclingApiKeyEnv => config.docling.api_key_env.clone().unwrap_or_default(),
            ConfigField::DoclingHeadersJson => {
                serde_json::to_string(&config.docling.headers).unwrap_or_default()
            }
            ConfigField::McpEnabled => config.mcp.enabled.to_string(),
            ConfigField::McpServersJson => {
                serde_json::to_string(&config.mcp.servers).unwrap_or_default()
            }
        }
    }

    pub(crate) fn public_value(self, config: &ResolvedConfig) -> ConfigFieldPublicValue {
        let configured = match self {
            ConfigField::ExtraHeadersJson => !config.model.extra_headers.is_empty(),
            ConfigField::ExtraBodyJson => config.model.extra_body_json.is_some(),
            ConfigField::DoclingHeadersJson => !config.docling.headers.is_empty(),
            ConfigField::McpServersJson => !config.mcp.servers.is_empty(),
            _ => true,
        };
        ConfigFieldPublicValue {
            value: if self.is_sensitive() {
                String::new()
            } else {
                self.editor_value(config)
            },
            sensitive: self.is_sensitive(),
            configured,
        }
    }

    pub(crate) fn redacted_input_preserves_configured(
        self,
        current_editor_value: &str,
        input: &str,
    ) -> bool {
        self.is_sensitive() && input.trim().is_empty() && !current_editor_value.is_empty()
    }
}

pub(crate) fn build_resolved_config_from_field_values(
    base: &ResolvedConfig,
    fields: &[(ConfigField, &str)],
) -> Result<ResolvedConfig, String> {
    validate_complete_config_field_values(fields)?;
    let approve_changed = fields
        .iter()
        .any(|(field, value)| field.is_approve() && value.trim() != field.editor_value(base));
    let fields = fields
        .iter()
        .copied()
        .filter(|(field, _)| base.approve.is_some() || approve_changed || !field.is_approve())
        .collect::<Vec<_>>();
    let mut config = apply_config_patch(base.clone(), parse_config_field_patch(&fields)?);

    for (field, value) in &fields {
        if !value.trim().is_empty() {
            continue;
        }
        match field {
            ConfigField::CompactionBudgetTokens => config.model.compaction_budget_tokens = None,
            ConfigField::Temperature => config.model.temperature = None,
            ConfigField::TopP => config.model.top_p = None,
            ConfigField::TopK => config.model.top_k = None,
            ConfigField::PresencePenalty => config.model.presence_penalty = None,
            ConfigField::FrequencyPenalty => config.model.frequency_penalty = None,
            ConfigField::Seed => config.model.seed = None,
            ConfigField::ApiKeyEnv => config.model.api_key_env = None,
            ConfigField::SideChatApiKeyEnv => config.side_chat.api_key_env = None,
            ConfigField::ApproveApiKeyEnv => {
                config
                    .approve
                    .as_mut()
                    .expect("explicit approval patch")
                    .api_key_env = None
            }
            ConfigField::SystemPrompt => config.model.system_prompt.clear(),
            ConfigField::SideChatSystemPrompt => config.side_chat.system_prompt.clear(),
            ConfigField::ExtraHeadersJson => config.model.extra_headers.clear(),
            ConfigField::ExtraBodyJson => config.model.extra_body_json = None,
            ConfigField::DoclingApiKeyEnv => config.docling.api_key_env = None,
            ConfigField::DoclingHeadersJson => config.docling.headers.clear(),
            ConfigField::McpServersJson => config.mcp.servers.clear(),
            _ => {}
        }
    }

    config.normalize_and_validate_provider_runtime()?;
    config.normalize_and_validate_docling_runtime()?;
    config.normalize_and_validate_mcp_runtime()?;
    Ok(config)
}

#[cfg(any(feature = "tauri-desktop", test))]
pub(crate) fn build_resolved_config_from_key_values(
    base: &ResolvedConfig,
    values: Vec<(String, String)>,
) -> Result<ResolvedConfig, String> {
    let approve_requested = values.iter().any(|(key, _)| key.starts_with("approve."));
    let mut fields = ConfigField::ALL
        .into_iter()
        .filter(|field| base.approve.is_some() || approve_requested || !field.is_approve())
        .map(|field| (field, field.editor_value(base)))
        .collect::<Vec<_>>();
    let mut seen = HashSet::new();
    let mut explicit = HashSet::new();
    for (key, value) in values {
        if !seen.insert(key.clone()) {
            return Err(format!("duplicate config field key: {key}"));
        }
        let field = fields
            .iter_mut()
            .find(|(field, _)| field.label() == key)
            .ok_or_else(|| format!("unknown config field key: {key}"))?;
        if field
            .0
            .redacted_input_preserves_configured(&field.1, &value)
        {
            continue;
        }
        explicit.insert(field.0);
        field.1 = value;
    }
    // A baseline value is not an explicit credential grant to a new endpoint.
    fields.retain(|(field, _)| !field.is_connection_private_value() || explicit.contains(field));
    let borrowed = fields
        .iter()
        .map(|(field, value)| (*field, value.as_str()))
        .collect::<Vec<_>>();
    build_resolved_config_from_field_values(base, &borrowed)
}

pub(crate) fn parse_config_field_patch(
    fields: &[(ConfigField, &str)],
) -> Result<PartialResolvedConfig, String> {
    let mut patch = PartialResolvedConfig::default();
    let mut model = PartialModelConfig::default();
    let mut side_chat = PartialSideChatConfig::default();
    let mut approve = PartialApproveConfig::default();
    let mut permissions = PartialPermissionsConfig::default();
    let mut multi_agent = PartialMultiAgentConfig::default();
    let mut shell = PartialShellConfig::default();
    let mut inspection = PartialInspectionConfig::default();
    let mut file_guard = PartialFileGuardConfig::default();
    let mut docling = PartialDoclingConfig::default();
    let mut mcp = PartialMcpConfig::default();

    for (field, value) in fields {
        let text = value.trim();
        match field {
            ConfigField::BaseUrl => {
                model.base_url = match parse_string(text) {
                    Some(value) => Some(
                        ProviderEndpoint::parse(&value)
                            .map_err(|error| error.to_string())?
                            .as_str()
                            .to_string(),
                    ),
                    None => None,
                }
            }
            ConfigField::Model => model.model = parse_string(text),
            ConfigField::SystemPrompt => model.system_prompt = parse_string(text),
            ConfigField::ProviderProfile => {
                model.provider_profile = match parse_string(text) {
                    Some(value) => Some(parse_provider_profile(&value)?),
                    None => None,
                }
            }
            ConfigField::ApiKeyEnv => model.api_key_env = Some(parse_string(text)),
            ConfigField::SideChatApiKeyEnv => side_chat.api_key_env = Some(parse_string(text)),
            ConfigField::SideChatBaseUrl => {
                side_chat.base_url = match parse_string(text) {
                    Some(value) => Some(
                        ProviderEndpoint::parse(&value)
                            .map_err(|error| format!("{}: {error}", field.label()))?
                            .as_str()
                            .to_string(),
                    ),
                    None => None,
                }
            }
            ConfigField::SideChatModel => side_chat.model = parse_string(text),
            ConfigField::SideChatSystemPrompt => side_chat.system_prompt = parse_string(text),
            ConfigField::SideChatProviderProfile => {
                side_chat.provider_profile = match parse_string(text) {
                    Some(value) => Some(parse_provider_profile(&value)?),
                    None => None,
                }
            }
            ConfigField::SideChatContextWindow => {
                side_chat.context_window = parse_integer(text, field.descriptor())?
            }
            ConfigField::SideChatRequestTimeoutMs => {
                side_chat.request_timeout_ms = parse_integer(text, field.descriptor())?
            }
            ConfigField::SideChatConnectTimeoutMs => {
                side_chat.connect_timeout_ms = parse_integer(text, field.descriptor())?
            }
            ConfigField::SideChatMaxRetries => {
                side_chat.max_retries = parse_integer(text, field.descriptor())?
            }
            ConfigField::ApproveBaseUrl => {
                approve.base_url = match parse_string(text) {
                    Some(value) => Some(
                        ProviderEndpoint::parse(&value)
                            .map_err(|error| format!("{}: {error}", field.label()))?
                            .as_str()
                            .to_string(),
                    ),
                    None => None,
                };
            }
            ConfigField::ApproveModel => approve.model = parse_string(text),
            ConfigField::ApproveApiKeyEnv => approve.api_key_env = Some(parse_string(text)),
            ConfigField::ApproveProviderProfile => {
                approve.provider_profile = parse_string(text)
                    .map(|value| parse_provider_profile(&value))
                    .transpose()?;
            }
            ConfigField::ApproveContextWindow => {
                approve.context_window = parse_integer(text, field.descriptor())?
            }
            ConfigField::ApproveRequestTimeoutMs => {
                approve.request_timeout_ms = parse_integer(text, field.descriptor())?
            }
            ConfigField::ApproveConnectTimeoutMs => {
                approve.connect_timeout_ms = parse_integer(text, field.descriptor())?
            }
            ConfigField::ApproveMaxRetries => {
                approve.max_retries = parse_integer(text, field.descriptor())?
            }
            ConfigField::AccessMode => {
                permissions.access_mode = match parse_string(text) {
                    Some(value) => Some(parse_access_mode(&value)?),
                    None => None,
                }
            }
            ConfigField::MultiAgentEnabled => multi_agent.enabled = parse_bool(text)?,
            ConfigField::MultiAgentMode => {
                multi_agent.mode = match parse_string(text) {
                    Some(value) => Some(parse_multi_agent_mode(&value)?),
                    None => None,
                }
            }
            ConfigField::MultiAgentMaxAgents => {
                multi_agent.max_concurrent_agents = parse_integer(text, field.descriptor())?
            }
            ConfigField::MultiAgentMaxModelRequests => {
                multi_agent.max_concurrent_model_requests = parse_integer(text, field.descriptor())?
            }
            ConfigField::Temperature => model.temperature = parse_provider_float(text, *field)?,
            ConfigField::TopP => model.top_p = parse_provider_float(text, *field)?,
            ConfigField::TopK => model.top_k = parse_integer(text, field.descriptor())?,
            ConfigField::PresencePenalty => {
                model.presence_penalty = parse_provider_float(text, *field)?
            }
            ConfigField::FrequencyPenalty => {
                model.frequency_penalty = parse_provider_float(text, *field)?
            }
            ConfigField::Seed => model.seed = parse_integer(text, field.descriptor())?,
            ConfigField::StopSequences => model.stop_sequences = Some(parse_csv(text)),
            ConfigField::ContextWindow => {
                model.context_window = parse_integer(text, field.descriptor())?
            }
            ConfigField::CompactionBudgetTokens => {
                model.compaction_budget_tokens = parse_integer(text, field.descriptor())?
            }
            ConfigField::MaxOutputTokens => {
                model.max_output_tokens = parse_integer(text, field.descriptor())?
            }
            ConfigField::RequestTimeoutMs => {
                model.request_timeout_ms = parse_integer(text, field.descriptor())?
            }
            ConfigField::ConnectTimeoutMs => {
                model.connect_timeout_ms = parse_integer(text, field.descriptor())?
            }
            ConfigField::MaxRetries => model.max_retries = parse_integer(text, field.descriptor())?,
            ConfigField::SupportsTools => model.supports_tools = parse_bool(text)?,
            ConfigField::SupportsReasoning => model.supports_reasoning = parse_bool(text)?,
            ConfigField::SupportsImages => model.supports_images = parse_bool(text)?,
            ConfigField::ParallelToolCalls => model.parallel_tool_calls = parse_bool(text)?,
            ConfigField::MaxParallelPredictions => {
                model.max_parallel_predictions = parse_integer(text, field.descriptor())?
            }
            ConfigField::ExtraHeadersJson => {
                model.extra_headers = match parse_string(text) {
                    Some(value) => Some(
                        serde_json::from_str(&value)
                            .map_err(|error| format!("extra_headers_json: {error}"))?,
                    ),
                    None => None,
                }
            }
            ConfigField::ExtraBodyJson => {
                model.extra_body_json = match parse_string(text) {
                    Some(value) => Some(
                        serde_json::from_str(&value)
                            .map_err(|error| format!("extra_body_json: {error}"))?,
                    ),
                    None => None,
                }
            }
            ConfigField::ShellHideWindows => shell.hide_windows = parse_bool(text)?,
            ConfigField::InspectionDefaultMaxDepth => {
                inspection.default_max_depth = parse_integer(text, field.descriptor())?
            }
            ConfigField::InspectionDefaultMaxEntriesPerDir => {
                inspection.default_max_entries_per_dir = parse_integer(text, field.descriptor())?
            }
            ConfigField::InspectionMaxExtensionsReported => {
                inspection.max_extensions_reported = parse_integer(text, field.descriptor())?
            }
            ConfigField::InspectionIncludeHiddenByDefault => {
                inspection.include_hidden_by_default = parse_bool(text)?
            }
            ConfigField::FileGuardMaxInlineReadBytes => {
                file_guard.max_inline_read_bytes = parse_integer(text, field.descriptor())?
            }
            ConfigField::FileGuardLargeFileWarningBytes => {
                file_guard.large_file_warning_bytes = parse_integer(text, field.descriptor())?
            }
            ConfigField::FileGuardBlockedReadExtensions => {
                file_guard.blocked_read_extensions = Some(parse_extension_csv(text))
            }
            ConfigField::FileGuardStructuredDocumentExtensions => {
                file_guard.structured_document_extensions = Some(parse_extension_csv(text))
            }
            ConfigField::FreEnabled => {
                patch.session.get_or_insert_default().fre_enabled = parse_bool(text)?
            }
            ConfigField::DoclingEnabled => docling.enabled = parse_bool(text)?,
            ConfigField::DoclingBaseUrl => docling.base_url = parse_string(text),
            ConfigField::DoclingTimeoutMs => {
                docling.timeout_ms = parse_integer(text, field.descriptor())?
            }
            ConfigField::DoclingApiKeyEnv => docling.api_key_env = Some(parse_string(text)),
            ConfigField::DoclingHeadersJson => {
                docling.headers = match parse_string(text) {
                    Some(value) => Some(
                        serde_json::from_str(&value)
                            .map_err(|error| format!("docling.headers_json: {error}"))?,
                    ),
                    None => None,
                }
            }
            ConfigField::McpEnabled => mcp.enabled = parse_bool(text)?,
            ConfigField::McpServersJson => {
                mcp.servers = match parse_string(text) {
                    Some(value) => Some(
                        serde_json::from_str::<Vec<McpServerConfig>>(&value)
                            .map_err(|error| format!("mcp.servers_json: {error}"))?,
                    ),
                    None => None,
                }
            }
        }
    }

    patch.model = Some(model);
    patch.side_chat = Some(side_chat);
    if fields.iter().any(|(field, _)| field.is_approve()) {
        patch.approve = Some(approve);
    }
    patch.permissions = Some(permissions);
    patch.multi_agent = Some(multi_agent);
    patch.shell = Some(shell);
    patch.inspection = Some(inspection);
    patch.file_guard = Some(file_guard);
    patch.docling = Some(docling);
    patch.mcp = Some(mcp);
    Ok(patch)
}

pub(crate) fn validate_complete_config_field_values(
    fields: &[(ConfigField, &str)],
) -> Result<(), String> {
    for (field, value) in fields {
        if !value.trim().is_empty() || !field.descriptor().required() {
            continue;
        }
        return Err(format!("{} must not be empty", field.label()));
    }
    Ok(())
}

fn parse_provider_profile(value: &str) -> Result<ProviderProfile, String> {
    ProviderProfile::parse(value).ok_or_else(|| {
        format!(
            "unsupported provider_profile `{}`",
            value.trim().to_ascii_lowercase()
        )
    })
}

fn parse_access_mode(value: &str) -> Result<AccessMode, String> {
    AccessMode::parse(value).ok_or_else(|| {
        format!(
            "unsupported access_mode `{}`",
            value.trim().to_ascii_lowercase()
        )
    })
}

fn parse_multi_agent_mode(value: &str) -> Result<MultiAgentMode, String> {
    MultiAgentMode::parse(&value.to_ascii_lowercase())
        .ok_or_else(|| format!("unsupported multi_agent.mode `{value}`"))
}

fn parse_string(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_string())
}

fn parse_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn parse_extension_csv(value: &str) -> Vec<String> {
    parse_csv(value)
        .into_iter()
        .map(|value| value.trim_start_matches('.').to_ascii_lowercase())
        .collect()
}

fn parse_bool(value: &str) -> Result<Option<bool>, String> {
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse::<bool>()
        .map(Some)
        .map_err(|error| error.to_string())
}

fn parse_number<T>(value: &str) -> Result<Option<T>, String>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse::<T>()
        .map(Some)
        .map_err(|error| error.to_string())
}

fn parse_integer<T>(value: &str, descriptor: ConfigFieldDescriptor) -> Result<Option<T>, String>
where
    T: TryFrom<u64>,
    T::Error: std::fmt::Display,
{
    let parsed = parse_number::<u64>(value)?;
    let Some(parsed) = parsed else {
        return Ok(None);
    };
    match (descriptor.integer_min(), descriptor.integer_max()) {
        (Some(minimum), Some(maximum)) if !(minimum..=maximum).contains(&parsed) => {
            return Err(format!(
                "{} must be between {minimum} and {maximum} inclusive",
                descriptor.key(),
            ));
        }
        (Some(minimum), None) if parsed < minimum => {
            return Err(format!("{} must be at least {minimum}", descriptor.key(),));
        }
        (None, Some(maximum)) if parsed > maximum => {
            return Err(format!("{} must be at most {maximum}", descriptor.key(),));
        }
        _ => {}
    }
    T::try_from(parsed).map(Some).map_err(|error| {
        format!(
            "{} is outside the supported integer range: {error}",
            descriptor.key(),
        )
    })
}

fn parse_provider_float(value: &str, field: ConfigField) -> Result<Option<f64>, String> {
    let parsed = parse_number::<f64>(value)?;
    validate_optional_provider_float(field.label(), parsed)?;
    Ok(parsed)
}

fn option_value<T: ToString>(value: Option<T>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{ConfigField, ConfigFieldValueType, build_resolved_config_from_key_values};
    use crate::config::ResolvedConfig;

    #[test]
    fn descriptor_inventory_has_one_stable_entry_per_field() {
        assert_eq!(ConfigField::ALL.len(), 64);
        let mut keys = HashSet::new();
        for field in ConfigField::ALL {
            let descriptor = field.descriptor();
            assert_eq!(descriptor.key(), field.label());
            assert!(keys.insert(descriptor.key()));
            assert_eq!(descriptor.required(), !field.allows_empty_complete_value());
        }
    }

    #[test]
    fn approval_fields_preserve_unconfigured_state_when_other_settings_change() {
        let mut base = ResolvedConfig::default();
        base.model.model = "main-one".into();
        let mut complete = ConfigField::ALL
            .into_iter()
            .map(|field| (field.label().to_string(), field.editor_value(&base)))
            .collect::<Vec<_>>();
        complete
            .iter_mut()
            .find(|(key, _)| key == "model.model")
            .unwrap()
            .1 = "main-two".into();
        let changed = build_resolved_config_from_key_values(&base, complete).unwrap();
        assert!(changed.approve.is_none());
        assert_eq!(changed.approve_model().model, "main-two");
        let independent = build_resolved_config_from_key_values(
            &changed,
            vec![("approve.model".into(), "fast-review".into())],
        )
        .unwrap();
        assert_eq!(independent.approve.as_ref().unwrap().model, "fast-review");
        let later = build_resolved_config_from_key_values(
            &independent,
            vec![("model.model".into(), "main-three".into())],
        )
        .unwrap();
        assert_eq!(later.approve, independent.approve);
        assert_eq!(later.model.model, "main-three");
    }

    #[test]
    fn compaction_budget_field_sets_clears_and_validates_the_global_value() {
        let field = ConfigField::CompactionBudgetTokens;
        assert!(!field.descriptor().required());
        assert!(!field.is_host_owned_generation());
        assert_eq!(field.descriptor().integer_min(), Some(1));
        assert_eq!(field.env_override(), Some("MOYAI_COMPACTION_BUDGET_TOKENS"));
        let base = ResolvedConfig::default();
        let configured = build_resolved_config_from_key_values(
            &base,
            vec![(field.label().into(), "98304".into())],
        )
        .unwrap();
        assert_eq!(configured.model.compaction_budget_tokens, Some(98_304));
        assert_eq!(field.editor_value(&configured), "98304");
        let cleared = build_resolved_config_from_key_values(
            &configured,
            vec![(field.label().into(), String::new())],
        )
        .unwrap();
        assert_eq!(cleared.model.compaction_budget_tokens, None);
        assert!(field.editor_value(&cleared).is_empty());
        for value in ["0", "124519", "not-a-number"] {
            assert!(
                build_resolved_config_from_key_values(
                    &base,
                    vec![(field.label().into(), value.into())],
                )
                .is_err()
            );
        }
    }

    #[test]
    fn approval_target_edits_drop_unconfirmed_credentials_and_keep_explicit_references() {
        let mut base = ResolvedConfig::default();
        base.model.api_key_env = Some("MAIN_KEY".into());
        base.model
            .extra_headers
            .insert("x-private".into(), "private-value".into());
        let changed = build_resolved_config_from_key_values(
            &base,
            vec![
                (
                    "approve.base_url".into(),
                    "https://review.example.test/v1".into(),
                ),
                ("approve.model".into(), "fast-review".into()),
            ],
        )
        .unwrap();
        let approve = changed.approve.as_ref().unwrap();
        assert!(approve.api_key_env.is_none());
        assert!(approve.extra_headers.is_empty());
        let explicit = build_resolved_config_from_key_values(
            &base,
            vec![
                (
                    "approve.base_url".into(),
                    "https://review.example.test/v1".into(),
                ),
                ("approve.api_key_env".into(), "MAIN_KEY".into()),
            ],
        )
        .unwrap();
        assert_eq!(
            explicit.approve.as_ref().unwrap().api_key_env.as_deref(),
            Some("MAIN_KEY")
        );
        assert!(explicit.approve.as_ref().unwrap().extra_headers.is_empty());
    }

    #[test]
    fn main_and_sub_target_edits_require_explicit_private_values() {
        let mut base = ResolvedConfig::default();
        base.model.base_url = "https://main.example.test/v1".into();
        base.model.api_key_env = Some("MAIN_KEY".into());
        base.model
            .extra_headers
            .insert("Authorization".into(), "private".into());
        base.model.extra_body_json = Some(serde_json::json!({"token": "private"}));
        base.side_chat.base_url = "https://sub.example.test/v1".into();
        base.side_chat.api_key_env = Some("SUB_KEY".into());
        for (url_key, key_key, reference, is_main) in [
            ("model.base_url", "model.api_key_env", "MAIN_KEY", true),
            (
                "side_chat.base_url",
                "side_chat.api_key_env",
                "SUB_KEY",
                false,
            ),
        ] {
            let target: (String, String) = (url_key.into(), "https://new.example.test/v1".into());
            let changed =
                build_resolved_config_from_key_values(&base, vec![target.clone()]).unwrap();
            if is_main {
                assert!(changed.model.api_key_env.is_none());
                assert!(changed.model.extra_headers.is_empty());
                assert!(changed.model.extra_body_json.is_none());
                assert_eq!(changed.side_chat.api_key_env, base.side_chat.api_key_env);
            } else {
                assert!(changed.side_chat.api_key_env.is_none());
                assert_eq!(changed.model.api_key_env, base.model.api_key_env);
                assert_eq!(changed.model.extra_headers, base.model.extra_headers);
                assert!(changed.model.extra_body_json.is_none());
            }
            let confirmed = build_resolved_config_from_key_values(
                &base,
                vec![target, (key_key.into(), reference.into())],
            )
            .unwrap();
            let actual = if is_main {
                &confirmed.model.api_key_env
            } else {
                &confirmed.side_chat.api_key_env
            };
            assert_eq!(actual.as_deref(), Some(reference));
        }
        let same_target = build_resolved_config_from_key_values(
            &base,
            vec![
                (
                    "model.base_url".into(),
                    "https://main.example.test/v1/".into(),
                ),
                ("model.model".into(), "new-model".into()),
                ("side_chat.model".into(), "new-sub-model".into()),
            ],
        )
        .unwrap();
        assert_eq!(same_target.model.api_key_env, base.model.api_key_env);
        assert_eq!(
            same_target.side_chat.api_key_env,
            base.side_chat.api_key_env
        );
        assert_eq!(same_target.model.extra_headers, base.model.extra_headers);
        assert!(same_target.model.extra_body_json.is_none());
    }

    #[test]
    fn main_system_prompt_field_trims_clears_and_enforces_the_shared_limit() {
        let mut base = ResolvedConfig::default();
        base.model.system_prompt = "previous rule".to_string();

        let configured = build_resolved_config_from_key_values(
            &base,
            vec![(
                ConfigField::SystemPrompt.label().to_string(),
                "  first\n  second  ".to_string(),
            )],
        )
        .expect("valid main system prompt field");
        assert_eq!(configured.model.system_prompt, "first\n  second");
        let public = ConfigField::SystemPrompt.public_value(&configured);
        assert_eq!(public.value, "first\n  second");
        let public_debug = format!("{public:?}");
        assert!(public_debug.contains("value_chars"));
        assert!(!public_debug.contains("first"));

        let cleared = build_resolved_config_from_key_values(
            &configured,
            vec![(
                ConfigField::SystemPrompt.label().to_string(),
                " \r\n\t ".to_string(),
            )],
        )
        .expect("blank main system prompt field");
        assert!(cleared.model.system_prompt.is_empty());

        let oversized =
            "界".repeat(crate::system_prompt::MAX_USER_CONFIGURED_SYSTEM_PROMPT_CHARS + 1);
        let error = build_resolved_config_from_key_values(
            &base,
            vec![(ConfigField::SystemPrompt.label().to_string(), oversized)],
        )
        .expect_err("oversized main system prompt field");
        assert!(error.contains("model.system_prompt"), "{error}");
    }

    #[test]
    fn side_chat_fields_form_an_independent_typed_section_without_environment_overrides() {
        let fields = [
            (ConfigField::SideChatBaseUrl, "side_chat.base_url"),
            (ConfigField::SideChatModel, "side_chat.model"),
            (ConfigField::SideChatApiKeyEnv, "side_chat.api_key_env"),
            (ConfigField::SideChatSystemPrompt, "side_chat.system_prompt"),
            (
                ConfigField::SideChatProviderProfile,
                "side_chat.provider_profile",
            ),
            (
                ConfigField::SideChatContextWindow,
                "side_chat.context_window",
            ),
            (
                ConfigField::SideChatRequestTimeoutMs,
                "side_chat.request_timeout_ms",
            ),
            (
                ConfigField::SideChatConnectTimeoutMs,
                "side_chat.connect_timeout_ms",
            ),
            (ConfigField::SideChatMaxRetries, "side_chat.max_retries"),
        ];
        for (field, key) in fields {
            assert_eq!(field.label(), key);
            assert_eq!(
                field.toml_path(),
                ("side_chat", key.trim_start_matches("side_chat."))
            );
            assert_eq!(field.env_override(), None);
        }

        let base = ResolvedConfig::default();
        let configured = build_resolved_config_from_key_values(
            &base,
            vec![
                (
                    ConfigField::SideChatBaseUrl.label().to_string(),
                    " https://side.example.test/v1/ ".to_string(),
                ),
                (
                    ConfigField::SideChatModel.label().to_string(),
                    "side-model".to_string(),
                ),
                (
                    ConfigField::SideChatApiKeyEnv.label().to_string(),
                    " SIDE_KEY ".to_string(),
                ),
                (
                    ConfigField::SideChatSystemPrompt.label().to_string(),
                    "  side instructions  ".to_string(),
                ),
                (
                    ConfigField::SideChatProviderProfile.label().to_string(),
                    "openai_compatible".to_string(),
                ),
                (
                    ConfigField::SideChatContextWindow.label().to_string(),
                    "65536".to_string(),
                ),
                (
                    ConfigField::SideChatRequestTimeoutMs.label().to_string(),
                    "45000".to_string(),
                ),
                (
                    ConfigField::SideChatConnectTimeoutMs.label().to_string(),
                    "5000".to_string(),
                ),
                (
                    ConfigField::SideChatMaxRetries.label().to_string(),
                    "4".to_string(),
                ),
            ],
        )
        .expect("valid Side Chat field values");

        assert_eq!(configured.model.model, base.model.model);
        assert_eq!(configured.model.base_url, base.model.base_url);
        assert_eq!(configured.model.system_prompt, base.model.system_prompt);
        assert_eq!(configured.model.api_key_env, base.model.api_key_env);
        assert_eq!(
            configured.side_chat.base_url,
            "https://side.example.test/v1"
        );
        assert_eq!(configured.side_chat.model, "side-model");
        assert_eq!(
            configured.side_chat.api_key_env.as_deref(),
            Some("SIDE_KEY")
        );
        assert_eq!(configured.side_chat.system_prompt, "side instructions");
        assert_eq!(
            configured.side_chat.provider_profile,
            crate::config::ProviderProfile::OpenAiCompatible
        );
        assert_eq!(configured.side_chat.context_window, 65_536);
        assert_eq!(configured.side_chat.request_timeout_ms, 45_000);
        assert_eq!(configured.side_chat.connect_timeout_ms, 5_000);
        assert_eq!(configured.side_chat.max_retries, 4);

        let secret = "side-url-secret";
        let error = build_resolved_config_from_key_values(
            &base,
            vec![(
                ConfigField::SideChatBaseUrl.label().to_string(),
                format!("https://user:{secret}@side.example.test/v1"),
            )],
        )
        .expect_err("URL-borne Side Chat credentials are rejected");
        assert!(error.contains("side_chat.base_url"), "{error}");
        assert!(!error.contains(secret), "{error}");

        let cleared = build_resolved_config_from_key_values(
            &configured,
            vec![(
                ConfigField::SideChatSystemPrompt.label().to_string(),
                String::new(),
            )],
        )
        .expect("blank Side Chat prompt clears only the prompt");
        assert!(cleared.side_chat.system_prompt.is_empty());
        let cleared_reference = build_resolved_config_from_key_values(
            &configured,
            vec![(
                ConfigField::SideChatApiKeyEnv.label().to_string(),
                String::new(),
            )],
        )
        .expect("blank Side reference clears it");
        assert_eq!(cleared_reference.side_chat.api_key_env, None);
        assert_eq!(cleared_reference.model.api_key_env, base.model.api_key_env);
    }

    #[test]
    fn host_owned_generation_classification_keeps_compatibility_fields_out_of_current_uis() {
        let classified = ConfigField::ALL
            .into_iter()
            .filter(|field| field.is_host_owned_generation())
            .map(ConfigField::label)
            .collect::<Vec<_>>();

        assert_eq!(
            classified,
            vec![
                "model.temperature",
                "model.top_p",
                "model.top_k",
                "model.presence_penalty",
                "model.frequency_penalty",
                "model.seed",
                "model.stop_sequences",
                "model.max_output_tokens",
                "model.supports_reasoning",
                "model.extra_body_json",
            ]
        );
    }

    #[test]
    fn sensitive_field_owner_exposes_only_configured_state_to_public_projections() {
        let mut config = ResolvedConfig::default();
        let secrets = [
            "model-header-super-secret",
            "model-body-super-secret",
            "docling-header-super-secret",
            "mcp-header-super-secret",
        ];
        config
            .model
            .extra_headers
            .insert("Authorization".to_string(), secrets[0].to_string());
        config.model.extra_body_json = Some(serde_json::json!({"token": secrets[1]}));
        config
            .docling
            .headers
            .insert("Authorization".to_string(), secrets[2].to_string());
        config.mcp.servers[0]
            .headers
            .insert("Authorization".to_string(), secrets[3].to_string());

        let sensitive = ConfigField::ALL
            .into_iter()
            .filter(|field| field.is_sensitive())
            .collect::<Vec<_>>();
        assert_eq!(
            sensitive,
            vec![
                ConfigField::ExtraHeadersJson,
                ConfigField::ExtraBodyJson,
                ConfigField::DoclingHeadersJson,
                ConfigField::McpServersJson,
            ]
        );
        for field in sensitive {
            let public = field.public_value(&config);
            assert!(public.sensitive);
            assert!(public.configured);
            assert!(public.value.is_empty());
            let public_debug = format!("{public:?}");
            for secret in secrets {
                assert!(!public_debug.contains(secret));
            }
            assert!(
                secrets
                    .iter()
                    .any(|secret| field.editor_value(&config).contains(secret)),
                "internal editor value for {} must retain its mutation input",
                field.label()
            );
        }

        let ordinary = ConfigField::Model.public_value(&config);
        assert!(!ordinary.sensitive);
        assert!(ordinary.configured);
        assert_eq!(ordinary.value, config.model.model);
    }

    #[test]
    fn redacted_sensitive_inputs_preserve_raw_config_until_an_explicit_json_replacement() {
        let mut base = ResolvedConfig::default();
        base.model
            .extra_headers
            .insert("Authorization".to_string(), "model-secret".to_string());
        base.docling
            .headers
            .insert("Authorization".to_string(), "docling-secret".to_string());
        base.mcp.servers[0]
            .headers
            .insert("Authorization".to_string(), "mcp-secret".to_string());

        let preserved = build_resolved_config_from_key_values(
            &base,
            vec![
                (
                    ConfigField::ExtraHeadersJson.label().to_string(),
                    String::new(),
                ),
                (
                    ConfigField::DoclingHeadersJson.label().to_string(),
                    " ".to_string(),
                ),
                (
                    ConfigField::McpServersJson.label().to_string(),
                    String::new(),
                ),
            ],
        )
        .expect("redacted public values preserve configured raw inputs");
        assert_eq!(preserved.model.extra_headers, base.model.extra_headers);
        assert_eq!(preserved.docling.headers, base.docling.headers);
        assert_eq!(
            preserved.mcp.servers[0].headers,
            base.mcp.servers[0].headers
        );

        let cleared = build_resolved_config_from_key_values(
            &base,
            vec![
                (
                    ConfigField::ExtraHeadersJson.label().to_string(),
                    "{}".to_string(),
                ),
                (
                    ConfigField::DoclingHeadersJson.label().to_string(),
                    "{}".to_string(),
                ),
                (
                    ConfigField::McpServersJson.label().to_string(),
                    "[]".to_string(),
                ),
            ],
        )
        .expect("explicit empty JSON replaces configured raw inputs");
        assert!(cleared.model.extra_headers.is_empty());
        assert!(cleared.docling.headers.is_empty());
        assert!(cleared.mcp.servers.is_empty());
    }

    #[test]
    fn descriptor_exposes_canonical_editor_shapes_and_bounds() {
        let context = ConfigField::ContextWindow.descriptor();
        assert_eq!(context.value_type(), ConfigFieldValueType::Integer);
        assert_eq!(context.integer_min(), Some(1));
        assert_eq!(context.integer_max(), Some(u32::MAX as u64));

        let parallel = ConfigField::MaxParallelPredictions.descriptor();
        assert_eq!(parallel.integer_min(), Some(1));
        assert_eq!(parallel.integer_max(), Some(u32::MAX as u64));

        for field in [
            ConfigField::MultiAgentMaxAgents,
            ConfigField::MultiAgentMaxModelRequests,
        ] {
            assert_eq!(field.descriptor().integer_min(), Some(1));
        }

        let timeout = ConfigField::RequestTimeoutMs.descriptor();
        assert_eq!(timeout.integer_min(), Some(1));
        assert_eq!(timeout.integer_max(), Some(3_600_000));

        let access = ConfigField::AccessMode.descriptor();
        assert_eq!(access.value_type(), ConfigFieldValueType::Enum);
        assert_eq!(access.options(), &["default", "auto_review", "full_access"]);

        let profile = ConfigField::ProviderProfile.descriptor();
        assert_eq!(profile.value_type(), ConfigFieldValueType::Enum);
        assert_eq!(
            profile.options(),
            &[
                "lm_studio",
                "openai_compatible",
                "openai_responses",
                "lm_studio_chat_completions",
            ]
        );
        let side_profile = ConfigField::SideChatProviderProfile.descriptor();
        assert_eq!(side_profile.value_type(), profile.value_type());
        assert_eq!(side_profile.options(), profile.options());
        assert_eq!(
            ConfigField::SideChatContextWindow
                .descriptor()
                .integer_min(),
            Some(1)
        );
        assert_eq!(
            ConfigField::SideChatRequestTimeoutMs
                .descriptor()
                .integer_max(),
            Some(3_600_000)
        );
        let side_connect_timeout = ConfigField::SideChatConnectTimeoutMs.descriptor();
        assert_eq!(side_connect_timeout.integer_min(), Some(1));
        assert_eq!(side_connect_timeout.integer_max(), Some(i64::MAX as u64));
        assert!(!ConfigField::ApiKeyEnv.descriptor().required());
        assert!(!ConfigField::SideChatApiKeyEnv.descriptor().required());
    }

    #[test]
    fn every_integer_descriptor_bound_is_enforced_by_the_neutral_builder() {
        let base = ResolvedConfig::default();
        for field in ConfigField::ALL {
            let descriptor = field.descriptor();
            if descriptor.value_type() != ConfigFieldValueType::Integer {
                continue;
            }
            if let Some(minimum) = descriptor.integer_min() {
                build_resolved_config_from_key_values(
                    &base,
                    vec![(descriptor.key().to_string(), minimum.to_string())],
                )
                .unwrap_or_else(|error| {
                    panic!(
                        "{} rejected its declared minimum: {error}",
                        descriptor.key()
                    )
                });
                if let Some(below_minimum) = minimum.checked_sub(1) {
                    let error = build_resolved_config_from_key_values(
                        &base,
                        vec![(descriptor.key().to_string(), below_minimum.to_string())],
                    )
                    .unwrap_err();
                    assert!(
                        error.contains(descriptor.key()),
                        "{} lower-bound error omitted the field key: {error}",
                        descriptor.key(),
                    );
                }
            }
            if let Some(maximum) = descriptor.integer_max() {
                let valid_maximum = if field == ConfigField::CompactionBudgetTokens {
                    u64::from(
                        crate::llm::model_policy::ContextWindowLimits::resolve(
                            base.model.context_window,
                            base.session.overflow_margin_tokens,
                        )
                        .effective_full,
                    )
                } else {
                    maximum
                };
                build_resolved_config_from_key_values(
                    &base,
                    vec![(descriptor.key().to_string(), valid_maximum.to_string())],
                )
                .unwrap_or_else(|error| {
                    panic!(
                        "{} rejected its declared maximum: {error}",
                        descriptor.key()
                    )
                });
                if valid_maximum < maximum {
                    let error = build_resolved_config_from_key_values(
                        &base,
                        vec![(
                            descriptor.key().to_string(),
                            (valid_maximum + 1).to_string(),
                        )],
                    )
                    .unwrap_err();
                    assert!(error.contains(descriptor.key()), "{error}");
                }
                if let Some(above_maximum) = maximum.checked_add(1) {
                    let error = build_resolved_config_from_key_values(
                        &base,
                        vec![(descriptor.key().to_string(), above_maximum.to_string())],
                    )
                    .unwrap_err();
                    assert!(
                        error.contains(descriptor.key()),
                        "{} upper-bound error omitted the field key: {error}",
                        descriptor.key(),
                    );
                }
            }
        }
    }

    #[test]
    fn optional_provider_numbers_reject_non_finite_values() {
        let base = ResolvedConfig::default();
        for field in [
            ConfigField::Temperature,
            ConfigField::TopP,
            ConfigField::PresencePenalty,
            ConfigField::FrequencyPenalty,
        ] {
            for value in ["NaN", "inf", "-inf"] {
                let error = build_resolved_config_from_key_values(
                    &base,
                    vec![(field.label().to_string(), value.to_string())],
                )
                .unwrap_err();
                assert_eq!(
                    error,
                    format!("config field `{}` must be finite", field.label())
                );
            }
        }
    }

    #[test]
    fn neutral_builder_preserves_stable_key_and_complete_empty_contract() {
        let base = ResolvedConfig::default();
        let changed = build_resolved_config_from_key_values(
            &base,
            vec![(
                ConfigField::Model.label().to_string(),
                "next-model".to_string(),
            )],
        )
        .expect("valid stable-key update");
        assert_eq!(changed.model.model, "next-model");

        let openai_compatible = build_resolved_config_from_key_values(
            &base,
            vec![
                (
                    ConfigField::ProviderProfile.label().to_string(),
                    "openai_compatible".to_string(),
                ),
                (
                    ConfigField::ApiKeyEnv.label().to_string(),
                    "OPENAI_API_KEY".to_string(),
                ),
            ],
        )
        .expect("valid atomic provider profile update");
        assert_eq!(
            openai_compatible.model.provider_profile,
            crate::config::ProviderProfile::OpenAiCompatible
        );
        assert_eq!(
            openai_compatible.model.api_key_env.as_deref(),
            Some("OPENAI_API_KEY")
        );

        let error = build_resolved_config_from_key_values(
            &base,
            vec![(ConfigField::Model.label().to_string(), String::new())],
        )
        .expect_err("required model must stay non-empty");
        assert!(error.contains("model.model must not be empty"));

        let duplicate = build_resolved_config_from_key_values(
            &base,
            vec![
                (ConfigField::Model.label().to_string(), "first".to_string()),
                (ConfigField::Model.label().to_string(), "second".to_string()),
            ],
        )
        .expect_err("duplicate stable keys must remain invalid");
        assert_eq!(duplicate, "duplicate config field key: model.model");

        let unknown = build_resolved_config_from_key_values(
            &base,
            vec![("model.unknown".to_string(), "value".to_string())],
        )
        .expect_err("unknown stable keys must remain invalid");
        assert_eq!(unknown, "unknown config field key: model.unknown");
    }

    #[test]
    fn fre_is_opt_in_and_preserves_other_session_settings() {
        let mut base = ResolvedConfig::default();
        assert!(!base.session.fre_enabled);
        base.session.overflow_margin_tokens = 777;
        for value in ["true", "false"] {
            base = build_resolved_config_from_key_values(
                &base,
                vec![("session.fre_enabled".into(), value.into())],
            )
            .unwrap();
            assert_eq!(base.session.fre_enabled, value == "true");
            assert_eq!(base.session.overflow_margin_tokens, 777);
        }
        assert!(
            build_resolved_config_from_key_values(
                &base,
                vec![("session.fre_enabled".into(), "maybe".into())]
            )
            .is_err()
        );
    }

    #[test]
    fn enabled_docling_uses_the_neutral_http_endpoint_validator() {
        let base = ResolvedConfig::default();
        let resolved = build_resolved_config_from_key_values(
            &base,
            vec![
                (
                    ConfigField::DoclingEnabled.label().to_string(),
                    "true".to_string(),
                ),
                (
                    ConfigField::DoclingBaseUrl.label().to_string(),
                    " https://docling.example.test/api/ ".to_string(),
                ),
            ],
        )
        .expect("valid Docling endpoint");
        assert_eq!(
            resolved.docling.base_url,
            "https://docling.example.test/api"
        );

        for invalid in [
            "not-an-absolute-url",
            "file:///tmp/docling.sock",
            "https://user:super-secret@docling.example.test",
            "https://docling.example.test?api_key=hidden",
            "https://docling.example.test#hidden",
        ] {
            let error = build_resolved_config_from_key_values(
                &base,
                vec![
                    (
                        ConfigField::DoclingEnabled.label().to_string(),
                        "true".to_string(),
                    ),
                    (
                        ConfigField::DoclingBaseUrl.label().to_string(),
                        invalid.to_string(),
                    ),
                ],
            )
            .expect_err("invalid enabled Docling endpoint");
            assert!(error.contains("docling.base_url"), "{error}");
            assert!(!error.contains("super-secret"));
            assert!(!error.contains("hidden"));
            assert!(!error.contains(invalid));
        }

        let disabled = build_resolved_config_from_key_values(
            &base,
            vec![(
                ConfigField::DoclingBaseUrl.label().to_string(),
                "not-used-while-disabled".to_string(),
            )],
        )
        .expect("disabled Docling preserves an inactive draft value");
        assert!(!disabled.docling.enabled);
        assert_eq!(disabled.docling.base_url, "not-used-while-disabled");
    }
}
