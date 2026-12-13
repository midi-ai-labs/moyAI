//! Native checking of a loop-free Boolean subset of the Strata Core language.
mod lean;
mod semantics;
mod syntax;
#[cfg(test)]
mod tests;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::context::ToolContext;
use super::registry::Tool;
use super::verification::{Evidence, Finding, Interpretation, RecordResult, Subject};
use super::{ToolEffectPolicy, ToolName, ToolResult, ToolSpec};
use crate::error::ToolError;
use semantics::{Mode, Observation, ProcedureReport, Severity};
use syntax::{Issue, Kind};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    source: String,
    #[serde(default)]
    mode: Mode,
    #[serde(default)]
    observations: Vec<Observation>,
    #[serde(default)]
    interpretation: Interpretation,
}

const BOOL_OPERATORS: &[&str] = &["!", "&&", "||", "==", "!=", "==>", "<==>"];
const CORE_EXAMPLE: &str = "program Core;
procedure Check(a: bool, b: bool) {
  var x: bool;
  if (a && b) { x := !b; } else { x := b; }
  assert [claim]: x == (a || b);
};";

fn diagnostic(issue: Issue) -> Value {
    let mut result = json!({
        "fragment": "core_bool_loop_free",
        "parse": if issue.phase != "parse" { "accepted" } else if issue.kind == "syntax_error" { "rejected" } else { "not_established" },
        "typecheck": if issue.kind == "type_error" { "rejected" } else { "not_established" },
        "verification": "not_checked",
        "diagnostic": {"phase": issue.phase, "kind": issue.kind, "at": issue.at, "message": issue.message}
    });
    if issue.phase == "parse" {
        result["diagnostic"]["syntax_example"] = json!(CORE_EXAMPLE);
        result["diagnostic"]["boolean_operators"] = json!(BOOL_OPERATORS);
    }
    result
}

fn record_result(record: &Observation, report: &ProcedureReport) -> Value {
    let checks: Vec<_> = report
        .obligations
        .iter()
        .map(|check| {
            let named = |values: &Option<Vec<bool>>| {
                values.as_ref().map(|v| {
                    report
                        .choice_order
                        .iter()
                        .zip(v.iter().copied())
                        .collect::<std::collections::BTreeMap<_, _>>()
                })
            };
            let status = match (check.path_and_goal, check.path_and_not_goal) {
                ("sat", "unsat") => "holds_for_all_reaching_cases",
                ("unsat", "sat") => "false_for_all_reaching_cases",
                ("sat", "sat") => "undetermined_from_record",
                _ => "no_compatible_reaching_case",
            };
            json!({"label":check.label,"kind":check.kind,"clause":check.clause,"status":status,
            "true_witness":named(&check.satisfying_choice_values),
            "false_witness":named(&check.falsifying_choice_values)})
        })
        .collect();
    json!({"reference":record.reference,"procedure":record.procedure,"provided_inputs":record.inputs,
        "obligations":checks})
}

fn prepare(source: &str, mode: Mode, records: &[Observation]) -> (Value, Option<String>) {
    let results = syntax::parse(source).and_then(|procs| semantics::verify(&procs, mode, records));
    let analysis = match results {
        Ok(value) => value,
        Err(issue) => return (diagnostic(issue), None),
    };
    let mut record_checks: Vec<_> = records
        .iter()
        .zip(&analysis.records)
        .map(|(record, report)| record_result(record, report))
        .collect();
    let procedures = analysis.procedures;
    for (i, record) in record_checks.iter_mut().enumerate() {
        record["certificate_program"] = json!(format!("p{}", procedures.len() + i));
    }
    let mut max_severity = Severity::None;
    let mut has_check = false;
    let mut failed = false;
    let mut vacuous = false;
    for check in procedures.iter().flat_map(|p| &p.obligations) {
        has_check = true;
        max_severity = max_severity.max(check.severity);
        if check.kind == Kind::Cover {
            failed |= check.path_and_goal == "unsat";
        } else {
            failed |= check.path_and_not_goal == "sat";
            vacuous |= check.outcome == "unreachable";
        }
    }
    let verification = if failed {
        "obligation_failed"
    } else if vacuous {
        "vacuous"
    } else if has_check {
        "verified"
    } else {
        "no_obligations"
    };
    let procedures: Vec<_> = procedures
        .iter()
        .enumerate()
        .map(|(i, procedure)| {
            let mut data = json!(procedure);
            data["certificate_program"] = json!(format!("p{i}"));
            data
        })
        .collect();
    (
        json!({"fragment":"core_bool_loop_free","parse":"accepted","typecheck":"accepted","mode":mode,
        "verification":verification,"max_severity":max_severity,"procedures":procedures,
        "record_checks":record_checks}),
        analysis.replay,
    )
}

