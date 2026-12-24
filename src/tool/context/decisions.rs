use super::*;
use crate::storage::session_repo::DeferredPermission;
use crate::tool::permission_guardian::PermissionGuardianEvidence;
use crate::tool::{PermissionRequest, PermissionRisk as Risk};
use sha2::{Digest, Sha256};

const COMMIT_DEFERRED: &str = "この版ではご自身でコミットしてください。";
const EXTERNAL_CHANGE: &str = "登録していない場所への変更です。";
pub(super) const NOTICE: &str =
    "この操作は実行していません。ほかの作業を進め、最後に見送った操作を報告してください。";

pub(super) fn operation(request: &PermissionRequest) -> String {
    let details = request
        .details
        .iter()
        .filter(|s| {
            !s.starts_with("Canonical executable candidate")
                && !s.starts_with("Workspace modes")
                && !s.starts_with("execution boundary:")
        })
        .cloned()
        .collect::<Vec<_>>();
    let mut lines = vec![format!(
        "{} {}",
        match request.access {
            AccessKind::Edit => "ファイルの変更",
            AccessKind::Shell => "コマンド",
            AccessKind::Read => "読み取り",
            AccessKind::List => "一覧の取得",
            AccessKind::Search => "検索",
        },
        request
            .targets
            .iter()
            .map(|p| p.as_str())
            .collect::<Vec<_>>()
            .join("、")
    )];
    lines.extend(details);
    lines.join("\n")
}

pub(super) fn identity(
    request: &PermissionRequest,
    evidence: &PermissionGuardianEvidence,
    root: &Utf8Path,
    call: Option<&crate::llm::ModelToolCall>,
) -> Result<String, ToolError> {
    let mut args = call
        .map(|call| serde_json::from_str::<serde_json::Value>(&call.arguments_json))
        .transpose()?;
    if let Some(serde_json::Value::Object(ref mut fields)) = args {
        // Descriptions can be reworded when the model re-requests the same shell command.
        if call.is_some_and(|c| c.tool_name == "shell") {
            fields.remove("description");
            fields.remove("justification");
            // The wait budget is not an authority to run a different command.
            fields.remove("timeout_ms");
        }
    }
    if matches!(evidence, PermissionGuardianEvidence::FileExport { .. }) {
        // Both paths and the exact byte identities are bound below, independently of relative spelling.
        args = None;
    }
    let bytes = serde_json::to_vec(&(
        root,
        request.access,
        &request.targets,
        &request.risks,
        request.outside_workspace,
        &request.agent_path,
        call.map(|c| c.tool_name.as_str()),
        args,
        evidence,
    ))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

pub(super) fn must_defer(request: &PermissionRequest) -> Option<&'static str> {
    if request.access == AccessKind::Shell
        && request.risks.contains(&Risk::ProtectedWorkspaceAuthority)
        && request
            .details
            .iter()
            .filter_map(|d| d.strip_prefix("Command: "))
            .any(|command| {
                let words = crate::tool::shell::command_tokens(command);
                words.iter().any(|w| w == "git") && words.iter().any(|w| w == "commit")
            })
    {
        return Some(COMMIT_DEFERRED);
    }
    if request.risks.contains(&Risk::ProtectedWorkspaceAuthority)
        || (request.access == AccessKind::Edit
            && request.targets.iter().any(|path| {
                path.components()
                    .any(|part| part.as_str().eq_ignore_ascii_case(".git"))
            }))
    {
        return Some("設定や保護対象への操作です。");
    }
    if request.risks.iter().any(|r| {
        matches!(
            r,
            Risk::ExternalMutation | Risk::ExternalDestructiveOperation
        )
    }) || (request.outside_workspace && request.access == AccessKind::Edit)
    {
        return Some(EXTERNAL_CHANGE);
    }
    None
}

pub(super) fn reviewed_network(plan: &mut ProcessSandboxPlan, request: &PermissionRequest) {
    if let ProcessSandboxPlan::WorkspaceWrite(profile) = plan
        && request
            .risks
            .iter()
            .any(|r| matches!(r, Risk::Network | Risk::ExternalConnection))
    {
        profile.network = crate::tool::os_sandbox::SandboxNetworkPolicy::Reviewed;
    }
}

pub(super) fn reason(request: &PermissionRequest) -> &'static str {
    if request.risks.iter().any(|r| {
        matches!(
            r,
            Risk::Network | Risk::ExternalConnection | Risk::ConfiguredLocalService
        )
    }) {
        "外部との通信を伴う操作です。"
    } else if request.outside_workspace {
        "作業場所の外へのアクセスです。"
    } else {
        "操作の影響を確認できませんでした。"
    }
}

pub(super) fn local(request: &PermissionRequest) -> bool {
    !request.outside_workspace
        && request.risks.iter().all(|r| {
            matches!(
                r,
                Risk::UnclassifiedShell | Risk::DestructiveDelete | Risk::MoveOrRename
            )
        })
}

const EXPORT_GUIDANCE: &str =
    "外への書き出しは作業場所に成果物を保存し、write の copy_from でコピーを申し出てください。";

impl ToolContext<'_> {
    pub(in crate::tool) fn decline_legacy_elevation<T>(&self) -> Result<T, ToolError> {
        self.decline_permission(format!(
            "保護を外す申し出は受け付けていません。コマンドは実行していません。{EXPORT_GUIDANCE}"
        ))
    }

    pub(in crate::tool) async fn unavailable_export<T>(
        &self,
        source: Utf8PathBuf,
        destination: Utf8PathBuf,
        purpose: String,
        reason: &str,
    ) -> Result<T, ToolError> {
        if self.current_permission_access_mode().await? != AccessMode::AutoReview {
            return Err(ToolError::Message(reason.to_owned()));
        }
        let request = PermissionRequest {
            access: AccessKind::Edit,
            summary: purpose,
            targets: vec![source, destination],
            details: vec!["コピーできませんでした。".into()],
            outside_workspace: true,
            risks: vec![Risk::ExternalMutation],
            agent_path: self
                .agent
                .filter(|a| a.is_sub_agent())
                .map(|a| a.path().to_string()),
            agent_task_name: self
                .agent
                .filter(|a| a.is_sub_agent())
                .map(|a| a.task_name().to_string()),
        };
        let digest = Sha256::digest(serde_json::to_vec(&(
            &self.workspace.root,
            &request.targets,
            &request.agent_path,
        ))?);
        self.defer_action(&request, &format!("unavailable:{digest:x}"), reason, false)
    }

    pub(super) fn defer_action<T>(
        &self,
        request: &PermissionRequest,
        identity: &str,
        reason: &str,
        reviewable: bool,
    ) -> Result<T, ToolError> {
        let session = self
            .agent
            .map(crate::app::AgentRunContext::root_session_id)
            .unwrap_or(self.session.session.id);
        self.services
            .store
            .session_repo()
            .record_deferred_permission(
                session,
                &DeferredPermission {
                    id: ulid::Ulid::new().to_string(),
                    identity: identity.into(),
                    operation: operation(request),
                    purpose: request.summary.clone(),
                    reason: reason.into(),
                    reviewable: reviewable && !self.agent.is_some_and(|agent| agent.is_sub_agent()),
                    resolved: false,
                },
            )?;
        let guidance = if reason == COMMIT_DEFERRED {
            "コミットは再試行せず、編集と試験を続けて、最後にコミットメッセージの文案を報告してください。"
        } else if reason == EXTERNAL_CHANGE {
            EXPORT_GUIDANCE
        } else {
            ""
        };
        self.decline_permission(format!("{reason}{guidance} {NOTICE}"))
    }
}
