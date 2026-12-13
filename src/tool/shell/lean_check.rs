//! Only the fixed sibling checker can produce named proof evidence. A Lean file
//! may execute code: use the process permission, sandbox and cancellation path.
use super::*;
use crate::tool::verification::{
    Evidence, Finding, FindingStatus, Interpretation, LeanResult, LeanStatus, Subject,
};
use serde_json::Value;

pub(crate) struct LeanCheckTool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    file: Utf8PathBuf,
    names: Vec<String>,
    #[serde(default)]
    interpretation: Interpretation,
    #[serde(default)]
    sandbox_permissions: ShellSandboxPermissions,
    #[serde(default)]
    justification: String,
    timeout_ms: Option<u64>,
}

#[async_trait(?Send)]
impl Tool for LeanCheckTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: ToolName::LeanCheck,
            effect: crate::tool::ToolEffectPolicy::destructive(),
            description: "Check named theorems in a workspace .lean file. Runs code with shell permissions. Load moyai-security-review before execution and record security_review afterwards. execution.call_id identifies this operation, not a safety verdict. Only claims with status checked are accepted under their declared premises. Compiler errors leave claims open. Document and implementation correspondence remain unchecked.",
            input_schema: json!({"type":"object","additionalProperties":false,"required":["file","names"],
                "properties":{"file":{"type":"string"},"names":{"type":"array","minItems":1,"maxItems":32,"uniqueItems":true,
                    "items":{"type":"string","description":"Fully qualified theorem name."}},
                    "interpretation":Interpretation::schema(),
                    "timeout_ms":{"type":"integer","minimum":1},
                    "sandbox_permissions":{"type":"string","enum":["use_default","require_escalated"],
                      "description":"Use default sandbox. Escalation outside it requires justification and review."},
                    "justification":{"type":"string"}}}),
        }
    }

    async fn execute(&self, raw: Value, mut ctx: ToolContext<'_>) -> Result<ToolResult, ToolError> {
        let input: Input = serde_json::from_value(raw)?;
        input.interpretation.validate()?;
        let file = PathGuard::require_path(ctx.workspace, &input.file, AccessKind::Read)?;
        let cwd = PathGuard::require_path(ctx.workspace, &ctx.workspace.cwd, AccessKind::Shell)?;
        if !file.inside_workspace
            || !cwd.inside_workspace
            || file.absolute.extension() != Some("lean")
            || !file.absolute.is_file()
            || input.names.is_empty()
            || input.names.len() > 32
            || input.names.iter().enumerate().any(|(i, n)| {
                n.is_empty()
                    || n.len() > 512
                    || n.chars().any(char::is_control)
                    || input.names[..i].contains(n)
            })
        {
            return Err(ToolError::Message(
                "lean_check requires a workspace .lean file and 1–32 distinct theorem names".into(),
            ));
        }
        let elevated = input.sandbox_permissions == ShellSandboxPermissions::RequireEscalated;
        if elevated && input.justification.trim().is_empty() {
            return Err(ToolError::Message(
                "Lean sandbox elevation requires justification".into(),
            ));
        }
        let Some(path) = crate::runtime::lean::named_checker() else {
            return result(
                &ctx,
                input,
                None,
                Value::Null,
                "offline_checker_unavailable",
            );
        };
        let config = &ctx.config.shell;
        let environment = captured_process_environment(config);
        let path = Utf8PathBuf::from_path_buf(path)
            .map_err(|_| ToolError::Message("non-UTF8 checker path".into()))?;
        let program = ResolvedExecutable::resolve(path.as_str(), &cwd.absolute, &environment)
            .map_err(|e| ToolError::Message(e.to_string()))?;
        if program.path().starts_with(ctx.workspace.authority_root()) {
            return Err(ToolError::Message(
                "checker must be installed outside the workspace".into(),
            ));
        }
        let mut arguments = vec!["--".to_owned(), file.absolute.to_string()];
        arguments.extend_from_slice(&input.names);
        let mut details = vec![
            format!("Lean source can execute code. Program: {}", program.path()),
            format!("Arguments: {}", json!(arguments)),
        ];
        if elevated {
            details.push(format!(
                "Requested sandbox elevation: {}",
                input.justification
            ));
        }
        let guardian =
            PermissionGuardianEvidenceState::Complete(PermissionGuardianEvidence::LeanCheck {
                cwd: cwd.absolute.clone(),
                executable: program.path().to_owned(),
                arguments: arguments.clone(),
            });
        let admission = ctx
            .confirm_if_needed_with_details_and_guardian_evidence(
                AccessKind::Shell,
                format!("Lean 検査 {}", file.relative_to_root),
                details,
                vec![
                    cwd.absolute.clone(),
                    file.absolute.clone(),
                    program.path().to_owned(),
                ],
                elevated,
                vec![],
                guardian,
            )
            .await?;
        ctx.run_mutation_fence.assert_owned().await?;
        admission.admit()?;
        PathGuard::revalidate(&cwd)?;
        PathGuard::revalidate(&file)?;
        let plan = admission.sandbox_plan().clone();
        let output = execute_process_observed(
            config,
            &cwd.absolute,
            arguments,
            Some(
                input
                    .timeout_ms
                    .unwrap_or(config.default_timeout_ms)
                    .min(config.max_timeout_ms),
            ),
            ctx.config.tool_output.max_bytes.clamp(1, 256 * 1024),
            ctx.cancel.clone(),
            &plan,
            environment,
            vec![program],
            None,
        )
        .await?;
        admission.finish_started_effect()?;
        result(
            &ctx,
            input,
            Some((&output, &file.absolute)),
            json!(plan.audit_description()),
            "invalid_or_incomplete_checker_output",
        )
    }
}

