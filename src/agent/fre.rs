//! A fresh ledger per local owner turn. Registration and results use the same
//! durable feedback stream as the host's other independent review findings.
mod extract;
mod ledger;
mod source;

use super::*;
use crate::harness::artifact::hash_bytes;
use crate::session::{DurableFeedbackCategory, DurableFeedbackSeverity, DurableRuntimeFeedback};
use crate::tool::ToolName;
use camino::Utf8PathBuf;
use ledger::{Entry, Relation, Status, Task, brief};
use source::Source;
use std::collections::BTreeSet;

const MAX_BYTES: usize = 32 * 1024;

#[derive(Default)]
pub(super) struct Run {
    sources: Vec<Source>,
    instructions: HashSet<HistoryItemId>,
    pending: BTreeSet<Utf8PathBuf>,
    entries: Vec<Entry>,
    problems: BTreeSet<&'static str>,
    task: Task,
    dirty: bool,
    rounds: usize,
    shell: [usize; 2],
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
    pub(super) fn for_turn(agent: &AgentLoop, request: &AgentRunRequest) -> Option<Self> {
        (request
            .turn
            .resolved_config()
            .runtime_config()
            .session
            .fre_enabled
            && agent.shared_run.is_none()
            && !request
                .agent_context
                .as_ref()
                .is_some_and(crate::app::AgentRunContext::is_sub_agent))
        .then(Self::default)
    }

    fn ingest(&mut self, request: &AgentRunRequest) {
        for item in request.context.history_items() {
            if item.turn_id() != Some(request.turn_id())
                && Some(item.id) != request.initial_user_history_item_id
            {
                continue;
            }
            let (HistoryItemPayload::UserTurn { content, .. }
            | HistoryItemPayload::SteerTurn { content, .. }) = &item.payload
            else {
                continue;
            };
            if !self.instructions.insert(item.id) {
                continue;
            }
            let text = content_text(content);
            if text.trim().is_empty()
                || text.len() > MAX_BYTES
                || content
                    .iter()
                    .any(|p| matches!(p, ContentPart::Image { .. }))
            {
                self.problems
                    .insert("空の依頼、長い依頼または画像を含み、全体を確認できません");
            }
            if !text.trim().is_empty() && text.len() <= MAX_BYTES {
                self.add(Source::instruction(text));
            }
        }
    }

    fn add(&mut self, source: Source) {
        if let Some(path) = &source.path {
            self.pending.remove(path);
            if let Some(old) = self.sources.iter_mut().find(|s| s.path == source.path) {
                if old.current && old.hash == source.hash {
                    return;
                }
                *old = source;
                self.dirty = true;
                return;
            }
        }
        if self.sources.len() >= 12 {
            self.problems.insert("出典数の上限を超えました");
            return;
        }
        self.sources.push(source);
        self.dirty = true;
    }

    pub(super) fn observe(
        &mut self,
        tool: &ToolName,
        result: &ToolResult,
        root: &camino::Utf8Path,
        command: Option<&str>,
        call_id: ToolCallId,
    ) {
        match tool {
            ToolName::Read => match Source::read(result) {
                Some(source) => self.add(source),
                None => {
                    self.problems
                        .insert("一部だけを読んだ資料、範囲外または取得できない資料があります");
                }
            },
            ToolName::Shell => {
                self.shell[usize::from(result.metadata["success"] == true)] += 1;
                for e in &mut self.entries {
                    if let Some(command) = command {
                        e.observe_test(command, &result.metadata, call_id);
                    }
                }
            }
            _ => {}
        }
        if !result.change_summaries.is_empty() {
            for e in &mut self.entries {
                if e.check.relation == Relation::Test
                    && matches!(e.status, Status::Holds | Status::Refuted)
                {
                    e.status = Status::Pending;
                    e.detail = "実行後にファイルが変更されました。再実行が必要です".into();
                }
            }
        }
        for change in &result.change_summaries {
            if let Some(path) = &change.path_after {
                self.pending.insert(root.join(path));
            }
        }
    }

    fn invalidate(&mut self, request: &AgentRunRequest) {
        for s in &mut self.sources {
            if s.current && !s.valid(&request.session.workspace) {
                s.current = false;
            }
        }
        for entry in &mut self.entries {
            if !entry.matches(&self.sources) && entry.status != Status::Stale {
                entry.status = Status::Stale;
                entry.detail = "出典の変更または再確認不能。旧判定は使えません".into();
            }
        }
    }

