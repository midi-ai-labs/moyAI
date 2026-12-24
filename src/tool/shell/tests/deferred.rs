use super::*;
use crate::error::ToolError;
use crate::tool::write::WriteTool;
use serde_json::json;

async fn open_fixture() -> ShellToolFixture {
    let mut f = shell_tool_fixture().await;
    f.config.permissions.access_mode = AccessMode::AutoReview;
    f.services
        .store
        .session_repo()
        .compare_and_set_root_session_access_mode(
            f.session.session.id,
            AccessMode::FullAccess,
            AccessMode::AutoReview,
        )
        .await
        .unwrap()
        .unwrap();
    f
}

#[tokio::test]
async fn legacy_elevation_never_runs_or_leaves_a_permission_to_approve() {
    for f in [open_fixture().await, shell_tool_fixture().await] {
        let (control, fence) = admit_test_run(&f).await;
        for tool in [
            &crate::tool::shell::ShellTool as &dyn Tool,
            &crate::tool::shell::ShellStartTool,
        ] {
            for mut request in [
                json!({"sandbox_permissions":"require_escalated","justification":"old request"}),
                json!({"sandbox_permissions":"require_escalated"}),
                json!({"justification":"old request"}),
            ] {
                request["command"] = json!("echo must-not-run > legacy.txt");
                let result = execute_tool_in_test_run(&f, tool, request, &control, &fence).await;
                assert!(matches!(
                    result,
                    Err(ToolError::PermissionDenied { ref reason, .. })
                        if reason.contains("write") && reason.contains("copy_from")
                ));
            }
        }
        assert!(!f.session.session.cwd.join("legacy.txt").exists());
        assert!(
            f.services
                .store
                .session_repo()
                .deferred_permissions(f.session.session.id)
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn deferred_exports_are_scoped_single_use_and_do_not_mutate_neighbors() {
    let f = open_fixture().await;
    let id = f.session.session.id;
    let repo = f.services.store.session_repo();
    let (control, fence) = admit_test_run(&f).await;
    let outside = Utf8PathBuf::from_path_buf(f._temp.path().join("result.bin")).unwrap();
    let neighbor = outside.with_file_name("neighbor.bin");
    let src = f.session.session.cwd.join("done.bin");
    std::fs::write(&src, [0, 0xff, 1]).unwrap();
    std::fs::write(&neighbor, b"keep").unwrap();
    let req = json!({"path":outside,"copy_from":"done.bin"});
    let denied = execute_tool_in_test_run(&f, &WriteTool, req.clone(), &control, &fence).await;
    assert!(
        matches!(&denied, Err(ToolError::PermissionDenied { .. })),
        "{:?}",
        denied.err()
    );
    // The dispatcher finishes settling each declined call before issuing another.
    drop(denied);
    assert!(!outside.exists());
    let mut items = repo.deferred_permissions(id).unwrap();
    assert_eq!(items.len(), 1);
    let item = items.pop().unwrap();
    assert!(item.reviewable && !item.resolved);
    assert!(
        !serde_json::to_string(&item)
            .unwrap()
            .contains(&item.identity)
    );
    assert!(
        !repo
            .consume_deferred_permission(crate::session::SessionId::new(), &item.id, &item.identity)
            .unwrap()
    );
    control.grant_once(id, item.identity.clone(), item.id.clone());
    let other = json!({"path":neighbor,"copy_from":"done.bin"});
    assert!(matches!(
        execute_tool_in_test_run(&f, &WriteTool, other, &control, &fence).await,
        Err(ToolError::PermissionDenied { .. })
    ));
    execute_tool_in_test_run(&f, &WriteTool, req.clone(), &control, &fence)
        .await
        .expect("the chosen copy");
    assert_eq!(std::fs::read(&outside).unwrap(), [0, 0xff, 1]);
    assert_eq!(std::fs::read(&neighbor).unwrap(), b"keep");
    assert_eq!(std::fs::read(&src).unwrap(), [0, 0xff, 1]);
    assert!(
        !repo
            .consume_deferred_permission(id, &item.id, &item.identity)
            .unwrap()
    );
    assert!(matches!(
        execute_tool_in_test_run(&f, &WriteTool, req, &control, &fence).await,
        Err(ToolError::PermissionDenied { .. })
    ));
    assert!(!control.is_cancelled());
}

#[tokio::test]
async fn deferred_overwrite_does_not_follow_a_changed_source() {
    let f = open_fixture().await;
    let session = f.session.session.id;
    let (control, fence) = admit_test_run(&f).await;
    let dst = Utf8PathBuf::from_path_buf(f._temp.path().join("shared.txt")).unwrap();
    let src = f.session.session.cwd.join("done.txt");
    std::fs::write(&src, "one").unwrap();
    std::fs::write(&dst, "original").unwrap();
    let req = json!({"path":dst,"copy_from":"done.txt"});
    let _ = execute_tool_in_test_run(&f, &WriteTool, req.clone(), &control, &fence).await;
    let first = f
        .services
        .store
        .session_repo()
        .deferred_permissions(session)
        .unwrap()
        .pop()
        .unwrap();
    control.grant_once(session, first.identity, first.id);
    std::fs::write(&src, "two").unwrap();
    assert!(matches!(
        execute_tool_in_test_run(&f, &WriteTool, req, &control, &fence).await,
        Err(ToolError::PermissionDenied { .. })
    ));
    assert_eq!(std::fs::read_to_string(&dst).unwrap(), "original");
}

#[test]
fn cards_count_denials_separately_from_identical_requests() {
    let c = RunControl::new();
    assert!(!c.denied_by_guardian());
    assert!(!c.repeated_request("read"));
    assert!(!c.denied_by_guardian());
    assert!(c.denied_by_guardian());
    c.finish_permission_card();
    assert!(!c.denied_by_guardian());
    c.permission_progress();
    assert!(!c.denied_by_guardian());
    assert!(!c.denied_by_guardian());
    assert!(!c.repeated_request("a"));
    assert!(!c.repeated_request("b"));
    assert!(!c.repeated_request("b"));
    assert!(c.repeated_request("b"));
    c.answer_with_comment("説明をお願いします".into());
    assert_eq!(
        c.finish_permission_card().as_deref(),
        Some("説明をお願いします")
    );
    assert!(!c.repeated_request("b"));
}

#[tokio::test]
async fn git_commit_is_deferred_without_an_approval_or_a_sandbox_exception() {
    let f = open_fixture().await;
    let (control, fence) = admit_test_run(&f).await;
    let result = execute_tool_in_test_run(
        &f,
        &crate::tool::shell::ShellTool,
        json!({
            "command": "git commit --dry-run -m check",
            "workdir": f.session.workspace.root,
        }),
        &control,
        &fence,
    )
    .await;
    let error = result.err().expect("commit must not run").to_string();
    assert!(
        error.contains("編集と試験") && error.contains("文案"),
        "{error}"
    );
    let items = f
        .services
        .store
        .session_repo()
        .deferred_permissions(f.session.session.id)
        .unwrap();
    assert_eq!(items.len(), 1);
    assert!(!items[0].reviewable && !items[0].resolved);
    assert!(
        items[0]
            .reason
            .contains("この版ではご自身でコミットしてください")
    );
}
