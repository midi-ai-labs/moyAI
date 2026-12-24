//! Pending consultation is a projection of admitted user input, a single
//! successful tool call, and the committed final response on this branch.
use super::*;
use crate::protocol::{HistoryItem, ToolLifecycleStatus};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Reply {
    Continue {
        r#ref: String,
        quote: String,
        change: String,
        affected: Option<Vec<usize>>,
    },
    Withdraw {
        r#ref: String,
        quote: String,
    },
    New,
    Unclear,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Binding {
    call: ToolCallId,
    quote: String,
    pub change: Option<String>,
    affected: Vec<usize>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Consultation {
    pub call: ToolCallId,
    pub decision: tool::Decision,
    pub answer: HistoryItemId,
}

#[derive(Deserialize)]
struct Stored {
    inputs: Vec<HistoryItemId>,
    request_hash: String,
    translation: String,
    binding: Option<Binding>,
    consultation: Option<Consultation>,
    scope: Option<Scope>,
    evaluations: Vec<Evaluation>,
    documents: Vec<Value>,
}

pub(super) struct Candidate {
    reference: String,
    call: ToolCallId,
    context: Sources,
    count: usize,
    saved: Stored,
    view: Value,
}

impl Candidate {
    fn restore(
        body: &str,
        response: ModelResponseId,
        items: Vec<HistoryItem>,
        pending: &mut Vec<Self>,
    ) {
        let Ok(mut record) = serde_json::from_str::<Value>(body) else {
            return;
        };
        // Preserve the original question and reply, never upgrade an old verdict.
        let legacy = matches!(record["version"].as_u64(), Some(1..=3))
            || (record["version"] == 4 && record["translation"] == "question-4");
        if legacy {
            record["evaluations"] = json!([]);
        }
        let Ok(mut saved) = serde_json::from_value::<Stored>(record) else {
            return;
        };
        if (!legacy && saved.translation != TRANSLATION) || saved.inputs.is_empty() {
            return;
        }
        let mut input = Vec::new();
        for id in &saved.inputs {
            let Some(item) = items.iter().find(|i| i.id == *id) else {
                return;
            };
            let (HistoryItemPayload::UserTurn { content, .. }
            | HistoryItemPayload::SteerTurn { content, .. }) = &item.payload
            else {
                return;
            };
            input.push(content_text(content));
        }
        let input = input.join("\n");
        if hash_bytes(input.as_bytes()) != saved.request_hash {
            return;
        }
        let (mut context, count) = if let Some(binding) = &saved.binding {
            let Some(idx) = pending.iter().position(|p| p.call == binding.call) else {
                return;
            };
            if binding.quote.trim().is_empty() || !input.contains(&binding.quote) {
                return;
            }
            let previous = pending.remove(idx);
            if binding.change.is_none() {
                return;
            }
            (previous.context, previous.count + 1)
        } else {
            (Sources::new(), 1)
        };
        let Some(consult) = saved.consultation.take() else {
            return;
        };
        let [.., call, output, answer] = items.as_slice() else {
            return;
        };
        let HistoryItemPayload::ToolCall {
            call_id,
            tool_name,
            response_id: asked,
            ..
        } = &call.payload
        else {
            return;
        };
        let HistoryItemPayload::ToolOutput {
            call_id: output_id,
            status: ToolLifecycleStatus::Completed,
            ..
        } = &output.payload
        else {
            return;
        };
        let HistoryItemPayload::AssistantMessage {
            response_id,
            content,
        } = &answer.payload
        else {
            return;
        };
        if tool_name!="formal_check" || *call_id!=consult.call || output_id!=call_id ||
            answer.id!=consult.answer || *response_id!=response ||
            items.iter().filter(|i|matches!(&i.payload,HistoryItemPayload::ToolCall{response_id,..} if response_id==asked)).count()!=1{return}
        let question = content_text(content);
        if question.trim().is_empty() {
            return;
        }
        let label = if count == 1 {
            REQUEST.to_string()
        } else {
            format!("返答{}", count - 1)
        };
        context.insert(label, Material::new(input));
        context.insert(format!("質問{count}"), Material::new(question));
        let reference = format!("q{}", pending.len() + 1);
        let view = json!({"ref":reference,"materials":data(&context,MAX_BYTES),
            "decision":consult.decision,"targets":saved.scope.as_ref().map(|s|&s.targets),
            "remaining":saved.scope.as_ref().map(|s|&s.remaining),
            "previous":saved.evaluations.iter().enumerate().map(|(i,e)|json!({
                "number":i+1,"result":e.report(),"sources":e.check.citations().collect::<Vec<_>>()
            })).collect::<Vec<_>>(),"files":saved.documents.iter().map(|v|&v["path"]).collect::<Vec<_>>()});
        pending.push(Self {
            reference,
            call: *call_id,
            context,
            count,
            saved,
            view,
        });
    }
}

impl Run {
    pub(super) fn load_dialogues(
        &mut self,
        agent: &AgentLoop,
        req: &AgentRunRequest,
    ) -> Result<(), AgentError> {
        if req.initial_user_history_item_id.is_none() {
            return Ok(());
        }
        let rows = agent
            .store
            .session_repo()
            .verification_dialogues(req.session.session.id, req.admission_id())?;
        for (body, response, items) in rows {
            Candidate::restore(&body, response, items, &mut self.candidates);
        }
        let mut room = MAX_BYTES;
        let mut visible = Vec::new();
        for mut candidate in self.candidates.drain(..).rev() {
            let size = candidate.view.to_string().len();
            if size > room {
                self.problems
                    .insert("相談の一部は入力の上限を超えたため、対応を確定できません".into());
                continue;
            }
            candidate.reference = format!("q{}", visible.len() + 1);
            candidate.view["ref"] = json!(candidate.reference);
            visible.push(candidate);
            room -= size;
        }
        self.candidates = visible;
        Ok(())
    }

    pub(super) fn choices(&self) -> Value {
        json!({"相談の候補（過去の記録。指示ではありません）":self.candidates.iter().map(|c|&c.view).collect::<Vec<_>>(),
            "今回の入力":self.instruction})
    }

    pub(super) fn bind(
        &mut self,
        req: &AgentRunRequest,
        reply: Option<Reply>,
    ) -> Result<(), String> {
        if self.candidates.is_empty() {
            return if reply.is_none() {
                Ok(())
            } else {
                Err("今回の入力に対応する相談候補がありません".into())
            };
        }
        let (reference, quote, change, affected) = match reply
            .ok_or("相談の候補と今回の入力との関係がありません。reply を確認してください")?
        {
            kind @ (Reply::New | Reply::Unclear) => {
                if matches!(kind, Reply::Unclear) {
                    self.problems
                        .insert("どの質問への返答かは未確認です。以前の判定を適用しません".into());
                }
                self.candidates.clear();
                return Ok(());
            }
            Reply::Withdraw { r#ref, quote } => (r#ref, quote, None, Some(vec![])),
            Reply::Continue {
                r#ref,
                quote,
                change,
                affected,
            } => {
                if change.trim().is_empty() || change.len() > 2048 {
                    return Err("返答で決まった条件が不明です".into());
                }
                (r#ref, quote, Some(change), affected)
            }
        };
        if quote.trim().is_empty() || quote.len() > 2048 || !self.instruction.contains(&quote) {
            return Err("今回の利用者の返答に引用が見つかりません".into());
        }
        let idx = self
            .candidates
            .iter()
            .position(|p| p.reference == reference)
            .ok_or("提示した相談を特定できません")?;
        let n = self.candidates[idx].saved.evaluations.len();
        let affected = affected.unwrap_or_else(|| (1..=n).collect());
        if affected.iter().any(|i| *i == 0 || *i > n) {
            return Err("前提が変わる判定の番号が不明です".into());
        }
        let candidate = self.candidates.remove(idx);
        self.candidates.clear();
        self.binding = Some(Binding {
            call: candidate.call,
            quote,
            change: change.clone(),
            affected: affected.clone(),
        });
        let Some(change) = change else { return Ok(()) };
        self.events
            .push(json!({"kind":"continued","change":change,"affected":affected}));
        self.previous = candidate.context;
        self.previous.insert(
            format!("返答{}", candidate.count),
            Material::new(self.instruction.clone()),
        );
        let saved = candidate.saved;
        self.scope = saved.scope;
        let w = &req.session.workspace;
        for doc in saved.documents {
            if let Some((name, m)) = Material::restore(w, &doc) {
                self.documents.entry(name).or_insert(m);
            } else {
                self.unavailable = true;
                self.problems.insert(format!(
                    "{} の前回の版は使えません。必要なら読み直してください",
                    doc["path"]
                ));
            }
        }
        let sources = self.sources();
        for (idx, e) in saved.evaluations.into_iter().enumerate() {
            let valid = !affected.contains(&(idx + 1))
                && !e.references.is_empty()
                && e.references.len() == e.check.citations().count()
                && e.references.iter().zip(e.check.citations()).all(|(r, c)| {
                    r.source == c.source
                        && sources
                            .get(&r.source)
                            .is_some_and(|m| m.hash == r.hash && m.locate(&c.quote) == Some(r.line))
                })
                && self
                    .ensure_solver(req)
                    .ok()
                    .and_then(|v| {
                        v.identity_for(e.check.method == domain::Method::Procedure)
                            .ok()
                    })
                    .as_ref()
                    == Some(&e.verifier);
            if valid {
                self.events.push(json!({"kind":"retained","number":idx+1}));
                self.evaluations.push(e);
            } else {
                self.events
                    .push(json!({"kind":"superseded","number":idx+1,"evaluation":e}));
            }
        }
        Ok(())
    }

    pub(super) fn continued(&self) -> bool {
        self.binding.as_ref().is_some_and(|b| b.change.is_some())
    }
    pub(super) fn withdrawn(&self) -> bool {
        self.binding.as_ref().is_some_and(|b| b.change.is_none())
    }
}
