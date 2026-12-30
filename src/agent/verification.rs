//! Turn-local execution for opted-in main conversations. The ordinary route
//! does not create a ledger, register a tool, or materialize model requests.
mod clarification;
mod dialogue;
mod domain;
mod material;
mod proposal;
mod tool;

use super::*;
use crate::fre::Verifiers;
use crate::harness::artifact::hash_bytes;
use crate::session::{DurableFeedbackCategory, DurableFeedbackSeverity, DurableRuntimeFeedback};
use crate::tool::ToolName;
use crate::workspace::{AccessKind, PathGuard, Workspace};
use camino::Utf8Path;
use clarification::{Batch, DRAFT, Evaluation, REQUEST, Scope, Sources, bounded, data, excerpt};
use domain::{Check, Outcome};
use material::Material;
use proposal::{Context, Requests};
use serde_json::json;
use std::collections::BTreeSet;
use std::time::SystemTime;

const TRANSLATION: &str = "question-5";
const NOTATION: &str = include_str!("../../assets/prompts/verification-notation.md");

const MAX_BYTES: usize = 32 * 1024;
const SELECT: &str = include_str!("../../assets/prompts/verification-vocabulary.md");
const FORMULATE: &str = include_str!("../../assets/prompts/verification-rules.md");

// Some providers emit null for every unused property. Only declared
// optional fields may be omitted. Unknown keys and array positions stay.
pub(super) fn omit_optional_nulls(value: &mut Value, schema: &Value) {
    if let (Some(fields), Some(props)) = (value.as_object_mut(), schema["properties"].as_object()) {
        fields.retain(|name, v| {
            let Some(spec) = props.get(name) else {
                return true;
            };
            if v.is_null() {
                return schema["required"]
                    .as_array()
                    .is_some_and(|r| r.iter().any(|k| k == name));
            }
            omit_optional_nulls(v, spec);
            true
        });
    } else if let (Some(items), Some(spec)) = (value.as_array_mut(), schema.get("items")) {
        for item in items {
            omit_optional_nulls(item, spec);
        }
    }
}

#[derive(Default)]
pub(super) struct Run {
    candidates: Vec<dialogue::Candidate>,
    binding: Option<dialogue::Binding>,
    previous: Sources,
    inputs: Vec<HistoryItemId>,
    waiting: Option<(ToolCallId, tool::Decision)>,
    consultation: Option<dialogue::Consultation>,
    instruction: String,
    seen: HashSet<HistoryItemId>,
    documents: BTreeMap<String, Material>,
    originals: BTreeMap<String, Material>,
    images: BTreeMap<String, ModelContentPart>,
    draft: Option<Material>,
    scope: Option<Scope>,
    evaluations: Vec<Evaluation>,
    consulted: bool,
    saved: bool,
    solver: Option<Verifiers>,
    worker: Requests,
    events: Vec<Value>,
    problems: BTreeSet<String>,
    staged_write: BTreeMap<String, Option<String>>,
    shell_start: Option<SystemTime>,
    completed_shells: Vec<(SystemTime, SystemTime)>,
    attempted: bool,
    /// Results from the completion check whose sources could not be matched.
    hypotheses: Vec<String>,
    /// Counterexamples which sent the agent back, kept for the user after a revision.
    answered: Vec<(Check, String)>,
    returned: usize,
    unavailable: bool,
}

fn record(
    request: &AgentRunRequest,
    sink: &mut dyn RunEventSink,
    message: String,
    warning: bool,
) -> Result<(), AgentError> {
    let severity = if warning {
        DurableFeedbackSeverity::Warning
    } else {
        DurableFeedbackSeverity::Info
    };
    sink.emit(RunEvent::RecoverableRuntimeFeedback {
        session_id: request.session.session.id,
        feedback: DurableRuntimeFeedback::new(severity, DurableFeedbackCategory::Runtime, message),
    })?;
    Ok(())
}

impl Run {
    pub(super) fn for_turn(agent: &AgentLoop, req: &AgentRunRequest) -> Option<Box<Self>> {
        (req.session.session.formal_verification
            && agent.shared_run.is_none()
            && !req
                .agent_context
                .as_ref()
                .is_some_and(crate::app::AgentRunContext::is_sub_agent))
        .then(Box::default)
    }

    pub(super) fn tool(&self) -> Arc<tool::FormalCheck> {
        Arc::new(tool::FormalCheck {
            reply: !self.candidates.is_empty(),
        })
    }
    pub(super) fn awaiting_answer(&self) -> bool {
        self.consultation.is_some()
    }

    pub(super) fn prepare(&self, chat: &mut ChatRequest) {
        chat.system_prompt.push_str("\n\n");
        chat.system_prompt
            .push_str(include_str!("../../assets/prompts/verification-main.md"));
        if !self.candidates.is_empty() {
            let pos = chat
                .messages
                .iter()
                .rposition(|m| {
                    matches!(
                        m,
                        ModelMessage::User { .. } | ModelMessage::UserParts { .. }
                    )
                })
                .unwrap_or(chat.messages.len());
            chat.messages.insert(
                pos,
                ModelMessage::Assistant {
                    content: self.choices().to_string(),
                },
            );
        }
        let last = self.events.iter().rev().find(|e| {
            matches!(
                e["kind"].as_str(),
                Some("feedback" | "tool_result" | "invalidated" | "superseded" | "revised_request")
            )
        });
        let Some(event) = last else { return };
        if event["kind"] == "revised_request" {
            return;
        }
        chat.system_prompt.push_str(include_str!(
            "../../assets/prompts/verification-feedback.md"
        ));
        let visible = event["kind"] == "tool_result"
            && chat.messages.iter().any(|m| matches!(m, ModelMessage::Tool{tool_name,result,..}
                if tool_name == "formal_check" && event["report"].as_str().is_some_and(|r|result.contains(r))));
        if visible
            && !chat
                .messages
                .iter()
                .any(context_manager::is_semantic_compaction_message)
        {
            return;
        }
        // This is input from the verifier, never a continuation of the assistant's answer.
        // A checkpoint can omit limits even when a later tool result is still visible.
        chat.messages.push(ModelMessage::Agent {
            content: json!({"形式検証の参考情報（自動生成・返信不要）": self.conclusions()})
                .to_string(),
        });
    }

