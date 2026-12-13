//! The result of one submission, never a verdict on the surrounding task.
//! Only native tool handlers construct this metadata. User/model annotations
//! cannot supply a verdict. The full report and arguments stay in history.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::ToolError;
use crate::protocol::{HistoryItem, HistoryItemId, HistoryItemPayload, ToolLifecycleStatus};
use crate::session::ToolCallId;
use crate::tool::context::ToolContext;

pub(crate) const MAX_RECENT: usize = 4;

#[derive(Debug, Clone)]
pub(crate) struct HistoricalCheck {
    pub item_id: HistoryItemId,
    pub call_id: ToolCallId,
    pub evidence: Evidence,
}

impl HistoricalCheck {
    pub fn from_output(item: &HistoryItem, history: &[HistoryItem]) -> Option<Self> {
        let HistoryItemPayload::ToolOutput {
            call_id,
            status: ToolLifecycleStatus::Completed,
            metadata,
            ..
        } = &item.payload
        else {
            return None;
        };
        let data = metadata.pointer("/tool_metadata/evidence")?;
        let e: Evidence = serde_json::from_value(data.clone()).ok()?;
        let name = history.iter().rev().find_map(|c| match &c.payload {
            HistoryItemPayload::ToolCall {
                call_id: id,
                tool_name,
                ..
            } if id == call_id && c.session_id == item.session_id && c.scope == item.scope => {
                Some(tool_name)
            }
            _ => None,
        })?;
        e.matches_tool(name).then_some(Self {
            item_id: item.id,
            call_id: *call_id,
            evidence: e,
        })
    }

