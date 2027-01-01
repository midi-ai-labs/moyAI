use async_trait::async_trait;
use camino::{Utf8Path, Utf8PathBuf};
use encoding_rs::SHIFT_JIS;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::process::Command;
use tokio::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::config::ShellFamily;
use crate::error::ToolError;
use crate::tool::context::ToolContext;
use crate::tool::executable::ResolvedExecutable;
use crate::tool::os_sandbox::ProcessSandboxPlan;
use crate::tool::permission_guardian::{
    PermissionGuardianEvidence, PermissionGuardianEvidenceState,
};
use crate::tool::process::ManagedProcess;
#[cfg(test)]
use crate::tool::process::{ProcessTerminationStep, process_tree_termination_plan};
use crate::tool::registry::Tool;
use crate::tool::sandbox_process::{
    SandboxedProcessRequest, captured_process_environment, execute_workspace_write_observed,
};
use crate::tool::truncate::{BoundedPipeOutput, clip_text_with_ellipsis};
use crate::tool::{PermissionRisk, ToolName, ToolResult, ToolSpec};
use crate::workspace::{AccessKind, GuardedPath, PathGuard};

#[derive(Debug, Deserialize)]
pub struct ShellInput {
    pub command: String,
    pub workdir: Option<Utf8PathBuf>,
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub description: String,
}

impl ShellInput {
    fn parse(raw: serde_json::Value, ctx: &ToolContext<'_>) -> Result<Self, ToolError> {
        // A replayed request for different authority must never become a normal command.
        if raw
            .get("sandbox_permissions")
            .is_some_and(|v| v != "use_default")
            || raw.get("justification").is_some_and(|v| v != "")
        {
            return ctx.decline_legacy_elevation();
        }
        Ok(serde_json::from_value(raw)?)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ShellSandboxFailureHint {
    WorkspaceWriteEffectTempAccessDenied,
    WorkspaceWriteOutsideAccessDenied,
}

#[derive(Debug, Default)]
pub struct ShellTool;

#[async_trait(?Send)]
impl Tool for ShellTool {
    fn spec(&self) -> ToolSpec {
        let description = if cfg!(windows) {
            include_str!("../../assets/prompts/shell_powershell.md")
        } else {
            "Run a bash command. Approval preserves workspace-write file protection. Use write with copy_from and path to request export of each finished file. After access denial, use a writable workspace path or continue independent work. Only Full Access runs unrestricted. Shell side effects have no typed file-change owner; current edit baselines are retained and revalidated per path against current contents before the next whole-file write."
        };
        ToolSpec {
            name: ToolName::Shell,
            effect: crate::tool::ToolEffectPolicy::destructive(),
            description,
            input_schema: json!({
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": { "type": "string" },
                    "workdir": { "type": "string" },
                    "timeout_ms": { "type": "integer" },
                    "description": { "type": "string" }
                }
            }),
        }
    }

    async fn execute(
        &self,
        raw_arguments: serde_json::Value,
        mut ctx: ToolContext<'_>,
    ) -> Result<ToolResult, ToolError> {
        let input = ShellInput::parse(raw_arguments, &ctx)?;
        let ShellPermissionIntent {
            guarded,
            description,
            details,
            targets,
            outside_workspace,
            risks,
            execution,
        } = shell_permission_intent(ctx.workspace, ctx.config, &input)?;
        let guardian_evidence = execution.guardian_evidence(&guarded.absolute, &input.command);
        let effect_admission = ctx
            .confirm_if_needed_with_details_and_guardian_evidence(
                AccessKind::Shell,
                description.clone(),
                details,
                targets,
                outside_workspace,
                risks,
                guardian_evidence,
            )
            .await?;
        let timeout_ms = input
            .timeout_ms
            .unwrap_or(ctx.config.shell.default_timeout_ms)
            .min(ctx.config.shell.max_timeout_ms);
        ctx.run_mutation_fence.assert_owned().await?;
        effect_admission.admit()?;
        PathGuard::revalidate(&guarded)?;
        let sandbox_plan = effect_admission.sandbox_plan().clone();
        let output = execute_shell_command_with_resolved_programs(
            &ctx.config.shell,
            &guarded.absolute,
            &input.command,
            timeout_ms,
            ctx.config.tool_output.max_bytes.max(1),
            ctx.cancel.clone(),
            &sandbox_plan,
            execution.family,
            execution.environment,
            execution.programs,
        )
        .await?;
        effect_admission.finish_started_effect()?;
        let sections = shell_output_sections(
            &input.command,
            &output.stdout,
            &output.stderr,
            output.exit_code,
            output.timed_out,
            output.cancelled,
        );
        let preview = ctx.services.truncator.preview_shell(
            &sections,
            [output.stdout_omitted_bytes, output.stderr_omitted_bytes],
            &ctx.config.tool_output,
            &ctx.services.storage_paths,
        )?;
        let change_evidence_status = if output.effect_started {
            "unknown"
        } else {
            "not_started"
        };
        let sandbox_failure_hint = classify_shell_sandbox_failure_hint(&sandbox_plan, &output);
        let excel = matches!(sandbox_plan, ProcessSandboxPlan::WorkspaceWrite(_))
            && input
                .command
                .to_ascii_lowercase()
                .contains("excel.application")
            && (output.exit_code != Some(0) || !output.stderr.is_empty());
        let reply = if excel {
            "Excelは起動できません。ほかの方法でファイルを作成してください。".to_string()
        } else {
            preview.preview_text
        };

        Ok(ToolResult {
            title: description,
            output_text: reply,
            metadata: json!({
                "exit_code": output.exit_code,
                "timeout": output.timed_out,
                "cancelled": output.cancelled,
                "effect_started": output.effect_started,
                "stdout_capture_truncated": output.stdout_truncated,
                "stderr_capture_truncated": output.stderr_truncated,
                "stdout_capture_omitted_bytes": output.stdout_omitted_bytes,
                "stderr_capture_omitted_bytes": output.stderr_omitted_bytes,
                "truncated": preview.truncated,
                "success": output.exit_code == Some(0) && !output.timed_out && !output.cancelled && !output.cleanup_failed,
                "cleanup_failed": output.cleanup_failed,
                "sandbox_failure_hint": sandbox_failure_hint,
                "change_evidence": {
                    "status": change_evidence_status,
                    "effects_unknown": output.effect_started,
                    "session_edit_baselines_invalidated": false,
                },
                "sandbox": sandbox_plan.audit_description(),
            }),
            truncated_output_path: preview.truncated_output_path,
            recorded_changes: Vec::new(),
            change_summaries: Vec::new(),
            _internal_file_lease: preview.internal_file_lease,
        })
    }
}

struct ShellPermissionIntent {
    guarded: GuardedPath,
    description: String,
    details: Vec<String>,
    targets: Vec<Utf8PathBuf>,
    outside_workspace: bool,
    risks: Vec<PermissionRisk>,
    execution: ResolvedShellExecution,
}

struct ResolvedShellExecution {
    family: ShellFamily,
    environment: std::collections::HashMap<String, String>,
    programs: Vec<ResolvedExecutable>,
}

impl ResolvedShellExecution {
    fn guardian_evidence(&self, cwd: &Utf8Path, command: &str) -> PermissionGuardianEvidenceState {
        PermissionGuardianEvidenceState::Complete(PermissionGuardianEvidence::ShellExecution {
            shell_family: self.family,
            cwd: cwd.to_path_buf(),
            executable_candidates: self
                .programs
                .iter()
                .map(|program| program.path().to_path_buf())
                .collect(),
            arguments: shell_arguments(self.family, command),
        })
    }
}

fn shell_arguments(family: ShellFamily, command: &str) -> Vec<String> {
    match family {
        ShellFamily::PowerShell => vec![
            "-NoProfile".to_string(),
            "-Command".to_string(),
            command.to_string(),
        ],
        ShellFamily::Bash => vec!["-lc".to_string(), command.to_string()],
    }
}

#[cfg(windows)]
fn powershell_workdir(
    workspace: &crate::workspace::Workspace,
    guarded: GuardedPath,
) -> Result<GuardedPath, ToolError> {
    // Windows PowerShell 5.1 can write a relative file and then report access
    // denied when its current directory has the extended prefix saved by Runner.
    // Select one spelling for review and execution. Keep the original authority.
    let Some(local) = guarded.absolute.as_str().strip_prefix(r"\\?\") else {
        return Ok(guarded);
    };
    if is_windows_unc_path(&guarded.absolute)
        || local.encode_utf16().count() >= windows_sys::Win32::Foundation::MAX_PATH as usize
        || !PathGuard::same_existing_object_identity(&guarded.absolute, Utf8Path::new(local))
            .unwrap_or(false)
    {
        return Ok(guarded);
    }
    Ok(PathGuard::require_path(
        workspace,
        Utf8Path::new(local),
        AccessKind::Shell,
    )?)
}

fn shell_permission_intent(
    workspace: &crate::workspace::Workspace,
    config: &crate::config::ResolvedConfig,
    input: &ShellInput,
) -> Result<ShellPermissionIntent, ToolError> {
    let requested_workdir = input
        .workdir
        .clone()
        .unwrap_or_else(|| Utf8PathBuf::from("."));
    let guarded = PathGuard::require_path(workspace, &requested_workdir, AccessKind::Shell)?;
    if !guarded.absolute.is_dir() {
        return Err(ToolError::Message(format!(
            "shell workdir `{}` is not a directory",
            guarded.absolute
        )));
    }
    let family = configured_shell_family(&config.shell);
    #[cfg(windows)]
    let guarded = if family == ShellFamily::PowerShell {
        powershell_workdir(workspace, guarded)?
    } else {
        guarded
    };
    let environment = captured_process_environment(&config.shell);
    let programs = resolve_shell_executables(
        &config.shell,
        family,
        &environment,
        &guarded.absolute,
        &workspace.root,
    )?;
    let literal_paths = shell_literal_paths(&guarded.absolute, &input.command, family);
    let words = command_tokens(&input.command);
    let outside_write = literal_paths
        .write_targets
        .iter()
        .any(|p| path_is_outside_writable_boundary(workspace, p));
    let outside_workspace = outside_write
        || (!guarded.inside_workspace && !guarded.trusted_external)
        || literal_paths.paths.iter().any(|path| {
            path_is_outside_writable_boundary(workspace, path)
                && !workspace
                    .path_policy
                    .additional_read_roots
                    .iter()
                    .any(|root| PathGuard::security_path_is_within(path, root).unwrap_or(false))
        });
    let description = if input.description.trim().is_empty() {
        default_description(&input.command)
    } else {
        input.description.clone()
    };
    let mut risks = shell_permission_risks_from(
        workspace,
        &guarded,
        &input.command,
        &literal_paths,
        shell_has_move_risk_for_family(&input.command, family),
    );
    if outside_write {
        risks.push(PermissionRisk::ExternalMutation);
    }
    if words.iter().any(|w| w == "git")
        && words.iter().any(|w| {
            matches!(
                w.as_str(),
                "add"
                    | "commit"
                    | "reset"
                    | "rebase"
                    | "revert"
                    | "merge"
                    | "push"
                    | "cherry-pick"
                    | "update-ref"
                    | "reflog"
            )
        })
        && !risks.contains(&PermissionRisk::ProtectedWorkspaceAuthority)
    {
        risks.push(PermissionRisk::ProtectedWorkspaceAuthority);
    }
    let requires_typed_review = match family {
        ShellFamily::PowerShell => powershell_command_requires_typed_review(&input.command),
        ShellFamily::Bash => shell_command_has_child_interpreter_boundary(&input.command),
    };
    if (requires_typed_review || literal_paths.unresolved)
        && !risks.contains(&PermissionRisk::UnclassifiedShell)
    {
        risks.push(PermissionRisk::UnclassifiedShell);
    }
    if command_mentions_configured_instruction_target(
        workspace,
        &config.instructions.additional_files,
        &input.command,
        &literal_paths.paths,
    ) && !risks.contains(&PermissionRisk::ProtectedWorkspaceAuthority)
    {
        risks.push(PermissionRisk::ProtectedWorkspaceAuthority);
    }
    let mut details = shell_permission_details(&input.command, &guarded.absolute);
    let mut targets = shell_permission_targets(&guarded, &literal_paths.paths);
    for program in &programs {
        details.push(format!(
            "Canonical executable candidate (identity pinned): {}",
            program.path()
        ));
        if !targets.iter().any(|target| {
            PathGuard::stable_identity_key(target) == PathGuard::stable_identity_key(program.path())
        }) {
            targets.push(program.path().to_path_buf());
        }
    }
    Ok(ShellPermissionIntent {
        guarded,
        description,
        details,
        targets,
        outside_workspace,
        risks,
        execution: ResolvedShellExecution {
            family,
            environment,
            programs,
        },
    })
}

fn shell_permission_targets(
    guarded_workdir: &GuardedPath,
    paths: &[Utf8PathBuf],
) -> Vec<Utf8PathBuf> {
    let mut targets = vec![guarded_workdir.absolute.clone()];
    for target in paths {
        if !targets.contains(target) {
            targets.push(target.clone());
        }
    }
    targets
}

fn shell_output_sections(
    command: &str,
    stdout: &str,
    stderr: &str,
    exit_code: Option<i32>,
    timed_out: bool,
    cancelled: bool,
) -> [String; 3] {
    [
        format!(
            "Command: {}\n\nExit code: {}{}",
            command.trim(),
            exit_code
                .map(|value| value.to_string())
                .unwrap_or_else(|| "unknown".to_string()),
            if timed_out {
                " (timeout)"
            } else if cancelled {
                " (cancelled)"
            } else {
                ""
            }
        ),
        format!(
            "Stdout:\n{}",
            if stdout.trim().is_empty() {
                "(empty)"
            } else {
                stdout.trim_end()
            }
        ),
        format!(
            "Stderr:\n{}",
            if stderr.trim().is_empty() {
                "(empty)"
            } else {
                stderr.trim_end()
            }
        ),
    ]
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CommandOutput {
    stdout: String,
    stderr: String,
    exit_code: Option<i32>,
    timed_out: bool,
    cancelled: bool,
    effect_started: bool,
    cleanup_failed: bool,
    stdout_truncated: bool,
    stderr_truncated: bool,
    stdout_omitted_bytes: Option<u64>,
    stderr_omitted_bytes: Option<u64>,
}

fn classify_shell_sandbox_failure_hint(
    sandbox_plan: &ProcessSandboxPlan,
    output: &CommandOutput,
) -> Option<ShellSandboxFailureHint> {
    let ProcessSandboxPlan::WorkspaceWrite(profile) = sandbox_plan else {
        return None;
    };
    if !output.effect_started || output.timed_out || output.cancelled || output.cleanup_failed {
        return None;
    }
    let roots = profile
        .writable_roots
        .iter()
        .map(|root| root.requested.as_path())
        .collect::<Vec<_>>();
    // A wrapper can print the failure and still exit 0, so the exit code is not a condition.
    if output
        .stdout
        .lines()
        .chain(output.stderr.lines())
        .any(|line| denies_outside_path(line, &roots))
    {
        return Some(ShellSandboxFailureHint::WorkspaceWriteOutsideAccessDenied);
    }
    if !output.exit_code.is_some_and(|code| code != 0) {
        return None;
    }

    output
        .stdout
        .lines()
        .chain(output.stderr.lines())
        .any(|line| {
            let line = line.to_ascii_lowercase();
            line.contains("permissionerror: [winerror 5]") && line.contains("moyai-sandbox-effect-")
        })
        .then_some(ShellSandboxFailureHint::WorkspaceWriteEffectTempAccessDenied)
}

/// Whether one line reports a refused access and names a path outside every writable root.
fn denies_outside_path(line: &str, roots: &[&Utf8Path]) -> bool {
    static DENIED: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(
            r"(?i)access is denied|access to the path .* is denied|permission denied|アクセスが拒否|os error 5\)|winerror 5\]|\bEPERM\b|\bEACCES\b",
        )
        .expect("access denial regex")
    });
    static PATH: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?i)[`'"]([A-Z]:[\\/][^`'"]+)[`'"]|(?:^|[\s(=])([A-Z]:[\\/][^\s`'",;:()]+)"#)
            .expect("denied path regex")
    });
    DENIED.is_match(line)
        && PATH.captures_iter(line).any(|found| {
            let Some(path) = found.get(1).or_else(|| found.get(2)) else {
                return false;
            };
            // Python prints a path with doubled separators.
            let path = path.as_str().replace(r"\\", r"\");
            !path.to_ascii_lowercase().contains("moyai-sandbox-effect-")
                && !roots.iter().any(|root| {
                    PathGuard::security_path_is_within(Utf8Path::new(&path), root).unwrap_or(true)
                })
        })
}

enum ShellWaitOutcome {
    Exited(Result<std::process::ExitStatus, std::io::Error>),
    TimedOut,
    Cancelled,
}