    fn conclusions(&self) -> String {
        let mut lines = Vec::new();
        for event in self
            .events
            .iter()
            .rev()
            .take_while(|e| e["kind"] != "revised_request")
        {
            match event["kind"].as_str() {
                Some("invalidated") => {
                    lines.push(event["report"].as_str().unwrap_or_default().to_owned())
                }
                Some("superseded") => lines.push(format!(
                    "変更前の判定は無効　{}",
                    event["evaluation"]["check"]["question"]
                )),
                Some("unlinked") => {
                    let hint = event["conclusion"].as_str().unwrap_or_default();
                    lines.push(format!(
                        "資料との対応は未確認（式のみ・実績外）　{}　{hint}",
                        event["question"]
                    ));
                }
                _ => continue,
            }
        }
        if let Some(scope) = &self.scope {
            for part in &scope.remaining {
                lines.push(format!("未確認　{}（{}）", part.question, part.reason));
            }
            for (_, target) in scope.missing(&self.evaluations) {
                lines.push(format!("未確認　{}", target.quote));
            }
        }
        for e in &self.evaluations {
            let status = if e.grounded() {
                "検査した式の判定"
            } else {
                "未確認（実績外）"
            };
            lines.push(format!(
                "{status}　{}　{}",
                e.check.question,
                e.result.conclusion(e.check.method, &e.inputs)
            ));
        }
        if !self.evaluations.iter().any(Evaluation::grounded) {
            lines.push("資料に基づく有効な判定はありません。".into());
        }
        if !self.problems.is_empty() {
            lines.push("資料の不足や検査できなかった範囲は未確認です。".into());
        }
        bounded(&lines.join("\n"), MAX_BYTES).to_owned()
    }

    pub(super) fn invalidate_previous(
        &mut self,
        agent: &AgentLoop,
        req: &AgentRunRequest,
        sink: &mut dyn RunEventSink,
    ) -> Result<(), AgentError> {
        if self.consulted {
            return Ok(());
        }
        self.consulted = true;
        self.load_dialogues(agent, req)?;
        let repo = agent.store.session_repo();
        let Some(previous) =
            repo.previous_verification(req.session.session.id, req.admission_id())?
        else {
            return Ok(());
        };
        let saved = serde_json::from_str::<Value>(&previous).unwrap_or(Value::Null);
        let Some(invalid) =
            material::invalidated(&req.session.workspace, &saved["documents"].to_string())
        else {
            self.problems
                .insert("前回の記録を確認できません。過去の判定は適用しません".into());
            return Ok(());
        };
        if !invalid.is_empty() {
            let msg = format!(
                "{} は前回と同じ内容であることを確認できません。関連する前回の判定は使えません。",
                invalid.join("、")
            );
            self.events
                .push(json!({"kind":"invalidated","paths":invalid,"report":msg}));
            record(req, sink, msg, true)?;
        }
        Ok(())
    }

    fn payload(&self, report: &str, incomplete: bool) -> Value {
        let documents=self.documents.iter().map(|(path,m)|json!({"path":path,"hash":m.hash,"first_line":m.first,"lines":m.text.lines().count(),"partial":m.partial})).collect::<Vec<_>>();
        json!({"version":4,"translation":TRANSLATION, "inputs":self.inputs,"binding":self.binding,"consultation":self.consultation,"incomplete":incomplete,"report":report,
            "request_hash":hash_bytes(self.instruction.as_bytes()),"scope":self.scope,
            "evaluations":self.evaluations,"events":self.events,"requests":self.worker.requests,
            "documents":documents,"launches":self.solver.as_ref().map_or(0,Verifiers::launches),
            "limits":{"integer":null,"witness":"i64"}})
    }

    pub(super) fn incomplete(
        &mut self,
        agent: &AgentLoop,
        req: &AgentRunRequest,
        sink: &mut dyn RunEventSink,
    ) {
        if self.saved {
            return;
        }
        let cause = if req.run_control.is_cancelled() {
            "停止しました"
        } else {
            "途中で終了しました"
        };
        let msg = format!(
            "形式検証が{cause}。評価した問いは{}件です。現行版の確認は未完了です。",
            self.evaluations.len()
        );
        let payload = self.payload(&msg, true);
        self.saved = agent
            .store
            .session_repo()
            .record_verification(
                req.session.session.id,
                req.admission_id(),
                req.turn_id(),
                &payload.to_string(),
            )
            .is_ok();
        let _ = record(req, sink, msg, true);
    }