#[cfg(test)]
fn analyze(source: &str, mode: Mode) -> Value {
    prepare(source, mode, &[]).0
}

// A completed check can find a counterexample. Neither result authenticates
// the caller's transcription of a document or execution of another program.
fn attach_evidence(
    report: &mut Value,
    checked: Value,
    source: &str,
    observations: &[Observation],
) -> String {
    let native = report
        .as_object_mut()
        .expect("model report")
        .remove("verification")
        .unwrap();
    let model_outcome = if checked["status"] == "not_established" {
        "inconclusive"
    } else if native == "verified" {
        "holds_in_submitted_model"
    } else {
        native.as_str().expect("native verdict")
    };
    let engine = match checked["status"].as_str() {
        Some("checked") => "Rust・Lean 検査完了",
        Some("not_established") => "Rust 検査済み・Lean 証明未確定",
        _ if native == "not_checked" => "モデル未検査・Lean 未実行",
        _ => "Rust 検査済み・Lean 未実行",
    };
    let verdict = match model_outcome {
        "holds_in_submitted_model" => "モデル内で成立",
        "obligation_failed" => "検証条件を満たさない",
        "vacuous" => "到達不能な検証条件あり",
        "no_obligations" => "検証条件なし",
        _ => "未確定",
    };
    report["model_outcome"] = json!(model_outcome);
    report["evidence"] = json!({"subject":"submitted_core_model","source_sha256":lean::digest(source),
        "observation_sha256":lean::digest(&serde_json::to_string(observations).expect("serializable observations")),
        "record_input_correspondence":"caller_supplied_not_independently_verified",
        "rust_exhaustive":native,"lean":checked,"source_correspondence":"not_checked","implementation_execution":"not_checked"});
    let summary = format!("{engine} ({verdict})・原資料と実装の対応は未検査");
    report["checker_summary"] = json!(summary);
    summary
}

pub(crate) struct StrataVerifyTool;

fn core_evidence(report: &Value, interpretation: Interpretation) -> Result<Evidence, ToolError> {
    let original = &report["evidence"];
    let mut e = Evidence::new(
        Subject::SubmittedCoreModel,
        serde_json::from_value(original["source_sha256"].clone())?,
        serde_json::from_value(original["lean"].clone())?,
        interpretation,
    );
    e.rust_exhaustive = serde_json::from_value(original["rust_exhaustive"].clone())?;
    e.observation_sha256 = serde_json::from_value(original["observation_sha256"].clone())?;
    e.record_input_correspondence =
        serde_json::from_value(original["record_input_correspondence"].clone())?;
    for p in report["procedures"].as_array().into_iter().flatten() {
        // These are declared premises in the procedure. A conditional assume
        // does not become an unconditional fact about every execution.
        let premises: Vec<_> = p["premises"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|x| {
                format!(
                    "{} L{}: {}",
                    x["kind"].as_str().unwrap_or_default(),
                    x["at"]["line"],
                    x["clause"].as_str().unwrap_or_default()
                )
            })
            .collect();
        for check in p["obligations"].as_array().into_iter().flatten() {
            e.findings.push(Finding {
                name: format!(
                    "{}.{} {}",
                    p["name"].as_str().unwrap_or_default(),
                    check["kind"].as_str().unwrap_or_default(),
                    check["label"].as_str().unwrap_or_default()
                ),
                statement: serde_json::from_value(check["clause"].clone())?,
                status: serde_json::from_value(check["outcome"].clone())?,
                premises: premises.clone(),
                axioms: vec![],
            });
        }
    }
    for r in report["record_checks"].as_array().into_iter().flatten() {
        for check in r["obligations"].as_array().into_iter().flatten() {
            e.records.push(RecordResult {
                procedure: serde_json::from_value(r["procedure"].clone())?,
                reference: serde_json::from_value(r["reference"].clone())?,
                label: serde_json::from_value(check["label"].clone())?,
                status: serde_json::from_value(check["status"].clone())?,
            });
        }
    }
    Ok(e)
}

