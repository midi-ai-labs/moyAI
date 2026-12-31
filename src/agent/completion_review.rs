//! One optional review of a committed answer, using this turn's evidence only.
use super::*;
use crate::protocol::ToolLifecycleStatus;
use crate::tool::truncate::clip_text_head_tail_with_marker;
use crate::workspace::{PathGuard, Workspace};
use camino::Utf8Path;
use serde_json::json;

pub(super) struct FollowUp {
    pub answer: ModelResponseId,
    pub review: Option<String>,
}

impl FollowUp {
    pub(super) fn prepare(&self, chat: &mut ChatRequest) {
        let Some(input) = &self.review else { return };
        // Rebuild the same request before its tool rounds, never between a call and
        // its result. A checkpoint may have replaced the original assistant answer.
        let pos = chat
            .messages
            .iter()
            .rposition(|message| {
                matches!(message, ModelMessage::Assistant { .. })
                    || context_manager::is_semantic_compaction_message(message)
            })
            .map_or(chat.messages.len(), |i| i + 1);
        chat.messages.insert(
            pos,
            ModelMessage::Agent {
                content: input.clone(),
            },
        );
    }
}

type Paths = BTreeMap<String, String>;

fn add_path(paths: &mut Paths, workspace: &Workspace, path: &Utf8Path) {
    // Reads record an absolute path, edits a project-relative one. Tools
    // resolve relative inputs from cwd, which can be below the project root.
    let absolute = workspace.root.join(path);
    if let Some(relative) = PathGuard::relative_path_from_root(&absolute, &workspace.root) {
        let display =
            PathGuard::relative_path_from_root(&absolute, &workspace.cwd).unwrap_or(absolute);
        paths.insert(
            PathGuard::stable_identity_key(&relative),
            display.as_str().replace(std::path::MAIN_SEPARATOR, "/"),
        );
    }
}

// Clip only between complete names. A clipped path could direct the agent to
// a different file. Each list gets its own budget even for very large edits.
fn locations(paths: Paths) -> Value {
    let mut remaining = 2048usize;
    let count = paths.len();
    let visible: Vec<_> = paths
        .into_values()
        .filter(|path| {
            let Some(left) = remaining.checked_sub(path.len() + 3) else {
                return false;
            };
            remaining = left;
            true
        })
        .collect();
    json!({"パス": visible, "省略件数": count - visible.len()})
}

pub(super) fn input(
    start: work_progress::Position,
    store: &StoreBundle,
    request: &AgentRunRequest,
    tally: &TurnTally,
) -> Result<Option<String>, AgentError> {
    let Some(initial) = request.initial_user_history_item_id else {
        return Ok(None);
    };
    if tally.change_count == 0 || !tally.tool_calls_by_name.contains_key("read") {
        return Ok(None);
    }
    let workspace = &request.session.workspace;
    let mut calls = HashSet::new();
    let mut read = Paths::new();
    let mut changed = Paths::new();
    let mut corrections = Vec::new();
    start.visit_since(store, request, |item| {
        if item.turn_id() != Some(request.turn_id()) {
            return;
        }
        match &item.payload {
            HistoryItemPayload::SteerTurn { content, .. } => {
                corrections.push(content_text(content))
            }
            HistoryItemPayload::ToolCall {
                call_id, tool_name, ..
            } if tool_name == "read" => {
                calls.insert(*call_id);
            }
            HistoryItemPayload::ToolOutput {
                call_id,
                status: ToolLifecycleStatus::Completed,
                success,
                metadata,
                ..
            } if calls.remove(call_id) && *success != Some(false) => {
                // Use the opened path, never an argument or a guess from shell text.
                let detail = metadata.get("tool_metadata").unwrap_or(metadata);
                if let Some(path) = detail["path"].as_str() {
                    add_path(&mut read, workspace, Utf8Path::new(path));
                }
            }
            HistoryItemPayload::FileChange { changes, .. } => {
                for change in changes {
                    for path in change.path_before.iter().chain(&change.path_after) {
                        add_path(&mut changed, workspace, path);
                    }
                }
            }
            _ => {}
        }
    })?;
    read.retain(|key, _| !changed.contains_key(key));
    if read.is_empty() || changed.is_empty() || request.run_control.is_cancelled() {
        return Ok(None);
    }
    let items = store
        .protocol_event_store()
        .history_items_by_id(request.session.session.id, &[initial])?;
    let Some(HistoryItemPayload::UserTurn { content, .. }) =
        items.first().map(|item| &item.payload)
    else {
        return Ok(None);
    };
    let excerpt = |text: &str, limit| clip_text_head_tail_with_marker(text, limit, "\n…中略…\n");
    Ok(Some(
        json!({
            "提出前の見直し（自動生成）": {
                "指示": include_str!("../../assets/prompts/completion-review.md").trim(),
                "元の依頼": excerpt(&content_text(content), 6144),
                "途中の追加・訂正（時系列）": excerpt(&corrections.join("\n"), 3072),
                "読み取った資料（作業フォルダー基準）": locations(read),
                "変更したファイル（移動前・削除を含む）": locations(changed),
            }
        })
        .to_string(),
    ))
}