    pub(super) fn ingest(&mut self, req: &AgentRunRequest) {
        for item in req.context.history_items() {
            if item.turn_id() != Some(req.turn_id())
                && Some(item.id) != req.initial_user_history_item_id
            {
                continue;
            }
            let (HistoryItemPayload::UserTurn { content, .. }
            | HistoryItemPayload::SteerTurn { content, .. }) = &item.payload
            else {
                continue;
            };
            if !self.seen.insert(item.id) {
                continue;
            }
            self.inputs.push(item.id);
            if !self.instruction.is_empty() {
                self.events
                    .push(json!({"kind":"revised_request","previous":self.evaluations}));
                self.evaluations.clear();
                self.draft = None;
                self.scope = None;
                self.waiting = None;
                self.consultation = None;
                self.attempted = false;
                self.instruction.push('\n');
            }
            for part in content {
                if let ContentPart::Image { image } = part {
                    if req
                        .turn
                        .policy
                        .model
                        .input_modalities
                        .contains(&crate::llm::model_policy::InputModality::Image)
                    {
                        let name = format!("添付{}（読取案）", self.images.len() + 1);
                        self.images.insert(
                            name,
                            ModelContentPart::Image {
                                mime_type: image.mime_type.clone(),
                                data_base64: image.data_base64.clone(),
                            },
                        );
                    } else {
                        self.unavailable = true;
                        self.problems
                            .insert("このモデルでは添付画像を読み取れません".into());
                    }
                }
            }
            let text = content_text(content);
            let clipped = bounded(&text, MAX_BYTES.saturating_sub(self.instruction.len()));
            if clipped.len() != text.len() {
                self.unavailable = true;
                self.problems
                    .insert("長い依頼の一部は範囲外です。指定のすべてを確認できません".into());
            }
            self.instruction.push_str(clipped);
        }
    }

    fn invalidate(&mut self, source: &str) {
        let mut retained = Vec::new();
        for e in std::mem::take(&mut self.evaluations) {
            let original = source.strip_prefix("./").map(|p| format!("変更前/{p}"));
            if e.references
                .iter()
                .any(|r| r.source == source || original.as_ref() == Some(&r.source))
            {
                self.events
                    .push(json!({"kind":"superseded","source":source,"evaluation":e}));
            } else {
                retained.push(e);
            }
        }
        self.evaluations = retained;
        self.attempted = false;
    }

    fn observe_document(&mut self, path: String, doc: Option<Material>) {
        let key = format!("./{path}");
        if let Some(old) = self.documents.get(&path) {
            if let Some(new) = &doc
                && old.hash == new.hash
                && (!old.partial || (old.first == new.first && old.text == new.text))
            {
                return;
            }
            if doc.as_ref().is_none_or(|new| old.hash != new.hash) {
                self.invalidate(&key);
            }
        } else if self.documents.len() >= 32 {
            self.unavailable = true;
            self.problems
                .insert("資料の件数の上限を超えたため、一部は未確認です".into());
            return;
        }
        self.attempted = false;
        if let Some(m) = doc {
            self.events.push(json!({"kind":"material","source":key,"hash":m.hash,"first_line":m.first,"partial":m.partial}));
            self.documents.insert(path, m);
        } else {
            self.unavailable = true;
            self.documents.remove(&path);
            self.problems.insert(format!(
                "{path} の現行版を確認できません。変更前の判定は適用しません"
            ));
        }
    }

    pub(super) fn observe(&mut self, w: &Workspace, name: ToolName, result: &ToolResult) {
        if name == ToolName::Shell
            && let Some(start) = self.shell_start.take()
            && result.metadata["success"] == true
        {
            self.completed_shells.push((start, SystemTime::now()));
        }
        if name == ToolName::Read {
            if let Some((p, m)) = Material::observed(w, result, &self.documents) {
                self.observe_document(p, Some(m));
            } else {
                self.unavailable = true;
                self.problems
                    .insert("読み取った範囲を原文と照合できない資料があります".into());
            }
        }
        for change in &result.change_summaries {
            if let Some(before) = &change.path_before
                && let Some(p) = material::relative(w, w.root.join(before).as_str())
                && let Some(m) = self.documents.get(&p)
                && self.originals.len() < 32
            {
                self.originals.entry(p).or_insert_with(|| m.clone());
            }
            if let Some(before) = &change.path_before
                && Some(before) != change.path_after.as_ref()
                && let Some(p) = material::relative(w, w.root.join(before).as_str())
            {
                self.observe_document(p, None);
            }
            if let Some(after) = &change.path_after
                && let Some(p) = material::relative(w, w.root.join(after).as_str())
            {
                let m = self
                    .staged_write
                    .get(&p)
                    .and_then(Option::as_ref)
                    .and_then(|s| Material::from_visible(w, &p, s));
                self.observe_document(p, m);
            }
        }
        self.staged_write.clear();
    }

    fn refresh(&mut self, w: &Workspace) {
        let changed = self
            .documents
            .iter()
            .filter(|(p, m)| !m.current(w, p))
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>();
        for p in changed {
            self.observe_document(p, None);
        }
    }

    fn sources(&self) -> Sources {
        let mut sources = self.previous.clone();
        if sources.is_empty() {
            sources.insert(REQUEST.into(), Material::new(self.instruction.clone()));
        }
        if let Some(d) = &self.draft {
            sources.insert(DRAFT.into(), d.clone());
        }
        for (p, m) in &self.originals {
            if self.documents.get(p).is_some_and(|d| d.hash != m.hash) {
                sources.insert(format!("変更前/{p}"), m.clone());
            }
        }
        for (p, m) in &self.documents {
            sources.insert(format!("./{p}"), m.clone());
        }
        sources
    }

    fn sufficient(&self) -> bool {
        self.scope.as_ref().is_some_and(|scope| {
            self.evaluations.iter().any(Evaluation::grounded)
                && scope.missing(&self.evaluations).is_empty()
        })
    }

    fn skipped(&self) -> bool {
        !self.continued()
            && self.images.is_empty()
            && self
                .scope
                .as_ref()
                .is_some_and(|s| !s.material && s.targets.is_empty())
            && self.documents.is_empty()
            && !self.unavailable
    }