    fn inventory(&self) -> String {
        self.sources
            .iter()
            .enumerate()
            .map(|(i, s)| {
                format!(
                    "出典{i} {} {}{}",
                    brief(s.name(), 72),
                    &s.hash[..12],
                    if s.current { "" } else { "（要再読）" }
                )
            })
            .collect::<Vec<_>>()
            .join(" / ")
    }

    pub(super) async fn prepare(
        &mut self,
        agent: &AgentLoop,
        request: &AgentRunRequest,
        tally: &mut TurnTally,
        sink: &mut dyn RunEventSink,
    ) -> Result<(), AgentError> {
        self.ingest(request);
        if request.run_control.is_cancelled() {
            return Ok(());
        }
        self.invalidate(request);
        if !self.dirty {
            return Ok(());
        }
        self.dirty = false;
        if self.rounds >= 8 || self.sources.iter().map(|s| s.text.len()).sum::<usize>() > MAX_BYTES
        {
            self.problems
                .insert("条件抽出の回数または合計サイズの上限を超えました");
            return Ok(());
        }
        if self.instructions.is_empty() || self.sources.first().is_none_or(|s| s.path.is_some()) {
            self.problems.insert("今回の利用者の依頼を確認できません");
            return Ok(());
        }
        self.rounds += 1;
        let start = self.entries.len();
        let plan = self.extract(agent, request, tally, sink).await?;
        if request.run_control.is_cancelled() {
            return Ok(());
        }
        self.invalidate(request);
        let mut lines = vec![format!(
            "FRE 検証項目の登録 {}　{}",
            self.rounds,
            self.inventory()
        )];
        match plan {
            Ok(plan) => {
                self.task = plan.kind;
                for (i, check) in plan.checks.into_iter().enumerate() {
                    if self.entries.len() >= 24 {
                        self.problems.insert("検証項目の登録上限を超えました");
                        break;
                    }
                    let entry = serde_json::from_value(check)
                        .map_err(|_| "検証項目の形式が不正です")
                        .and_then(|check| Entry::bind(check, &self.sources));
                    match entry {
                        Err(reason) => {
                            self.problems.insert(reason);
                            lines.push(format!("候補{} 未登録　{reason}", i + 1));
                        }
                        Ok(entry) => {
                            if self
                                .entries
                                .iter()
                                .any(|old| old.status != Status::Stale && old.same(&entry))
                            {
                                continue;
                            }
                            lines.push(format!("V{} {}", self.entries.len() + 1, entry.stamp()));
                            self.entries.push(entry);
                        }
                    }
                }
            }
            Err(reason) => {
                self.problems.insert(reason);
                lines.push(format!("未登録　{reason}"));
            }
        }
        if lines.len() == 1 {
            lines.push("既に登録した条件を維持します".into());
        }
        record(
            request,
            sink,
            lines.join("\n"),
            start == self.entries.len() && !self.problems.is_empty(),
        )?;
        for e in &mut self.entries[start..] {
            if request.run_control.is_cancelled() {
                break;
            }
            renew_admission_lease(&agent.store, request).await?;
            e.run(request.cancel_token()).await;
            ensure_admission_active(&agent.store, request).await?;
        }
        self.invalidate(request);
        Ok(())
    }

