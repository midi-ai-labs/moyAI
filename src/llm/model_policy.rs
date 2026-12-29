use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::agent::mode::CollaborationMode;
use crate::config::ResolvedConfig;
use crate::config::model::{ProviderApiMode, ProviderReasoningCapability, ReasoningSummary};
use crate::error::AgentError;
use crate::llm::{ModelCapabilities, ModelProfile, ReasoningRequest};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputModality {
    Text,
    Image,
}

#[derive(Clone)]
pub struct ModelPolicy {
    pub id: String,
    pub base_instructions: String,
    /// moyAI-local input-accounting budget before Codex-style headroom.
    pub context_window: u32,
    pub working_context_token_limit: u32,
    /// Effective full input limit after Codex's 95% headroom and any
    /// non-inverting configured overflow margin.
    pub effective_context_token_limit: u32,
    pub input_modalities: BTreeSet<InputModality>,
    pub supports_tools: bool,
    pub supports_parallel_tool_calls: bool,
}

impl std::fmt::Debug for ModelPolicy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ModelPolicy")
            .field("id", &self.id)
            .field(
                "base_instructions_chars",
                &self.base_instructions.chars().count(),
            )
            .field("context_window", &self.context_window)
            .field(
                "working_context_token_limit",
                &self.working_context_token_limit,
            )
            .field(
                "effective_context_token_limit",
                &self.effective_context_token_limit,
            )
            .field("input_modalities", &self.input_modalities)
            .field("supports_tools", &self.supports_tools)
            .field(
                "supports_parallel_tool_calls",
                &self.supports_parallel_tool_calls,
            )
            .finish()
    }
}

// `ModelProfile` retains this field for old serialized/request-construction
// compatibility. Provider transports do not serialize it, and policy must not
// copy a legacy moyAI generation setting into a new request.
const RETIRED_MAX_OUTPUT_TOKENS_PLACEHOLDER: u32 = 1;

impl ModelPolicy {
    pub fn from_config(config: &ResolvedConfig) -> Self {
        let mut input_modalities = BTreeSet::from([InputModality::Text]);
        if config.model.supports_images {
            input_modalities.insert(InputModality::Image);
        }
        let context_limits = ContextWindowLimits::resolve(
            config.model.context_window,
            config.session.overflow_margin_tokens,
        );
        let builtin_instructions = format!(
            "{}\n\n{}\n\n{}",
            include_str!("../../assets/prompts/system.md").trim(),
            include_str!("../../assets/prompts/profile_default.md").trim(),
            crate::system_prompt::DOCUMENTATION_INSTRUCTIONS.trim()
        );
        Self {
            id: config.model.model.clone(),
            base_instructions: crate::system_prompt::append_user_configured_system_prompt(
                &builtin_instructions,
                Some(&config.model.system_prompt),
            ),
            context_window: config.model.context_window,
            working_context_token_limit: context_limits.working.min(
                config
                    .model
                    .compaction_budget_tokens
                    .unwrap_or(context_limits.working),
            ),
            effective_context_token_limit: context_limits.effective_full,
            input_modalities,
            supports_tools: config.model.supports_tools,
            supports_parallel_tool_calls: config.model.parallel_tool_calls,
        }
    }

    /// Automatic compaction trigger captured with the turn; generation remains host-owned.
    pub fn compaction_budget_tokens(&self) -> u32 {
        self.working_context_token_limit
    }

    pub fn transport_profile(
        &self,
        provider_profile: crate::config::ProviderProfile,
    ) -> ModelProfile {
        ModelProfile {
            name: self.id.clone(),
            // Transport admission receives the immutable effective input-accounting
            // window. Provider load-time context remains host-owned and is not derived
            // from this value or projected as a generation override.
            context_window: self.effective_context_token_limit,
            max_output_tokens: RETIRED_MAX_OUTPUT_TOKENS_PLACEHOLDER,
            provider_profile,
            capabilities: ModelCapabilities {
                supports_tools: self.supports_tools,
                supports_reasoning: false,
                supports_images: self.input_modalities.contains(&InputModality::Image),
            },
        }
    }
}

/// The single owner of the relationship between advertised, working, and hard
/// local input-accounting limits.
///
/// Codex starts automatic compaction at 90% of the local context budget and
/// treats 95% as the effective full input window. A configured overflow margin
/// may lower the hard limit only when the result remains strictly above the
/// working limit. `max_output_tokens` is intentionally absent: it is a
/// generation cap, not an input reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextWindowLimits {
    pub working: u32,
    pub effective_full: u32,
}