    fn ensure_solver(&mut self, req: &AgentRunRequest) -> Result<&Verifiers, String> {
        if self.solver.is_none() {
            let solver =
                Verifiers::installed(req.cancel_token()).map_err(|_| "検査器を利用できません")?;

            self.solver = Some(solver);
        }
        Ok(self.solver.as_ref().expect("installed"))
    }
    async fn formulate(
        &mut self,
        c: &mut Context<'_>,
        focus: Option<tool::Question>,
        sources: &Sources,
        failed: &mut BTreeSet<String>,
    ) -> Result<Batch, AgentError> {
        let scope = self.scope.as_ref().unwrap();
        let mut batch = if let Some(q) = focus {
            Batch {
                checks: q.checks,
                unresolved: q.unresolved,
            }
        } else {
            let missing = scope
                .missing(&self.evaluations)
                .iter()
                .map(|(i, t)| json!({"id":i,"quote":t.quote,"sources":t.sources,"relation":t.relation}))
                .collect::<Vec<_>>();
            let input = json!({"materials":data(sources,MAX_BYTES),"targets":missing,"pending":[],"question":scope.question,
                    "answered":self.binding,"remaining":scope.remaining,
                    "evaluated":self.evaluations.iter().map(|e| e.report()).collect::<Vec<_>>(),
                    "limitations":self.problems});
            self.worker
                .ask::<Batch>(
                    c,
                    "formulate",
                    &format!("{FORMULATE}\n{NOTATION}"),
                    ModelMessage::User {
                        content: input.to_string(),
                    },
                )
                .await?
                .unwrap_or_else(|| {
                    failed.insert("問いの形式化を取得できません".into());
                    Batch::default()
                })
        };

        if batch.unresolved.len() > 32
            || batch.unresolved.iter().any(|p| {
                p.target.is_some_and(|i| i >= scope.targets.len())
                    || p.question.trim().is_empty()
                    || p.reason.trim().is_empty()
                    || p.reason.len() > 2048
                    || p.question.len() > 1024
            })
        {
            failed.insert("未確認の条件と指定の対応を確認できません".to_string());
            batch.unresolved.clear();
        }
        if batch.checks.len() > 12 {
            failed.insert("一度に扱える問いの数を超えました".into());
        }

        Ok(batch)
    }

    async fn check(
        &mut self,
        c: &mut Context<'_>,
        focus: Option<tool::Question>,
    ) -> Result<String, AgentError> {
        let mut lines = Vec::new();
        let during_work = focus.is_some();
        let mut prior = if during_work {
            std::mem::take(&mut self.problems)
        } else {
            self.hypotheses.clear();
            BTreeSet::new()
        };
        let result = self.assess(c, focus, &mut lines).await;
        if during_work {
            lines.extend(self.problems.iter().cloned());
            self.problems.append(&mut prior);
        } else {
            lines.push(self.report());
        }
        result?;
        Ok(lines.join("\n"))
    }

    fn match_outputs(&mut self, w: &Workspace, q: &tool::Question) {
        if self.completed_shells.is_empty() {
            return;
        }
        for side in q
            .checks
            .iter()
            .flat_map(|check| [&check["left"], &check["right"]])
        {
            let Some(cites) = side["sources"].as_array() else {
                continue;
            };
            for cite in cites {
                let (Some(name), Some(quote)) = (cite["source"].as_str(), cite["quote"].as_str())
                else {
                    continue;
                };
                let name = name.replace('\\', "/");
                let path = name.strip_prefix("./").unwrap_or(&name);
                if self.documents.contains_key(path)
                    || Utf8Path::new(path).is_absolute()
                    || path
                        .split('/')
                        .any(|s| matches!(s, "." | ".." | "") || s.contains(':'))
                {
                    continue;
                }
                if let Some(m) = Material::generated(w, path, &self.completed_shells)
                    && m.locate(quote).is_some()
                {
                    self.observe_document(path.to_string(), Some(m));
                }
            }
        }
    }

