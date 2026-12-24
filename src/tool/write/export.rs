use super::*;
use crate::tool::permission_guardian::{
    PermissionGuardianEvidence, PermissionGuardianEvidenceState,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Export {
    path: Utf8PathBuf,
    copy_from: Utf8PathBuf,
    #[serde(default)]
    purpose: Option<String>,
}

// A finished artifact need not fit in the model's inline text budget.
// Keep a bounded byte buffer only during the approved copy.
const MAX_EXPORT_BYTES: u64 = 64 * 1024 * 1024;

struct PreparedCopy {
    src: crate::workspace::GuardedPath,
    dst: crate::workspace::GuardedPath,
    source_id: String,
    parent_id: String,
    source: crate::edit::FileContentIdentity,
    existing: Option<(String, crate::edit::FileContentIdentity)>,
}

fn inspect_copy(ctx: &ToolContext<'_>, input: &Export) -> Result<PreparedCopy, String> {
    let src = PathGuard::require_path(ctx.workspace, &input.copy_from, AccessKind::Read)
        .map_err(|_| "コピー元を確認できません。作業場所の成果物を指定してください。")?;
    let dst = PathGuard::path_for_review(ctx.workspace, &input.path, AccessKind::Edit)
        .map_err(|_| "コピー先が保護されているか、場所を確認できません。")?;
    if !src.inside_workspace
        || PathGuard::targets_protected_workspace_authority(&ctx.workspace.root, &src)
        || PathGuard::targets_protected_workspace_authority(&ctx.workspace.root, &dst)
        || targets_configured_instruction_authority(ctx.config, ctx.workspace, &dst.absolute)
        || dst.absolute.components().any(|p| {
            matches!(
                p.as_str().to_ascii_lowercase().as_str(),
                ".git" | ".moyai" | ".agents" | ".codex" | ".claude"
            )
        })
        || PathGuard::same_path_identity(&src.absolute, &dst.absolute)
    {
        return Err(
            "コピー元は作業場所の成果物、コピー先は保護対象外の別ファイルにしてください。".into(),
        );
    }
    let read = |path: &camino::Utf8Path, reason: &'static str| -> Result<_, String> {
        let info = std::fs::symlink_metadata(path).map_err(|_| reason)?;
        if !info.is_file() || info.file_type().is_symlink() {
            return Err(reason.into());
        }
        if info.len() > MAX_EXPORT_BYTES {
            let file = if path == src.absolute {
                match dst.absolute.try_exists() {
                    Ok(true) => "上書きするファイル",
                    Ok(false) => "新規作成するファイル",
                    Err(_) => "コピー元",
                }
            } else {
                "上書き先の既存ファイル"
            };
            return Err(format!(
                "{file}が書き出しの上限（64 MiB）を超えています（{} バイト）。",
                info.len()
            ));
        }
        crate::edit::safety::read_file_identity_bounded(path, MAX_EXPORT_BYTES)
            .map_err(|_| reason.into())
    };
    let source_id = PathGuard::entry_identity(&src.absolute)
        .map_err(|_| "コピー元のファイルを確認できません。")?;
    let source = read(
        &src.absolute,
        "コピー元を読み取れません。作業場所に保存済みのファイルを指定してください。",
    )?;
    PathGuard::revalidate(&src).map_err(|_| "確認中にコピー元が変わりました。")?;
    let path = &dst.absolute;
    let parent = path.parent().ok_or("保存先のフォルダーがありません。")?;
    let parent_id = PathGuard::entry_identity(parent)
        .map_err(|_| "保存先のフォルダーを確認できません。既存の場所を指定してください。")?;
    let existing = if path.try_exists().map_err(|_| "保存先を確認できません。")? {
        let id = PathGuard::entry_identity(path).map_err(|_| "上書き先を確認できません。")?;
        if id == source_id {
            return Err("同じファイルはコピー先にできません。".into());
        }
        Some((
            id,
            read(
                path,
                "上書き先が通常のファイルでないか、内容を確認できません。",
            )?,
        ))
    } else {
        None
    };
    Ok(PreparedCopy {
        src,
        dst,
        source_id,
        parent_id,
        source,
        existing,
    })
}