#[async_trait(?Send)]
impl Tool for StrataVerifyTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: ToolName::StrataVerify,
            effect: ToolEffectPolicy::read(),
            description: "Check Boolean rules by exhaustive Rust evaluation. The checker_summary names the engines that actually ran; Lean can be skipped or inconclusive. A witness is a model possibility. For particular records submit references and only known inputs in observations. Both truth values are tested over compatible completions. Undetermined records need source evidence. If no compatible case reaches an assertion, it gives no verdict on that record. Use ASCII names and labels; end procedures with `};`. No integers, loops or calls.",
            input_schema: json!({"type":"object","properties":{
                "source":{"type":"string","description":format!("Complete program Core; with Boolean procedures, contracts, := assignment, if (condition), havoc, assume/assert/cover. Operators: {}. Use identifiers other than keywords for labels.", BOOL_OPERATORS.join(" ")),"examples":[CORE_EXAMPLE],"maxLength":syntax::MAX_BYTES},
                "interpretation": Interpretation::schema(),
                "mode":{"type":"string","enum":["deductive","bugFinding","bugFindingAssumingCompleteSpec"],"description":"Severity policy; defaults to deductive."},
                "observations":{"type":"array","maxItems":semantics::MAX_RECORDS,"description":"Supply these when discussing individual records. Each reference names its source. Omitted or null inputs remain unknown.","items":{
                    "type":"object","required":["reference","procedure","inputs"],"additionalProperties":false,
                    "properties":{"reference":{"type":"string","description":"Document and record locator supplied by the caller."},
                    "procedure":{"type":"string","description":"Name of one submitted Core procedure."},
                    "inputs":{"type":"object","additionalProperties":{"type":["boolean","null"]},"description":"Entry input names mapped only to observed facts."}}}}},
                "required":["source"],"additionalProperties":false}),
        }
    }
    async fn execute(&self, raw: Value, ctx: ToolContext<'_>) -> Result<ToolResult, ToolError> {
        let a: Arguments = serde_json::from_value(raw)
            .map_err(|e| ToolError::Message(format!("invalid strata_verify arguments: {e}")))?;
        a.interpretation.validate()?;
        let (mut report, replay) = prepare(&a.source, a.mode, &a.observations);
        let native = report["verification"].clone();
        let checked = match &replay {
            Some(fragment) => {
                lean::check(crate::runtime::lean::bundled_runtime().as_deref(), fragment).await
            }
            None => {
                json!({"status":"not_run","reason":if native == "no_obligations" || native == "not_checked" { "no_checked_obligation" } else { "replay_work_limit" }})
            }
        };
        let title = attach_evidence(&mut report, checked, &a.source, &a.observations);
        let mut evidence = core_evidence(&report, a.interpretation)?;
        evidence.bind_reads(&ctx)?;
        report["evidence"] = json!(evidence);
        // Detailed results below already carry the original clauses and witnesses.
        let public = report["evidence"].as_object_mut().expect("evidence object");
        public.remove("findings");
        public.remove("records");
        let decision = &report["model_outcome"];
        Ok(ToolResult {
            title,
            output_text: report.to_string(),
            metadata: json!({"success":decision!="not_checked" && decision!="inconclusive",
                "model_outcome":decision,"fragment":"core_bool_loop_free","evidence":evidence,
                "lean_replay_fragment":replay}),
            truncated_output_path: None,
            recorded_changes: Vec::new(),
            change_summaries: Vec::new(),
            _internal_file_lease: None,
        })
    }
}