    async fn assess(
        &mut self,
        c: &mut Context<'_>,
        mut focus: Option<tool::Question>,
        notes: &mut Vec<String>,
    ) -> Result<(), AgentError> {
        if c.req.run_control.is_cancelled() {
            return Ok(());
        }
        if let Some(q) = &focus {
            self.match_outputs(&c.req.session.workspace, q);
        }
        let mut sources = self.sources();
        let focused = focus
            .as_mut()
            .and_then(|q| q.within.as_mut())
            .map(|part| clarification::narrow(part, &mut sources))
            .transpose();
        let origin = if focus.is_some() {
            "during_work"
        } else {
            "before_finish"
        };
        self.events
            .push(json!({"kind":"selection","origin":origin,"focus":focus}));
        let mut scope = if let Some(q) = &mut focus {
            // Indices refer to this submission. Merge earlier targets by their
            // original quotes afterwards, without shifting the current indices.
            let mut targets = Vec::new();
            let mut positions = Vec::new();
            for target in &q.targets {
                if !sources.iter().any(|(k, m)| {
                    (k == REQUEST || k.starts_with("返答"))
                        && !target.quote.trim().is_empty()
                        && m.text.contains(&target.quote)
                }) {
                    self.problems.insert(
                        "明示された指定の引用を照合できません。仮説の検討は続けます".into(),
                    );
                    positions.push(None);
                    continue;
                }
                positions.push(Some(targets.len()));
                targets.push(target.clone());
            }
            if !positions.is_empty() {
                for check in &mut q.checks {
                    if let Some(i) = check["target"].as_u64() {
                        check["target"] = json!(positions.get(i as usize).copied().flatten());
                    }
                }
                for part in &mut q.unresolved {
                    part.target = part
                        .target
                        .and_then(|i| positions.get(i).copied().flatten());
                }
            }
            Scope {
                material: true,
                targets,
                ..Default::default()
            }
        } else if self.candidates.is_empty()
            && self.images.is_empty()
            && self.scope.as_ref().is_some_and(|s| {
                !s.question.is_empty()
                    || !s.remaining.is_empty()
                    || !s.missing(&self.evaluations).is_empty()
            })
        {
            Scope {
                material: true,
                question: self.scope.as_ref().unwrap().question.clone(),
                ..Default::default()
            }
        } else {
            let mut preview = data(&sources, (MAX_BYTES / sources.len()).min(4096));
            if let Some(r) = preview.iter_mut().find(|s| s["source"] == REQUEST) {
                r["text"] = json!(sources[REQUEST].text);
            }
            let previous = self.scope.as_ref().map(|s| &s.targets);
            let mut input = json!({"materials":preview,"focus":focus,"previous_targets":previous,"answered":self.binding});
            let mut prompt = SELECT.to_owned();
            if !self.candidates.is_empty() {
                input["dialogue"] = self.choices();
                prompt.push_str(include_str!("../../assets/prompts/verification-resume.md"));
                prompt.push_str(include_str!("../../assets/prompts/verification-reply.md"));
            }
            let Some(mut selected) = self
                .worker
                .ask::<Scope>(
                    c,
                    "select",
                    &prompt,
                    clarification::selection_input(input.to_string(), &self.images),
                )
                .await?
            else {
                self.problems
                    .insert("材料や指定の選択結果を取得できません".into());
                return Ok(());
            };
            if !self.candidates.is_empty() {
                if let Err(reason) = self.bind(c.req, selected.reply.take()) {
                    self.problems.insert(reason);
                    return Ok(());
                }
                if self.withdrawn() {
                    return Ok(());
                }
                sources = self.sources();
            }
            selected.remaining.clear();
            selected
        };
        for name in scope
            .selected
            .iter_mut()
            .chain(scope.targets.iter_mut().flat_map(|t| &mut t.sources))
        {
            clarification::match_document(name, &sources);
        }
        if scope.targets.len() > 32
            || scope.targets.iter().any(|t| {
                t.quote.trim().is_empty()
                    || t.quote.len() > 2048
                    || t.sources.len() > 32
                    || !sources.iter().any(|(k, m)| {
                        (k == REQUEST || k.starts_with("返答")) && m.text.contains(&t.quote)
                    })
            })
        {
            self.problems
                .insert("利用者の指定を依頼・返答の原文と照合できません。作業中に自分で選んだ問いは指定に含めません".into());
            return Ok(());
        }
        if !self.images.is_empty() {
            let pictures = clarification::image_sources(&self.images, &scope);
            if pictures.len() != self.images.len() {
                self.problems
                    .insert("読み取れなかった添付画像があります".into());
            }
            self.problems
                .insert("添付画像の文字はモデルの読取案です。原画像との一致は未確認です".into());
            scope.material = true;
            sources.extend(pictures);
        }
        if let Some(old) = &self.scope {
            scope.material |= old.material;
            scope
                .remaining
                .extend(old.remaining.iter().filter(|p| p.target.is_none()).cloned());
            for (index, t) in old.targets.iter().enumerate() {
                if let Some(resolved) = scope.targets.iter_mut().find(|v| v.quote == t.quote) {
                    if focus.is_none()
                        && !t.sources.is_empty()
                        && t.sources.iter().all(|s| sources.contains_key(s))
                    {
                        *resolved = t.clone();
                    }
                    resolved.relation |= t.relation;
                } else {
                    scope.targets.push(t.clone());
                }
                let target = scope.targets.iter().position(|x| x.quote == t.quote);
                for part in old.remaining.iter().filter(|p| p.target == Some(index)) {
                    scope.remaining.push(clarification::Part {
                        target,
                        ..part.clone()
                    });
                }
            }
        }
        if scope.targets.len() > 32 {
            self.problems
                .insert("指定の上限を超えました。すべての指定を確認できません".into());
            return Ok(());
        }
        if let Some(q) = &focus {
            scope.question = q
                .checks
                .iter()
                .filter_map(|x| x["question"].as_str())
                .collect::<Vec<_>>()
                .join(" ／ ");
        }
        scope.material |= focus.is_some()
            || self.continued()
            || !self.documents.is_empty()
            || !scope.targets.is_empty()
            || self.unavailable;
        self.events.push(json!({"kind":"selected","scope":scope}));
        self.scope = Some(scope);
        if self.skipped() || (focus.is_none() && self.sufficient()) {
            return Ok(());
        }
        let scope = self.scope.as_ref().unwrap();
        let mut selected = scope.selected.iter().cloned().collect::<BTreeSet<_>>();
        selected.extend(scope.targets.iter().flat_map(|t| t.sources.iter().cloned()));
        if let Ok(Some(name)) = &focused {
            selected.insert(name.clone());
        }
        if focus.is_some() || selected.is_empty() {
            selected.extend(sources.keys().cloned());
        }
        selected.insert(REQUEST.into());
        selected.extend(self.previous.keys().cloned());
        sources.retain(|name, _| selected.contains(name));
        let limit = if focus.as_ref().is_some_and(|q| {
            q.checks
                .iter()
                .all(|x| tool::missing_fields(0, x).is_none())
        }) {
            usize::MAX
        } else {
            MAX_BYTES / sources.len().max(1)
        };
        for doc in sources.values_mut() {
            *doc = excerpt(doc, limit);
        }
        if sources.values().any(|m| m.partial) {
            self.problems
                .insert("一部の資料は見えている範囲だけを使いました。省略部分は未確認です".into());
        }
        let mut failed = BTreeSet::new();
        let mut hints = Vec::new();
        let mut current = Vec::new();
        {
            let during_work = focus.is_some();
            let mut batch = self.formulate(c, focus, &sources, &mut failed).await?;
            for (index, raw) in batch.checks.into_iter().take(12).enumerate() {
                if during_work && let Some(hint) = tool::missing_fields(index, &raw) {
                    hints.push(hint);
                    continue;
                }
                if c.req.run_control.is_cancelled() {
                    return Ok(());
                }
                let Ok(mut check) = serde_json::from_value::<Check>(raw) else {
                    failed.insert("問いの形式を読み取れません".into());
                    continue;
                };
                if let Err(reason) = check.validate_limits() {
                    if check
                        .target
                        .is_some_and(|i| i < self.scope.as_ref().unwrap().targets.len())
                    {
                        batch.unresolved.push(clarification::Part {
                            target: check.target,
                            question: bounded(&check.question, 1024).to_owned(),
                            reason: reason.clone(),
                        });
                    }
                    failed.insert(reason);
                    continue;
                }
                for cite in check
                    .left
                    .sources
                    .iter_mut()
                    .chain(&mut check.right.sources)
                {
                    clarification::match_document(&mut cite.source, &sources);
                }
                // Match only against already visible material. The match controls attribution
                // and reuse, not whether the verifier can reason about the supplied formula.
                let binding = match &focused {
                    Err(reason) => Err(reason.clone()),
                    Ok(Some(k)) if !check.citations().any(|a| a.source == *k) => {
                        Err(format!("{k} の根拠がありません"))
                    }
                    _ => self.scope.as_ref().unwrap().resolve(&sources, &check),
                };
                let part = clarification::Part {
                    target: check.target,
                    question: check.question.clone(),
                    reason: if binding.is_err() {
                        "資料との対応が未確認です"
                    } else {
                        "条件の評価を確認できません"
                    }
                    .into(),
                };
                if part
                    .target
                    .is_some_and(|i| i < self.scope.as_ref().unwrap().targets.len())
                {
                    batch.unresolved.push(part.clone());
                }
                if let Ok((specified, references)) = &binding
                    && let Some(previous) = self.evaluations.iter().find(|e| {
                        &e.specified == specified && e.check == check && &e.references == references
                    })
                {
                    if during_work {
                        current.push(check);
                    }
                    if previous.grounded() {
                        batch.unresolved.retain(|p| p != &part);
                    }
                    continue;
                }
                let solver = match self.ensure_solver(c.req) {
                    Ok(v) => v,
                    Err(reason) => {
                        failed.insert(reason);
                        continue;
                    }
                };
                let verifier = match solver.identity_for(check.method == domain::Method::Procedure)
                {
                    Ok(version) => version,
                    Err(_) => {
                        failed.insert(format!(
                            "「{}」の検査器の版を確認できません",
                            check.question
                        ));
                        continue;
                    }
                };
                match check.evaluate(solver).await {
                    Ok((result, inputs)) => {
                        let (specified, references) = match binding {
                            Ok(pair) => pair,
                            Err(reason) => {
                                let hint = check.hypothesis(&reason, &result, &inputs);
                                if during_work {
                                    notes.push(hint);
                                } else {
                                    self.hypotheses.push(hint);
                                }
                                // No source binding: keep this out of the reusable evaluations.
                                self.events.push(json!({"kind":"unlinked", "question":check.question,
                                    "conclusion":(!during_work).then(|| result.conclusion(check.method, &inputs))}));
                                continue;
                            }
                        };
                        let e = Evaluation {
                            verifier,
                            check,
                            inputs,
                            specified,
                            references,
                            result,
                        };
                        if e.grounded() {
                            batch.unresolved.retain(|p| p != &part);
                            self.scope
                                .as_mut()
                                .unwrap()
                                .remaining
                                .retain(|p| p.target != part.target || p.question != part.question);
                        }
                        self.events
                            .push(json!({"kind":"evaluated","origin":origin,"evaluation":e}));
                        if during_work {
                            current.push(e.check.clone());
                        }
                        self.evaluations.push(e);
                    }
                    Err(err) => {
                        if let Err(reason) = binding {
                            failed.insert(reason);
                        }
                        self.events.push(
                            json!({"kind":"rejected","check":check,"reason":err.to_string()}),
                        );
                        let hint = match &err {
                            crate::fre::Failure::Invalid(msg)
                                if msg.contains("expr")
                                    || msg.contains("Z3")
                                    || msg.contains("式の") =>
                            {
                                "　比較式の例　x == y - 1（等しいかは == で比較します）"
                            }
                            _ => "",
                        };
                        failed.insert(format!(
                            "{} は評価できませんでした（{err}）{hint}",
                            check.question
                        ));
                    }
                }
            }
            let scope = self.scope.as_mut().unwrap();
            for part in batch.unresolved {
                if during_work {
                    hints.push(format!("未確認　{}（{}）", part.question, part.reason));
                }
                if !scope
                    .remaining
                    .iter()
                    .any(|p| p.target == part.target && p.question == part.question)
                {
                    scope.remaining.push(part);
                }
            }
        }
        if !notes.is_empty() {
            let names = sources
                .keys()
                .take(8)
                .map(|k| format!("{:?}", bounded(k, 96)))
                .collect::<Vec<_>>()
                .join("、");
            notes.push(format!("選べる出典（最大8件）　{names}"));
        }
        notes.extend(hints);
        self.problems.extend(failed);
        self.refresh(&c.req.session.workspace);
        // Refresh can invalidate and renumber entries. Keep the full ledger
        // for consultation and completion, and return only this submission.
        for (i, e) in self.evaluations.iter().enumerate() {
            if current.contains(&e.check) {
                notes.push(format!("判定{}　{}", i + 1, e.report()));
            }
        }
        Ok(())
    }
    fn report(&self) -> String {
        if self.withdrawn() {
            return "取り下げのため、該当する仕事の検査は続けません。".into();
        }
        if self.skipped() {
            return "業務の条件や成果物がないため、実施の必要はありません。".into();
        }
        let mut lines = vec![];
        if let Some(scope) = &self.scope {
            if !scope.question.is_empty() {
                lines.push(format!("元の問い　{}", scope.question));
            }
            for part in &scope.remaining {
                lines.push(format!("未確認　{}（{}）", part.question, part.reason));
            }
            for (_, target) in scope.missing(&self.evaluations) {
                lines.push(format!(
                    "未実施　「{}」の根拠や評価を確認できません。",
                    target.quote
                ));
            }
        }
        if self.events.iter().any(|e| e["kind"] == "superseded") {
            lines.push("変更前の検査結果は、変更後の資料や回答には適用していません。".into());
            for event in self.events.iter().filter(|e| e["kind"] == "superseded") {
                let old = &event["evaluation"]["check"];
                let Some(q) = old["question"].as_str() else {
                    continue;
                };
                let current = self.evaluations.iter().find(|e| {
                    e.check.question == q
                        && e.grounded()
                        && json!(e.check.assumptions) == old["assumptions"]
                        && json!(e.check.method) == old["method"]
                        && [&e.check.left, &e.check.right]
                            .iter()
                            .zip(["left", "right"])
                            .all(|(side, k)| {
                                side.sources
                                    .iter()
                                    .map(|s| s.source.as_str())
                                    .collect::<BTreeSet<_>>()
                                    == old[k]["sources"]
                                        .as_array()
                                        .into_iter()
                                        .flatten()
                                        .filter_map(|s| s["source"].as_str())
                                        .collect::<BTreeSet<_>>()
                            })
                });
                if current.is_none() {
                    lines.push(format!("「{q}」の変更後の再検査は未確認です。"))
                } else {
                    lines.push(format!(
                        "「{q}」の新しい判定について、修正前と同じ条件・範囲かを確認してください。"
                    ))
                }
            }
        } else if !self.evaluations.iter().any(Evaluation::grounded) {
            lines.push("形式検証の実施を確認できません。".into());
        }
        lines.extend(
            self.evaluations
                .iter()
                .enumerate()
                .map(|(i, e)| format!("判定{}　{}", i + 1, e.report())),
        );
        lines.extend(self.problems.iter().cloned());
        // A changed answer or document clears `attempted`; its old hints no longer apply.
        if self.attempted {
            lines.extend(self.hypotheses.iter().cloned());
        }

        if !self.evaluations.is_empty() {
            lines.push("判定は引用の解釈と式の範囲に限ります。実際の成果物を全入力で試したことにはなりません。".into());
        }
        lines.join("\n")
    }

