use crate::agent::mode::ModeKind;
use crate::agent::step_context::StepContext;
use crate::llm::ToolSchema;
use crate::tool::ToolEffectClass;
use crate::tool::registry::ToolRegistry;

#[derive(Clone)]
pub struct ToolSpecPlan {
    router: ToolRegistry,
    model_visible_specs: Vec<ToolSchema>,
    parallel_tool_calls: bool,
}

impl ToolSpecPlan {
    pub fn build(step: &StepContext, registry: &ToolRegistry) -> Self {
        if !step.turn.policy.model.supports_tools {
            return Self {
                router: ToolRegistry::empty(),
                model_visible_specs: Vec::new(),
                parallel_tool_calls: false,
            };
        }

        let mut router = registry.clone();
        if step.turn.mode.kind == ModeKind::Plan {
            router.retain_effect_with_exceptions(
                ToolEffectClass::Read,
                step.external_tools.mcp.as_ref(),
                &[
                    "spawn_agent",
                    "send_message",
                    "followup_task",
                    "interrupt_agent",
                ],
            );
        }
        if step.turn.multi_agent_mode().is_none() {
            router.retain_tools(|name| {
                !matches!(
                    name,
                    "spawn_agent"
                        | "send_message"
                        | "followup_task"
                        | "wait_agent"
                        | "interrupt_agent"
                        | "list_agents"
                )
            });
        }
        if !step.external_tools.docling_enabled {
            router.retain_tools(|name| name != "docling_convert");
        }
        if step.external_tools.mcp.is_none() {
            router.retain_tools(|name| name != "mcp_call");
        }
        if !crate::tool::wait_remote_tasks::remote_wait_available(
            step.turn.resolved_config().runtime_config(),
        ) {
            router.retain_tools(|name| name != "wait_remote_tasks");
        }

        let model_visible_specs = router
            .specs()
            .into_iter()
            .map(|spec| ToolSchema {
                name: spec.name.to_string(),
                description: spec.description.to_string(),
                input_schema: spec.input_schema,
            })
            .collect::<Vec<_>>();
        // Shared delegation can yield a checkpoint for only one tool call at a time.
        let parallel_tool_calls = model_visible_specs.len() > 1
            && step.turn.policy.model.supports_parallel_tool_calls
            && !model_visible_specs
                .iter()
                .any(|spec| spec.name == "shared_delegate");
        Self {
            router,
            model_visible_specs,
            parallel_tool_calls,
        }
    }

    pub fn router(&self) -> &ToolRegistry {
        &self.router
    }

    pub fn model_visible_specs(&self) -> &[ToolSchema] {
        &self.model_visible_specs
    }

    pub fn parallel_tool_calls(&self) -> bool {
        self.parallel_tool_calls
    }