    pub fn excerpt(&self) -> Value {
        let e = &self.evidence;
        let mut row = json!({"item_id":self.item_id, "call_id":self.call_id,
            "subject":e.subject,"sha256":e.source_sha256,"observation_sha256":e.observation_sha256,
            "rust":e.rust_exhaustive,"lean":e.lean.status,
            "claims":e.findings.len(),"records":e.records.len(),
            "declared_premises_present":e.findings.iter().any(|f|!f.statement.is_empty())
                .then(||e.findings.iter().any(|f| !f.premises.is_empty())),
            "caller_assumptions":e.caller_interpretation.assumptions.len()});
        let mut add = |key: &str, value: Value, limit| {
            if value.to_string().len() <= limit {
                row[key] = value;
            } else {
                row[key] = json!("omitted: read_history");
            }
        };
        if let Some(reason) = e.lean.details.get("reason").filter(|v| v.is_string()) {
            add("reason", reason.clone(), 96);
        }
        if !e.caller_interpretation.question.is_empty() {
            add(
                "caller_question",
                json!(e.caller_interpretation.question),
                192,
            );
        }
        if let Some(file) = e.lean.details.get("source") {
            add("submitted_file", file.clone(), 128);
        }
        if !e.caller_interpretation.assumptions.is_empty() {
            add(
                "unverified_assumptions",
                json!(e.caller_interpretation.assumptions),
                192,
            );
        }
        if e.subject == Subject::NamedTheorems {
            let statuses = e
                .findings
                .iter()
                .map(|c| {
                    json!([
                        c.name,
                        c.status,
                        (!c.statement.is_empty()).then_some(c.premises.len())
                    ])
                })
                .collect::<Vec<_>>();
            add("name_status_premise_count", json!(statuses), 512);
        }
        if !e.findings.is_empty() {
            add(
                "claim_sample",
                json!(
                    e.findings
                        .iter()
                        .find(|c| !matches!(
                            c.status,
                            FindingStatus::Checked | FindingStatus::AlwaysTrue
                        ))
                        .unwrap_or(&e.findings[0])
                ),
                360,
            );
        }
        if !e.records.is_empty() {
            add(
                "record_sample",
                json!(e.records.iter().take(4).collect::<Vec<_>>()),
                640,
            );
        }
        row
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Interpretation {
    question: String,
    references: Vec<String>,
    assumptions: Vec<String>,
}

impl Interpretation {
    pub fn schema() -> Value {
        json!({"type":"object","additionalProperties":false,
            "description":"Your interpretation only. Identify the question, source locations and any assumptions beyond the available facts.",
            "properties":{"question":{"type":"string","maxLength":512},
                "references":{"type":"array","maxItems":8,"items":{"type":"string","maxLength":256}},
                "assumptions":{"type":"array","description":"Unconfirmed hypotheses. Omit if none.","maxItems":8,"items":{"type":"string","maxLength":256}}}})
    }

    pub fn validate(&self) -> Result<(), ToolError> {
        if self.question.chars().count() > 512
            || self.references.len() > 8
            || self.assumptions.len() > 8
            || self
                .references
                .iter()
                .chain(&self.assumptions)
                .any(|x| x.trim().is_empty() || x.chars().count() > 256)
        {
            return Err(ToolError::Message(
                "interpretation exceeds bounds or contains empty entries".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Subject {
    SubmittedCoreModel,
    NamedTheorems,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RustOutcome {
    Verified,
    ObligationFailed,
    Vacuous,
    NoObligations,
    NotChecked,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LeanStatus {
    Checked,
    SeeClaims,
    NotEstablished,
    NotRun,
    NotChecked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct LeanResult {
    pub status: LeanStatus,
    #[serde(flatten)]
    pub details: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Limit {
    NotChecked,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FindingStatus {
    AlwaysTrue,
    AlwaysFalse,
    Mixed,
    Unreachable,
    Checked,
    AdditionalAxioms,
    Placeholder,
    Missing,
    ImportedDeclaration,
    NotATheorem,
}

impl FindingStatus {
    fn is_core(self) -> bool {
        matches!(
            self,
            Self::AlwaysTrue | Self::AlwaysFalse | Self::Mixed | Self::Unreachable
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RecordOutcome {
    HoldsForAllReachingCases,
    FalseForAllReachingCases,
    UndeterminedFromRecord,
    NoCompatibleReachingCase,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Finding {
    pub name: String,
    pub statement: String,
    pub status: FindingStatus,
    pub premises: Vec<String>,
    pub axioms: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecordResult {
    pub procedure: String,
    pub reference: String,
    pub label: String,
    pub status: RecordOutcome,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadVersion {
    pub item_id: crate::protocol::HistoryItemId,
    pub path: String,
    pub sha256: String,
}

/// Scope limits are deliberately not writable by a checker or caller.
/// A separate execution and its inputs have their own history item.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evidence {
    pub subject: Subject,
    pub source_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rust_exhaustive: Option<RustOutcome>,
    pub lean: LeanResult,
    pub findings: Vec<Finding>,
    pub records: Vec<RecordResult>,
    pub caller_interpretation: Interpretation,
    pub recent_reads_not_verified_as_sources: Vec<ReadVersion>,
    source_correspondence: Limit,
    implementation_execution: Limit,
    current_files: Limit,
    dependencies: Limit,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_input_correspondence: Option<String>,
}

impl Evidence {
    pub fn new(
        subject: Subject,
        source_sha256: Option<String>,
        lean: LeanResult,
        caller_interpretation: Interpretation,
    ) -> Self {
        Self {
            subject,
            source_sha256,
            lean,
            caller_interpretation,
            observation_sha256: None,
            rust_exhaustive: None,
            findings: vec![],
            records: vec![],
            recent_reads_not_verified_as_sources: vec![],
            source_correspondence: Limit::NotChecked,
            implementation_execution: Limit::NotChecked,
            current_files: Limit::NotChecked,
            dependencies: Limit::NotChecked,
            record_input_correspondence: None,
        }
    }

    pub fn bind_reads(&mut self, ctx: &ToolContext<'_>) -> Result<(), ToolError> {
        self.recent_reads_not_verified_as_sources = ctx
            .services
            .store
            .session_repo()
            .verification_reads(ctx.session.session.id, ctx.run_mutation_fence.turn_id())
            .map_err(|e| ToolError::Message(e.to_string()))?;
        Ok(())
    }

    pub fn matches_tool(&self, tool: &str) -> bool {
        let valid_hash = |h: &String| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit());
        let versioned = self.source_sha256.as_ref().is_some_and(valid_hash);
        match (tool, self.subject) {
            ("strata_verify", Subject::SubmittedCoreModel) => {
                versioned
                    && self.findings.iter().all(|c| c.status.is_core())
                    && self.rust_exhaustive.is_some()
                    && self.observation_sha256.as_ref().is_some_and(valid_hash)
                    && matches!(
                        self.lean.status,
                        LeanStatus::Checked | LeanStatus::NotRun | LeanStatus::NotEstablished
                    )
            }
            ("lean_check", Subject::NamedTheorems) => {
                self.rust_exhaustive.is_none()
                    && self.records.is_empty()
                    && self.findings.iter().all(|c| !c.status.is_core())
                    && match self.lean.status {
                        LeanStatus::Checked => {
                            versioned
                                && !self.findings.is_empty()
                                && self.findings.iter().all(|c| {
                                    c.status == FindingStatus::Checked && !c.statement.is_empty()
                                })
                        }
                        LeanStatus::SeeClaims => {
                            versioned
                                && self
                                    .findings
                                    .iter()
                                    .any(|c| c.status != FindingStatus::Checked)
                        }
                        _ => self.findings.is_empty(),
                    }
            }
            _ => false,
        }
    }
}
