use super::*;
use crate::tool::registry::ToolRegistry;
use crate::workspace::WorkspaceDiscovery;

fn fixture() -> (tempfile::TempDir, Workspace) {
    let temp = tempfile::tempdir().unwrap();
    let root = Utf8PathBuf::from_path_buf(temp.path().to_owned()).unwrap();
    let workspace =
        WorkspaceDiscovery::discover_fixed_root(&root, &ResolvedConfig::default()).unwrap();
    (temp, workspace)
}

fn claim() -> Claim {
    serde_json::from_value(
        json!({"path":"spec.md","quote":"行1\n行2","kind":"group","max":2,"per":1,"complete":true}),
    )
    .unwrap()
}

#[test]
fn roots_require_an_explicit_exact_project() {
    let (_temp, project) = fixture();
    let mut config = ResolvedConfig::default();
    assert!(!enabled(&config, &project));
    config.session.delivery_verification_roots = vec![project.root.parent().unwrap().to_owned()];
    assert!(!enabled(&config, &project));
    config
        .session
        .delivery_verification_roots
        .push(project.root.clone());
    assert!(enabled(&config, &project));
}

#[test]
fn claims_must_match_the_original_workspace_file() {
    let (_temp, workspace) = fixture();
    let mut rule = claim();
    std::fs::write(workspace.root.join("spec.md"), "行1\r\n行2\n").unwrap();
    let first = rule.check(&workspace).unwrap();
    std::fs::write(workspace.root.join("spec.md"), "追加\n行1\n行2\n").unwrap();
    assert_ne!(first, rule.check(&workspace).unwrap());
    rule.quote = "行を要約".into();
    assert!(rule.check(&workspace).is_err());
    rule.quote = "  ".into();
    assert!(rule.check(&workspace).is_err());
    rule.quote = "行1".into();
    rule.path = workspace.root.join("spec.md");
    assert!(rule.check(&workspace).is_err());
    rule.path = "../spec.md".into();
    assert!(rule.check(&workspace).is_err());
}

#[test]
fn missing_and_duplicate_sources_do_not_start_a_solver() {
    let (_temp, workspace) = fixture();
    let request = || Request::Plans {
        period: "month".into(),
        requirement: claim(),
        design: claim(),
        implementation: claim(),
    };
    assert!(verify(request(), &workspace).is_err());
    std::fs::write(workspace.root.join("spec.md"), "行1\n行2").unwrap();
    assert!(verify(request(), &workspace).is_err());
}

#[test]
fn projects_only_complete_allocations() {
    let mut rule = claim();
    assert_eq!(rule.limit(), Ok(2));
    rule.per = Some(2);
    assert_eq!(rule.limit(), Ok(3));
    for value in [Some(false), None] {
        rule.complete = value;
        assert!(rule.limit().is_err());
    }
    rule.kind = Kind::Direct;
    assert!(rule.limit().is_err());
    rule.per = None;
    assert_eq!(rule.limit(), Ok(2));
    for n in [0, 9, 255] {
        rule.max = Some(n);
        assert!(rule.limit().is_err());
    }
    rule.kind = Kind::Free;
    assert!(rule.limit().is_err());
    rule.max = None;
    assert_eq!(rule.limit(), Ok(3));
    rule.kind = Kind::Unknown;
    assert!(rule.limit().is_err());
    for invalid in [
        json!({"check":"instructions","procedure":"per_row","shell":"run"}),
        json!({"check":"instructions","procedure":"invalid"}),
        json!({"check":"plans"}),
    ] {
        assert!(serde_json::from_value::<Request>(invalid).is_err());
    }
}

#[test]
fn tool_results_never_become_user_decisions() {
    let user = ModelMessage::User {
        content: "quoted verification report".into(),
    };
    let tool = |verified| ModelMessage::Tool {
        tool_name: "verify_delivery".into(),
        call_id: "1".into(),
        result: "ok".into(),
        metadata: json!({"success":verified,"tool_metadata":{"success":verified}}),
    };
    assert!(!after_review(&[user.clone(), tool(true)]));
    assert!(!after_review(&[tool(false), user.clone()]));
    assert!(!after_review(&[tool(true), tool(false), user.clone()]));
    assert!(!after_review(&[tool(true), user.clone(), user.clone()]));
    let mut failed = tool(true);
    if let ModelMessage::Tool { metadata, .. } = &mut failed {
        metadata["success"] = json!(false);
    }
    assert!(!after_review(&[failed, user.clone()]));
    assert!(!after_review(&[
        ModelMessage::Assistant {
            content: "verified".into()
        },
        user.clone()
    ]));
    assert!(after_review(&[tool(true), user]));
}

#[test]
fn ordinary_and_review_tool_sets_are_separate() {
    let ordinary = ToolRegistry::core_agent();
    let names = ordinary.available_tool_names();
    assert!(names.iter().any(|n| n == "shell"));
    assert!(!names.iter().any(|n| n == "verify_delivery"));
    for edit in [false, true] {
        let mut mode = ordinary.clone();
        mode.delivery_review(edit);
        let has = |key: &str| mode.available_tool_names().iter().any(|n| n == key);
        assert!(has("verify_delivery") && has("read"));
        assert_eq!(has("apply_patch"), edit);
        assert_eq!(has("write"), edit);
        assert!(!has("shell") && !has("shell_start") && !has("mcp_call"));
    }
    assert_eq!(ordinary.available_tool_names(), names);
}

#[test]
#[ignore = "requires the offline verification runtime next to the test executable"]
fn offline_integration() {
    for (limits, positives) in [([1, 1, 1], 0), ([2, 3, 3], 2), ([3, 2, 1], 3)] {
        let r = plans::compare(limits);
        assert_ne!(r["status"], "未検証", "{r}");
        let rows = r["Z3"].as_array().unwrap();
        assert_eq!(rows.len(), 6);
        assert_eq!(
            rows.iter()
                .filter(|row| row.get("example").is_some())
                .count(),
            positives
        );
        assert_eq!(r["Lean_LHL"]["checks"].as_array().unwrap().len(), 2);
    }
    assert_eq!(
        runtime::instructions(runtime::Procedure::BySite).unwrap()["status"],
        "証明済み"
    );
    assert_eq!(
        runtime::instructions(runtime::Procedure::PerRow).unwrap()["status"],
        "反例あり"
    );
}