impl ContextWindowLimits {
    const INPUT_PERCENT: u32 = 95;
    const WORKING_PERCENT: u32 = 90;
    /// Diagnostics store the effective input limit, not the advertised
    /// window. A direct host may only have been resolved inside the run.
    /// Recover it for display only when the policy has a unique preimage.
    pub(crate) fn recorded_window(effective: u32, margin: u32, current: u32) -> Option<u32> {
        let matches = |n| n > 0 && Self::resolve(n, margin as usize).effective_full == effective;
        if matches(current) {
            return Some(current);
        }
        let first = (u64::from(effective) * 100).div_ceil(u64::from(Self::INPUT_PERCENT));
        let working = (u64::from(effective.saturating_sub(1)) * 100)
            .div_ceil(u64::from(Self::WORKING_PERCENT));
        let mut answer = None;
        // The rounded percentage has at most two candidates. A small
        // window can also use the minimum hard limit. Check each with resolve.
        for n in [
            first,
            first + 1,
            working,
            working + 1,
            u64::from(effective) + u64::from(margin),
        ] {
            if let Ok(n) = u32::try_from(n)
                && matches(n)
            {
                if answer.is_some_and(|v| v != n) {
                    return None;
                }
                answer = Some(n);
            }
        }
        answer
    }

    pub(crate) fn resolve(
        advertised_context_window: u32,
        configured_overflow_margin_tokens: usize,
    ) -> Self {
        let working = percentage_of(advertised_context_window, Self::WORKING_PERCENT);
        let minimum_hard = working.saturating_add(1).min(advertised_context_window);
        let codex_effective_full =
            percentage_of(advertised_context_window, Self::INPUT_PERCENT).max(minimum_hard);
        let configured_margin = configured_overflow_margin_tokens.min(u32::MAX as usize) as u32;
        let margin_limited = advertised_context_window.saturating_sub(configured_margin);
        let effective_full = if margin_limited > working {
            codex_effective_full.min(margin_limited)
        } else {
            // A fixed margin must never make the hard boundary precede
            // automatic compaction. Ignore that invalid cap and retain the
            // Codex effective window.
            codex_effective_full
        };
        Self {
            working,
            effective_full,
        }
    }
}

fn percentage_of(value: u32, percent: u32) -> u32 {
    (u64::from(value) * u64::from(percent) / 100).min(u64::from(u32::MAX)) as u32
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub api_mode: ProviderApiMode,
    pub reasoning: ProviderReasoningCapability,
}