pub(super) async fn copy(
    raw: serde_json::Value,
    mut ctx: ToolContext<'_>,
) -> Result<ToolResult, ToolError> {
    let input = serde_json::from_value::<Export>(raw)?;
    let purpose = input
        .purpose
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "完成した {} を保存",
                input.copy_from.file_name().unwrap_or("ファイル")
            )
        });
    let PreparedCopy {
        src,
        dst,
        source_id,
        parent_id,
        source,
        existing,
    } = match inspect_copy(&ctx, &input) {
        Ok(copy) => copy,
        Err(reason) => {
            return ctx
                .unavailable_export(input.copy_from, input.path, purpose, &reason)
                .await;
        }
    };
    let path = dst.absolute.clone();
    let parent = path
        .parent()
        .ok_or_else(|| ToolError::Message("保存先のフォルダーがありません。".into()))?;
    let limit = MAX_EXPORT_BYTES;
    let external = !dst.inside_workspace && !dst.trusted_external;
    let action = if existing.is_some() {
        "上書き"
    } else {
        "新規作成"
    };
    let evidence = PermissionGuardianEvidence::FileExport {
        source_sha256: source.content_sha256.clone(),
        source_id: source_id.clone(),
        parent_id: parent_id.clone(),
        existing: existing
            .as_ref()
            .map(|(id, f)| (id.clone(), f.content_sha256.clone())),
    };
    let admission = ctx
        .confirm_if_needed_with_details_and_guardian_evidence(
            AccessKind::Edit,
            purpose,
            vec![format!(
                "write でコピー（{action}） copy_from = {} 、path = {} 、{} バイト",
                src.absolute, path, source.size_bytes
            )],
            vec![src.absolute.clone(), path.clone()],
            external,
            if external {
                vec![PermissionRisk::ExternalMutation]
            } else {
                vec![]
            },
            PermissionGuardianEvidenceState::Complete(evidence),
        )
        .await?;
    let (bytes, verified_source) = crate::edit::read_file_with_identity(&src.absolute, limit)?;
    let services = ctx.services.clone();
    let fence = ctx.run_mutation_fence.clone();
    let session = ctx.session.session.id;
    services
        .edit_safety
        .with_file_lock(&path, async {
            PathGuard::revalidate(&src)?;
            PathGuard::revalidate(&dst)?;
            if PathGuard::entry_identity(parent)? != parent_id
                || PathGuard::entry_identity(&src.absolute)? != source_id
                || verified_source != source
                || existing.as_ref().is_some_and(|(id, _)| {
                    PathGuard::entry_identity(&path).as_ref().ok() != Some(id)
                })
            {
                return Err(ToolError::Message(
                    "コピーの対象が変わりました。実行していません。".into(),
                ));
            }
            if !external {
                if let Some((_, identity)) = &existing {
                    services
                        .edit_safety
                        .assert_fresh_write(session, &path, identity)?;
                } else {
                    services.edit_safety.assert_fresh_create(session, &path)?;
                }
            }
            fence.assert_owned().await?;
            admission.admit()?;
            let _commit = fence.begin_effect_commit()?;
            let identity = crate::tool::write_support::write_bytes_file_conditionally(
                &dst,
                &bytes,
                existing.as_ref().map(|(_, f)| f),
                |file| validate_write_temporary_file(&dst, file),
            )?;
            services.edit_safety.sync_file_mutations(
                session,
                &[CommittedFileMutation::present(path.clone(), identity)],
                limit,
            )?;
            Ok::<(), ToolError>(())
        })
        .await?;
    ctx.run_control.permission_progress();
    let mut result = no_content_write_result(path.to_string());
    result.title = format!("コピーしました（{action}）");
    result.output_text = format!("{} → {} ({} bytes)", src.absolute, path, bytes.len());
    result.metadata =
        json!({"success":true,"path":path,"copy_from":src.absolute,"bytes":bytes.len()});
    Ok(result)
}