    pub(super) fn before(&mut self, w: &Workspace, call: &PreparedModelToolCall) {
        // Any intervening call, including a rejected one, ends the immediate
        // question path. A mixed batch cannot start that path.
        self.waiting = None;
        self.shell_start =
            (call.tool == ToolName::Shell && call.validation_error.is_none()).then(SystemTime::now);
        if call.validation_error.is_none() {
            self.staged_write = material::planned(w, call, &self.documents);
        }
    }

    pub(super) async fn execute(
        &mut self,
        agent: &AgentLoop,
        req: &AgentRunRequest,
        tally: &mut TurnTally,
        sink: &mut dyn RunEventSink,
        id: ToolCallId,
        single: bool,
        result: &mut ToolResult,
    ) -> Result<(), AgentError> {
        self.refresh(&req.session.workspace);
        let mut args = result.metadata.take();
        let consult = args["operation"] == "consult";
        let reply = args.as_object_mut().and_then(|x| x.remove("reply"));
        result.metadata = json!({"operation":args["operation"]});
        if consult {
            result.title = "利用者への相談".into();
        }
        let parsed = (|| -> Result<tool::Operation, String> {
            let op=serde_json::from_value::<tool::Operation>(args).map_err(|_|"検査は checks に question、相談は decision と impact を指定し、操作を混ぜないでください")?;
            if consult && !single {
                return Err("相談は必要な作業を終えてから単独で登録してください".into());
            }
            let reply = reply
                .map(serde_json::from_value::<dialogue::Reply>)
                .transpose()
                .map_err(|_| "今回の入力と質問の関係を確認してください")?;
            self.bind(req, reply)?;
            if self.withdrawn() {
                return Err("取り下げた依頼の作業は終了します".into());
            }
            match &op {
                tool::Operation::Check(q)
                    if q.checks.is_empty()
                        || q.checks.len() > 12
                        || q.checks.iter().all(|x| {
                            x["question"].as_str().is_none_or(|s| s.trim().is_empty())
                        }) =>
                {
                    return Err("確かめたい問いがありません".into());
                }
                tool::Operation::Consult(d)
                    if d.decision.trim().is_empty()
                        || d.impact.trim().is_empty()
                        || d.evidence
                            .is_some_and(|n| n == 0 || n > self.evaluations.len()) =>
                {
                    return Err("決める点、選択による違い、参照した判定を確認してください".into());
                }
                _ => (),
            }
            Ok(op)
        })();
        let mut ctx = Context {
            agent,
            req,
            tally,
            sink,
        };
        result.output_text = match parsed {
            Err(reason) if consult => format!(
                "{reason}。相談は受理していません。理由を確認し、利用者の判断を待たずに進められる作業を続けてください。"
            ),
            Err(reason) => format!("今回の検査は未実施です。{reason}"),
            Ok(tool::Operation::Consult(d)) => {
                if self.continued() && !self.evaluations.iter().any(Evaluation::grounded) {
                    let report = if !self.attempted {
                        self.attempted = true;
                        self.check(&mut ctx, None).await?
                    } else {
                        self.report()
                    };
                    self.events.push(
                        json!({"kind":"tool_result","origin":"before_consult","report":report}),
                    );
                    format!(
                        "相談は受理していません。先に検査の記録を読んで、元の問いにどこまで答えられるか、まだ利用者の判断が必要かを考えてください。解決したら作業に戻り、確かめられなかった点は理由とともに残してください。\n{report}"
                    )
                } else {
                    self.waiting = Some((id, d));
                    "相談を受理しました。ほかの操作はせず、この回答で分かったこと、未決の点、選択による違いを示し、利用者に決めてほしいことを尋ねて終えてください。".into()
                }
            }
            Ok(tool::Operation::Check(q)) => {
                let before = self.events.len();
                let question = q
                    .checks
                    .iter()
                    .filter_map(|x| x["question"].as_str())
                    .collect::<Vec<_>>()
                    .join(" ／ ");
                let mut report = self.check(&mut ctx, Some(q)).await?;
                if !self.events[before..]
                    .iter()
                    .any(|e| e["kind"] == "evaluated")
                {
                    report =
                        format!("今回の問いについて資料に基づく新しい判定はありません。\n{report}");
                }
                self.events
                    .push(json!({"kind":"tool_result","question":question,"report":report}));
                report
            }
        };
        Ok(())
    }