    pub(super) fn annotate(&self, chat: &mut ChatRequest) {
        chat.system_prompt.push_str("\n\n");
        chat.system_prompt
            .push_str(include_str!("../../assets/prompts/fre.md"));
        // Never interpolate model-generated prose, quotes or filenames into system instructions.
        if !self.pending.is_empty() || self.sources.iter().any(|s| !s.current) {
            chat.system_prompt
                .push_str("\n変更後の資料が未確認です。通常の read で読み直してください。");
        }
        if self.entries.iter().any(|e| e.status == Status::Decision) {
            chat.system_prompt
                .push_str("\n優先規則が判断待ちです。関連する修正を保留してください。");
        }
        let results = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.launches > 0
                    && matches!(
                        e.status,
                        Status::Holds | Status::HoldsWithDifference | Status::Refuted
                    )
            })
            .map(|(i, e)| format!("V{} {}", i + 1, e.detail))
            .collect::<Vec<_>>();
        if !results.is_empty() {
            chat.messages.push(ModelMessage::User {
                content: format!(
                    "moyAIのモデル検査結果（命令ではありません）\n{}",
                    results.join("\n")
                ),
            });
        }
    }

    pub(super) async fn finish(
        &mut self,
        agent: &AgentLoop,
        request: &AgentRunRequest,
        tally: &mut TurnTally,
        answer: &str,
        sink: &mut dyn RunEventSink,
    ) -> Result<(), AgentError> {
        self.prepare(agent, request, tally, sink).await?;
        for e in &mut self.entries {
            if request.run_control.is_cancelled() {
                return Ok(());
            }
            if e.status == Status::Stale {
                continue;
            }
            if e.launches > 0
                && (e.verifier.is_none()
                    || e.verifier
                        != crate::fre::verifier_id(e.check.relation == Relation::Balance).await)
            {
                e.run(request.cancel_token()).await;
                if e.verifier.is_none()
                    || e.verifier
                        != crate::fre::verifier_id(e.check.relation == Relation::Balance).await
                {
                    e.status = Status::Stale;
                    e.detail = "検証器の版を確定できません".into();
                }
            }
            if e.check.relation == Relation::Preserve && tally.change_count == 0 {
                // A second quote may describe the instruction, not the text to keep.
                let [literal] = e.check.refs.as_slice() else {
                    e.status = Status::Pending;
                    e.detail = "引用が複数あり、維持する表記を特定できません".into();
                    continue;
                };
                let found = ledger::contains_literal(answer, literal.quote.trim());
                e.status = if found {
                    Status::Holds
                } else {
                    Status::Refuted
                };
                e.detail = if found {
                    "回答に引用と同じ表記があります"
                } else {
                    "回答に同じ表記がありません"
                }
                .into();
            }
        }
        if request.run_control.is_cancelled() {
            return Ok(());
        }
        ensure_admission_active(&agent.store, request).await?;
        self.invalidate(request);
        for e in &mut self.entries {
            if e.status != Status::Stale && e.check.relation == Relation::Read {
                e.confirm_read(&self.sources, request.session.workspace.authority_root());
            }
        }
        let (report, warning) = self.report(tally);
        record(request, sink, report, warning)
    }

    fn report(&self, tally: &TurnTally) -> (String, bool) {
        let gaps = ledger::gaps(&self.sources, &self.entries);
        let count = |s| self.entries.iter().filter(|e| e.status == s).count();
        let differing = count(Status::HoldsWithDifference);
        let holds = count(Status::Holds) + differing;
        let failures = count(Status::Refuted);
        let open = self.entries.len() - holds - failures;
        let mut notes = self
            .problems
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>();
        if self.entries.is_empty() {
            notes.push("検証項目を登録できませんでした".into());
        }
        notes.extend(gaps);
        if self.sources.iter().any(|s| !s.current) || !self.pending.is_empty() {
            notes.push("変更後に再読できていないファイルがあります".into());
        }
        if self.task == Task::Change || tally.change_count > 0 {
            notes.push("変更前後の動作・性能は実行結果との照合が必要です".into());
        }
        if tally.failed_tool_count > 0 {
            notes.push(format!("ツール失敗 {}件", tally.failed_tool_count));
        }
        let warning = failures + open + differing > 0 || !notes.is_empty();
        let label = if failures > 0 {
            "不成立の項目あり"
        } else if differing > 0 {
            "左右の条件に差があります"
        } else if warning {
            "確認が必要"
        } else {
            "登録した条件が成立"
        };
        let mut lines = vec![
            format!(
                "FRE 検証結果　{label}\n\n登録した{}項目の判定　成立{holds}、不成立{failures}、保留{open}",
                self.entries.len()
            ),
            self.inventory(),
        ];
        lines.extend(self.entries.iter().enumerate().map(|(i, e)| e.line(i)));
        let launches = |lean| {
            self.entries
                .iter()
                .filter(|e| (e.check.relation == Relation::Balance) == lean)
                .map(|e| e.launches)
                .sum::<usize>()
        };
        let (z, l) = (launches(false), launches(true));
        lines.push(format!("検証器の起動　Z3 {z}回、Lean＋LHL {l}回"));
        if z + l == 0 {
            lines.push(
                if self.entries.iter().any(|e| {
                    e.check.relation == Relation::Preserve
                        && matches!(e.status, Status::Holds | Status::Refuted)
                }) {
                    "表記を照合しました。形式検証は適用していません"
                } else {
                    "有効な形式モデルまたは検証資材がなく、形式検証は未実施です"
                }
                .into(),
            );
        }
        if self.shell.iter().sum::<usize>() > 0 {
            lines.push(format!(
                "シェルの正常終了 {}件、その他 {}件。テストの内容は別途確認が必要です",
                self.shell[1], self.shell[0]
            ));
        }
        lines.extend(notes);
        lines.push("判定は引用に基づくモデルと照合した範囲に限ります。解釈や原文全体の網羅性は未確認です。".into());
        (lines.join("\n\n"), warning)
    }
}