#[cfg(test)]
async fn execute_shell_command(
    shell: &crate::config::ShellConfig,
    workdir: &Utf8Path,
    command_text: &str,
    timeout_ms: u64,
    max_output_bytes: usize,
    cancel: CancellationToken,
    sandbox_plan: &ProcessSandboxPlan,
) -> Result<CommandOutput, ToolError> {
    if cancel.is_cancelled() {
        return Ok(CommandOutput {
            stdout: String::new(),
            stderr: "command cancelled by user".to_string(),
            exit_code: None,
            timed_out: false,
            cancelled: true,
            effect_started: false,
            cleanup_failed: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_omitted_bytes: None,
            stderr_omitted_bytes: None,
        });
    }
    let family = configured_shell_family(shell);
    let environment = captured_process_environment(shell);
    let programs = resolve_shell_executables(shell, family, &environment, workdir, workdir)?;
    execute_shell_command_with_resolved_programs(
        shell,
        workdir,
        command_text,
        timeout_ms,
        max_output_bytes,
        cancel,
        sandbox_plan,
        family,
        environment,
        programs,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
async fn execute_shell_command_with_programs(
    shell: &crate::config::ShellConfig,
    workdir: &Utf8Path,
    command_text: &str,
    timeout_ms: u64,
    max_output_bytes: usize,
    cancel: CancellationToken,
    sandbox_plan: &ProcessSandboxPlan,
    family: ShellFamily,
    environment: std::collections::HashMap<String, String>,
    programs: Vec<String>,
) -> Result<CommandOutput, ToolError> {
    let programs = resolve_program_candidates(&programs, workdir, &environment)?;
    execute_shell_command_with_resolved_programs(
        shell,
        workdir,
        command_text,
        timeout_ms,
        max_output_bytes,
        cancel,
        sandbox_plan,
        family,
        environment,
        programs,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_shell_command_with_resolved_programs(
    shell: &crate::config::ShellConfig,
    workdir: &Utf8Path,
    command_text: &str,
    timeout_ms: u64,
    max_output_bytes: usize,
    cancel: CancellationToken,
    sandbox_plan: &ProcessSandboxPlan,
    family: ShellFamily,
    environment: std::collections::HashMap<String, String>,
    programs: Vec<ResolvedExecutable>,
) -> Result<CommandOutput, ToolError> {
    execute_shell_command_observed(
        shell,
        workdir,
        command_text,
        Some(timeout_ms),
        max_output_bytes,
        cancel,
        sandbox_plan,
        family,
        environment,
        programs,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_shell_command_observed(
    shell: &crate::config::ShellConfig,
    workdir: &Utf8Path,
    command_text: &str,
    timeout_ms: Option<u64>,
    max_output_bytes: usize,
    cancel: CancellationToken,
    sandbox_plan: &ProcessSandboxPlan,
    family: ShellFamily,
    environment: std::collections::HashMap<String, String>,
    programs: Vec<ResolvedExecutable>,
    started: Option<crate::tool::sandbox_process::ProcessStarted>,
) -> Result<CommandOutput, ToolError> {
    if cancel.is_cancelled() {
        return Ok(CommandOutput {
            stdout: String::new(),
            stderr: "command cancelled before start".into(),
            exit_code: None,
            timed_out: false,
            cancelled: true,
            effect_started: false,
            cleanup_failed: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_omitted_bytes: None,
            stderr_omitted_bytes: None,
        });
    }
    let arguments = shell_arguments(family, command_text);

    if let ProcessSandboxPlan::NoProcess = sandbox_plan {
        return Err(ToolError::SandboxExecution(
            crate::tool::sandbox_process::SandboxExecutionError::InvalidProfile(
                "shell process was not authorized by this tool admission".to_string(),
            ),
        ));
    }
    if let ProcessSandboxPlan::WorkspaceWrite(profile) = sandbox_plan {
        let mut completed = None;
        let program_count = programs.len();
        for (index, program) in programs.iter().enumerate() {
            let mut argv = Vec::with_capacity(arguments.len() + 1);
            argv.push(program.path().to_string());
            argv.extend(arguments.iter().cloned());
            match execute_workspace_write_observed(
                profile.clone(),
                SandboxedProcessRequest {
                    executable: program.clone(),
                    argv,
                    cwd: workdir.to_path_buf(),
                    environment: environment.clone(),
                    stdin: Vec::new(),
                    timeout_ms,
                    max_output_bytes,
                    hide_window: shell.hide_windows,
                    cancel: cancel.clone(),
                },
                started.clone(),
            )
            .await
            {
                Ok(output) => {
                    completed = Some(output);
                    break;
                }
                Err(crate::tool::sandbox_process::SandboxExecutionError::Spawn(_))
                    if index + 1 < program_count =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
        }
        let completed = completed.ok_or_else(|| {
            ToolError::Message("no shell program candidate could be launched".to_string())
        })?;
        let stdout = captured_shell_text(&completed.stdout);
        let mut stderr = captured_shell_text(&completed.stderr);
        let cleanup_error = completed.cleanup_error();
        if let Some(cleanup_error) = &cleanup_error {
            if !stderr.is_empty() {
                stderr.push('\n');
            }
            stderr.push_str(&cleanup_error);
        }
        return Ok(CommandOutput {
            stdout,
            stderr,
            exit_code: completed.exit_code,
            timed_out: completed.timed_out,
            cancelled: completed.cancelled,
            effect_started: completed.effect_started,
            cleanup_failed: cleanup_error.is_some(),
            stdout_truncated: completed.stdout.truncated,
            stderr_truncated: completed.stderr.truncated,
            stdout_omitted_bytes: completed.stdout.omitted_bytes,
            stderr_omitted_bytes: completed.stderr.omitted_bytes,
        });
    }

    let mut process = None;
    let program_count = programs.len();
    for (index, program) in programs.iter().enumerate() {
        program.revalidate().map_err(|error| {
            ToolError::Message(format!(
                "shell executable identity revalidation failed: {error}"
            ))
        })?;
        let mut command = Command::new(program.path());
        command.args(&arguments);
        command.current_dir(workdir.as_std_path());
        apply_captured_shell_environment(&mut command, &environment);
        match ManagedProcess::spawn(command, shell.hide_windows, max_output_bytes).await {
            Ok(spawned) => {
                process = Some(spawned);
                break;
            }
            Err(error)
                if index + 1 < program_count && retryable_windows_shell_spawn_error(&error) =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        }
    }
    let mut process = process
        .ok_or_else(|| ToolError::Message("no shell program candidate could be launched".into()))?;
    if let Some(started) = started {
        started(process.id());
    }
    let wait_outcome = tokio::select! {
        _ = cancel.cancelled() => ShellWaitOutcome::Cancelled,
        result = process.wait() => ShellWaitOutcome::Exited(result),
        _ = async {
            match timeout_ms {
                Some(timeout_ms) => tokio::time::sleep(Duration::from_millis(timeout_ms)).await,
                None => std::future::pending::<()>().await,
            }
        } => ShellWaitOutcome::TimedOut,
    };
    let (completed, timed_out, cancelled, execution_error) = match wait_outcome {
        ShellWaitOutcome::Exited(Ok(status)) => {
            (process.finish_after_exit(status).await, false, false, None)
        }
        ShellWaitOutcome::Exited(Err(error)) => (
            process.terminate().await,
            false,
            false,
            Some(error.to_string()),
        ),
        ShellWaitOutcome::TimedOut => (process.terminate().await, true, false, None),
        ShellWaitOutcome::Cancelled => (process.terminate().await, false, true, None),
    };
    let cleanup_error = completed.cleanup_error();
    let stdout_capture = completed.stdout;
    let stderr_capture = completed.stderr;
    let stdout = captured_shell_text(&stdout_capture);
    let mut stderr = captured_shell_text(&stderr_capture);
    for message in [
        timed_out.then_some("command timed out"),
        cancelled.then_some("command cancelled by user"),
        execution_error.as_deref(),
        cleanup_error.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if !stderr.is_empty() {
            stderr.push('\n');
        }
        stderr.push_str(message);
    }

    Ok(CommandOutput {
        stdout,
        stderr,
        exit_code: completed.status.and_then(|value| value.code()),
        timed_out,
        cancelled,
        effect_started: true,
        cleanup_failed: execution_error.is_some() || cleanup_error.is_some(),
        stdout_truncated: stdout_capture.truncated,
        stderr_truncated: stderr_capture.truncated,
        stdout_omitted_bytes: stdout_capture.omitted_bytes,
        stderr_omitted_bytes: stderr_capture.omitted_bytes,
    })
}

mod managed;
pub use managed::{ManagedShells, ShellStartTool, ShellStatusTool, ShellStopTool};
pub(crate) use managed::{RetainedService, RetainedServiceState};

fn resolve_shell_programs(
    shell: &crate::config::ShellConfig,
    family: ShellFamily,
    environment: &std::collections::HashMap<String, String>,
) -> Vec<String> {
    if let Some(program) = &shell.program {
        return vec![program.to_string()];
    }
    match family {
        ShellFamily::PowerShell => default_powershell_programs(environment),
        ShellFamily::Bash => vec!["bash".to_string()],
    }
}

/// Names the program the next shell command would start with, using the same selection as
/// execution. Windows PowerShell 5.1 and PowerShell 7 differ in syntax and default file
/// encodings, so the model needs the actual one. `None` when no candidate resolves.
pub(crate) fn default_shell_program_description(
    shell: &crate::config::ShellConfig,
    workdir: &Utf8Path,
    workspace_root: &Utf8Path,
) -> Option<String> {
    // Resolving the candidates validates every PATH entry and can take more than a second.
    // The environment section is rebuilt for every model request, so reuse the answer while
    // the inputs of the selection stay the same.
    static DESCRIPTIONS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Option<String>>>,
    > = std::sync::OnceLock::new();
    let family = configured_shell_family(shell);
    let environment = crate::tool::sandbox_process::captured_process_environment(shell);
    let path = environment
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value.as_str());
    let key = format!(
        "{family:?}\0{:?}\0{workdir}\0{workspace_root}\0{path:?}",
        shell.program
    );
    let descriptions = DESCRIPTIONS.get_or_init(Default::default);
    if let Some(description) = descriptions
        .lock()
        .expect("shell description cache poisoned")
        .get(&key)
    {
        return description.clone();
    }
    let description = describe_selected_shell(shell, family, &environment, workdir, workspace_root);
    descriptions
        .lock()
        .expect("shell description cache poisoned")
        .insert(key, description.clone());
    description
}

fn describe_selected_shell(
    shell: &crate::config::ShellConfig,
    family: ShellFamily,
    environment: &std::collections::HashMap<String, String>,
    workdir: &Utf8Path,
    workspace_root: &Utf8Path,
) -> Option<String> {
    let selected =
        resolve_shell_executables(shell, family, environment, workdir, workspace_root).ok()?;
    let name = selected.first()?.path().file_name()?.to_ascii_lowercase();
    Some(match name.as_str() {
        "powershell.exe" => "Windows PowerShell 5.1 (powershell.exe)".to_string(),
        "pwsh.exe" => "PowerShell 7 or later (pwsh.exe)".to_string(),
        _ => name,
    })
}

fn configured_shell_family(shell: &crate::config::ShellConfig) -> ShellFamily {
    shell.family.unwrap_or(if cfg!(windows) {
        ShellFamily::PowerShell
    } else {
        ShellFamily::Bash
    })
}

fn resolve_shell_executables(
    shell: &crate::config::ShellConfig,
    family: ShellFamily,
    environment: &std::collections::HashMap<String, String>,
    workdir: &Utf8Path,
    workspace_root: &Utf8Path,
) -> Result<Vec<ResolvedExecutable>, ToolError> {
    let programs = resolve_shell_programs(shell, family, environment);
    if shell.program.is_some() {
        resolve_program_candidates(&programs, workdir, environment)
    } else {
        resolve_program_candidates_with(&programs, |program| {
            ResolvedExecutable::discover_shell_from_captured_search_path(
                program,
                environment,
                workspace_root,
            )
        })
    }
}

fn resolve_program_candidates(
    programs: &[String],
    workdir: &Utf8Path,
    environment: &std::collections::HashMap<String, String>,
) -> Result<Vec<ResolvedExecutable>, ToolError> {
    resolve_program_candidates_with(programs, |program| {
        ResolvedExecutable::resolve(program, workdir, environment)
    })
}

fn resolve_program_candidates_with(
    programs: &[String],
    mut resolve: impl FnMut(
        &str,
    ) -> Result<
        ResolvedExecutable,
        crate::tool::executable::ExecutableIdentityError,
    >,
) -> Result<Vec<ResolvedExecutable>, ToolError> {
    let mut resolved = Vec::new();
    let mut last_not_found = None;
    for program in programs {
        match resolve(program) {
            Ok(executable) => resolved.push(executable),
            Err(error) if error.is_not_found() => last_not_found = Some(error),
            Err(error) => {
                return Err(ToolError::Message(format!(
                    "shell executable admission failed: {error}"
                )));
            }
        }
    }
    if resolved.is_empty() {
        return Err(ToolError::Message(format!(
            "shell executable admission failed: {}",
            last_not_found
                .map(|error| error.to_string())
                .unwrap_or_else(|| "no shell program candidate was configured".to_string())
        )));
    }
    Ok(resolved)
}

#[cfg(windows)]
fn default_powershell_programs(
    environment: &std::collections::HashMap<String, String>,
) -> Vec<String> {
    if environment
        .keys()
        .any(|key| key.eq_ignore_ascii_case("PATH"))
    {
        vec!["pwsh".to_string(), "powershell".to_string()]
    } else {
        vec!["powershell".to_string()]
    }
}

#[cfg(not(windows))]
fn default_powershell_programs(
    _environment: &std::collections::HashMap<String, String>,
) -> Vec<String> {
    vec!["powershell".to_string()]
}

fn retryable_windows_shell_spawn_error(error: &std::io::Error) -> bool {
    cfg!(windows) && error.raw_os_error().is_some()
}

#[cfg(all(test, windows))]
fn apply_shell_environment(command: &mut Command, shell: &crate::config::ShellConfig) {
    let environment = captured_process_environment(shell);
    apply_captured_shell_environment(command, &environment);
}

fn apply_captured_shell_environment(
    command: &mut Command,
    environment: &std::collections::HashMap<String, String>,
) {
    command.env_clear();
    command.envs(environment);
}

fn captured_shell_text(output: &BoundedPipeOutput) -> String {
    if let Some(omitted) = output.omitted_bytes {
        let (head, tail) = output.bytes.split_at(output.bytes.len() / 2);
        // A retained split may cut a UTF-8 character at either edge of the gap.
        let head_end = match std::str::from_utf8(head) {
            Ok(_) => Some(head.len()),
            Err(error) if error.error_len().is_none() => Some(error.valid_up_to()),
            Err(_) => None,
        };
        let tail_start = tail
            .iter()
            .take(3)
            .take_while(|&&b| b & 0xc0 == 0x80)
            .count();
        let (head, tail, omitted) = if let Some(end) = head_end
            && std::str::from_utf8(&tail[tail_start..]).is_ok()
        {
            (
                &head[..end],
                &tail[tail_start..],
                omitted + (head.len() - end + tail_start) as u64,
            )
        } else {
            (head, tail, omitted)
        };
        return format!(
            "{}\n[shell stream capture truncated: {omitted} bytes omitted]\n{}",
            decode_shell_bytes_for_display(head),
            decode_shell_bytes_for_display(tail)
        );
    }
    let mut text = decode_shell_bytes_for_display(&output.bytes);
    if output.truncated {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("[shell stream capture truncated]");
    }
    text
}

fn decode_shell_bytes_for_display(bytes: &[u8]) -> String {
    if let Ok(value) = std::str::from_utf8(bytes) {
        return value.to_owned();
    }
    if let Some((codec, prefix)) = encoding_rs::Encoding::for_bom(bytes) {
        let (decoded, errors) = codec.decode_without_bom_handling(&bytes[prefix..]);
        if !errors {
            return decoded.into_owned();
        }
    }
    let mut text = String::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|&byte| byte == b'\n') {
        if let Ok(value) = std::str::from_utf8(line) {
            text.push_str(value);
        } else {
            let (decoded, had_errors) = SHIFT_JIS.decode_without_bom_handling(line);
            if had_errors {
                text.push_str(&String::from_utf8_lossy(line));
            } else {
                text.push_str(&decoded);
            }
        }
    }
    text
}

#[cfg(test)]
fn shell_timeout_termination_plan() -> Vec<ShellTerminationStep> {
    process_tree_termination_plan()
}

#[cfg(test)]
type ShellTerminationStep = ProcessTerminationStep;

#[cfg(test)]
fn references_outside_workspace(workspace: &crate::workspace::Workspace, command: &str) -> bool {
    references_outside_workspace_from(workspace, &workspace.cwd, command)
}

#[cfg(test)]
fn references_outside_workspace_from(
    workspace: &crate::workspace::Workspace,
    workdir: &Utf8Path,
    command: &str,
) -> bool {
    shell_literal_paths(
        workdir,
        command,
        if cfg!(windows) {
            ShellFamily::PowerShell
        } else {
            ShellFamily::Bash
        },
    )
    .paths
    .into_iter()
    .any(|path| path_is_outside_writable_boundary(workspace, &path))
}

#[derive(Default)]
struct ShellLiteralPaths {
    paths: Vec<Utf8PathBuf>,
    write_targets: Vec<Utf8PathBuf>,
    unresolved: bool,
}

struct ShellLiteralWord {
    text: String,
    literal: bool,
    quoted: bool,
    option_prefix: bool,
    redirection: bool,
}

// This is a literal-word view, not a script evaluator. Unknown effects retain
// review; only a known operand with a known cwd becomes a relative target.
fn shell_literal_words(command: &str, family: ShellFamily) -> (Vec<Vec<ShellLiteralWord>>, bool) {
    let mut segments = Vec::new();
    let mut words = Vec::new();
    let mut text = String::new();
    let mut literal = true;
    let mut quoted: Option<usize> = None;
    let mut redirection = false;
    let mut quote = None;
    let mut complete = true;
    let mut characters = command.chars().peekable();
    let flush = |words: &mut Vec<ShellLiteralWord>,
                 text: &mut String,
                 literal: &mut bool,
                 quoted: &mut Option<usize>,
                 redirection: &mut bool| {
        if !text.is_empty() || quoted.is_some() {
            let option_prefix = text.starts_with('-') && *quoted != Some(0);
            words.push(ShellLiteralWord {
                text: std::mem::take(text),
                literal: *literal,
                quoted: quoted.is_some(),
                option_prefix,
                redirection: *redirection,
            });
            *literal = true;
            *quoted = None;
            *redirection = false;
        }
    };
    while let Some(character) = characters.next() {
        let escape = match family {
            ShellFamily::PowerShell => character == '`' && quote != Some('\''),
            ShellFamily::Bash => character == '\\' && quote != Some('\''),
        };
        if escape {
            if let Some(next) = characters.next() {
                text.push(next);
                // Escaped shell syntax and continued lines are not resolved
                // as literal filesystem operands by this bounded view.
                literal = false;
            } else {
                complete = false;
            }
            continue;
        }
        if let Some(active_quote) = quote {
            if character == active_quote {
                if family == ShellFamily::PowerShell
                    && character == '\''
                    && characters.peek() == Some(&'\'')
                {
                    characters.next();
                    text.push('\'');
                } else {
                    quote = None;
                }
            } else {
                if active_quote == '"'
                    && (character == '$' || (family == ShellFamily::Bash && character == '`'))
                {
                    literal = false;
                }
                text.push(character);
            }
            continue;
        }
        match character {
            '\'' | '"' => {
                quote = Some(character);
                quoted.get_or_insert(text.len());
            }
            '#' if family == ShellFamily::PowerShell || text.is_empty() => {
                while characters
                    .peek()
                    .is_some_and(|next| !matches!(next, '\r' | '\n'))
                {
                    characters.next();
                }
            }
            '{' | '}' if family == ShellFamily::Bash && !text.is_empty() => {
                // Braces within a Bash word are expansion syntax, not a new
                // command boundary (for example, a parameter expansion).
                literal = false;
                text.push(character);
            }
            ';' | '|' | '\r' | '\n' | '{' | '}' | '(' | ')' | '&' => {
                flush(
                    &mut words,
                    &mut text,
                    &mut literal,
                    &mut quoted,
                    &mut redirection,
                );
                if !words.is_empty() {
                    segments.push(std::mem::take(&mut words));
                }
                if character == '&' && characters.peek() == Some(&'&') {
                    characters.next();
                } else if character == '&' && family == ShellFamily::PowerShell {
                    words.push(ShellLiteralWord {
                        text: "&".to_string(),
                        literal: false,
                        quoted: false,
                        option_prefix: false,
                        redirection: false,
                    });
                }
            }
            '>' | '<' => {
                flush(
                    &mut words,
                    &mut text,
                    &mut literal,
                    &mut quoted,
                    &mut redirection,
                );
                redirection = true;
                if characters.peek() == Some(&character) {
                    characters.next();
                }
                if character == '<' && characters.peek() == Some(&'#') {
                    complete = false;
                }
            }
            ',' => {
                flush(
                    &mut words,
                    &mut text,
                    &mut literal,
                    &mut quoted,
                    &mut redirection,
                );
                words.push(ShellLiteralWord {
                    text: ",".to_string(),
                    literal: false,
                    quoted: false,
                    option_prefix: false,
                    redirection: false,
                });
            }
            whitespace if whitespace.is_whitespace() => flush(
                &mut words,
                &mut text,
                &mut literal,
                &mut quoted,
                &mut redirection,
            ),
            other => {
                if other == '$' || (family == ShellFamily::Bash && other == '`') {
                    literal = false;
                }
                text.push(other);
            }
        }
    }
    flush(
        &mut words,
        &mut text,
        &mut literal,
        &mut quoted,
        &mut redirection,
    );
    if !words.is_empty() {
        segments.push(words);
    }
    // Here-strings and block comments require a different grammar. Keep their
    // effects under review instead of treating their contents as known data.
    complete &= quote.is_none()
        && !command.contains("<#")
        && !command.contains("@\"")
        && !command.contains("@'");
    (segments, complete)
}

fn is_literal_data_command(command: &str, family: ShellFamily) -> bool {
    if family == ShellFamily::Bash {
        return matches!(command, "echo" | "printf");
    }
    matches!(
        command,
        "write-output"
            | "write-host"
            | "write-debug"
            | "write-error"
            | "write-verbose"
            | "write-warning"
            | "echo"
    )
}

fn is_literal_path_command(command: &str, family: ShellFamily) -> bool {
    if family == ShellFamily::Bash {
        return matches!(command, "cat" | "ls" | "cp" | "mv" | "rm" | "rmdir" | "cd");
    }
    matches!(
        command,
        "get-content"
            | "get-childitem"
            | "get-item"
            | "get-itemproperty"
            | "set-content"
            | "add-content"
            | "out-file"
            | "export-csv"
            | "import-csv"
            | "test-path"
            | "resolve-path"
            | "new-item"
            | "remove-item"
            | "move-item"
            | "rename-item"
            | "copy-item"
            | "cd"
            | "chdir"
            | "set-location"
            | "push-location"
            | "cat"
            | "ls"
            | "cp"
            | "copy"
            | "mv"
            | "move"
            | "ren"
            | "rename"
            | "rm"
            | "del"
            | "rd"
            | "rmdir"
    )
}

fn literal_path_value(value: &str) -> &str {
    if !value.starts_with('-') {
        return value;
    }
    let binding = value.split_once(['=', ':']).filter(|(name, _)| {
        name.chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    });
    binding.map_or(value, |(_, rhs)| rhs)
}

fn has_parent_path_component(value: &str) -> bool {
    !value.contains("://")
        && value
            .split(|character| character == '/' || (cfg!(windows) && character == '\\'))
            .any(|component| component == "..")
}

fn add_resolved_literal_path(paths: &mut ShellLiteralPaths, workdir: &Utf8Path, path: &Utf8Path) {
    match crate::workspace::project::normalize_path(workdir, path) {
        Ok(path) => paths.paths.push(path),
        Err(_) => paths.unresolved = true,
    }
}

fn shell_literal_paths(
    workdir: &Utf8Path,
    command: &str,
    family: ShellFamily,
) -> ShellLiteralPaths {
    let (segments, complete) = shell_literal_words(command, family);
    let mut paths = ShellLiteralPaths {
        unresolved: !complete,
        ..Default::default()
    };
    let mut known_cwd = complete;
    for words in segments {
        let invoked = words.first().is_some_and(|word| word.text == "&");
        let head_index = usize::from(invoked);
        let Some(head) = words.get(head_index) else {
            continue;
        };
        let head_name = match family {
            ShellFamily::PowerShell => head.text.to_ascii_lowercase(),
            ShellFamily::Bash => head.text.clone(),
        };
        let arguments = words
            .iter()
            .skip(head_index + 1)
            .map(|word| word.text.to_ascii_lowercase())
            .collect::<Vec<_>>();
        let child = child_interpreter_reinterprets_input(&head_name, &arguments);
        let literal_expression = family == ShellFamily::PowerShell
            && head.literal
            && !head.quoted
            && head
                .text
                .starts_with(|character: char| character.is_ascii_digit())
            && head.text.chars().all(|character| {
                character.is_ascii_digit() || matches!(character, '.' | '+' | '-')
            });
        let known_head =
            head.literal && !(family == ShellFamily::PowerShell && head.quoted && !invoked);
        let data = known_head && is_literal_data_command(&head_name, family);
        let path_command = known_head && is_literal_path_command(&head_name, family);
        if family == ShellFamily::Bash
            && words.iter().any(|word| {
                !word.redirection
                    && (head.redirection || (!path_command && !data) || !word.literal)
                    && command_tokens(&word.text)
                        .iter()
                        .any(|token| is_move_command(token))
            })
        {
            // Prefixes, wrappers and control grammar can hide the actual head.
            // Retain review for the previous move suspicion without claiming
            // that an unresolved word is an executed move command.
            paths.unresolved = true;
        }
        let ambiguous_binding = words.iter().any(|word| word.text == ",");
        let mut next_parameter: Option<String> = None;
        let mut positional = 0;
        let mut bound_path = false;
        for (index, word) in words.iter().enumerate() {
            // An absolute program name is not a request to read an external data file.
            if index == head_index && known_head {
                let path = Utf8Path::new(&word.text);
                if path.is_absolute()
                    && path.is_file()
                    && (!cfg!(windows)
                        || path
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe")))
                {
                    continue;
                }
            }
            let mut parameter = next_parameter.take();
            let option = index > head_index && parameter.is_none() && word.option_prefix;
            let value = if option {
                literal_path_value(&word.text)
            } else {
                &word.text
            };
            if option {
                let name = word
                    .text
                    .split(['=', ':'])
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if value == word.text {
                    next_parameter = Some(name);
                } else {
                    parameter = Some(name);
                }
            } else if index > head_index && parameter.is_none() && !word.redirection {
                positional += 1;
            }
            let content_command = family == ShellFamily::PowerShell
                && path_command
                && matches!(head_name.as_str(), "set-content" | "add-content");
            let data_value = content_command
                && !ambiguous_binding
                && (matches!(parameter.as_deref(), Some("-value"))
                    || (parameter.is_none() && bound_path));
            if content_command && matches!(parameter.as_deref(), Some("-path" | "-literalpath")) {
                bound_path = true;
            }
            if (data || data_value) && index > head_index && !word.redirection {
                if known_cwd && word.literal {
                    continue;
                }
                paths.unresolved = true;
            }
            // Preserve existing literal absolute evidence, including nested
            // interpreter arguments, without reinterpreting relative child code.
            let value = match cfg!(windows)
                .then(|| windows_provider_path(value))
                .flatten()
            {
                Some(WindowsProviderPath::FileSystem(path)) => path,
                Some(WindowsProviderPath::Unresolved) => {
                    // Unknown providers and PSDrives are not filesystem evidence.
                    paths.unresolved = true;
                    continue;
                }
                None => value,
            };
            // Only a known destination is a proposed outside change. Reading an
            // input and saving a local result still needs review of that input.
            let destination = if word.redirection {
                !command.contains('<')
            } else if !known_head || ambiguous_binding || index <= head_index {
                false
            } else {
                match head_name.as_str() {
                    "copy-item" | "copy" | "cp" => {
                        parameter.as_deref() == Some("-destination")
                            || (parameter.is_none() && positional >= 2 && index + 1 == words.len())
                    }
                    "set-content" | "add-content" | "clear-content" | "new-item" | "out-file"
                    | "export-csv" | "tee" | "tee-object" => {
                        matches!(
                            parameter.as_deref(),
                            Some("-path" | "-literalpath" | "-filepath")
                        ) || (parameter.is_none() && positional == 1)
                    }
                    "move-item" | "rename-item" | "remove-item" | "move" | "mv" | "ren"
                    | "rename" | "rm" | "del" | "rd" | "rmdir" | "mkdir" | "touch" => !option,
                    _ => false,
                }
            };
            if destination
                && word.literal
                && !child
                && (Utf8Path::new(value).is_absolute()
                    || (known_cwd && has_parent_path_component(value)))
                && let Ok(path) =
                    crate::workspace::project::normalize_path(workdir, Utf8Path::new(value))
            {
                paths.write_targets.push(path);
            }
            let drive_relative = cfg!(windows) && is_windows_drive_relative(value);
            if drive_relative
                && (!known_cwd || child || !word.literal || !(path_command || word.redirection))
            {
                paths.unresolved = true;
                continue;
            }
            let whole_path = if cfg!(windows) {
                resolve_quoted_windows_path(workdir, value)
            } else {
                let path = Utf8PathBuf::from(value);
                path.is_absolute().then_some(path)
            };
            if cfg!(windows) && is_windows_drive_relative(value) && whole_path.is_none() {
                paths.unresolved = true;
            }
            if let Some(absolute) = whole_path {
                add_resolved_literal_path(&mut paths, workdir, &absolute);
                if !word.literal {
                    paths.unresolved = true;
                }
            } else {
                for absolute in extract_absolute_paths(workdir, &word.text) {
                    add_resolved_literal_path(&mut paths, workdir, &absolute);
                    if !word.literal {
                        paths.unresolved = true;
                    }
                }
            }
            let path_operand = path_command
                && !ambiguous_binding
                && !(content_command && parameter.is_none() && positional > 1)
                && (parameter.is_none()
                    || matches!(
                        parameter.as_deref(),
                        Some("-path" | "-literalpath" | "-filepath" | "-source" | "-destination")
                    ));
            let effect_path_operand = path_operand || word.redirection;
            if word.text.contains("..")
                && (!effect_path_operand || !known_cwd || child || !word.literal)
            {
                paths.unresolved = true;
            }
            if !has_parent_path_component(value) || Utf8Path::new(value).is_absolute() {
                continue;
            }
            if word.literal && known_cwd && !child && effect_path_operand {
                add_resolved_literal_path(&mut paths, workdir, Utf8Path::new(value));
            } else {
                paths.unresolved = true;
            }
        }
        if invoked
            || !known_head
            || child
            || matches!(
                head_name.as_str(),
                "cd" | "chdir" | "set-location" | "push-location" | "pop-location"
            )
            || (family == ShellFamily::PowerShell
                && !literal_expression
                && powershell_has_unknown_literal_command(&head.text))
            || (family == ShellFamily::Bash && !path_command && !data)
        {
            known_cwd = false;
        }
    }
    paths.paths.sort();
    paths.paths.dedup();
    paths
}

fn path_is_outside_writable_boundary(
    workspace: &crate::workspace::Workspace,
    path: &Utf8Path,
) -> bool {
    let inside = |root: &Utf8Path| PathGuard::security_path_is_within(path, root).unwrap_or(false);
    !inside(workspace.authority_root())
        && !workspace
            .path_policy
            .additional_write_roots
            .iter()
            .any(|root| inside(root))
}

fn extract_absolute_paths(workdir: &Utf8Path, command: &str) -> Vec<Utf8PathBuf> {
    let mut paths = Vec::new();
    let mut quoted_path_ranges = Vec::new();
    static QUOTED_VALUES: std::sync::LazyLock<[Regex; 2]> = std::sync::LazyLock::new(|| {
        [
            Regex::new(r#""([^"]+)""#).expect("double-quoted shell value regex"),
            Regex::new(r"'([^']+)'").expect("single-quoted shell value regex"),
        ]
    });
    for quoted in QUOTED_VALUES.iter() {
        for capture in quoted.captures_iter(command) {
            let Some(candidate) = capture.get(1) else {
                continue;
            };
            let resolved = if cfg!(windows) {
                resolve_quoted_windows_path(workdir, candidate.as_str())
            } else {
                let path = Utf8PathBuf::from(candidate.as_str());
                path.is_absolute().then_some(path)
            };
            if let Some(path) = resolved {
                paths.push(path);
                quoted_path_ranges.push(candidate.start()..candidate.end());
            } else if cfg!(windows) && windows_provider_path(candidate.as_str()).is_some() {
                quoted_path_ranges.push(candidate.start()..candidate.end());
            }
        }
    }

    if cfg!(windows) {
        static ABSOLUTE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
            Regex::new(
                r#"(?i)(?:^|[\s"'|;=,()<>\[\]{}])((?:(?:Microsoft\.PowerShell\.Core\\)?FileSystem::)?(?:[A-Z]:[\\/]|\\\\|//)[^\s"'|;,<>]+)"#,
            )
            .expect("windows path regex")
        });
        for capture in ABSOLUTE.captures_iter(command) {
            let Some(candidate) = capture.get(1) else {
                continue;
            };
            if quoted_path_ranges
                .iter()
                .any(|range| range.contains(&candidate.start()))
                || shell_path_candidate_is_inside_uri(command, candidate.start(), candidate.end())
            {
                continue;
            }
            if let Some(path) = resolve_quoted_windows_path(workdir, candidate.as_str()) {
                paths.push(path);
            }
        }
        static DRIVE_RELATIVE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
            Regex::new(r#"(?i)(?:^|[\s"'|;=,()<>\[\]{}])([A-Z]:[^\\/\s"'|;,<>][^\s"'|;,<>]*)"#)
                .expect("windows drive-relative path regex")
        });
        for capture in DRIVE_RELATIVE.captures_iter(command) {
            let Some(candidate) = capture.get(1) else {
                continue;
            };
            if quoted_path_ranges
                .iter()
                .any(|range| range.contains(&candidate.start()))
                || shell_path_candidate_is_inside_uri(command, candidate.start(), candidate.end())
            {
                continue;
            }
            if let Some(path) = resolve_windows_drive_relative(workdir, candidate.as_str()) {
                paths.push(path);
            }
        }
    } else {
        static ABSOLUTE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
            Regex::new(r#"(?:^|[\s"'|;=,()<>\[\]{}])(/[^\s"'|;,<>]+)"#).expect("unix path regex")
        });
        for capture in ABSOLUTE.captures_iter(command) {
            let Some(candidate) = capture.get(1) else {
                continue;
            };
            if quoted_path_ranges
                .iter()
                .any(|range| range.contains(&candidate.start()))
                || shell_path_candidate_is_inside_uri(command, candidate.start(), candidate.end())
            {
                continue;
            }
            let path = Utf8PathBuf::from(candidate.as_str());
            if path.is_absolute() {
                paths.push(path);
            }
        }
    }
    paths.sort();
    paths.dedup();
    paths
}

enum WindowsProviderPath<'a> {
    FileSystem(&'a str),
    Unresolved,
}

fn windows_provider_path(value: &str) -> Option<WindowsProviderPath<'_>> {
    let (name, path) = value.split_once(':')?;
    if name.len() <= 1
        || name.starts_with('\\')
        || path.starts_with("//")
        || !name.chars().all(|character| {
            character.is_alphanumeric() || matches!(character, '_' | '-' | '.' | '\\')
        })
    {
        return None;
    }
    Some(match path.strip_prefix(':') {
        Some(path)
            if (name.eq_ignore_ascii_case("FileSystem")
                || name.eq_ignore_ascii_case(r"Microsoft.PowerShell.Core\FileSystem"))
                && Utf8Path::new(path).is_absolute() =>
        {
            WindowsProviderPath::FileSystem(path)
        }
        _ => WindowsProviderPath::Unresolved,
    })
}

fn resolve_quoted_windows_path(workdir: &Utf8Path, value: &str) -> Option<Utf8PathBuf> {
    let value = match windows_provider_path(value) {
        Some(WindowsProviderPath::FileSystem(path)) => path,
        Some(WindowsProviderPath::Unresolved) => return None,
        None => value,
    };
    let path = Utf8PathBuf::from(value.replace('/', "\\"));
    if path.is_absolute() {
        return Some(path);
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !matches!(bytes[2], b'\\' | b'/')
    {
        return resolve_windows_drive_relative(workdir, value);
    }
    None
}

fn shell_path_candidate_is_inside_uri(command: &str, start: usize, end: usize) -> bool {
    let token_start = command[..start]
        .char_indices()
        .rfind(|(_, ch)| ch.is_whitespace() || matches!(ch, '"' | '\'' | '|' | ';' | ','))
        .map(|(index, ch)| index + ch.len_utf8())
        .unwrap_or(0);
    let token_end = command[end..]
        .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | '|' | ';' | ','))
        .map(|index| end + index)
        .unwrap_or(command.len());
    let token = &command[token_start..token_end];
    let candidate = &command[start..end];
    let candidate_bytes = candidate.as_bytes();
    let candidate_offset = start.saturating_sub(token_start);
    let candidate_end = end.saturating_sub(token_start);
    let marker_is_valid_scheme = |marker: usize| {
        if marker > candidate_end {
            return false;
        }
        let scheme_start = token[..marker]
            .char_indices()
            .rfind(|(_, ch)| !ch.is_ascii_alphanumeric() && !matches!(ch, '+' | '-' | '.'))
            .map(|(index, ch)| index + ch.len_utf8())
            .unwrap_or(0);
        let scheme = &token[scheme_start..marker];
        scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
    };
    let valid_markers = token
        .match_indices("://")
        .map(|(marker, _)| marker)
        .filter(|marker| marker_is_valid_scheme(*marker))
        .collect::<Vec<_>>();
    let windows_drive_with_forward_slashes = cfg!(windows)
        && candidate_bytes.len() >= 3
        && candidate_bytes[0].is_ascii_alphabetic()
        && candidate_bytes[1] == b':'
        && candidate_bytes[2] == b'/';
    if windows_drive_with_forward_slashes {
        let prior_uri = valid_markers
            .iter()
            .any(|marker| *marker < candidate_offset + 1);
        let continues_longer_scheme =
            candidate_offset > 0 && token.as_bytes()[candidate_offset - 1].is_ascii_alphanumeric();
        if !prior_uri && !continues_longer_scheme {
            return false;
        }
    }
    !valid_markers.is_empty()
}

fn resolve_windows_drive_relative(workdir: &Utf8Path, drive_relative: &str) -> Option<Utf8PathBuf> {
    let bytes = drive_relative.as_bytes();
    if bytes.len() < 3 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let drive = &drive_relative[..2];
    let relative = drive_relative[2..].replace('/', "\\");
    let workdir_text = workdir
        .as_str()
        .strip_prefix(r"\\?\")
        .unwrap_or(workdir.as_str());
    if workdir_text.len() >= 2 && workdir_text[..2].eq_ignore_ascii_case(drive) {
        return Some(workdir.join(relative));
    }
    // Other drives have their own process cwd, which is not captured here.
    None
}

fn is_windows_drive_relative(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !matches!(bytes[2], b'\\' | b'/')
}

fn default_description(command: &str) -> String {
    let summary = command
        .lines()
        .find(|line| !line.trim().is_empty())
        .map(str::trim)
        .unwrap_or("run shell command");
    let shortened = if summary.len() > 80 {
        clip_text_with_ellipsis(summary, 80)
    } else {
        summary.to_string()
    };
    format!("Run shell command: {shortened}")
}

fn shell_permission_details(command: &str, workdir: &Utf8Path) -> Vec<String> {
    vec![
        format!("Command: {}", command.trim()),
        format!("Workdir: {workdir}"),
        "Workspace modes run this process in the native workspace-write OS sandbox; approval keeps file protection active. Only Full Access runs unrestricted. Windows network controls are advisory."
            .to_string(),
    ]
}

#[cfg(test)]
fn shell_permission_risks(
    workspace: &crate::workspace::Workspace,
    command: &str,
) -> Vec<PermissionRisk> {
    let guarded = PathGuard::require_path(workspace, &workspace.cwd, AccessKind::Shell)
        .expect("test workspace cwd");
    let family = if cfg!(windows) {
        ShellFamily::PowerShell
    } else {
        ShellFamily::Bash
    };
    let paths = shell_literal_paths(&guarded.absolute, command, family);
    shell_permission_risks_from(
        workspace,
        &guarded,
        command,
        &paths,
        shell_has_move_risk_for_family(command, family),
    )
}

fn shell_permission_risks_from(
    workspace: &crate::workspace::Workspace,
    guarded_workdir: &GuardedPath,
    command: &str,
    paths: &ShellLiteralPaths,
    move_risk: bool,
) -> Vec<PermissionRisk> {
    let mut risks = Vec::new();
    let references_network_path = cfg!(windows)
        && (is_windows_unc_path(&guarded_workdir.absolute)
            || paths.paths.iter().any(|path| is_windows_unc_path(path)));
    if shell_has_delete_risk(command) {
        risks.push(PermissionRisk::DestructiveDelete);
    }
    if move_risk {
        risks.push(PermissionRisk::MoveOrRename);
    }
    if shell_has_network_risk(command) || references_network_path {
        risks.push(PermissionRisk::Network);
    }
    if shell_requires_external_connection_review(command) || references_network_path {
        risks.push(PermissionRisk::ExternalConnection);
    }
    if command_mentions_protected_target(workspace, guarded_workdir, command, &paths.paths) {
        risks.push(PermissionRisk::ProtectedWorkspaceAuthority);
    }
    if paths.unresolved {
        risks.push(PermissionRisk::UnclassifiedShell);
    }
    risks
}

pub(crate) fn process_argv_permission_risks(
    workspace: &crate::workspace::Workspace,
    guarded_workdir: &GuardedPath,
    argv: &[String],
    configured_instruction_files: &[Utf8PathBuf],
) -> Vec<PermissionRisk> {
    let command = argv.join(" ");
    let paths = process_argv_literal_paths(&guarded_workdir.absolute, argv);
    let mut risks = shell_permission_risks_from(
        workspace,
        guarded_workdir,
        &command,
        &paths,
        argv.first().is_some_and(|head| is_move_command(head)),
    );
    if process_argv_has_child_interpreter_boundary(argv)
        && !risks.contains(&PermissionRisk::UnclassifiedShell)
    {
        risks.push(PermissionRisk::UnclassifiedShell);
    }
    let structured_paths = &paths.paths;
    if structured_paths.iter().any(|path| {
        PathGuard::require_path(workspace, path, AccessKind::Shell).is_ok_and(|guarded| {
            PathGuard::targets_protected_workspace_authority(&workspace.root, &guarded)
        })
    }) && !risks.contains(&PermissionRisk::ProtectedWorkspaceAuthority)
    {
        risks.push(PermissionRisk::ProtectedWorkspaceAuthority);
    }
    if command_mentions_configured_instruction_target(
        workspace,
        configured_instruction_files,
        &command,
        structured_paths,
    ) && !risks.contains(&PermissionRisk::ProtectedWorkspaceAuthority)
    {
        risks.push(PermissionRisk::ProtectedWorkspaceAuthority);
    }
    if configured_instruction_files.iter().any(|configured| {
        let candidate = if configured.is_absolute() {
            configured.clone()
        } else {
            workspace.root.join(configured)
        };
        crate::workspace::project::normalize_path(&workspace.root, &candidate).is_ok_and(
            |candidate| {
                structured_paths.iter().any(|path| {
                    PathGuard::stable_identity_key(path)
                        == PathGuard::stable_identity_key(&candidate)
                })
            },
        )
    }) && !risks.contains(&PermissionRisk::ProtectedWorkspaceAuthority)
    {
        risks.push(PermissionRisk::ProtectedWorkspaceAuthority);
    }
    risks
}

pub(crate) fn process_argv_references_outside_workspace(
    workspace: &crate::workspace::Workspace,
    guarded_workdir: &GuardedPath,
    argv: &[String],
) -> bool {
    process_argv_literal_paths(&guarded_workdir.absolute, argv)
        .paths
        .iter()
        .any(|path| path_is_outside_writable_boundary(workspace, path))
}

fn process_argv_literal_paths(workdir: &Utf8Path, argv: &[String]) -> ShellLiteralPaths {
    let mut paths = ShellLiteralPaths::default();
    for argument in argv {
        for candidate in std::iter::once(argument.as_str()).chain(
            argument
                .starts_with('-')
                .then(|| argument.split_once('='))
                .flatten()
                .map(|(_, value)| value),
        ) {
            let candidate = candidate.trim_matches(['"', '\'']);
            let candidate = match cfg!(windows)
                .then(|| windows_provider_path(literal_path_value(candidate)))
                .flatten()
            {
                Some(WindowsProviderPath::FileSystem(path)) => path,
                Some(WindowsProviderPath::Unresolved) => {
                    paths.unresolved = true;
                    continue;
                }
                None => candidate,
            };
            let resolved = if cfg!(windows) {
                resolve_quoted_windows_path(workdir, candidate)
            } else {
                let path = Utf8PathBuf::from(candidate);
                path.is_absolute().then_some(path)
            };
            if let Some(path) = resolved {
                add_resolved_literal_path(&mut paths, workdir, &path);
            } else {
                for path in extract_absolute_paths(workdir, candidate) {
                    add_resolved_literal_path(&mut paths, workdir, &path);
                }
                if has_parent_path_component(candidate)
                    || candidate
                        .split_once('=')
                        .is_some_and(|(_, value)| has_parent_path_component(value))
                    || (cfg!(windows) && is_windows_drive_relative(candidate))
                {
                    // A formatter's argv has no shell range/quote grammar. A
                    // parent-looking argument may be data or an effect path.
                    paths.unresolved = true;
                }
            }
        }
    }
    paths.paths.sort();
    paths.paths.dedup();
    paths
}

#[cfg(test)]
fn shell_references_network_path(workdir: &Utf8Path, command: &str) -> bool {
    cfg!(windows)
        && (is_windows_unc_path(workdir)
            || extract_absolute_paths(workdir, command)
                .iter()
                .any(|path| is_windows_unc_path(path)))
}

fn is_windows_unc_path(path: &Utf8Path) -> bool {
    let normalized = path.as_str().replace('/', "\\");
    // Extended DOS paths name the same local drive paths as ordinary DOS paths.
    // Keep UNC and unknown device namespaces subject to network-path review.
    let extended_dos_path = normalized.strip_prefix(r"\\?\").is_some_and(|suffix| {
        let bytes = suffix.as_bytes();
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\'
    });
    normalized.starts_with(r"\\") && !extended_dos_path
}

fn shell_has_delete_risk(command: &str) -> bool {
    command_tokens(command).iter().any(|token| {
        matches!(
            token.as_str(),
            "remove-item" | "rm" | "del" | "erase" | "rmdir" | "rd"
        )
    })
}

fn is_move_command(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    let name = lower.rsplit(['/', '\\']).next().unwrap_or_default();
    matches!(
        name.strip_suffix(".exe").unwrap_or(name),
        "mv" | "move" | "ren" | "rename" | "move-item" | "rename-item"
    )
}

#[cfg(test)]
fn shell_has_move_risk(command: &str) -> bool {
    shell_has_move_risk_for_family(
        command,
        if cfg!(windows) {
            ShellFamily::PowerShell
        } else {
            ShellFamily::Bash
        },
    )
}

fn shell_has_move_risk_for_family(command: &str, family: ShellFamily) -> bool {
    let (segments, _) = shell_literal_words(command, family);
    segments.iter().any(|words| {
        let invoked = words.first().is_some_and(|word| word.text == "&");
        words.get(usize::from(invoked)).is_some_and(|head| {
            head.literal
                && !head.redirection
                && !(family == ShellFamily::PowerShell && head.quoted && !invoked)
                && is_move_command(&head.text)
        })
    })
}

fn shell_has_network_risk(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    if lower.contains("http://") || lower.contains("https://") {
        return true;
    }
    let tokens = command_tokens(command);
    if tokens.iter().any(|token| {
        matches!(
            token.as_str(),
            "curl" | "wget" | "invoke-webrequest" | "invoke-restmethod" | "iwr" | "irm"
        )
    }) {
        return true;
    }
    tokens.iter().any(|token| token == "git")
        && tokens
            .iter()
            .any(|token| matches!(token.as_str(), "fetch" | "pull" | "push" | "clone"))
}

fn shell_requires_external_connection_review(command: &str) -> bool {
    if shell_has_network_risk(command) {
        return true;
    }
    let tokens = command_tokens(command);
    let has_setup_action = tokens.iter().any(|token| {
        matches!(
            token.as_str(),
            "install"
                | "add"
                | "sync"
                | "fetch"
                | "update"
                | "upgrade"
                | "restore"
                | "download"
                | "pull"
                | "clone"
                | "ci"
                | "dlx"
        )
    });
    if !has_setup_action {
        return tokens.iter().any(|token| token == "npx")
            || (tokens.iter().any(|token| token == "uv")
                && tokens.iter().any(|token| token == "run"));
    }
    tokens.iter().any(|token| {
        matches!(
            token.as_str(),
            "pip"
                | "pip3"
                | "uv"
                | "npm"
                | "pnpm"
                | "yarn"
                | "poetry"
                | "pipenv"
                | "cargo"
                | "rustup"
                | "pyenv"
                | "conda"
                | "mamba"
                | "winget"
                | "choco"
                | "scoop"
                | "apt"
                | "apt-get"
                | "brew"
                | "git"
        )
    })
}

pub(super) fn command_tokens(command: &str) -> Vec<String> {
    command
        .to_ascii_lowercase()
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '-')
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

fn powershell_command_requires_typed_review(command: &str) -> bool {
    let (structural, structural_complete) =
        powershell_syntax_view(command, PowerShellSyntaxView::Structural);
    let (expandable, expandable_complete) =
        powershell_syntax_view(command, PowerShellSyntaxView::Expandable);
    let (arguments, arguments_complete) =
        powershell_syntax_view(command, PowerShellSyntaxView::Arguments);
    if !structural_complete || !expandable_complete || !arguments_complete {
        return true;
    }
    let lower = structural.to_ascii_lowercase();
    let tokens = command_tokens(&structural);
    if tokens.iter().any(|token| {
        matches!(
            token.as_str(),
            "invoke-expression" | "iex" | "start-process"
        )
    }) {
        return true;
    }
    if lower.contains("-encodedcommand") || lower.contains("-encoded-command") {
        return true;
    }
    // Variable/subexpression expansion can construct a command, path, endpoint,
    // or redirection target that the literal permission classifier never saw.
    if Regex::new(r"(?i)\$(?:\{|\(|env:|[a-z_])")
        .expect("PowerShell dynamic expression regex")
        .is_match(&expandable)
    {
        return true;
    }
    // Invocation (`&`) and dot-sourcing (`.`) transfer execution to another
    // command/script boundary. Keep boolean `&&` and ordinary dotted values out.
    if Regex::new(r#"(?m)(?:^|[;|\r\n])\s*(?:&\s*[^&]|\.\s+(?:['"$({a-zA-Z_]))"#)
        .expect("PowerShell indirect invocation regex")
        .is_match(&structural)
    {
        return true;
    }
    if powershell_has_child_interpreter_boundary(&arguments) {
        return true;
    }
    powershell_has_unknown_literal_command(&structural)
}

fn shell_command_has_child_interpreter_boundary(command: &str) -> bool {
    let (arguments, complete) = powershell_syntax_view(command, PowerShellSyntaxView::Arguments);
    !complete || powershell_has_child_interpreter_boundary(&arguments)
}

fn powershell_has_child_interpreter_boundary(structural: &str) -> bool {
    Regex::new(r"(?m)(?:&&|[;|\r\n{}]+)")
        .expect("PowerShell command boundary regex")
        .split(structural)
        .any(|segment| {
            let mut tokens = segment.split_whitespace().map(normalized_powershell_token);
            let Some(command) = tokens.next().filter(|command| !command.is_empty()) else {
                return false;
            };
            let arguments = tokens
                .filter(|argument| !argument.is_empty())
                .collect::<Vec<_>>();
            child_interpreter_reinterprets_input(&command, &arguments)
        })
}

fn process_argv_has_child_interpreter_boundary(argv: &[String]) -> bool {
    let Some((command, arguments)) = argv.split_first() else {
        return false;
    };
    let command = normalized_powershell_token(command);
    let arguments = arguments
        .iter()
        .map(|argument| normalized_powershell_token(argument))
        .collect::<Vec<_>>();
    child_interpreter_reinterprets_input(&command, &arguments)
}

fn child_interpreter_reinterprets_input(command: &str, arguments: &[String]) -> bool {
    let command = command.rsplit(['/', '\\']).next().unwrap_or(command);
    match command {
        "cmd" | "cmd.exe" => arguments
            .iter()
            .any(|argument| argument.starts_with("/c") || argument.starts_with("/k")),
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" => arguments
            .iter()
            .any(|argument| powershell_child_parameter_reinterprets_input(argument)),
        "py" | "py.exe" | "python" | "python.exe" => {
            arguments.iter().any(|argument| argument.starts_with("-c"))
        }
        "node" | "node.exe" => arguments.iter().any(|argument| {
            argument.starts_with("-e")
                || argument.starts_with("--eval")
                || argument.starts_with("-p")
                || argument.starts_with("--print")
        }),
        _ => false,
    }
}

fn normalized_powershell_token(token: &str) -> String {
    token
        .trim_matches(|character: char| matches!(character, '(' | ')' | ','))
        .to_ascii_lowercase()
}

fn powershell_child_parameter_reinterprets_input(argument: &str) -> bool {
    let parameter = argument
        .strip_prefix('-')
        .or_else(|| argument.strip_prefix('/'))
        .unwrap_or_default()
        .split([':', '='])
        .next()
        .unwrap_or_default()
        .replace('-', "");
    !parameter.is_empty()
        && ["command", "encodedcommand", "file"]
            .iter()
            .any(|canonical| canonical.starts_with(&parameter))
}

fn powershell_has_unknown_literal_command(structural: &str) -> bool {
    Regex::new(r"(?m)(?:&&|[;|\r\n{}]+)")
        .expect("PowerShell command boundary regex")
        .split(structural)
        .filter_map(|segment| segment.split_whitespace().next())
        .map(|command| {
            command
                .trim_matches(|character: char| matches!(character, '(' | ')' | ','))
                .to_ascii_lowercase()
        })
        .filter(|command| !command.is_empty())
        .any(|command| {
            !matches!(
                command.as_str(),
                "add-content"
                    | "cargo"
                    | "cd"
                    | "cmd"
                    | "cmd.exe"
                    | "compare-object"
                    | "convertfrom-json"
                    | "convertto-json"
                    | "copy"
                    | "copy-item"
                    | "del"
                    | "dotnet"
                    | "erase"
                    | "exit"
                    | "export-csv"
                    | "fd"
                    | "foreach-object"
                    | "format-list"
                    | "format-table"
                    | "format-wide"
                    | "get-childitem"
                    | "get-command"
                    | "get-content"
                    | "get-date"
                    | "get-item"
                    | "get-itemproperty"
                    | "get-location"
                    | "get-process"
                    | "git"
                    | "group-object"
                    | "import-csv"
                    | "join-path"
                    | "measure-object"
                    | "move"
                    | "move-item"
                    | "mv"
                    | "new-item"
                    | "node"
                    | "npm"
                    | "npx"
                    | "out-file"
                    | "out-null"
                    | "out-string"
                    | "pnpm"
                    | "pop-location"
                    | "powershell"
                    | "powershell.exe"
                    | "push-location"
                    | "pwsh"
                    | "pwsh.exe"
                    | "py"
                    | "pytest"
                    | "python"
                    | "python.exe"
                    | "rd"
                    | "remove-item"
                    | "ren"
                    | "rename-item"
                    | "resolve-path"
                    | "rg"
                    | "rmdir"
                    | "rustfmt"
                    | "select-object"
                    | "select-string"
                    | "set-content"
                    | "set-location"
                    | "sort-object"
                    | "split-path"
                    | "tee-object"
                    | "test-path"
                    | "uv"
                    | "where-object"
                    | "write-debug"
                    | "write-error"
                    | "write-host"
                    | "write-output"
                    | "write-verbose"
                    | "write-warning"
                    | "yarn"
            )
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PowerShellSyntaxView {
    Structural,
    Expandable,
    Arguments,
}

fn powershell_syntax_view(command: &str, view: PowerShellSyntaxView) -> (String, bool) {
    let characters = command.chars().collect::<Vec<_>>();
    let mut rendered = String::with_capacity(command.len());
    let mut index = 0usize;
    let mut quote = None;
    let mut dangling_escape = false;
    let mut indirect_escape = false;
    while index < characters.len() {
        let character = characters[index];
        if character == '`' && quote != Some('\'') {
            rendered.push(' ');
            if index + 1 < characters.len() {
                rendered.push(' ');
                if view == PowerShellSyntaxView::Arguments {
                    indirect_escape = true;
                }
                index += 2;
                continue;
            }
            dangling_escape = true;
        }
        match quote {
            Some('\'') => {
                if character == '\'' {
                    if index + 1 < characters.len() && characters[index + 1] == '\'' {
                        rendered.push(' ');
                        rendered.push(' ');
                        index += 2;
                        continue;
                    }
                    quote = None;
                }
                if view == PowerShellSyntaxView::Arguments
                    && !matches!(character, ';' | '|' | '{' | '}' | '\r' | '\n')
                    && character != '\''
                {
                    rendered.push(character);
                } else {
                    rendered.push(' ');
                }
            }
            Some('"') => {
                if character == '"' {
                    quote = None;
                    rendered.push(' ');
                } else if view != PowerShellSyntaxView::Structural
                    && !(view == PowerShellSyntaxView::Arguments
                        && matches!(character, ';' | '|' | '{' | '}' | '\r' | '\n'))
                {
                    rendered.push(character);
                } else {
                    rendered.push(' ');
                }
            }
            None => match character {
                '\'' | '"' => {
                    quote = Some(character);
                    rendered.push(if view == PowerShellSyntaxView::Arguments {
                        ' '
                    } else {
                        'q'
                    });
                }
                '#' => {
                    while index < characters.len() && !matches!(characters[index], '\r' | '\n') {
                        rendered.push(' ');
                        index += 1;
                    }
                    continue;
                }
                _ => rendered.push(character),
            },
            Some(_) => unreachable!("PowerShell quote state is restricted to single/double"),
        }
        index += 1;
    }
    (
        rendered,
        quote.is_none() && !dangling_escape && !indirect_escape,
    )
}

fn command_mentions_protected_target(
    workspace: &crate::workspace::Workspace,
    guarded_workdir: &GuardedPath,
    command: &str,
    paths: &[Utf8PathBuf],
) -> bool {
    if PathGuard::targets_protected_workspace_authority(&workspace.root, guarded_workdir) {
        return true;
    }
    let lower = command.to_ascii_lowercase();
    if [
        "agents.md",
        "agent.md",
        "agents.local.md",
        "claude.md",
        "skill.md",
        ".moyai/rules",
        ".moyai\\rules",
    ]
    .into_iter()
    .any(|needle| lower.contains(needle))
    {
        return true;
    }
    paths.iter().any(|path| {
        PathGuard::require_path(workspace, &path, AccessKind::Shell).is_ok_and(|guarded| {
            PathGuard::targets_protected_workspace_authority(&workspace.root, &guarded)
        })
    })
}

fn command_mentions_configured_instruction_target(
    workspace: &crate::workspace::Workspace,
    configured_files: &[Utf8PathBuf],
    command: &str,
    paths: &[Utf8PathBuf],
) -> bool {
    let lower = command.replace('/', "\\").to_ascii_lowercase();
    configured_files.iter().any(|configured| {
        let candidate = if configured.is_absolute() {
            configured.clone()
        } else {
            workspace.root.join(configured)
        };
        let Ok(candidate) = crate::workspace::project::normalize_path(&workspace.root, &candidate)
        else {
            return false;
        };
        paths.iter().any(|path| {
            PathGuard::stable_identity_key(path) == PathGuard::stable_identity_key(&candidate)
        }) || lower.contains(&candidate.as_str().replace('/', "\\").to_ascii_lowercase())
            || candidate
                .file_name()
                .is_some_and(|name| lower.contains(&name.to_ascii_lowercase()))
    })
}

#[cfg(test)]
mod tests {
    mod deferred;
    mod managed_tests;
    use camino::Utf8PathBuf;
    use std::sync::Arc;
    use tokio_util::sync::CancellationToken;

    use crate::cli::ConfirmationPrompt;
    use crate::config::{AccessMode, ResolvedConfig};
    use crate::edit::{ChangeTracker, EditSafety, Formatter};
    use crate::protocol::{ModelResponseId, ReviewDecision, TurnId};
    use crate::runtime::RunControl;
    use crate::session::{
        NewSession, ProjectId, ProjectRepository, SessionContext, SessionRepository, ToolCallId,
    };
    use crate::storage::session_repo::{ModelResponseWrite, PendingToolCallWrite};
    use crate::storage::{SqliteStore, StoragePaths, StoreBundle};
    use crate::tool::context::{RunMutationFence, ToolContext, ToolServices};
    use crate::tool::registry::Tool;
    use crate::tool::truncate::ToolTruncator;
    use crate::workspace::WorkspaceDiscovery;

    #[derive(Default)]
    struct AllowPrompt;

    impl ConfirmationPrompt for AllowPrompt {
        fn confirm(
            &mut self,
            _request: &crate::tool::PermissionRequest,
        ) -> Result<ReviewDecision, crate::error::CliPromptError> {
            Ok(ReviewDecision::Approved)
        }
    }

    struct ShellToolFixture {
        _temp: tempfile::TempDir,
        config: ResolvedConfig,
        session: SessionContext,
        services: ToolServices,
    }

    async fn shell_tool_fixture() -> ShellToolFixture {
        let temp = tempfile::tempdir().expect("tempdir");
        let root =
            Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 workspace");
        let data_dir = Utf8PathBuf::from_path_buf(temp.path().join("data")).expect("utf8 data");
        std::fs::create_dir_all(&root).expect("workspace");
        std::fs::create_dir_all(&data_dir).expect("data directory");
        let storage_paths = StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir,
        };
        let sqlite = SqliteStore::open(&storage_paths).expect("store");
        sqlite.migrate().expect("migrate");
        let store = StoreBundle::new(sqlite);
        let project_id = ProjectId::new();
        store
            .project_repo()
            .upsert_project(project_id, &root, "shell baseline fixture", "none")
            .await
            .expect("project");
        let session = store
            .session_repo()
            .create_session(NewSession {
                project_id,
                title: "shell baseline fixture".to_string(),
                cwd: root.clone(),
                model: "model".to_string(),
                base_url: "http://localhost:1234".to_string(),
                access_mode: AccessMode::FullAccess,
                provider_connection: None,
            })
            .await
            .expect("session");
        let mut config = ResolvedConfig::default();
        config.permissions.access_mode = AccessMode::FullAccess;
        let workspace =
            WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace discovery");
        let services = ToolServices {
            edit_safety: EditSafety::default(),
            formatter: Formatter::new(config.format.clone()),
            change_tracker: ChangeTracker,
            store,
            storage_paths,
            truncator: ToolTruncator,
            mcp: Arc::new(crate::mcp::McpClient::new(config.mcp.clone())),
            skills: crate::skill::SkillsService::new(),
            managed_shells: Default::default(),
        };
        ShellToolFixture {
            _temp: temp,
            config,
            session: SessionContext { session, workspace },
            services,
        }
    }

    async fn admit_test_run(fixture: &ShellToolFixture) -> (RunControl, RunMutationFence) {
        let turn_id = TurnId::new();
        let admission_id = fixture
            .services
            .store
            .session_repo()
            .admit_session_turn(fixture.session.session.id, turn_id)
            .await
            .expect("run admission")
            .expect("fresh session must admit")
            .admission_id;
        let control = RunControl::new();
        let mutation_fence = RunMutationFence::new(
            fixture.services.store.session_repo(),
            fixture.session.session.id,
            admission_id,
            turn_id,
            control.clone(),
        );
        (control, mutation_fence)
    }

    async fn execute_tool_in_test_run<T: Tool + ?Sized>(
        fixture: &ShellToolFixture,
        tool: &T,
        raw_arguments: serde_json::Value,
        control: &RunControl,
        mutation_fence: &RunMutationFence,
    ) -> Result<crate::tool::ToolResult, crate::error::ToolError> {
        execute_tool_with_id_in_test_run(
            fixture,
            tool,
            raw_arguments,
            ToolCallId::new(),
            control,
            mutation_fence,
        )
        .await
    }

    async fn execute_tool_with_id_in_test_run<T: Tool + ?Sized>(
        fixture: &ShellToolFixture,
        tool: &T,
        raw_arguments: serde_json::Value,
        tool_call_id: ToolCallId,
        control: &RunControl,
        mutation_fence: &RunMutationFence,
    ) -> Result<crate::tool::ToolResult, crate::error::ToolError> {
        let mut prompt = AllowPrompt;
        tool.execute(
            raw_arguments,
            ToolContext {
                session: &fixture.session,
                workspace: &fixture.session.workspace,
                config: &fixture.config,
                tool_call_id,
                cancel: control.token(),
                run_control: control.clone(),
                run_mutation_fence: mutation_fence.clone(),
                prompt: &mut prompt,
                services: &fixture.services,
                agent: None,
                permission_guardian: None,
            },
        )
        .await
    }

    #[cfg(windows)]
    fn successful_read_only_command() -> String {
        "Write-Output baseline-preserved".to_string()
    }

    #[cfg(not(windows))]
    fn successful_read_only_command() -> String {
        "printf baseline-preserved".to_string()
    }

    #[cfg(windows)]
    fn replace_baseline_command() -> String {
        "[System.IO.File]::WriteAllText((Join-Path (Get-Location) 'baseline.txt'), 'shell')"
            .to_string()
    }

    #[cfg(not(windows))]
    fn replace_baseline_command() -> String {
        "printf shell > baseline.txt".to_string()
    }

    #[cfg(windows)]
    fn delete_baseline_command() -> String {
        "[System.IO.File]::Delete((Join-Path (Get-Location) 'baseline.txt'))".to_string()
    }

    #[cfg(not(windows))]
    fn delete_baseline_command() -> String {
        "rm -- baseline.txt".to_string()
    }

    async fn write_baseline_in_test_run(
        fixture: &ShellToolFixture,
        content: &str,
        control: &RunControl,
        mutation_fence: &RunMutationFence,
    ) -> Result<crate::tool::ToolResult, crate::error::ToolError> {
        execute_tool_in_test_run(
            fixture,
            &crate::tool::write::WriteTool,
            serde_json::json!({
                "path": "baseline.txt",
                "content": content,
            }),
            control,
            mutation_fence,
        )
        .await
    }

    #[tokio::test]
    async fn untouched_baseline_survives_shell_and_the_next_whole_file_write() {
        let fixture = shell_tool_fixture().await;
        let path = fixture.session.workspace.root.join("baseline.txt");
        std::fs::write(&path, "original\n").expect("seed baseline");
        let session_id = fixture.session.session.id;
        fixture
            .services
            .edit_safety
            .record_current_file_state(session_id, &path, 1_024)
            .expect("record baseline");
        let (control, mutation_fence) = admit_test_run(&fixture).await;

        let result = execute_tool_in_test_run(
            &fixture,
            &super::ShellTool,
            serde_json::json!({
                "command": successful_read_only_command(),
                "workdir": fixture.session.workspace.root,
            }),
            &control,
            &mutation_fence,
        )
        .await
        .expect("read-only shell");
        write_baseline_in_test_run(&fixture, "original\n", &control, &mutation_fence)
            .await
            .expect("untouched baseline remains writable");

        assert_eq!(
            std::fs::read_to_string(&path).expect("typed write result"),
            "original\n"
        );
        assert_eq!(
            result.metadata["change_evidence"]["session_edit_baselines_invalidated"],
            false
        );
    }

    #[tokio::test]
    async fn shell_changed_target_is_rejected_by_the_next_whole_file_write() {
        let fixture = shell_tool_fixture().await;
        let path = fixture.session.workspace.root.join("baseline.txt");
        std::fs::write(&path, "original").expect("seed baseline");
        let session_id = fixture.session.session.id;
        fixture
            .services
            .edit_safety
            .record_current_file_state(session_id, &path, 1_024)
            .expect("record baseline");
        let (control, mutation_fence) = admit_test_run(&fixture).await;

        execute_tool_in_test_run(
            &fixture,
            &super::ShellTool,
            serde_json::json!({
                "command": replace_baseline_command(),
                "workdir": fixture.session.workspace.root,
            }),
            &control,
            &mutation_fence,
        )
        .await
        .expect("shell replacement");

        assert_eq!(
            std::fs::read_to_string(&path).expect("shell result"),
            "shell"
        );
        assert!(
            fixture
                .services
                .edit_safety
                .get_stamp(session_id, &path)
                .is_some(),
            "shell retains the pre-shell baseline for lazy per-path validation"
        );
        let error = write_baseline_in_test_run(&fixture, "typed-write", &control, &mutation_fence)
            .await
            .expect_err("shell-changed content must reject the next whole-file write");
        assert!(
            error
                .to_string()
                .contains("does not match its current contents")
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("shell result remains"),
            "shell"
        );
    }

    #[tokio::test]
    async fn shell_deleted_target_is_rejected_by_the_next_whole_file_write() {
        let fixture = shell_tool_fixture().await;
        let path = fixture.session.workspace.root.join("baseline.txt");
        std::fs::write(&path, "original").expect("seed baseline");
        let session_id = fixture.session.session.id;
        fixture
            .services
            .edit_safety
            .record_current_file_state(session_id, &path, 1_024)
            .expect("record baseline");
        let (control, mutation_fence) = admit_test_run(&fixture).await;

        execute_tool_in_test_run(
            &fixture,
            &super::ShellTool,
            serde_json::json!({
                "command": delete_baseline_command(),
                "workdir": fixture.session.workspace.root,
            }),
            &control,
            &mutation_fence,
        )
        .await
        .expect("shell deletion");
        assert!(!path.exists());

        let error = write_baseline_in_test_run(&fixture, "typed-write", &control, &mutation_fence)
            .await
            .expect_err("shell-deleted content must reject the next whole-file write");
        assert!(
            error
                .to_string()
                .contains("does not match its current contents")
        );
        assert!(
            !path.exists(),
            "stale write must not recreate a deleted target"
        );
    }

    #[tokio::test]
    async fn explicit_patch_add_recovers_a_shell_deleted_target_and_refreshes_its_baseline() {
        let fixture = shell_tool_fixture().await;
        let path = fixture.session.workspace.root.join("baseline.txt");
        std::fs::write(&path, "original\n").expect("seed baseline");
        let session_id = fixture.session.session.id;
        fixture
            .services
            .edit_safety
            .record_current_file_state(session_id, &path, 1_024)
            .expect("record baseline");

        let turn_id = TurnId::new();
        let admission_id = fixture
            .services
            .store
            .session_repo()
            .admit_session_turn(session_id, turn_id)
            .await
            .expect("run admission")
            .expect("fresh session must admit")
            .admission_id;
        let control = RunControl::new();
        let mutation_fence = RunMutationFence::new(
            fixture.services.store.session_repo(),
            session_id,
            admission_id,
            turn_id,
            control.clone(),
        );
        let patch_text = "*** Begin Patch\n*** Add File: baseline.txt\n+restored\n*** End Patch";
        let patch_call_id = ToolCallId::new();
        fixture
            .services
            .store
            .session_repo()
            .record_model_response_with_protocol_bundle(
                session_id,
                admission_id,
                turn_id,
                ModelResponseWrite {
                    response_id: ModelResponseId::new(),
                    assistant_text: None,
                    assistant_protocol_sequence_no: None,
                    tool_calls: vec![PendingToolCallWrite {
                        id: patch_call_id,
                        model_call_id: "intentional-shell-delete-recovery".to_string(),
                        tool_name: "apply_patch".to_string(),
                        arguments_json: serde_json::json!({
                            "patch_text": patch_text,
                        })
                        .to_string(),
                        protocol_sequence_no: None,
                    }],
                },
            )
            .await
            .expect("persist patch tool call");

        execute_tool_in_test_run(
            &fixture,
            &super::ShellTool,
            serde_json::json!({
                "command": delete_baseline_command(),
                "workdir": fixture.session.workspace.root,
            }),
            &control,
            &mutation_fence,
        )
        .await
        .expect("shell deletion");
        assert!(!path.exists());

        execute_tool_with_id_in_test_run(
            &fixture,
            &crate::tool::apply_patch::ApplyPatchTool,
            serde_json::json!({ "patch_text": patch_text }),
            patch_call_id,
            &control,
            &mutation_fence,
        )
        .await
        .expect("explicit patch add");
        let restored = std::fs::read_to_string(&path).expect("restored file");
        assert_eq!(restored.lines().collect::<Vec<_>>(), vec!["restored"]);

        write_baseline_in_test_run(&fixture, &restored, &control, &mutation_fence)
            .await
            .expect("patch add refreshes the whole-file write baseline");
    }

    #[tokio::test]
    async fn shell_spawn_failure_preserves_the_existing_edit_baseline() {
        let mut fixture = shell_tool_fixture().await;
        let path = fixture.session.workspace.root.join("baseline.txt");
        std::fs::write(&path, "original\n").expect("seed baseline");
        let session_id = fixture.session.session.id;
        fixture
            .services
            .edit_safety
            .record_current_file_state(session_id, &path, 1_024)
            .expect("record baseline");
        fixture.config.shell.program =
            Some(fixture.session.workspace.root.join("missing-shell-program"));
        let (control, mutation_fence) = admit_test_run(&fixture).await;

        execute_tool_in_test_run(
            &fixture,
            &super::ShellTool,
            serde_json::json!({
                "command": successful_read_only_command(),
                "workdir": fixture.session.workspace.root,
            }),
            &control,
            &mutation_fence,
        )
        .await
        .expect_err("missing shell executable must fail before an effect starts");
        write_baseline_in_test_run(&fixture, "original\n", &control, &mutation_fence)
            .await
            .expect("spawn failure must not destroy an untouched baseline");
    }

    #[test]
    fn shell_spec_describes_lazy_whole_file_baseline_revalidation() {
        let spec = crate::tool::registry::Tool::spec(&super::ShellTool);
        assert!(spec.description.contains("edit baselines are retained"));
        assert!(
            spec.description
                .contains("revalidated per path against current contents")
        );
        assert!(spec.description.contains("next whole-file write"));
        assert!(!spec.description.contains("every edit baseline"));
    }

    #[test]
    fn shell_audit_uses_captured_execution_and_excludes_model_explanations() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 root");
        let cwd = root.join("nested");
        std::fs::create_dir_all(&cwd).expect("workspace");
        let executable =
            Utf8PathBuf::from_path_buf(temp.path().join("custom-shell.exe")).expect("utf8 program");
        std::fs::write(&executable, b"pinned executable fixture").expect("program");
        for (family, command, expected_args) in [
            (
                crate::config::ShellFamily::PowerShell,
                "Write-Output hello",
                vec!["-NoProfile", "-Command", "Write-Output hello"],
            ),
            (
                crate::config::ShellFamily::Bash,
                "printf hello",
                vec!["-lc", "printf hello"],
            ),
        ] {
            let mut config = ResolvedConfig::default();
            config.shell.program = Some(executable.clone());
            config.shell.family = Some(family);
            let workspace =
                WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
            let mut input: super::ShellInput = serde_json::from_value(serde_json::json!({
                "command": command, "workdir": "nested", "description": "the user approved it",
            }))
            .expect("input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            let evidence = intent
                .execution
                .guardian_evidence(&intent.guarded.absolute, &input.command);
            let crate::tool::permission_guardian::PermissionGuardianEvidenceState::Complete(
                crate::tool::permission_guardian::PermissionGuardianEvidence::ShellExecution {
                    shell_family,
                    cwd: audited_cwd,
                    executable_candidates,
                    arguments,
                },
            ) = &evidence
            else {
                panic!("expected typed execution evidence")
            };
            assert_eq!(*shell_family, family);
            assert_eq!(audited_cwd, &intent.guarded.absolute);
            assert_eq!(
                executable_candidates,
                &vec![intent.execution.programs[0].path().to_path_buf()]
            );
            assert_eq!(arguments, &expected_args);
            input.description = "do not trust this explanation".into();
            let changed = super::shell_permission_intent(&workspace, &config, &input)
                .expect("changed intent");
            assert_eq!(
                evidence,
                changed
                    .execution
                    .guardian_evidence(&changed.guarded.absolute, &input.command)
            );
        }
    }

    #[test]
    fn shell_output_is_factual_without_retry_coaching() {
        let output = super::shell_output_sections(
            "Get-Process",
            "powershell 123",
            "error",
            Some(1),
            false,
            false,
        )
        .join("\n\n");
        assert!(output.contains("Exit code: 1"));
        assert!(output.contains("Stdout:\npowershell 123"));
        assert!(!output.contains("Recovery:"));
        assert!(!output.contains("retry"));
    }

    #[test]
    fn protected_effect_temp_access_denial_is_classified_narrowly() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let workspace_write = crate::tool::os_sandbox::ProcessSandboxPlan::for_access_mode(
            crate::config::AccessMode::AutoReview,
            &workspace,
        )
        .expect("workspace-write plan");
        let make_output = |stdout: &str, stderr: &str| super::CommandOutput {
            stdout: stdout.to_string(),
            stderr: stderr.to_string(),
            exit_code: Some(1),
            timed_out: false,
            cancelled: false,
            effect_started: true,
            cleanup_failed: false,
            stdout_truncated: false,
            stderr_truncated: false,
            stdout_omitted_bytes: None,
            stderr_omitted_bytes: None,
        };
        let signature = "PermissionError: [WinError 5] Access is denied: 'C:\\Temp\\moyai-sandbox-effect-ABC\\pytest'";

        let classified = super::classify_shell_sandbox_failure_hint(
            &workspace_write,
            &make_output("", signature),
        );
        assert_eq!(
            classified,
            Some(super::ShellSandboxFailureHint::WorkspaceWriteEffectTempAccessDenied)
        );
        assert_eq!(
            serde_json::to_value(classified).expect("serialize hint"),
            serde_json::json!("workspace_write_effect_temp_access_denied")
        );
        assert_eq!(
            super::classify_shell_sandbox_failure_hint(
                &workspace_write,
                &make_output(
                    "permissionERROR: [WINerror 5] C:\\Temp\\MOYAI-SANDBOX-EFFECT-mixed",
                    "",
                ),
            ),
            Some(super::ShellSandboxFailureHint::WorkspaceWriteEffectTempAccessDenied)
        );

        for output in [
            make_output("", "ordinary command failure"),
            make_output("", "PermissionError: [WinError 5] Access is denied"),
            make_output("", "C:\\Temp\\moyai-sandbox-effect-ABC\\pytest"),
            make_output(
                "PermissionError: [WinError 5] Access is denied",
                "C:\\Temp\\moyai-sandbox-effect-ABC\\pytest",
            ),
            make_output(
                "",
                "PermissionError: [WinError 5] Access is denied\nC:\\Temp\\moyai-sandbox-effect-ABC\\pytest",
            ),
        ] {
            assert_eq!(
                super::classify_shell_sandbox_failure_hint(&workspace_write, &output),
                None
            );
        }

        let mut exit_zero = make_output("", signature);
        exit_zero.exit_code = Some(0);
        let mut no_exit_code = make_output("", signature);
        no_exit_code.exit_code = None;
        let mut not_started = make_output("", signature);
        not_started.effect_started = false;
        let mut timed_out = make_output("", signature);
        timed_out.timed_out = true;
        let mut cancelled = make_output("", signature);
        cancelled.cancelled = true;
        let mut cleanup_failed = make_output("", signature);
        cleanup_failed.cleanup_failed = true;
        for output in [
            exit_zero,
            no_exit_code,
            not_started,
            timed_out,
            cancelled,
            cleanup_failed,
        ] {
            assert_eq!(
                super::classify_shell_sandbox_failure_hint(&workspace_write, &output),
                None
            );
        }
        assert_eq!(
            super::classify_shell_sandbox_failure_hint(
                &crate::tool::os_sandbox::ProcessSandboxPlan::Unrestricted,
                &make_output("", signature),
            ),
            None
        );
    }

    #[test]
    fn a_refused_path_outside_the_writable_roots_is_recognized_for_any_program() {
        let roots = [camino::Utf8Path::new(r"C:\work\app")];
        for line in [
            r"  cause: failed to open file `C:\Users\a b\AppData\Local\uv\cache\.lock`: アクセスが拒否されました。 (os error 5)",
            r"failed to initialize build cache at C:\Users\a\AppData\Local\go-build: mkdir C:\Users\a\AppData\Local\go-build: Access is denied.",
            r"Error: EPERM: operation not permitted, open 'C:\Users\a\.tool\x'",
            r"PermissionError: [WinError 5] Access is denied: 'C:\\Users\\a\\.tool'",
            r"Set-Content : パス 'C:\Users\a\x.txt' へのアクセスが拒否されました。",
        ] {
            assert!(super::denies_outside_path(line, &roots), "{line}");
        }
        for line in [
            r"PermissionError: [WinError 5] Access is denied: 'C:\\work\\app\\.git\\config'",
            r"Access is denied.",
            r"opened C:\Users\a\x.txt",
            r"PermissionError: [WinError 5] 'C:\Temp\moyai-sandbox-effect-ABC\pytest'",
        ] {
            assert!(!super::denies_outside_path(line, &roots), "{line}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn default_windows_powershell_candidate_order_preserves_explicit_override() {
        let environment = std::collections::HashMap::from([(
            "Path".to_string(),
            r"C:\first;\\unreachable\unused".to_string(),
        )]);
        let mut shell = ResolvedConfig::default().shell;

        assert_eq!(
            super::resolve_shell_programs(
                &shell,
                crate::config::ShellFamily::PowerShell,
                &environment,
            ),
            vec!["pwsh".to_string(), "powershell".to_string()]
        );

        shell.program = Some(Utf8PathBuf::from("explicit-shell.exe"));
        assert_eq!(
            super::resolve_shell_programs(
                &shell,
                crate::config::ShellFamily::PowerShell,
                &environment,
            ),
            vec!["explicit-shell.exe".to_string()]
        );
    }

    #[cfg(windows)]
    #[test]
    fn implicit_windows_shell_skips_workspace_candidates_and_explicit_override_retains_them() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace =
            Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 workspace");
        let workdir = workspace.join("nested");
        let trusted = Utf8PathBuf::from_path_buf(temp.path().join("trusted"))
            .expect("utf8 trusted directory");
        std::fs::create_dir_all(&workdir).expect("workspace directory");
        std::fs::create_dir_all(&trusted).expect("trusted directory");
        let workspace_candidate = workspace.join("pwsh.exe");
        let trusted_candidate = trusted.join("pwsh.exe");
        std::fs::write(&workspace_candidate, b"workspace executable")
            .expect("workspace executable fixture");
        std::fs::write(&trusted_candidate, b"trusted executable")
            .expect("trusted executable fixture");
        let search_path = std::env::join_paths([workspace.as_std_path(), trusted.as_std_path()])
            .expect("captured search path")
            .to_string_lossy()
            .into_owned();
        let environment = std::collections::HashMap::from([
            ("PATH".to_string(), search_path),
            ("PATHEXT".to_string(), ".EXE".to_string()),
        ]);
        let mut shell = ResolvedConfig::default().shell;

        let implicit = super::resolve_shell_executables(
            &shell,
            crate::config::ShellFamily::PowerShell,
            &environment,
            &workdir,
            &workspace,
        )
        .expect("implicit shell candidates");
        assert_eq!(implicit.len(), 1);
        assert_eq!(
            crate::workspace::PathGuard::stable_identity_key(implicit[0].path()),
            crate::workspace::PathGuard::stable_identity_key(&trusted_candidate)
        );

        shell.program = Some(Utf8PathBuf::from("pwsh"));
        let explicit = super::resolve_shell_executables(
            &shell,
            crate::config::ShellFamily::PowerShell,
            &environment,
            &workdir,
            &workspace,
        )
        .expect("explicit shell override");
        assert_eq!(explicit.len(), 1);
        assert_eq!(
            crate::workspace::PathGuard::stable_identity_key(explicit[0].path()),
            crate::workspace::PathGuard::stable_identity_key(&workspace_candidate)
        );
    }

    #[test]
    #[cfg(windows)]
    fn implicit_windows_shell_skips_reparse_candidates_but_explicit_override_rejects_them() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let workspace = root.join("workspace");
        let aliases = root.join("aliases");
        let trusted = root.join("trusted");
        for directory in [&workspace, &aliases, &trusted] {
            std::fs::create_dir_all(directory).expect("fixture directory");
        }
        let trusted_candidate = trusted.join("pwsh.exe");
        std::fs::write(&trusted_candidate, b"regular executable fixture")
            .expect("fixture executable");
        let alias = aliases.join("pwsh.exe");
        std::os::windows::fs::symlink_file(&trusted_candidate, &alias)
            .expect("shell reparse fixture");
        let search_path = std::env::join_paths([aliases.as_std_path(), trusted.as_std_path()])
            .expect("search path")
            .to_string_lossy()
            .into_owned();
        let environment = std::collections::HashMap::from([
            ("PATH".to_string(), search_path),
            ("PATHEXT".to_string(), ".EXE".to_string()),
        ]);
        let mut shell = ResolvedConfig::default().shell;

        let implicit = super::resolve_shell_executables(
            &shell,
            crate::config::ShellFamily::PowerShell,
            &environment,
            &workspace,
            &workspace,
        )
        .expect("regular shell after alias");
        assert_eq!(implicit.len(), 1);
        assert_eq!(
            crate::workspace::PathGuard::stable_identity_key(implicit[0].path()),
            crate::workspace::PathGuard::stable_identity_key(&trusted_candidate)
        );
        implicit[0].revalidate().expect("stable selected identity");
        drop(implicit);

        for program in [Utf8PathBuf::from("pwsh"), alias] {
            shell.program = Some(program);
            let error = super::resolve_shell_executables(
                &shell,
                crate::config::ShellFamily::PowerShell,
                &environment,
                &workspace,
                &workspace,
            )
            .expect_err("explicit alias must be rejected");
            assert!(error.to_string().contains("reparse point"));
        }
        assert!(
            crate::tool::executable::ResolvedExecutable::resolve_from_captured_search_path(
                "pwsh",
                &environment,
                &workspace,
            )
            .is_err(),
            "formatter discovery must remain strict"
        );
    }

    #[test]
    #[cfg(windows)]
    fn implicit_windows_shell_falls_back_from_an_alias_only_program_to_powershell() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let workspace = root.join("workspace");
        let bin = root.join("bin");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(&bin).expect("bin");
        let regular = bin.join("powershell.exe");
        std::fs::write(&regular, b"regular fallback fixture").expect("executable");
        std::os::windows::fs::symlink_file(&regular, bin.join("pwsh.exe")).expect("alias fixture");
        let environment = std::collections::HashMap::from([
            ("PATH".to_string(), bin.to_string()),
            ("PATHEXT".to_string(), ".EXE".to_string()),
        ]);
        let programs = super::resolve_shell_executables(
            &ResolvedConfig::default().shell,
            crate::config::ShellFamily::PowerShell,
            &environment,
            &workspace,
            &workspace,
        )
        .expect("fallback shell");
        assert_eq!(programs.len(), 1);
        assert_eq!(
            crate::workspace::PathGuard::stable_identity_key(programs[0].path()),
            crate::workspace::PathGuard::stable_identity_key(&regular)
        );
        drop(programs);
        std::fs::remove_file(&regular).expect("remove regular fallback");
        assert!(
            super::resolve_shell_executables(
                &ResolvedConfig::default().shell,
                crate::config::ShellFamily::PowerShell,
                &environment,
                &workspace,
                &workspace,
            )
            .is_err(),
            "alias-only discovery must not launch an alias"
        );
    }

    #[test]
    #[cfg(windows)]
    fn implicit_windows_shell_does_not_skip_a_non_reparse_directory_candidate() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let workspace = root.join("workspace");
        let bin = root.join("bin");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(bin.join("pwsh.exe")).expect("non-file candidate");
        std::fs::write(bin.join("powershell.exe"), b"fallback must not be selected")
            .expect("regular fallback");
        let environment = std::collections::HashMap::from([
            ("PATH".to_string(), bin.to_string()),
            ("PATHEXT".to_string(), ".EXE".to_string()),
        ]);

        assert!(
            super::resolve_shell_executables(
                &ResolvedConfig::default().shell,
                crate::config::ShellFamily::PowerShell,
                &environment,
                &workspace,
                &workspace,
            )
            .is_err(),
            "a non-reparse non-file must not permit fallback"
        );
    }

    #[test]
    fn shell_candidate_admission_failure_does_not_try_another_program() {
        for error in [
            crate::tool::executable::ExecutableIdentityError::InvalidPath {
                program: "pwsh".to_string(),
                reason: "identity unavailable".to_string(),
            },
            crate::tool::executable::ExecutableIdentityError::Unavailable {
                program: "pwsh".to_string(),
                source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            },
        ] {
            let mut error = Some(error);
            let mut attempts = Vec::new();
            let result = super::resolve_program_candidates_with(
                &["pwsh".to_string(), "powershell".to_string()],
                |program| {
                    attempts.push(program.to_string());
                    Err(error.take().expect("no fallback after admission failure"))
                },
            );
            assert!(result.is_err());
            assert_eq!(attempts, ["pwsh"]);
        }
    }

    #[test]
    fn network_urls_are_not_classified_as_outside_workspace_paths() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        for command in [
            "curl.exe http://127.0.0.1:18945/health",
            "Invoke-WebRequest https://example.com/C:/artifact.json",
        ] {
            assert!(!super::references_outside_workspace(&workspace, command));
            let risks = super::shell_permission_risks(&workspace, command);
            assert!(risks.contains(&crate::tool::PermissionRisk::Network));
            assert!(risks.contains(&crate::tool::PermissionRisk::ExternalConnection));
        }
    }

    #[cfg(windows)]
    #[test]
    fn review94_external_input_and_external_destination_have_distinct_admissions() {
        let dir = tempfile::tempdir().unwrap();
        let base = Utf8PathBuf::from_path_buf(dir.path().to_owned()).unwrap();
        let work = base.join("work");
        let outside = base.join("outside");
        for d in [&work, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        let src = outside.join("input.csv");
        std::fs::write(&src, "header").unwrap();
        let config = ResolvedConfig::default();
        for registered in [false, true] {
            let mut workspace = WorkspaceDiscovery::discover_fixed_root(&work, &config).unwrap();
            if registered {
                workspace
                    .path_policy
                    .additional_read_roots
                    .push(outside.clone());
            }
            for (cmd, external_write) in [
                (format!("Copy-Item '{src}' ./input.csv"), false),
                (
                    format!("Copy-Item -LiteralPath '{src}' -Destination result.csv"),
                    false,
                ),
                (format!("Get-Content '{src}' > ./result.txt"), false),
                (format!("Copy-Item ./result.csv '{src}'"), true),
                (format!("Copy-Item -Path ./data -Destination '{src}'"), true),
                (format!("Get-Content ./data > '{src}'"), true),
            ] {
                let input: super::ShellInput =
                    serde_json::from_value(serde_json::json!({"command":cmd})).unwrap();
                let intent = super::shell_permission_intent(&workspace, &config, &input).unwrap();
                assert_eq!(
                    intent.outside_workspace,
                    external_write || !registered,
                    "registered={registered} {cmd}"
                );
                assert_eq!(
                    intent
                        .risks
                        .contains(&crate::tool::PermissionRisk::ExternalMutation),
                    external_write,
                    "registered={registered} {cmd}"
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_permission_intent_accepts_local_workdir_namespaces() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 root");
        std::fs::create_dir_all(root.join("nested")).expect("workspace directories");
        let extended_root = Utf8PathBuf::from(format!(r"\\?\{root}"));
        let config = ResolvedConfig::default();

        for workspace_root in [&root, &extended_root] {
            let workspace = WorkspaceDiscovery::discover_fixed_root(workspace_root, &config)
                .expect("workspace");
            for workdir in [
                None,
                Some(Utf8PathBuf::from(".")),
                Some(Utf8PathBuf::from("nested")),
                Some(root.clone()),
                Some(extended_root.clone()),
            ] {
                let input: super::ShellInput = serde_json::from_value(serde_json::json!({
                    "command": "python --version",
                    "workdir": workdir,
                }))
                .expect("shell input");
                let intent = super::shell_permission_intent(&workspace, &config, &input)
                    .expect("permission intent");

                assert!(!intent.outside_workspace, "{workspace_root}: {workdir:?}");
                assert!(
                    intent.risks.is_empty(),
                    "{workspace_root}: {workdir:?}: {:?}",
                    intent.risks
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_permission_intent_preserves_literal_path_boundaries() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 root");
        let nested = root.join("nested");
        let external =
            Utf8PathBuf::from_path_buf(temp.path().join("sibling")).expect("utf8 sibling");
        std::fs::create_dir_all(&nested).expect("workspace directories");
        std::fs::create_dir_all(&external).expect("external directory");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");

        for (path, outside_workspace) in [(&root, false), (&nested, false), (&external, true)] {
            for literal in [path.clone(), Utf8PathBuf::from(format!(r"\\?\{path}"))] {
                for literal in [
                    literal.clone(),
                    Utf8PathBuf::from(literal.as_str().replace('\\', "/")),
                ] {
                    let input: super::ShellInput = serde_json::from_value(serde_json::json!({
                        "command": format!("Get-ChildItem -LiteralPath '{literal}'"),
                    }))
                    .expect("shell input");
                    let intent = super::shell_permission_intent(&workspace, &config, &input)
                        .expect("permission intent");

                    assert_eq!(intent.outside_workspace, outside_workspace, "{literal}");
                    assert!(intent.risks.is_empty(), "{literal}: {:?}", intent.risks);
                }
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_network_paths_keep_unc_and_device_review() {
        for literal in [
            r"\\server\shared folder\target.txt",
            r"\\?\UNC\server\shared folder\target.txt",
            r"\\?\uNc\server\shared folder\target.txt",
            r"//server/shared folder/target.txt",
            r"//?/UNC/server/shared folder/target.txt",
            r"\\.\C:\device-target",
            r"\\?\GLOBALROOT\Device\HarddiskVolume4\target",
            r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\target",
            r"\\?\C:drive-relative",
            r"\\?\1:\target",
            r"\\?\C:",
        ] {
            assert!(
                super::shell_references_network_path(
                    camino::Utf8Path::new(literal),
                    "python --version"
                ),
                "workdir: {literal}"
            );
            assert!(
                super::shell_references_network_path(
                    camino::Utf8Path::new(r"C:\workspace"),
                    &format!("Get-ChildItem -LiteralPath '{literal}'")
                ),
                "command path: {literal}"
            );
        }
    }

    #[test]
    fn shell_confirmation_discloses_execution_boundary() {
        let details =
            super::shell_permission_details("Get-Date", camino::Utf8Path::new("C:/workspace"));
        assert_eq!(details[0], "Command: Get-Date");
        assert_eq!(details[1], "Workdir: C:/workspace");
        assert!(details[2].contains("approval keeps file protection active"));
        assert!(details[2].contains("workspace-write OS sandbox"));
        assert!(details[2].contains("network controls are advisory"));
    }

    #[test]
    fn shell_permission_targets_include_detected_absolute_effect_paths() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let external = if cfg!(windows) {
            Utf8PathBuf::from(r"C:\outside\pytest-target")
        } else {
            Utf8PathBuf::from("/outside/pytest-target")
        };
        let input: super::ShellInput = serde_json::from_value(serde_json::json!({
            "command": format!("Remove-Item -Recurse -Force '{}'", external)
        }))
        .expect("shell input");

        let intent =
            super::shell_permission_intent(&workspace, &config, &input).expect("permission intent");

        assert_eq!(intent.targets.first(), Some(&workspace.cwd));
        assert!(intent.targets.contains(&external));
        for executable in &intent.execution.programs {
            assert!(intent.targets.iter().any(|target| {
                crate::workspace::PathGuard::stable_identity_key(target)
                    == crate::workspace::PathGuard::stable_identity_key(executable.path())
            }));
            assert!(intent.details.iter().any(|detail| {
                detail
                    == &format!(
                        "Canonical executable candidate (identity pinned): {}",
                        executable.path()
                    )
            }));
        }
        assert!(intent.outside_workspace);
        assert!(
            intent
                .risks
                .contains(&crate::tool::PermissionRisk::DestructiveDelete)
        );
    }

    #[test]
    fn nested_git_shell_treats_project_sibling_as_outside_selected_authority() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project_root =
            Utf8PathBuf::from_path_buf(temp.path().join("aaa")).expect("utf8 project root");
        let selected = project_root.join("bbb");
        let sibling = project_root.join("sibling");
        std::fs::create_dir_all(project_root.join(".git")).expect("git marker");
        std::fs::create_dir_all(&selected).expect("selected directory");
        std::fs::create_dir_all(&sibling).expect("project sibling");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover(&selected, &config).expect("nested workspace");
        let input: super::ShellInput = serde_json::from_value(serde_json::json!({
            "command": format!("Get-ChildItem -LiteralPath '{}'", sibling)
        }))
        .expect("shell input");

        let intent =
            super::shell_permission_intent(&workspace, &config, &input).expect("permission intent");

        assert_eq!(workspace.root, project_root);
        assert_eq!(workspace.authority_root(), selected);
        assert_eq!(intent.guarded.absolute, selected);
        assert!(intent.targets.contains(&sibling));
        assert!(intent.outside_workspace);
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_registry_provider_paths_do_not_become_filesystem_targets() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");

        for command in [
            r"Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending'",
            r#"Get-ItemProperty "HKCU:\Software\User Settings\Current""#,
            r"Get-Item HKLM:\SOFTWARE",
            r"Get-Item 'HKLM:SOFTWARE'",
            r"Get-Item 'Cert:\CurrentUser\My'",
            r"Get-Item 'FileSystem:M:\outside folder\target.txt'",
            r"Get-Item 'OtherModule\FileSystem::M:\outside folder\target.txt'",
            r"Get-Item 'Registry::HKEY_LOCAL_MACHINE\SOFTWARE\Component Based Servicing'",
            r"Get-Item 'Microsoft.PowerShell.Core\Registry::HKEY_CURRENT_USER\Software'",
            r"Get-Item 'HKLM:\SOFTWARE\Example Key \\server\shared folder'",
            r"Remove-Item 'HKLM:\SOFTWARE\Example Key'",
            r#"powershell -NoProfile -Command "Test-Path 'HKLM:\SOFTWARE\Component Based Servicing'""#,
            r#"powershell -NoProfile -Command "Get-Item 'HKLM:\SOFTWARE\Example Key \\server\shared folder'""#,
        ] {
            let input: super::ShellInput = serde_json::from_value(serde_json::json!({
                "command": command,
            }))
            .expect("shell input");
            let intent = super::shell_permission_intent(&workspace, &config, &input)
                .expect("permission intent");

            assert!(!intent.outside_workspace, "{command}: {:?}", intent.targets);
            assert!(
                intent.targets.iter().all(|target| {
                    target == &workspace.cwd
                        || intent.execution.programs.iter().any(|program| {
                            crate::workspace::PathGuard::stable_identity_key(target)
                                == crate::workspace::PathGuard::stable_identity_key(program.path())
                        })
                }),
                "{command}: {:?}",
                intent.targets
            );
            assert!(
                intent
                    .risks
                    .contains(&crate::tool::PermissionRisk::UnclassifiedShell),
                "unsupported provider must retain review: {command}: {:?}",
                intent.risks
            );
            if command.starts_with("Remove-Item") {
                assert!(
                    intent
                        .risks
                        .contains(&crate::tool::PermissionRisk::DestructiveDelete)
                );
            }
            assert_eq!(intent.details[0], format!("Command: {command}"));
            let request = crate::tool::PermissionRequest {
                access: crate::workspace::AccessKind::Shell,
                summary: intent.description,
                details: intent.details,
                targets: intent.targets,
                outside_workspace: intent.outside_workspace,
                risks: intent.risks,
                agent_path: None,
                agent_task_name: None,
            };
            for mode in [AccessMode::AutoReview] {
                assert!(
                    !crate::tool::context::access_mode_allows_permission(mode, &request),
                    "provider requires a decision: {command}: {mode:?}"
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_registry_provider_paths_preserve_real_filesystem_targets() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let drive_path = Utf8PathBuf::from(r"M:\outside folder\日本語 target.txt");
        let unc_path = Utf8PathBuf::from(r"\\server\shared folder\target.txt");

        for command in [
            format!(
                "Get-Item 'HKLM:\\SOFTWARE\\Component Based Servicing'; Get-Item '{drive_path}'; Get-Item '{unc_path}'"
            ),
            format!(
                "powershell -NoProfile -Command \"Get-Item 'HKCU:\\Software\\User Settings'; Get-Item '{drive_path}'; Get-Item '{unc_path}'\""
            ),
        ] {
            let input: super::ShellInput = serde_json::from_value(serde_json::json!({
                "command": command,
            }))
            .expect("shell input");
            let intent = super::shell_permission_intent(&workspace, &config, &input)
                .expect("permission intent");

            assert!(intent.outside_workspace, "{command}");
            assert!(
                intent.targets.contains(&drive_path),
                "{command}: {:?}",
                intent.targets
            );
            assert!(
                intent.targets.contains(&unc_path),
                "{command}: {:?}",
                intent.targets
            );
            assert!(
                intent.targets.iter().all(|target| {
                    target == &workspace.cwd
                        || target == &drive_path
                        || target == &unc_path
                        || intent.execution.programs.iter().any(|program| {
                            crate::workspace::PathGuard::stable_identity_key(target)
                                == crate::workspace::PathGuard::stable_identity_key(program.path())
                        })
                }),
                "{command}: {:?}",
                intent.targets
            );
            assert!(
                intent
                    .risks
                    .contains(&crate::tool::PermissionRisk::UnclassifiedShell)
            );
            assert!(intent.risks.contains(&crate::tool::PermissionRisk::Network));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_filesystem_provider_paths_keep_filesystem_boundaries() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let external = Utf8PathBuf::from(r"M:\outside folder\日本語 target.txt");
        let unc = Utf8PathBuf::from(r"\\server\shared folder\target.txt");
        let unc_stream = Utf8PathBuf::from(r"\\server\shared folder\target.txt:stream");

        for (literal, expected, outside) in [
            (format!("FileSystem::{root}"), &root, false),
            (format!("FileSystem::{external}"), &external, true),
            (
                format!("Microsoft.PowerShell.Core\\FileSystem::{external}"),
                &external,
                true,
            ),
            (
                format!("Microsoft.PowerShell.Core\\FileSystem::{unc}"),
                &unc,
                true,
            ),
            (unc_stream.to_string(), &unc_stream, true),
        ] {
            let input: super::ShellInput = serde_json::from_value(serde_json::json!({
                "command": format!("Get-Item -LiteralPath '{literal}'"),
            }))
            .expect("shell input");
            let intent = super::shell_permission_intent(&workspace, &config, &input)
                .expect("permission intent");

            assert_eq!(
                intent.outside_workspace, outside,
                "{literal}: {:?}",
                intent.targets
            );
            assert!(
                intent.targets.contains(expected),
                "{literal}: {:?}",
                intent.targets
            );
            assert!(
                !intent
                    .risks
                    .contains(&crate::tool::PermissionRisk::UnclassifiedShell),
                "known filesystem provider: {literal}: {:?}",
                intent.risks
            );
        }

        for command in [
            r"Get-Item Microsoft.PowerShell.Core\FileSystem::M:\outside\target.txt",
            r#"powershell -Command "Get-Item Microsoft.PowerShell.Core\FileSystem::M:\outside\target.txt""#,
        ] {
            let input: super::ShellInput = serde_json::from_value(serde_json::json!({
                "command": command,
            }))
            .expect("shell input");
            let intent = super::shell_permission_intent(&workspace, &config, &input)
                .expect("permission intent");
            assert!(intent.outside_workspace);
            assert!(
                intent
                    .targets
                    .contains(&Utf8PathBuf::from(r"M:\outside\target.txt")),
                "{command}: {:?}",
                intent.targets
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_filesystem_provider_paths_keep_drive_relative_cwd_review() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 root");
        std::fs::create_dir_all(root.join("nested")).expect("workspace directories");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let drive = &root.as_str()[..2];
        let literal = format!("FileSystem::{drive}..\\provider-outside.txt");
        for command in [
            format!("Get-Item '{literal}'"),
            format!("python -c '{literal}'"),
            format!("Set-Location nested; Get-Item '{literal}'"),
            format!("powershell -Command \"Get-Item '{literal}'\""),
            format!("Get-Item 'Microsoft.PowerShell.Core\\{literal}'"),
            r"Get-Item 'FileSystem::..\provider-outside.txt'".into(),
            r#"powershell -Command "Get-Item 'FileSystem::..\provider-outside.txt'""#.into(),
        ] {
            let input: super::ShellInput = serde_json::from_value(serde_json::json!({
                "command": command,
            }))
            .expect("shell input");
            let intent = super::shell_permission_intent(&workspace, &config, &input)
                .expect("permission intent");
            assert!(
                !intent.outside_workspace,
                "unresolved cwd: {command}: {:?}",
                intent.targets
            );
            assert!(
                !intent
                    .targets
                    .contains(&root.parent().unwrap().join("provider-outside.txt"))
            );
            assert!(
                intent
                    .risks
                    .contains(&crate::tool::PermissionRisk::UnclassifiedShell)
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_process_argv_provider_paths_keep_review_and_real_targets() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let guarded = crate::workspace::PathGuard::require_path(
            &workspace,
            &root,
            crate::workspace::AccessKind::Shell,
        )
        .expect("guard");
        for argument in [
            r"HKLM:\SOFTWARE\Example Key \\server\shared folder",
            r"--path=HKLM:\SOFTWARE\Example Key \\server\shared folder",
            r"Registry::HKEY_LOCAL_MACHINE\SOFTWARE",
            r"FileSystem:M:\outside folder\target.txt",
            r"OtherModule\FileSystem::M:\outside folder\target.txt",
            r"FileSystem::C:..\provider-outside.txt",
            r"--path=FileSystem::..\provider-outside.txt",
        ] {
            let argv = vec!["formatter".into(), argument.into()];
            assert!(
                !super::process_argv_references_outside_workspace(&workspace, &guarded, &argv),
                "unknown provider: {argument}"
            );
            let risks = super::process_argv_permission_risks(&workspace, &guarded, &argv, &[]);
            assert!(
                risks.contains(&crate::tool::PermissionRisk::UnclassifiedShell),
                "{argument}"
            );
            assert!(
                !risks.contains(&crate::tool::PermissionRisk::Network),
                "{argument}"
            );
        }

        let drive_path = Utf8PathBuf::from(r"M:\outside folder\日本語 target.txt");
        let unc_path = Utf8PathBuf::from(r"\\server\shared folder\target.txt");
        let argv = vec![
            "formatter".into(),
            r"HKLM:\SOFTWARE\Example Key \\fake\share".into(),
            format!("--path=Microsoft.PowerShell.Core\\FileSystem::{drive_path}"),
            unc_path.to_string(),
        ];
        let paths = super::process_argv_literal_paths(&root, &argv);
        assert_eq!(paths.paths.len(), 2);
        assert!(paths.paths.contains(&drive_path));
        assert!(paths.paths.contains(&unc_path));
        assert!(super::process_argv_references_outside_workspace(
            &workspace, &guarded, &argv
        ));
        let risks = super::process_argv_permission_risks(&workspace, &guarded, &argv, &[]);
        assert!(risks.contains(&crate::tool::PermissionRisk::UnclassifiedShell));
        assert!(risks.contains(&crate::tool::PermissionRisk::Network));

        let argv = vec!["formatter".into(), format!("--path=FileSystem::{root}")];
        assert!(!super::process_argv_references_outside_workspace(
            &workspace, &guarded, &argv
        ));
        assert!(
            !super::process_argv_permission_risks(&workspace, &guarded, &argv, &[])
                .contains(&crate::tool::PermissionRisk::UnclassifiedShell)
        );
    }

    #[cfg(windows)]
    #[test]
    fn shell_permission_targets_extract_nested_quoted_windows_path_with_spaces() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let external = Utf8PathBuf::from(r"C:\outside folder\pytest target.txt");
        let input: super::ShellInput = serde_json::from_value(serde_json::json!({
            "command": format!(
                "powershell -NoProfile -Command \"Remove-Item -LiteralPath '{}'\"",
                external
            )
        }))
        .expect("shell input");

        let intent =
            super::shell_permission_intent(&workspace, &config, &input).expect("permission intent");

        assert_eq!(intent.targets.first(), Some(&workspace.cwd));
        assert_eq!(intent.targets.get(1), Some(&external));
    }

    #[cfg(windows)]
    #[test]
    fn shell_permission_targets_extract_multiple_nested_absolute_paths_exactly() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let source = Utf8PathBuf::from(r"C:\source folder\input.txt");
        let destination = Utf8PathBuf::from(r"D:\archive folder\output.txt");
        let input: super::ShellInput = serde_json::from_value(serde_json::json!({
            "command": format!(
                "powershell -NoProfile -Command \"Copy-Item -LiteralPath '{}' -Destination '{}'\"",
                source, destination
            )
        }))
        .expect("shell input");

        let intent =
            super::shell_permission_intent(&workspace, &config, &input).expect("permission intent");

        assert_eq!(intent.targets.first(), Some(&workspace.cwd));
        assert_eq!(intent.targets.get(1), Some(&source));
        assert_eq!(intent.targets.get(2), Some(&destination));
    }

    #[cfg(windows)]
    #[test]
    fn shell_permission_targets_extract_nested_quoted_unc_path_with_spaces() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let external = Utf8PathBuf::from(r"\\server\shared folder\pytest target.txt");
        let input: super::ShellInput = serde_json::from_value(serde_json::json!({
            "command": format!(
                "powershell -NoProfile -Command \"Remove-Item -LiteralPath '{}'\"",
                external
            )
        }))
        .expect("shell input");

        let intent =
            super::shell_permission_intent(&workspace, &config, &input).expect("permission intent");

        assert_eq!(intent.targets.first(), Some(&workspace.cwd));
        assert_eq!(intent.targets.get(1), Some(&external));
    }

    #[test]
    fn shell_tools_offer_no_elevation_arguments() {
        for tool in [&super::ShellTool as &dyn Tool, &super::ShellStartTool] {
            let schema = tool.spec().input_schema;
            let properties = &schema["properties"];
            assert!(properties.get("command").is_some());
            assert!(properties.get("sandbox_permissions").is_none());
            assert!(properties.get("justification").is_none());
        }
    }

    #[test]
    fn configured_instruction_command_is_routed_to_authority_review() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let mut config = ResolvedConfig::default();
        config.instructions.additional_files = vec![Utf8PathBuf::from("policy.md")];
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let input: super::ShellInput = serde_json::from_value(serde_json::json!({
            "command": "Set-Content -LiteralPath policy.md -Value changed"
        }))
        .expect("shell input");

        let intent = super::shell_permission_intent(&workspace, &config, &input)
            .expect("configured instruction intent");
        assert!(
            intent
                .risks
                .contains(&crate::tool::PermissionRisk::ProtectedWorkspaceAuthority)
        );
    }

    #[test]
    fn shell_intent_distinguishes_ranges_data_and_parent_paths() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).expect("utf8 root");
        std::fs::create_dir_all(root.join("nested")).expect("nested workdir");
        std::fs::write(root.join("README.txt"), "fixture").expect("workspace file");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        for command in [
            "1..5 | ForEach-Object { Write-Output $_ }",
            "$loads = 1..10 | ForEach-Object { Get-Process }",
            "Write-Output '..'",
            "Write-Output '../sibling/file.txt'",
            "Write-Output 'a..b.txt'",
        ] {
            let input = serde_json::from_value(serde_json::json!({"command": command}))
                .expect("shell input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(!intent.outside_workspace, "{command}");
            if command.starts_with("1..") || command.starts_with('$') {
                assert!(
                    intent
                        .risks
                        .contains(&crate::tool::PermissionRisk::UnclassifiedShell)
                );
            }
        }
        for (workdir, command, outside, target) in [
            (
                "nested",
                "Get-Content -LiteralPath '../README.txt'",
                false,
                root.join("README.txt"),
            ),
            (
                ".",
                "Get-Content -LiteralPath '../sibling/file.txt'",
                true,
                root.parent().unwrap().join("sibling/file.txt"),
            ),
            (
                ".",
                "1..5; Get-Content -LiteralPath '../sibling/file.txt'",
                true,
                root.parent().unwrap().join("sibling/file.txt"),
            ),
        ] {
            let input =
                serde_json::from_value(serde_json::json!({"command": command,"workdir": workdir}))
                    .expect("shell input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert_eq!(intent.outside_workspace, outside, "{command}");
            assert!(
                intent.targets.contains(&target),
                "{command}: {:?}",
                intent.targets
            );
        }
    }

    #[test]
    fn shell_intent_does_not_classify_argument_text_as_a_move_command() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        for command in [
            "python -c \"g2.move_player(1, 2)\"",
            "Write-Output move",
            "Write-Output 'mv source target'",
            "Write-Output ready # Move-Item source target",
        ] {
            let input = serde_json::from_value(serde_json::json!({"command": command}))
                .expect("shell input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(
                !intent
                    .risks
                    .contains(&crate::tool::PermissionRisk::MoveOrRename),
                "{command}"
            );
            if command.starts_with("python") {
                assert!(
                    intent
                        .risks
                        .contains(&crate::tool::PermissionRisk::UnclassifiedShell)
                );
            }
        }
        for command in [
            "Move-Item source target",
            "Write-Output ready | Move-Item source target",
            "Write-Output ready; ren source target",
        ] {
            let input =
                serde_json::from_value(serde_json::json!({"command": command})).expect("input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(
                intent
                    .risks
                    .contains(&crate::tool::PermissionRisk::MoveOrRename),
                "{command}"
            );
        }
    }

    #[test]
    fn shell_literal_classification_preserves_review_for_unresolved_effects() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().join("repo")).expect("utf8 root");
        std::fs::create_dir_all(root.join("nested")).expect("nested workdir");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        for command in [
            "Unknown-Command '../file.txt'",
            "Set-Location nested; Get-Content '../file.txt'",
            "Get-Content \"$folder/../file.txt\"",
            "Write-Output @'\n../file.txt\n'@",
            "Write-Output ready <# ../file.txt #>",
        ] {
            let input =
                serde_json::from_value(serde_json::json!({"command": command})).expect("input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(
                !intent.outside_workspace,
                "unresolved is not confirmed outside: {command}"
            );
            assert!(
                intent
                    .risks
                    .contains(&crate::tool::PermissionRisk::UnclassifiedShell),
                "{command}"
            );
            let request = crate::tool::PermissionRequest {
                access: crate::workspace::AccessKind::Shell,
                summary: intent.description,
                details: intent.details,
                targets: intent.targets,
                outside_workspace: intent.outside_workspace,
                risks: intent.risks,
                agent_path: None,
                agent_task_name: None,
            };
            for mode in [AccessMode::AutoReview] {
                assert!(
                    !crate::tool::context::access_mode_allows_permission(mode, &request),
                    "{command}: {mode:?}"
                );
            }
        }
        for command in [
            "Write-Output '..' > ../outside.txt",
            "Get-Content -LiteralPath:../outside.txt",
        ] {
            let input =
                serde_json::from_value(serde_json::json!({"command": command})).expect("input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(intent.outside_workspace, "{command}");
            assert!(
                intent
                    .targets
                    .contains(&root.parent().unwrap().join("outside.txt"))
            );
        }
        for command in [
            "Set-Content out.txt '..'",
            "Set-Content -LiteralPath out.txt -Value '..'",
        ] {
            let input =
                serde_json::from_value(serde_json::json!({"command": command})).expect("input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(!intent.outside_workspace, "value is data: {command}");
        }
    }

    #[test]
    fn shell_parent_paths_respect_additional_write_roots_and_bash_roles() {
        let temp = tempfile::tempdir().expect("tempdir");
        let fixture = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 fixture");
        let root = fixture.join("repo");
        let extra = fixture.join("extra");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::create_dir_all(&extra).expect("extra root");
        let mut config = ResolvedConfig::default();
        config.permissions.additional_write_roots = vec![extra.clone()];
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let input = serde_json::from_value(
            serde_json::json!({"command": "Get-Content '../extra/file.txt'"}),
        )
        .expect("input");
        let intent = super::shell_permission_intent(&workspace, &config, &input).expect("intent");
        assert!(!intent.outside_workspace);
        assert!(intent.targets.contains(&extra.join("file.txt")));
        for (command, outside, unclassified, moved) in [
            ("printf '../file.txt'", false, false, false),
            ("cat '../file.txt'", true, false, false),
            ("printf '..' > ../file.txt", true, false, false),
            ("unknown '../file.txt'", false, true, false),
            ("cd nested; cat '../file.txt'", false, true, false),
            ("printf 'mv source target'", false, false, false),
            ("printf ready; mv source target", false, false, true),
        ] {
            let paths =
                super::shell_literal_paths(&root, command, crate::config::ShellFamily::Bash);
            assert_eq!(
                paths
                    .paths
                    .iter()
                    .any(|path| super::path_is_outside_writable_boundary(&workspace, path)),
                outside,
                "{command}"
            );
            assert_eq!(paths.unresolved, unclassified, "{command}");
            assert_eq!(
                super::shell_has_move_risk_for_family(command, crate::config::ShellFamily::Bash),
                moved,
                "{command}"
            );
        }
        let guarded = crate::workspace::PathGuard::require_path(
            &workspace,
            &root,
            crate::workspace::AccessKind::Shell,
        )
        .expect("guard");
        for argv in [
            vec!["formatter".into(), "--label=..".into()],
            vec!["formatter".into(), "--out=../file.txt".into()],
        ] {
            assert!(!super::process_argv_references_outside_workspace(
                &workspace, &guarded, &argv
            ));
            assert!(
                super::process_argv_permission_risks(&workspace, &guarded, &argv, &[])
                    .contains(&crate::tool::PermissionRisk::UnclassifiedShell)
            );
        }
    }

    #[test]
    fn literal_effect_paths_preserve_quoted_names_and_uncertain_binding() {
        let temp = tempfile::tempdir().expect("tempdir");
        let fixture = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 fixture");
        let root = fixture.join("repo");
        let extra = fixture.join("allowed");
        let outside = fixture.join("allowed sibling/file.txt");
        std::fs::create_dir_all(&root).expect("root");
        std::fs::create_dir_all(&extra).expect("extra");
        let mut config = ResolvedConfig::default();
        config.permissions.additional_write_roots = vec![extra];
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        for (command, target) in [
            (format!("Get-Content -LiteralPath '{outside}'"), outside),
            (
                "Get-Content -LiteralPath '../x=y/../secret.txt'".to_string(),
                fixture.join("secret.txt"),
            ),
        ] {
            let input =
                serde_json::from_value(serde_json::json!({"command": command})).expect("input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(intent.outside_workspace, "{command}: {:?}", intent.targets);
            assert!(
                intent.targets.contains(&target),
                "{command}: {:?}",
                intent.targets
            );
        }
        for command in [
            "Set-Content out.txt,../outside.txt changed",
            "Unknown-Command -Message ../outside.txt",
        ] {
            let input =
                serde_json::from_value(serde_json::json!({"command": command})).expect("input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(
                intent.outside_workspace
                    || intent
                        .risks
                        .contains(&crate::tool::PermissionRisk::UnclassifiedShell),
                "{command}"
            );
        }
        let paths = super::shell_literal_paths(
            &root,
            "unknown -message ../outside.txt",
            crate::config::ShellFamily::Bash,
        );
        assert!(paths.unresolved);
        let paths = super::shell_literal_paths(
            &root,
            "ECHO ../outside.txt",
            crate::config::ShellFamily::Bash,
        );
        assert!(paths.unresolved);
        let input = serde_json::from_value(
            serde_json::json!({"command": "Set-Content -Path out.txt '..'"}),
        )
        .expect("input");
        let intent = super::shell_permission_intent(&workspace, &config, &input).expect("intent");
        assert!(!intent.outside_workspace);
        assert!(intent.risks.is_empty());
    }

    #[test]
    fn literal_roles_keep_family_binding_and_cwd_uncertainty_under_review() {
        let temp = tempfile::tempdir().expect("tempdir");
        let fixture = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 fixture");
        let root = fixture.join("repo");
        std::fs::create_dir_all(root.join("nested")).expect("root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        for command in [
            "Get-Content -LiteralPath '-dir/../../x=y'",
            "Get-Content -LiteralPath:'../x=y'",
        ] {
            let input =
                serde_json::from_value(serde_json::json!({"command": command})).expect("input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(intent.outside_workspace, "{command}: {:?}", intent.targets);
            assert!(
                intent.targets.iter().any(
                    |target| crate::workspace::PathGuard::stable_identity_key(target)
                        == crate::workspace::PathGuard::stable_identity_key(&fixture.join("x=y"))
                ),
                "{command}: {:?}",
                intent.targets
            );
        }
        for command in [
            "write-output ../outside.txt",
            "set-content nested/../inside.txt value",
            "echo \"$(cat ../secret.txt)\"",
            "echo `cat ../secret.txt`",
            "alias echo=cat; echo ../secret.txt",
            "unknown 'data ../outside.txt'",
        ] {
            let paths =
                super::shell_literal_paths(&root, command, crate::config::ShellFamily::Bash);
            assert!(paths.unresolved, "{command}");
        }
        #[cfg(windows)]
        {
            let drive = &root.as_str()[..2];
            let command = format!("Set-Location ..; Get-Content '{drive}..\\secret.txt'");
            let input =
                serde_json::from_value(serde_json::json!({"command": command,"workdir":"nested"}))
                    .expect("input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(
                intent
                    .risks
                    .contains(&crate::tool::PermissionRisk::UnclassifiedShell)
            );
            assert!(!intent.targets.contains(&root.join("secret.txt")));
            let other_drive = if drive.eq_ignore_ascii_case("C:") {
                "D:"
            } else {
                "C:"
            };
            let input = serde_json::from_value(
                serde_json::json!({"command":format!("Get-Content '{other_drive}..\\secret.txt'")}),
            )
            .expect("input");
            let intent =
                super::shell_permission_intent(&workspace, &config, &input).expect("intent");
            assert!(
                intent
                    .risks
                    .contains(&crate::tool::PermissionRisk::UnclassifiedShell)
            );
        }
    }

    #[test]
    fn bash_unresolved_move_heads_preserve_review_without_false_move_labels() {
        use crate::config::ShellFamily;
        let root = Utf8PathBuf::from(if cfg!(windows) { "C:/repo" } else { "/repo" });
        for command in [
            "> out.txt mv source target",
            "FLAG=1 mv source target",
            "command mv source target",
            "env FLAG=1 mv source target",
            "if true; then mv source target; fi",
            "for x in a; do mv source target; done",
            "cp \"$(mv source target)\" result",
            "$mv source target",
            "${mv} source target",
        ] {
            assert!(
                super::shell_literal_paths(&root, command, ShellFamily::Bash).unresolved,
                "unresolved move must retain review: {command}"
            );
            assert!(
                !super::shell_has_move_risk_for_family(command, ShellFamily::Bash),
                "unconfirmed head: {command}"
            );
        }
        for command in [
            "echo 'mv source target'",
            "cat g2.move_player",
            "> mv echo ready",
        ] {
            assert!(
                !super::shell_has_move_risk_for_family(command, ShellFamily::Bash),
                "data is not a move head: {command}"
            );
            assert!(
                !super::shell_literal_paths(&root, command, ShellFamily::Bash).unresolved,
                "literal data: {command}"
            );
        }
    }

    #[test]
    fn move_aliases_at_command_boundaries_are_routed_to_review() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");

        for command in [
            "mv -Force source.txt target.txt",
            "\tmv source.txt target.txt",
            "Write-Output ready;ren old.txt new.txt",
            "Write-Output ready\nRename-Item old.txt new.txt",
        ] {
            assert!(
                super::shell_permission_risks(&workspace, command)
                    .contains(&crate::tool::PermissionRisk::MoveOrRename),
                "command was not classified: {command}"
            );
        }
        assert!(!super::shell_has_move_risk("Write-Output movement"));
    }

    #[test]
    fn delete_and_network_aliases_with_non_space_boundaries_are_routed_to_review() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");

        let delete_risks = super::shell_permission_risks(&workspace, "rm\told.txt");
        assert!(delete_risks.contains(&crate::tool::PermissionRisk::DestructiveDelete));
        for command in [
            "curl\texample.com",
            "wget\texample.com",
            "git\tpush origin main",
        ] {
            let risks = super::shell_permission_risks(&workspace, command);
            assert!(
                risks.contains(&crate::tool::PermissionRisk::Network)
                    && risks.contains(&crate::tool::PermissionRisk::ExternalConnection),
                "command was not classified: {command}"
            );
        }
        assert!(!super::shell_has_delete_risk("Write-Output rmdirname"));
        assert!(!super::shell_has_network_risk("Write-Output curling"));
    }

    #[test]
    fn literal_powershell_commands_keep_deterministic_workspace_classification() {
        for command in [
            "Get-ChildItem -LiteralPath 'src'",
            "Set-Content -LiteralPath 'output.txt' -Value changed",
            "Write-Output ready; Get-Date",
            "python --version",
            "node --version",
            "Write-Output '$command Start-Process Invoke-Expression'",
            "Write-Output 'cmd.exe /c type %USERPROFILE%\\secret.txt'",
        ] {
            assert!(
                !super::powershell_command_requires_typed_review(command),
                "known literal command was marked unclassified: {command}"
            );
        }
    }

    #[test]
    fn dynamic_and_indirect_powershell_constructs_receive_typed_review_risk() {
        for command in [
            "$command = 'Remove-Item'; & $command -LiteralPath target.txt",
            "Invoke-Expression $payload",
            "Start-Process -FilePath powershell.exe -ArgumentList '-Command','Get-Date'",
            ". $env:USERPROFILE\\profile.ps1",
            "Write-Output $(Get-Date)",
            "powershell.exe -EncodedCommand ZQB4AGkAdAAgADAA",
            "cmd.exe /d /c type %USERPROFILE%\\secret.txt",
            "cmd.exe '/c' 'type %USERPROFILE%\\secret.txt'",
            "cmd.exe /ctype %USERPROFILE%\\secret.txt",
            "cmd /k echo ready",
            "powershell.exe -NoProfile -Command 'Get-Content $env:USERPROFILE\\secret.txt'",
            "powershell.exe '-Command' 'Get-Date'",
            "powershell.exe -Command:Get-Date",
            "pwsh -File '.\\script.ps1'",
            "pwsh -C 'Get-Date'",
            "python -c 'from pathlib import Path; print(Path.home())'",
            "python '-c' 'print(1)'",
            "python -cprint(1)",
            "py -c 'print(1)'",
            "node -e 'console.log(process.env.USERPROFILE)'",
            "node --eval 'console.log(1)'",
            "node '--eval' 'console.log(1)'",
            "node -econsole.log(1)",
            "Invoke-CustomWorkspaceMutation -Path target.txt",
            "Write-Output 'unterminated",
            "Write-Output ready`",
        ] {
            assert!(
                super::powershell_command_requires_typed_review(command),
                "dynamic/indirect command was automatically classified: {command}"
            );
        }

        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let input: super::ShellInput = serde_json::from_value(serde_json::json!({
            "command": "cmd.exe /d /c type %USERPROFILE%\\secret.txt"
        }))
        .expect("child interpreter shell input");

        let intent = super::shell_permission_intent(&workspace, &config, &input)
            .expect("child interpreter permission intent");
        assert!(
            intent
                .risks
                .contains(&crate::tool::PermissionRisk::UnclassifiedShell)
        );
        let request = crate::tool::PermissionRequest {
            access: crate::workspace::AccessKind::Shell,
            summary: intent.description,
            details: intent.details,
            targets: intent.targets,
            outside_workspace: intent.outside_workspace,
            risks: intent.risks,
            agent_path: None,
            agent_task_name: None,
        };
        assert!(!crate::tool::context::access_mode_allows_permission(
            crate::config::AccessMode::AutoReview,
            &request
        ));
    }

    #[cfg(windows)]
    #[test]
    fn structured_formatter_argv_preserves_spaces_when_classifying_outside_paths() {
        let temp = tempfile::tempdir().expect("tempdir");
        let fixture = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 fixture");
        let root = fixture.join("repo");
        let outside = fixture.join("repo escaped");
        std::fs::create_dir_all(&root).expect("workspace root");
        std::fs::create_dir_all(&outside).expect("outside root");
        let executable = outside.join("formatter.exe");
        std::fs::write(&executable, b"fixture").expect("outside formatter fixture");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let guarded = crate::workspace::PathGuard::require_path(
            &workspace,
            &root,
            crate::workspace::AccessKind::Shell,
        )
        .expect("guarded workdir");

        assert!(super::process_argv_references_outside_workspace(
            &workspace,
            &guarded,
            &[executable.to_string()]
        ));
    }

    #[test]
    fn shell_timeout_termination_starts_with_process_tree_kill() {
        assert_eq!(
            super::shell_timeout_termination_plan(),
            vec![
                super::ShellTerminationStep::ProcessTreeKill,
                super::ShellTerminationStep::ParentStartKill,
                super::ShellTerminationStep::WaitForParent,
            ]
        );
    }

    #[tokio::test]
    async fn pre_cancelled_shell_does_not_start_an_effect() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let output = super::execute_shell_command(
            &config.shell,
            &root,
            pre_cancelled_write_command(),
            5_000,
            1_024,
            cancel,
            &crate::tool::os_sandbox::ProcessSandboxPlan::Unrestricted,
        )
        .await
        .expect("pre-cancel output");

        assert!(output.cancelled);
        assert!(!output.effect_started);
        assert!(!root.join("pre-cancelled.txt").exists());
    }

    #[tokio::test]
    async fn shell_stream_capture_is_bounded() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let output = super::execute_shell_command(
            &config.shell,
            &root,
            large_output_command(),
            5_000,
            32,
            CancellationToken::new(),
            &crate::tool::os_sandbox::ProcessSandboxPlan::Unrestricted,
        )
        .await
        .expect("bounded shell output");

        assert!(output.effect_started);
        assert!(output.stdout_truncated);
        assert!(output.stdout.starts_with("START"));
        assert!(output.stdout.ends_with("FINAL"));
        assert!(output.stdout.contains("2026 bytes omitted"));
        assert_eq!(output.stdout_omitted_bytes, Some(2026));
    }

    #[test]
    fn shell_capture_decodes_mixed_utf8_and_shift_jis_lines() {
        let mut capture = crate::tool::truncate::PipeCapture::new(1024);
        capture.append("結果を確認\r\n".as_bytes());
        let (legacy, _, _) = encoding_rs::SHIFT_JIS.encode("処理に失敗\r\n");
        capture.append(&legacy);
        capture.append("次の行".as_bytes());
        assert_eq!(
            super::captured_shell_text(&capture.finish()),
            "結果を確認\r\n処理に失敗\r\n次の行"
        );
        let mut wide = vec![0xff, 0xfe];
        wide.extend("行\n末".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(super::decode_shell_bytes_for_display(&wide), "行\n末");
    }

    #[test]
    fn shell_capture_handles_split_utf8_and_legacy_broker_prefixes() {
        let mut capture = crate::tool::truncate::PipeCapture::new(8);
        capture.append("始🙂中🙂終".as_bytes());
        let text = super::captured_shell_text(&capture.finish());
        assert_eq!(
            text,
            "始\n[shell stream capture truncated: 11 bytes omitted]\n終"
        );
        let legacy =
            serde_json::from_value(serde_json::json!({"bytes":[65],"truncated":true})).unwrap();
        assert_eq!(
            super::captured_shell_text(&legacy),
            "A\n[shell stream capture truncated]"
        );
    }

    #[cfg(windows)]
    #[test]
    fn powershell_keeps_extended_paths_that_cannot_use_the_short_spelling() {
        let temp = tempfile::tempdir_in("target").expect("test directory");
        let root = Utf8PathBuf::from_path_buf(temp.path().canonicalize().unwrap()).unwrap();
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).unwrap();
        std::fs::create_dir(root.join("other")).unwrap();
        for directory in [
            root.join("other."),
            root.join("a".repeat(120)).join("b".repeat(120)),
        ] {
            std::fs::create_dir_all(&directory).unwrap();
            let input: super::ShellInput = serde_json::from_value(serde_json::json!({
                "command": "Get-Location",
                "workdir": directory,
            }))
            .unwrap();
            let intent = super::shell_permission_intent(&workspace, &config, &input).unwrap();
            assert_eq!(intent.guarded.absolute, directory);
            assert!(!intent.outside_workspace);
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_powershell_round_trips_relative_file_from_canonical_workdir() {
        let temp = tempfile::tempdir_in("target").expect("test directory");
        let directory = temp.path().join("shared folder");
        std::fs::create_dir(&directory).expect("shared folder");
        let root = Utf8PathBuf::from_path_buf(directory.canonicalize().unwrap()).unwrap();
        let mut config = ResolvedConfig::default();
        config.shell.program = Some("powershell.exe".into());
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).unwrap();
        let input: super::ShellInput = serde_json::from_value(serde_json::json!({
            "command": "$ErrorActionPreference = 'Stop'; Set-Content -LiteralPath ./answer.txt -Value saved -Encoding ASCII; Get-Content -LiteralPath ./answer.txt"
        }))
        .unwrap();
        let intent = super::shell_permission_intent(&workspace, &config, &input).unwrap();
        let plan = super::ProcessSandboxPlan::for_access_mode(AccessMode::AutoReview, &workspace)
            .expect("workspace plan");
        let output = super::execute_shell_command(
            &config.shell,
            &intent.guarded.absolute,
            &input.command,
            30_000,
            8_192,
            CancellationToken::new(),
            &plan,
        )
        .await
        .expect("protected Windows PowerShell");

        assert_eq!(output.exit_code, Some(0), "{}", output.stderr);
        assert_eq!(output.stdout.trim(), "saved");
        assert!(!output.cleanup_failed);
        assert_eq!(
            std::fs::read_to_string(directory.join("answer.txt"))
                .unwrap()
                .trim(),
            "saved"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn workspace_write_shell_dispatch_allows_workspace_and_denies_dynamic_outside_write() {
        std::fs::create_dir_all("target").expect("target directory");
        let temp = tempfile::Builder::new()
            .prefix("moyai-shell-sandbox-")
            .tempdir_in("target")
            .expect("tempdir");
        let fixture = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let workspace_root = fixture.join("workspace");
        let outside_root = fixture.join("outside");
        std::fs::create_dir_all(&workspace_root).expect("workspace");
        std::fs::create_dir_all(&outside_root).expect("outside");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&workspace_root, &config)
            .expect("workspace discovery");
        let plan = crate::tool::os_sandbox::ProcessSandboxPlan::for_access_mode(
            crate::config::AccessMode::AutoReview,
            &workspace,
        )
        .expect("workspace plan");
        let inside = workspace_root.join("inside.txt");
        let outside = outside_root.join("outside.txt");
        let command = format!(
            "Set-Content -LiteralPath '{}' -Value inside; try {{ Set-Content -LiteralPath '{}' -Value outside -ErrorAction Stop; Write-Output outside-allowed }} catch {{ Write-Output outside-denied }}",
            inside.as_str().replace('\'', "''"),
            outside.as_str().replace('\'', "''")
        );

        let output = super::execute_shell_command(
            &config.shell,
            &workspace_root,
            &command,
            30_000,
            8_192,
            CancellationToken::new(),
            &plan,
        )
        .await
        .expect("workspace-write shell");

        assert_eq!(output.exit_code, Some(0));
        assert!(inside.exists());
        assert!(!outside.exists());
        assert!(output.stdout.contains("outside-denied"));
        assert!(!output.cleanup_failed);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn installed_default_pwsh_supports_conjunction_in_both_process_profiles() {
        std::fs::create_dir_all("target").expect("target directory");
        let temp = tempfile::Builder::new()
            .prefix("moyai-shell-pwsh-")
            .tempdir_in("target")
            .expect("tempdir");
        let workspace_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        // Ask the product's own default selection. A Store app alias for pwsh can start
        // from a plain process launch, yet moyAI declines it and uses Windows PowerShell 5.1,
        // which has no `&&`. PCs without an admissible PowerShell 7 have nothing to check here.
        let environment = crate::tool::sandbox_process::captured_process_environment(&config.shell);
        let selected = super::resolve_shell_executables(
            &config.shell,
            crate::config::ShellFamily::PowerShell,
            &environment,
            &workspace_root,
            &workspace_root,
        )
        .expect("default PowerShell selection");
        if !selected[0]
            .path()
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("pwsh.exe"))
        {
            return;
        }
        let workspace = WorkspaceDiscovery::discover_fixed_root(&workspace_root, &config)
            .expect("workspace discovery");
        let workspace_plan = crate::tool::os_sandbox::ProcessSandboxPlan::for_access_mode(
            crate::config::AccessMode::AutoReview,
            &workspace,
        )
        .expect("workspace plan");

        for (label, plan) in [
            ("workspace-write", workspace_plan),
            (
                "unrestricted",
                crate::tool::os_sandbox::ProcessSandboxPlan::Unrestricted,
            ),
        ] {
            let output = super::execute_shell_command(
                &config.shell,
                &workspace_root,
                &format!("cmd.exe /d /c exit 0 && Write-Output {label}-pwsh-ok"),
                30_000,
                8_192,
                CancellationToken::new(),
                &plan,
            )
            .await
            .expect("pwsh shell execution");

            assert_eq!(output.exit_code, Some(0), "stderr={}", output.stderr);
            assert!(
                output.stdout.contains(&format!("{label}-pwsh-ok")),
                "stdout={}",
                output.stdout
            );
            assert!(!output.cleanup_failed);
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn unusable_pwsh_candidate_falls_back_before_effect_in_both_process_profiles() {
        std::fs::create_dir_all("target").expect("target directory");
        let temp = tempfile::Builder::new()
            .prefix("moyai-shell-pwsh-fallback-")
            .tempdir_in("target")
            .expect("tempdir");
        let workspace_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let unusable = workspace_root.join("pwsh.exe");
        std::fs::write(&unusable, b"not a Windows executable").expect("invalid pwsh fixture");
        let config = ResolvedConfig::default();
        let environment = crate::tool::sandbox_process::captured_process_environment(&config.shell);
        let workspace = WorkspaceDiscovery::discover_fixed_root(&workspace_root, &config)
            .expect("workspace discovery");
        let workspace_plan = crate::tool::os_sandbox::ProcessSandboxPlan::for_access_mode(
            crate::config::AccessMode::AutoReview,
            &workspace,
        )
        .expect("workspace plan");

        for (label, plan) in [
            ("workspace-write", workspace_plan),
            (
                "unrestricted",
                crate::tool::os_sandbox::ProcessSandboxPlan::Unrestricted,
            ),
        ] {
            let output = super::execute_shell_command_with_programs(
                &config.shell,
                &workspace_root,
                &format!("Write-Output {label}-fallback-ok"),
                30_000,
                8_192,
                CancellationToken::new(),
                &plan,
                crate::config::ShellFamily::PowerShell,
                environment.clone(),
                vec![unusable.to_string(), "powershell".to_string()],
            )
            .await
            .expect("pre-effect launch failure should use the next candidate");

            assert_eq!(output.exit_code, Some(0), "stderr={}", output.stderr);
            assert!(
                output.stdout.contains(&format!("{label}-fallback-ok")),
                "stdout={}",
                output.stdout
            );
            assert!(!output.cleanup_failed);
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn launched_candidate_is_never_replayed_after_a_nonzero_exit() {
        std::fs::create_dir_all("target").expect("target directory");
        let temp = tempfile::Builder::new()
            .prefix("moyai-shell-no-replay-")
            .tempdir_in("target")
            .expect("tempdir");
        let workspace_root =
            Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let environment = crate::tool::sandbox_process::captured_process_environment(&config.shell);
        let workspace = WorkspaceDiscovery::discover_fixed_root(&workspace_root, &config)
            .expect("workspace discovery");
        let workspace_plan = crate::tool::os_sandbox::ProcessSandboxPlan::for_access_mode(
            crate::config::AccessMode::AutoReview,
            &workspace,
        )
        .expect("workspace plan");

        // Both candidates are Windows PowerShell 5.1, so the check also runs on PCs without
        // PowerShell 7. Every launch appends one line; a replay would leave two.
        let system_root = std::env::var("SystemRoot").expect("SystemRoot");
        let second_candidate =
            format!(r"{system_root}\System32\WindowsPowerShell\v1.0\powershell.exe");
        for (label, plan) in [
            ("workspace-write", workspace_plan),
            (
                "unrestricted",
                crate::tool::os_sandbox::ProcessSandboxPlan::Unrestricted,
            ),
        ] {
            let runs = workspace_root.join(format!("{label}-runs.txt"));
            let command = format!(
                "Add-Content -LiteralPath '{}' -Value run; exit 23",
                runs.as_str().replace('\'', "''")
            );

            let output = super::execute_shell_command_with_programs(
                &config.shell,
                &workspace_root,
                &command,
                30_000,
                8_192,
                CancellationToken::new(),
                &plan,
                crate::config::ShellFamily::PowerShell,
                environment.clone(),
                vec!["powershell".to_string(), second_candidate.clone()],
            )
            .await
            .expect("a launched candidate's nonzero exit is a completed execution");

            assert_eq!(output.exit_code, Some(23), "stderr={}", output.stderr);
            let launches = std::fs::read_to_string(&runs).expect("first candidate did not run");
            assert_eq!(
                launches.lines().count(),
                1,
                "second candidate replayed an already-started effect"
            );
            assert!(!output.cleanup_failed);
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn unrestricted_shell_dispatch_can_write_outside_workspace() {
        let temp = tempfile::tempdir().expect("tempdir");
        let fixture = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let workspace_root = fixture.join("workspace");
        let outside_root = fixture.join("outside");
        std::fs::create_dir_all(&workspace_root).expect("workspace");
        std::fs::create_dir_all(&outside_root).expect("outside");
        let config = ResolvedConfig::default();
        let outside = outside_root.join("outside.txt");
        let host_environment =
            crate::tool::sandbox_process::captured_process_environment(&config.shell);
        let host_temp = host_environment
            .get("TEMP")
            .expect("default Windows shell environment includes TEMP");
        let host_tmp = host_environment
            .get("TMP")
            .expect("default Windows shell environment includes TMP");
        let command = format!(
            "Set-Content -LiteralPath '{}' -Value outside; Write-Output \"TEMP=$env:TEMP\"; Write-Output \"TMP=$env:TMP\"",
            outside.as_str().replace('\'', "''")
        );
        let output = super::execute_shell_command(
            &config.shell,
            &workspace_root,
            &command,
            30_000,
            8_192,
            CancellationToken::new(),
            &crate::tool::os_sandbox::ProcessSandboxPlan::Unrestricted,
        )
        .await
        .expect("unrestricted shell");

        assert_eq!(output.exit_code, Some(0));
        assert!(outside.exists());
        assert!(
            output
                .stdout
                .lines()
                .any(|line| line == format!("TEMP={host_temp}")),
            "Full Access changed the host TEMP: {}",
            output.stdout
        );
        assert!(
            output
                .stdout
                .lines()
                .any(|line| line == format!("TMP={host_tmp}")),
            "Full Access changed the host TMP: {}",
            output.stdout
        );
        assert!(!output.stdout.contains("moyai-sandbox-effect-"));
        assert!(!output.cleanup_failed);
    }

    #[tokio::test]
    async fn no_process_admission_never_spawns_a_shell() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let marker = root.join("must-not-start.txt");
        let config = ResolvedConfig::default();
        let command = if cfg!(windows) {
            format!("Set-Content -LiteralPath '{}' -Value started", marker)
        } else {
            format!("printf started > '{}'", marker)
        };
        let result = super::execute_shell_command(
            &config.shell,
            &root,
            &command,
            5_000,
            1_024,
            CancellationToken::new(),
            &crate::tool::os_sandbox::ProcessSandboxPlan::NoProcess,
        )
        .await;
        let Err(error) = result else {
            panic!("no-process admission must reject shell dispatch");
        };

        assert!(matches!(
            error,
            crate::error::ToolError::SandboxExecution(
                crate::tool::sandbox_process::SandboxExecutionError::InvalidProfile(_)
            )
        ));
        assert!(!marker.exists());
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn workspace_shell_fails_closed_without_a_native_backend() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8 root");
        std::fs::create_dir(&root).expect("workspace root");
        let marker = root.join("must-not-start.txt");
        let config = ResolvedConfig::default();
        let workspace =
            WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace discovery");
        let plan = crate::tool::os_sandbox::ProcessSandboxPlan::for_access_mode(
            crate::config::AccessMode::AutoReview,
            &workspace,
        )
        .expect("workspace sandbox plan");
        let error = super::execute_shell_command(
            &config.shell,
            &root,
            &format!("printf started > '{}'", marker),
            5_000,
            1_024,
            CancellationToken::new(),
            &plan,
        )
        .await
        .err()
        .expect("unsupported workspace sandbox must fail closed");

        assert!(matches!(
            error,
            crate::error::ToolError::SandboxExecution(
                crate::tool::sandbox_process::SandboxExecutionError::UnsupportedPlatform
            )
        ));
        assert!(!marker.exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_shell_machine_name_inheritance_respects_explicit_exclusion_in_both_profiles() {
        let expected = std::env::var("COMPUTERNAME").expect("Windows machine environment");
        assert!(!expected.is_empty());
        std::fs::create_dir_all("target").expect("target directory");
        let temp = tempfile::Builder::new()
            .prefix("moyai-shell-environment-")
            .tempdir_in("target")
            .expect("tempdir");
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8 root");
        let config = ResolvedConfig::default();
        let workspace = WorkspaceDiscovery::discover_fixed_root(&root, &config).expect("workspace");
        let plans = [
            crate::tool::os_sandbox::ProcessSandboxPlan::for_access_mode(
                crate::config::AccessMode::AutoReview,
                &workspace,
            )
            .expect("workspace process profile"),
            crate::tool::os_sandbox::ProcessSandboxPlan::Unrestricted,
        ];
        for plan in &plans {
            for inherit in [true, false] {
                let mut shell = config.shell.clone();
                if !inherit {
                    shell
                        .env_allowlist
                        .retain(|name| !name.eq_ignore_ascii_case("COMPUTERNAME"));
                }
                let output = super::execute_shell_command(
                    &shell,
                    &root,
                    "[Console]::Out.Write([Environment]::GetEnvironmentVariable('COMPUTERNAME'))",
                    30_000,
                    2_048,
                    CancellationToken::new(),
                    plan,
                )
                .await
                .expect("shell environment execution");
                assert_eq!(output.exit_code, Some(0), "stderr={}", output.stderr);
                assert_eq!(output.stdout, if inherit { expected.as_str() } else { "" });
                assert!(output.stderr.is_empty(), "{}", output.stderr);
                assert!(!output.cleanup_failed);
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_shell_environment_is_allowlist_only_without_encoding_injection() {
        let config = ResolvedConfig::default();
        let system_root = std::env::var("SystemRoot").expect("SystemRoot");
        let executable =
            Utf8PathBuf::from(system_root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let mut command = tokio::process::Command::new(executable);
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "$secret=[Environment]::GetEnvironmentVariable('MOYAI_FORBIDDEN_TEST'); $utf8=[Environment]::GetEnvironmentVariable('PYTHONUTF8'); [Console]::Out.Write(\"$secret|$utf8\")",
        ]);
        command.env("MOYAI_FORBIDDEN_TEST", "secret");
        command.env("PYTHONUTF8", "forced");
        super::apply_shell_environment(&mut command, &config.shell);
        let output = command.output().await.expect("run filtered child");
        let stdout = String::from_utf8(output.stdout).expect("utf8 output");
        assert!(output.status.success());
        assert_eq!(stdout, "|");
    }

    #[test]
    fn uri_path_classification_preserves_unicode_boundaries() {
        let command = "例　C:/temp/file.txt";
        assert!(!super::shell_path_candidate_is_inside_uri(
            command,
            "例　".len(),
            command.len(),
        ));
        let command = "界https://example.com/file";
        assert!(super::shell_path_candidate_is_inside_uri(
            command,
            "界https:".len(),
            command.len(),
        ));
    }

    #[cfg(windows)]
    #[test]
    fn absolute_path_extraction_accepts_japanese_quoted_argument_data() {
        let paths = super::extract_absolute_paths(
            camino::Utf8Path::new("C:/workspace"),
            "python -c \"print('例　C:/temp/file.txt')\"",
        );
        assert_eq!(paths, vec![camino::Utf8PathBuf::from(r"C:\temp\file.txt")]);
    }

    #[cfg(windows)]
    fn pre_cancelled_write_command() -> &'static str {
        "Set-Content -LiteralPath pre-cancelled.txt -Value changed"
    }

    #[cfg(not(windows))]
    fn pre_cancelled_write_command() -> &'static str {
        "printf changed > pre-cancelled.txt"
    }

    #[cfg(windows)]
    fn large_output_command() -> &'static str {
        "[Console]::Out.Write('START' + ('x' * 2048) + 'FINAL')"
    }

    #[cfg(not(windows))]
    fn large_output_command() -> &'static str {
        "printf START; printf '%02048d' 0; printf FINAL"
    }
}