    pub(super) async fn finish(
        &mut self,
        agent: &AgentLoop,
        req: &AgentRunRequest,
        tally: &mut TurnTally,
        sink: &mut dyn RunEventSink,
        answer: &str,
        response: ModelResponseId,
    ) -> Result<bool, AgentError> {
        let w = &req.session.workspace;
        self.refresh(w);
        if self
            .draft
            .as_ref()
            .is_some_and(|d| d.hash != hash_bytes(answer.as_bytes()))
            && self
                .evaluations
                .iter()
                .any(|e| e.references.iter().any(|r| r.source == DRAFT))
        {
            self.invalidate(DRAFT);
        }
        if let Some((call,decision))=self.waiting.take()
            && !req.run_control.is_cancelled() && !answer.trim().is_empty()
            && let Some(item)=req.context.history_items().iter().rev().find(|item|
                item.turn_id()==Some(req.turn_id()) && matches!(&item.payload,HistoryItemPayload::AssistantMessage{response_id,..} if *response_id==response))
        {
            self.consultation=Some(dialogue::Consultation{call,decision,answer:item.id});
        }
        if !self.awaiting_answer() && !self.withdrawn() && !self.sufficient() && !self.attempted {
            let mut draft = Material::new(bounded(answer, MAX_BYTES).to_string());
            draft.partial = draft.text.len() != answer.len();
            draft.hash = hash_bytes(answer.as_bytes());
            self.draft = Some(draft);
            self.attempted = true;
            let known = self
                .evaluations
                .iter()
                .map(|e| e.check.clone())
                .collect::<Vec<_>>();
            let mut c = Context {
                agent,
                req,
                tally,
                sink,
            };
            let report = self.check(&mut c, None).await?;
            if req.run_control.is_cancelled() {
                return Ok(false);
            }
            // Another answer costs a model round, so ask for one only when the check found
            // a case the agent has not seen. Every other result still reaches the user below.
            let found = self
                .evaluations
                .iter()
                .filter(|e| {
                    e.grounded() && e.result.has_counterexample() && !known.contains(&e.check)
                })
                .map(|e| (e.check.clone(), e.report()))
                .collect::<Vec<_>>();
            if !found.is_empty() && !self.withdrawn() && self.returned < 2 {
                self.answered.extend(found);
                self.events.push(json!({"kind":"feedback","report":report}));
                self.returned += 1;
                sink.emit(RunEvent::RecoverableRuntimeFeedback {
                    session_id: req.session.session.id,
                    feedback: DurableRuntimeFeedback::verification_follow_up(),
                })?;
                return Ok(true);
            }
        }
        self.refresh(w);
        if req.run_control.is_cancelled() {
            return Ok(false);
        }
        let report = if self.awaiting_answer() {
            if self.evaluations.iter().any(Evaluation::grounded) {
                format!("返答待ち。{}", self.report())
            } else {
                "返答待ち。形式検証は未実施です。".into()
            }
        } else {
            self.report()
        };
        let payload = self.payload(&report, false);
        agent.store.session_repo().record_verification(
            req.session.session.id,
            req.admission_id(),
            req.turn_id(),
            &payload.to_string(),
        )?;
        self.saved = true;
        if self.awaiting_answer() || self.withdrawn() || self.skipped() {
            return Ok(false);
        }
        let warning = !self.sufficient()
            || !self.problems.is_empty()
            || self
                .evaluations
                .iter()
                .any(|e| !matches!(e.result, Outcome::Proved | Outcome::Compatible(_)));
        let earlier = self
            .answered
            .iter()
            .filter(|(check, _)| !self.evaluations.iter().any(|e| &e.check == check))
            .map(|(_, found)| {
                format!("\n答え直す前に見つかった反例です。変更後の回答や資料に当てはまるとは限りません。\n{found}")
            })
            .collect::<String>();
        record(
            req,
            sink,
            format!("形式検証の結果\n{report}{earlier}"),
            warning,
        )?;
        Ok(false)
    }
}