impl ProviderCapabilities {
    pub fn from_config(config: &ResolvedConfig) -> Self {
        let api_mode = config.model.provider_profile.api_mode();
        Self {
            api_mode,
            reasoning: ProviderReasoningCapability::Unsupported,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedTurnPolicy {
    pub model: ModelPolicy,
    pub provider: ProviderCapabilities,
    pub reasoning: Option<ReasoningRequest>,
}

impl ResolvedTurnPolicy {
    pub fn resolve(
        mode: &CollaborationMode,
        model: ModelPolicy,
        provider: ProviderCapabilities,
        _reasoning_summary: ReasoningSummary,
    ) -> Result<Self, AgentError> {
        if let Some(model_override) = &mode.model_override {
            if model_override.trim() != model.id {
                return Err(AgentError::Message(format!(
                    "model override `{model_override}` has no explicit capability profile; configure that model before admitting the turn"
                )));
            }
        }
        Ok(Self {
            model,
            provider,
            reasoning: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::mode::{CollaborationMode, ModeKind};

    #[test]
    fn model_policy_does_not_branch_on_model_name_substrings() {
        let mut qwen = ResolvedConfig::default();
        qwen.model.model = "qwen/example".to_string();
        let mut other = qwen.clone();
        other.model.model = "other/example".to_string();
        assert_eq!(
            ModelPolicy::from_config(&qwen).base_instructions,
            ModelPolicy::from_config(&other).base_instructions
        );
    }

    #[test]
    fn main_system_prompt_is_appended_after_the_unchanged_builtin_prompt() {
        let builtin = format!(
            "{}\n\n{}\n\n{}",
            include_str!("../../assets/prompts/system.md").trim(),
            include_str!("../../assets/prompts/profile_default.md").trim(),
            crate::system_prompt::DOCUMENTATION_INSTRUCTIONS.trim()
        );
        let config = ResolvedConfig::default();
        assert_eq!(ModelPolicy::from_config(&config).base_instructions, builtin);

        let mut configured = config;
        configured.model.system_prompt = "  first rule\n  second rule  ".to_string();
        let instructions = ModelPolicy::from_config(&configured).base_instructions;
        assert_eq!(
            instructions,
            format!("{builtin}\n\n## User-configured system prompt\n\nfirst rule\n  second rule")
        );
        assert_eq!(
            instructions
                .matches("## User-configured system prompt")
                .count(),
            1
        );

        let debug = format!("{:?}", ModelPolicy::from_config(&configured));
        assert!(!debug.contains("first rule"));
        assert!(debug.contains("base_instructions_chars"));
    }

    #[test]
    fn turn_policy_uses_the_single_model_tool_capability_owner() {
        let config = ResolvedConfig::default();
        let resolved = ResolvedTurnPolicy::resolve(
            &CollaborationMode::resolve(ModeKind::Default),
            ModelPolicy::from_config(&config),
            ProviderCapabilities::from_config(&config),
            ReasoningSummary::None,
        )
        .expect("policy");
        assert_eq!(
            resolved.model.supports_parallel_tool_calls,
            config.model.parallel_tool_calls
        );
    }

    #[test]
    fn legacy_generation_config_does_not_change_transport_policy() {
        let mut first = ResolvedConfig::default();
        first.model.max_output_tokens = 65_536;
        first.model.supports_reasoning = true;
        first.model.reasoning_effort = Some(crate::config::ReasoningEffort::High);
        first.model.chat_completions_reasoning_parameters =
            Some(crate::config::ChatCompletionsReasoningParameters::EffortAndSummary);
        let mut second = first.clone();
        second.model.max_output_tokens = 1_024;
        second.model.supports_reasoning = false;
        second.model.reasoning_effort = None;
        second.model.chat_completions_reasoning_parameters = None;

        let first_policy = ModelPolicy::from_config(&first);
        let second_policy = ModelPolicy::from_config(&second);
        let first_profile = first_policy.transport_profile(first.model.provider_profile);
        let second_profile = second_policy.transport_profile(second.model.provider_profile);

        assert_eq!(
            first_profile.max_output_tokens,
            RETIRED_MAX_OUTPUT_TOKENS_PLACEHOLDER
        );
        assert_eq!(
            first_profile.max_output_tokens,
            second_profile.max_output_tokens
        );
        assert!(!first_profile.capabilities.supports_reasoning);
        assert!(!second_profile.capabilities.supports_reasoning);
        assert_eq!(
            ProviderCapabilities::from_config(&first).reasoning,
            ProviderReasoningCapability::Unsupported
        );
        assert_eq!(
            ProviderCapabilities::from_config(&second).reasoning,
            ProviderReasoningCapability::Unsupported
        );
    }

    #[test]
    fn legacy_reasoning_config_and_mode_override_do_not_affect_turn_admission() {
        let mut config = ResolvedConfig::default();
        config.model.provider_profile = crate::config::ProviderProfile::OpenAiCompatible;
        config.model.supports_reasoning = false;
        config.model.reasoning_effort = Some(crate::config::ReasoningEffort::High);
        config.model.reasoning_summary = ReasoningSummary::Detailed;
        let mut mode = CollaborationMode::resolve(ModeKind::Default);
        mode.reasoning_effort_override = Some(crate::config::ReasoningEffort::Low);

        let resolved = ResolvedTurnPolicy::resolve(
            &mode,
            ModelPolicy::from_config(&config),
            ProviderCapabilities::from_config(&config),
            config.model.reasoning_summary,
        )
        .expect("legacy reasoning config must not participate in turn admission");

        assert!(resolved.reasoning.is_none());
        assert_eq!(
            resolved.provider.reasoning,
            ProviderReasoningCapability::Unsupported
        );
    }

    #[test]
    fn unprofiled_mode_model_override_fails_closed() {
        let config = ResolvedConfig::default();
        let mut mode = CollaborationMode::resolve(ModeKind::Default);
        mode.model_override = Some("unprofiled-model".to_string());
        let error = ResolvedTurnPolicy::resolve(
            &mode,
            ModelPolicy::from_config(&config),
            ProviderCapabilities::from_config(&config),
            ReasoningSummary::None,
        )
        .expect_err("capabilities must not be inherited by an id-only override");
        assert!(error.to_string().contains("no explicit capability profile"));
    }

    #[test]
    fn compaction_budget_defaults_to_working_limit_without_output_reservation() {
        for context_window in [1, 8_192, 32_768, 131_072] {
            let mut config = ResolvedConfig::default();
            config.model.context_window = context_window;
            for legacy_output in [1, 32_768, 65_536] {
                config.model.max_output_tokens = legacy_output;
                let policy = ModelPolicy::from_config(&config);
                assert_eq!(
                    policy.compaction_budget_tokens(),
                    ContextWindowLimits::resolve(
                        context_window,
                        config.session.overflow_margin_tokens
                    )
                    .working
                );
            }
        }
    }

    #[test]
    fn explicit_compaction_budget_is_captured_without_changing_transport_limit() {
        let mut config = ResolvedConfig::default();
        config.model.context_window = 131_072;
        config.model.compaction_budget_tokens = Some(98_304);
        config.normalize_and_validate_provider_runtime().unwrap();
        let policy = ModelPolicy::from_config(&config);
        config.model.compaction_budget_tokens = Some(65_536);

        assert_eq!(policy.compaction_budget_tokens(), 98_304);
        assert_eq!(policy.effective_context_token_limit, 124_518);
        let transport = policy.transport_profile(config.model.provider_profile);
        assert_eq!(transport.context_window, 124_518);
        assert_eq!(
            transport.max_output_tokens,
            RETIRED_MAX_OUTPUT_TOKENS_PLACEHOLDER
        );
    }

    #[test]
    fn explicit_compaction_threshold_cannot_delay_the_normal_working_boundary() {
        let mut config = ResolvedConfig::default();
        config.model.context_window = 131_072;
        config.model.compaction_budget_tokens = Some(124_518);
        config.normalize_and_validate_provider_runtime().unwrap();
        let policy = ModelPolicy::from_config(&config);
        assert_eq!(policy.working_context_token_limit, 117_964);
        assert_eq!(
            policy.compaction_budget_tokens(),
            policy.working_context_token_limit
        );
        assert_eq!(policy.effective_context_token_limit, 124_518);
    }

    #[test]
    fn working_context_is_ninety_percent_independent_of_max_output() {
        let mut config = ResolvedConfig::default();
        config.model.context_window = 131_072;
        config.model.max_output_tokens = 65_536;
        let large_output = ModelPolicy::from_config(&config);
        config.model.max_output_tokens = 8_192;
        let small_output = ModelPolicy::from_config(&config);

        assert_eq!(large_output.working_context_token_limit, 117_964);
        assert_eq!(large_output.effective_context_token_limit, 124_518);
        assert_eq!(
            large_output.working_context_token_limit,
            small_output.working_context_token_limit
        );
        assert_eq!(
            large_output.effective_context_token_limit,
            small_output.effective_context_token_limit
        );
    }

    #[test]
    fn small_context_ignores_a_margin_that_would_precede_compaction() {
        let mut config = ResolvedConfig::default();
        config.model.context_window = 8_192;
        config.session.overflow_margin_tokens = 1_024;

        let policy = ModelPolicy::from_config(&config);

        assert_eq!(policy.working_context_token_limit, 7_372);
        assert_eq!(policy.effective_context_token_limit, 7_782);
        assert!(
            policy.working_context_token_limit < policy.effective_context_token_limit,
            "hard context limit must remain after automatic compaction"
        );
        assert_eq!(
            policy
                .transport_profile(config.model.provider_profile)
                .context_window,
            policy.effective_context_token_limit
        );
    }

    #[test]
    fn a_safe_configured_margin_can_lower_the_effective_full_limit() {
        let limits = ContextWindowLimits::resolve(16_384, 1_024);

        assert_eq!(limits.working, 14_745);
        assert_eq!(limits.effective_full, 15_360);
        assert!(limits.working < limits.effective_full);
    }

    #[test]
    fn percentage_limits_do_not_overflow_large_profiles() {
        let limits = ContextWindowLimits::resolve(u32::MAX, 0);

        assert_eq!(limits.working, 3_865_470_565);
        assert_eq!(limits.effective_full, 4_080_218_930);
        assert!(limits.working < limits.effective_full);
    }
}