// This is an adapter for a single process protocol, never a scanner for JSON
// fragments in a shell transcript. A nonzero exit can carry partial results.
fn decode(out: &CommandOutput, file: &Utf8Path, names: &[String]) -> Option<Value> {
    if !out.effect_started
        || out.timed_out
        || out.cancelled
        || out.cleanup_failed
        || out.stdout_truncated
        || out.stderr_truncated
        || !out.stderr.trim().is_empty()
    {
        return None;
    }
    let r: Value = serde_json::from_str(&out.stdout).ok()?;
    if r["source"] != file.as_str()
        || r["requested"] != json!(names)
        || r["implementation"] != "not_checked"
        || !r["sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return None;
    }
    let claims = r["claims"].as_array()?;
    match (out.exit_code, r["status"].as_str()?) {
        (Some(1), "not_checked") if claims.is_empty() && r["reason"].is_string() => return Some(r),
        (Some(0), "checked") | (Some(1), "see_claims") => {}
        _ => return None,
    }
    let compiler = r["compiler"].as_str()?;
    if !compiler.contains(crate::runtime::lean::REVISION)
        || !compiler.contains(&format!("version {},", crate::runtime::lean::VERSION))
        || claims.len() != names.len()
        || (out.exit_code == Some(0)) != claims.iter().all(|c| c["status"] == "checked")
    {
        return None;
    }
    for (c, name) in claims.iter().zip(names) {
        if c["name"].as_str() != Some(name.as_str()) {
            return None;
        }
        match c["status"].as_str()? {
            "missing" | "not_a_theorem" | "imported_declaration" => {}
            "checked" | "placeholder" | "additional_axioms" => {
                if c["statement"].as_str()?.is_empty() {
                    return None;
                }
                let _: Vec<String> = serde_json::from_value(c["premises"].clone()).ok()?;
                let axioms: Vec<String> = serde_json::from_value(c["axioms"].clone()).ok()?;
                let expected = if axioms.iter().any(|a| a == "sorryAx") {
                    "placeholder"
                } else if axioms
                    .iter()
                    .any(|a| !matches!(a.as_str(), "propext" | "Quot.sound" | "Classical.choice"))
                {
                    "additional_axioms"
                } else {
                    "checked"
                };
                if c["status"] != expected {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(r)
}

fn named_summary(status: LeanStatus, findings: &[Finding]) -> (String, Vec<&str>) {
    if status == LeanStatus::NotRun {
        return ("Lean 検査器を利用できないため未実行".into(), vec![]);
    }
    if !matches!(status, LeanStatus::Checked | LeanStatus::SeeClaims) {
        return ("Lean の定理は判定保留・実装との対応は未検査".into(), vec![]);
    }
    let mut accepted = 0;
    let mut conditional = Vec::new();
    let mut axioms = 0;
    let mut placeholders = 0;
    let mut other = 0;
    for finding in findings {
        match finding.status {
            FindingStatus::Checked => {
                accepted += 1;
                if !finding.premises.is_empty() {
                    conditional.push(finding.name.as_str());
                }
            }
            FindingStatus::AdditionalAxioms => axioms += 1,
            FindingStatus::Placeholder => placeholders += 1,
            _ => other += 1,
        }
    }
    let mut title = format!(
        "Lean 定理 {accepted}/{} 件受理（うち前提あり {} 件）",
        findings.len(),
        conditional.len()
    );
    if accepted < findings.len() {
        let reasons = [
            ("追加公理に依存", axioms),
            ("証明省略", placeholders),
            ("その他", other),
        ]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(label, n)| format!("{label} {n} 件"))
        .collect::<Vec<_>>();
        title.push_str(&format!("・未受理（{}）", reasons.join("、")));
    }
    title.push_str("・実装との対応は未検査");
    (title, conditional)
}

fn result(
    ctx: &ToolContext<'_>,
    input: Input,
    process: Option<(&CommandOutput, &Utf8Path)>,
    sandbox: Value,
    fallback: &str,
) -> Result<ToolResult, ToolError> {
    let output = process.map(|(o, _)| o);
    let mut report = process
        .and_then(|(o, file)| decode(o, file, &input.names))
        .unwrap_or_else(|| {
            let reason = match output {
                Some(o) if o.cancelled => "cancelled",
                Some(o) if o.timed_out => "timeout",
                Some(o) if o.cleanup_failed => "cleanup_failed",
                Some(o) if o.stdout_truncated || o.stderr_truncated => "output_limit",
                _ => fallback,
            };
            json!({"status":if output.is_none() {"not_run"} else {"not_checked"},
                "reason":reason,"source":input.file,"requested":input.names,
                "claims":[],"implementation":"not_checked"})
        });
    let lean: LeanResult = serde_json::from_value(json!({"status":report["status"],
        "reason":report["reason"], "compiler":report["compiler"],"source":input.file,"requested":input.names}))?;
    let mut e = Evidence::new(
        Subject::NamedTheorems,
        serde_json::from_value(report["sha256"].clone())?,
        lean,
        input.interpretation,
    );
    for c in report["claims"].as_array().into_iter().flatten() {
        e.findings.push(Finding {
            name: serde_json::from_value(c["name"].clone())?,
            statement: c["statement"].as_str().unwrap_or_default().to_owned(),
            status: serde_json::from_value(c["status"].clone())?,
            premises: serde_json::from_value::<Option<Vec<String>>>(c["premises"].clone())?
                .unwrap_or_default(),
            axioms: serde_json::from_value::<Option<Vec<String>>>(c["axioms"].clone())?
                .unwrap_or_default(),
        });
    }
    e.bind_reads(ctx)?;
    report["evidence"] = json!(e);
    report["evidence"]
        .as_object_mut()
        .unwrap()
        .remove("findings");
    let (title, conditional) = named_summary(e.lean.status, &e.findings);
    // Bind the operation reference to the host call, never to data printed by Lean.
    let started = output.is_some_and(|o| o.effect_started);
    report["execution"] =
        json!({"call_id":ctx.tool_call_id,"process_started":started,"sandbox":sandbox});
    report["checker_summary"] = json!(title);
    report["accepted_with_declared_premises"] = json!(conditional);
    report["checker_exit_code"] = json!(output.and_then(|o| o.exit_code));
    // As with Core counterexamples, a complete inspection can have mixed
    // findings. Preserve every result instead of clipping it as a tool error.
    let success = matches!(e.lean.status, LeanStatus::Checked | LeanStatus::SeeClaims);
    Ok(ToolResult {
        title,
        output_text: report.to_string(),
        metadata: json!({"evidence":e,"success":success,"sandbox":sandbox,
            "effect_started":started,
            "timeout":output.is_some_and(|o|o.timed_out),"cancelled":output.is_some_and(|o|o.cancelled),
            "cleanup_failed":output.is_some_and(|o|o.cleanup_failed),
            "exit_code":output.and_then(|o|o.exit_code)}),
        truncated_output_path: None,
        recorded_changes: vec![],
        change_summaries: vec![],
        _internal_file_lease: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (CommandOutput, Value) {
        let report = json!({"source":"check.lean","sha256":"a".repeat(64),"requested":["proof"],
            "status":"checked","implementation":"not_checked",
            "compiler":format!("Lean (version {}, {})",crate::runtime::lean::VERSION,crate::runtime::lean::REVISION),
            "claims":[{"name":"proof","status":"checked","statement":"P → P","premises":["P"],"axioms":[]}]});
        (
            CommandOutput {
                stdout: report.to_string(),
                stderr: String::new(),
                exit_code: Some(0),
                timed_out: false,
                cancelled: false,
                effect_started: true,
                cleanup_failed: false,
                stdout_truncated: false,
                stderr_truncated: false,
                stdout_omitted_bytes: None,
                stderr_omitted_bytes: None,
            },
            report,
        )
    }

    fn parse(out: &CommandOutput) -> Option<Value> {
        decode(out, Utf8Path::new("check.lean"), &["proof".to_owned()])
    }

    #[test]
    fn named_verification_rejects_unbound_output_even_with_successful_exit() {
        let (out, report) = fixture();
        assert_eq!(parse(&out).unwrap()["claims"][0]["premises"], json!(["P"]));
        for corrupt in [
            CommandOutput {
                stdout: format!("ok\n{report}"),
                ..out.clone()
            },
            CommandOutput {
                exit_code: Some(1),
                ..out.clone()
            },
            CommandOutput {
                timed_out: true,
                ..out.clone()
            },
            CommandOutput {
                cancelled: true,
                ..out.clone()
            },
            CommandOutput {
                effect_started: false,
                ..out.clone()
            },
            CommandOutput {
                cleanup_failed: true,
                ..out.clone()
            },
            CommandOutput {
                stdout_truncated: true,
                ..out.clone()
            },
            CommandOutput {
                stderr_truncated: true,
                ..out.clone()
            },
        ] {
            assert!(parse(&corrupt).is_none());
        }
        for (field, value) in [
            ("/implementation", json!("checked")),
            ("/source", json!("other.lean")),
            ("/claims/0/name", json!("sibling")),
            ("/claims/0/axioms", json!(["sorryAx"])),
            ("/claims/0/premises", Value::Null),
            ("/compiler", json!("unknown")),
            ("/sha256", json!("unknown")),
            ("/claims", json!([])),
        ] {
            let mut invalid = report.clone();
            *invalid.pointer_mut(field).unwrap() = value;
            assert!(
                parse(&CommandOutput {
                    stdout: invalid.to_string(),
                    ..out.clone()
                })
                .is_none(),
                "{field}"
            );
        }
    }

    #[test]
    fn named_verification_counts_only_checked_declarations_as_accepted() {
        let finding = |name: &str, status, premises: &[&str]| Finding {
            name: name.into(),
            statement: "P".into(),
            status,
            premises: premises.iter().map(|s| s.to_string()).collect(),
            axioms: vec![],
        };
        let rows = [
            finding("conditional", FindingStatus::Checked, &["Q"]),
            finding("complete", FindingStatus::Checked, &[]),
            finding("assumed", FindingStatus::AdditionalAxioms, &["Q"]),
            finding("open", FindingStatus::Placeholder, &[]),
            finding("absent", FindingStatus::Missing, &[]),
        ];
        let (title, conditional) = named_summary(LeanStatus::SeeClaims, &rows);
        assert_eq!(conditional, ["conditional"]);
        assert!(title.contains("2/5 件受理"));
        assert!(title.contains("追加公理に依存 1 件"));
        assert!(title.contains("証明省略 1 件"));
        assert!(title.contains("その他 1 件"));
        let (all, _) = named_summary(LeanStatus::Checked, &rows[..2]);
        assert!(all.contains("2/2 件受理"));
        assert!(!all.contains("未受理"));
        for status in [LeanStatus::NotRun, LeanStatus::NotChecked] {
            let (open, conditional) = named_summary(status, &[]);
            assert!(!open.contains("受理"));
            assert!(conditional.is_empty());
        }
    }

    #[test]
    fn named_verification_preserves_per_claim_and_compile_failure_as_different_outcomes() {
        let (mut out, mut report) = fixture();
        out.exit_code = Some(1);
        report["status"] = json!("see_claims");
        report["claims"][0]["status"] = json!("additional_axioms");
        report["claims"][0]["axioms"] = json!(["Study.unconfirmed"]);
        out.stdout = report.to_string();
        assert_eq!(
            parse(&out).unwrap()["claims"][0]["status"],
            "additional_axioms"
        );
        report["status"] = json!("not_checked");
        report["reason"] = json!("source_not_accepted");
        assert!(
            parse(&CommandOutput {
                stdout: report.to_string(),
                ..out.clone()
            })
            .is_none()
        );
        report["claims"] = json!([]);
        out.stdout = report.to_string();
        assert_eq!(parse(&out).unwrap()["reason"], "source_not_accepted");
    }
}