    pub fn tool_names(&self) -> Vec<String> {
        self.model_visible_specs
            .iter()
            .map(|spec| spec.name.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use camino::Utf8PathBuf;

    use super::*;
    use crate::agent::mode::{CollaborationMode, ModeKind};
    use crate::agent::step_context::ExternalToolSnapshot;
    use crate::agent::turn_context::TurnContext;
    use crate::config::ResolvedConfig;
    use crate::context::world_state::WorldState;
    use crate::llm::model_policy::{ModelPolicy, ProviderCapabilities, ResolvedTurnPolicy};
    use crate::protocol::TurnId;
    use crate::skill::SkillsSnapshot;

    fn step_for_config(mode_kind: ModeKind, config: &ResolvedConfig) -> StepContext {
        let mode = CollaborationMode::resolve(mode_kind);
        let policy = Arc::new(
            ResolvedTurnPolicy::resolve(
                &mode,
                ModelPolicy::from_config(config),
                ProviderCapabilities::from_config(config),
                config.model.reasoning_summary,
            )
            .expect("policy"),
        );
        StepContext {
            memory_index: None,
            turn: Arc::new(TurnContext {
                turn_id: TurnId::new(),
                admission_id: crate::session::AdmissionId::new(),
                mode,
                policy,
                config: Arc::new(
                    crate::config::ResolvedTurnConfig::from_effective(config)
                        .expect("valid provider endpoint"),
                ),
                goal: None,
                current_time: crate::context::current_time::CurrentTimeSnapshot::now(),
            }),
            world_state: WorldState {
                snapshot: Default::default(),
                rendered: String::new(),
            },
            skills: Arc::new(SkillsSnapshot {
                workspace_root: Utf8PathBuf::from("C:/workspace"),
                roots: Vec::new(),
                skills: Vec::new(),
            }),
            external_tools: ExternalToolSnapshot {
                docling_enabled: config.docling.enabled,
                mcp: config.mcp.enabled.then(|| config.mcp.clone()),
            },
        }
    }

    fn step(mode_kind: ModeKind) -> StepContext {
        step_for_config(mode_kind, &ResolvedConfig::default())
    }

    fn shared_registry(config: &ResolvedConfig, environments: &[String]) -> ToolRegistry {
        ToolRegistry::core_agent_for_config(config).with_shared_environments(
            "project",
            "parent-job",
            "parent-attempt",
            1,
            "current-environment",
            environments,
            &[],
        )
    }

    #[test]
    fn ordinary_tool_surfaces_keep_the_models_parallel_policy() {
        for supported in [false, true] {
            let mut config = ResolvedConfig::default();
            config.model.parallel_tool_calls = supported;
            let registry = ToolRegistry::core_agent_for_config(&config);
            for mode in [ModeKind::Default, ModeKind::Plan] {
                let plan = ToolSpecPlan::build(&step_for_config(mode, &config), &registry);
                assert!(plan.model_visible_specs().len() > 1);
                assert!(!plan.tool_names().contains(&"shared_delegate".into()));
                assert_eq!(plan.parallel_tool_calls(), supported);
                assert_eq!(plan.tool_names(), plan.router().available_tool_names());
            }
        }
    }

    #[test]
    fn shared_delegate_surface_disables_parallel_tool_calls() {
        for supported in [false, true] {
            let mut config = ResolvedConfig::default();
            config.model.parallel_tool_calls = supported;
            let registry = shared_registry(&config, &["child-environment".into()]);
            let plan = ToolSpecPlan::build(&step_for_config(ModeKind::Default, &config), &registry);
            assert!(plan.tool_names().contains(&"shared_delegate".into()));
            assert!(plan.tool_names().contains(&"read".into()));
            assert_eq!(plan.tool_names(), plan.router().available_tool_names());
            assert!(
                !plan.parallel_tool_calls(),
                "a surface with single-call shared delegation cannot advertise parallel calls"
            );
        }
    }

    #[test]
    fn shared_plan_surface_without_delegate_keeps_the_models_parallel_policy() {
        for supported in [false, true] {
            let mut config = ResolvedConfig::default();
            config.model.parallel_tool_calls = supported;
            let registry = shared_registry(&config, &["child-environment".into()]);
            let plan = ToolSpecPlan::build(&step_for_config(ModeKind::Plan, &config), &registry);
            assert!(!plan.tool_names().contains(&"shared_delegate".into()));
            assert!(plan.tool_names().contains(&"read".into()));
            assert!(plan.tool_names().contains(&"shared_services".into()));
            assert_eq!(plan.parallel_tool_calls(), supported);
            assert_eq!(plan.tool_names(), plan.router().available_tool_names());
        }
    }

    #[test]
    fn shared_surface_without_child_targets_keeps_the_models_parallel_policy() {
        for supported in [false, true] {
            let mut config = ResolvedConfig::default();
            config.model.parallel_tool_calls = supported;
            let registry = shared_registry(&config, &[]);
            let plan = ToolSpecPlan::build(&step_for_config(ModeKind::Default, &config), &registry);
            assert!(!plan.tool_names().contains(&"shared_delegate".into()));
            assert!(plan.tool_names().contains(&"shared_services".into()));
            assert_eq!(plan.parallel_tool_calls(), supported);
            assert_eq!(plan.tool_names(), plan.router().available_tool_names());
        }
    }

    #[test]
    fn remote_wait_is_advertised_and_routed_as_a_read_with_local_multi_agent_disabled() {
        let mut config = ResolvedConfig::default();
        config.multi_agent.enabled = false;
        config.mcp.enabled = true;
        config.mcp.servers[0].enabled = true;
        config.mcp.servers[0].remote_agent = true;
        config.mcp.servers[0].id = "hub-device-peer".into();
        let registry = ToolRegistry::core_agent_for_config(&config);
        for mode in [ModeKind::Default, ModeKind::Plan] {
            let plan = ToolSpecPlan::build(&step_for_config(mode, &config), &registry);
            assert!(plan.tool_names().contains(&"wait_remote_tasks".into()));
            assert!(!plan.tool_names().contains(&"wait_agent".into()));
            assert_eq!(plan.tool_names(), plan.router().available_tool_names());
            assert_eq!(
                plan.router()
                    .validate_call_effect("wait_remote_tasks", &serde_json::json!({}), &config.mcp)
                    .unwrap(),
                ToolEffectClass::Read
            );
        }
    }

    #[test]
    fn remote_wait_current_step_hides_stale_hub_registration() {
        let mut config = ResolvedConfig::default();
        config.mcp.enabled = true;
        config.mcp.servers[0].enabled = true;
        config.mcp.servers[0].remote_agent = true;
        config.mcp.servers[0].id = "hub-device-peer".into();
        let registry = ToolRegistry::core_agent_for_config(&config);
        config.mcp.servers[0].id = "manual-agent".into();
        for enabled in [true, false] {
            config.mcp.enabled = enabled;
            let plan = ToolSpecPlan::build(&step_for_config(ModeKind::Default, &config), &registry);
            assert!(!plan.tool_names().contains(&"wait_remote_tasks".into()));
            assert_eq!(plan.tool_names(), plan.router().available_tool_names());
            assert!(
                plan.router()
                    .validate_call_effect("wait_remote_tasks", &serde_json::json!({}), &config.mcp)
                    .is_err()
            );
        }
    }

    #[test]
    fn remote_wait_stays_available_for_configured_hub_when_live_directory_is_empty() {
        let mut config = ResolvedConfig::default();
        config.multi_agent.enabled = false;
        config.mcp.enabled = false;
        config.mcp.servers.clear();
        config.device_network.hub_url = "https://hub.example.test:9471".into();
        let registry = ToolRegistry::core_agent().with_config_overlays(&config);
        let plan = ToolSpecPlan::build(&step_for_config(ModeKind::Default, &config), &registry);
        assert!(plan.tool_names().contains(&"wait_remote_tasks".into()));
        assert!(!plan.tool_names().contains(&"mcp_call".into()));
        assert!(!plan.tool_names().contains(&"wait_agent".into()));
        assert_eq!(plan.tool_names(), plan.router().available_tool_names());
        assert_eq!(
            plan.router()
                .validate_call_effect("wait_remote_tasks", &serde_json::json!({}), &config.mcp)
                .unwrap(),
            ToolEffectClass::Read
        );
    }

    #[test]
    fn plan_mode_keeps_plan_projection_and_codex_collaboration_surface() {
        let mut config = ResolvedConfig::default();
        config.multi_agent.enabled = true;
        config.multi_agent.mode = crate::config::MultiAgentMode::Proactive;
        let registry = ToolRegistry::core_agent_for_config(&config);
        let plan = ToolSpecPlan::build(&step_for_config(ModeKind::Plan, &config), &registry);
        let names = plan.tool_names();
        assert!(!names.contains(&"apply_patch".to_string()));
        assert!(!names.contains(&"shell".to_string()));
        assert!(!names.contains(&"write".to_string()));
        assert!(!names.contains(&"create_goal".to_string()));
        assert!(!names.contains(&"update_goal".to_string()));
        assert!(names.contains(&"update_plan".to_string()));
        for name in [
            "spawn_agent",
            "send_message",
            "followup_task",
            "wait_agent",
            "interrupt_agent",
            "list_agents",
        ] {
            assert!(names.contains(&name.to_string()), "missing {name}");
            assert!(
                plan.router()
                    .validate_call_effect(name, &serde_json::json!({}), &config.mcp)
                    .is_ok(),
                "Plan must route collaboration tool {name}"
            );
        }
        assert!(
            plan.router()
                .available_tool_names()
                .iter()
                .all(|name| names.contains(name))
        );
    }

    #[test]
    fn default_mode_advertisement_and_router_are_identical() {
        let registry = ToolRegistry::core_agent();
        let plan = ToolSpecPlan::build(&step(ModeKind::Default), &registry);
        assert_eq!(plan.tool_names(), plan.router().available_tool_names());
    }

    #[test]
    fn history_retrieval_is_advertised_and_routed_as_a_read_in_both_modes() {
        let config = ResolvedConfig::default();
        let registry = ToolRegistry::core_agent_for_config(&config);
        for mode in [ModeKind::Default, ModeKind::Plan] {
            let plan = ToolSpecPlan::build(&step_for_config(mode, &config), &registry);
            assert!(plan.tool_names().contains(&"read_history".into()));
            assert_eq!(
                plan.router()
                    .validate_call_effect("read_history", &serde_json::json!({}), &config.mcp)
                    .unwrap(),
                ToolEffectClass::Read
            );
        }
    }

    #[test]
    fn every_agent_keeps_normal_and_collaboration_tools() {
        let mut config = ResolvedConfig::default();
        config.multi_agent.enabled = true;
        config.multi_agent.mode = crate::config::MultiAgentMode::Proactive;
        let registry = ToolRegistry::core_agent_for_config(&config);
        let step = step_for_config(ModeKind::Default, &config);

        let plan = ToolSpecPlan::build(&step, &registry);
        assert!(plan.tool_names().contains(&"spawn_agent".to_string()));
        assert!(plan.tool_names().contains(&"read".to_string()));
        assert!(plan.tool_names().contains(&"apply_patch".to_string()));
        for name in [
            "send_message",
            "followup_task",
            "wait_agent",
            "interrupt_agent",
            "list_agents",
        ] {
            assert!(
                plan.tool_names().contains(&name.to_string()),
                "missing {name}"
            );
        }
        assert_eq!(plan.tool_names(), plan.router().available_tool_names());
    }

    #[test]
    fn plan_mcp_router_allows_only_explicit_read_routes_at_execution() {
        let mut config = ResolvedConfig::default();
        config.mcp.enabled = true;
        config.mcp.servers[0].enabled = true;
        config.mcp.servers[0].tool_routes = vec![
            crate::config::McpToolRouteConfig {
                name: "inspect".to_string(),
                effect: ToolEffectClass::Read,
            },
            crate::config::McpToolRouteConfig {
                name: "write".to_string(),
                effect: ToolEffectClass::Mutation,
            },
        ];
        let registry = ToolRegistry::core_agent_for_config(&config);
        let step = step_for_config(ModeKind::Plan, &config);
        let plan = ToolSpecPlan::build(&step, &registry);

        assert!(plan.tool_names().contains(&"mcp_call".to_string()));
        assert!(
            plan.router()
                .validate_call_effect(
                    "mcp_call",
                    &serde_json::json!({"server_id": "docling"}),
                    &config.mcp,
                )
                .is_ok()
        );
        assert!(
            plan.router()
                .validate_call_effect(
                    "mcp_call",
                    &serde_json::json!({
                        "server_id": "docling",
                        "tool_name": "inspect"
                    }),
                    &config.mcp,
                )
                .is_ok()
        );
        for tool_name in ["write", "unconfigured"] {
            assert!(
                plan.router()
                    .validate_call_effect(
                        "mcp_call",
                        &serde_json::json!({
                            "server_id": "docling",
                            "tool_name": tool_name
                        }),
                        &config.mcp,
                    )
                    .is_err(),
                "Plan must reject MCP route {tool_name}"
            );
        }
    }
}
