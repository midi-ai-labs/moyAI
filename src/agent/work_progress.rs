//! Rebuilt from public canonical evidence, never from a previous checkpoint.
use std::collections::{HashMap, VecDeque};

use camino::Utf8Path;
use serde_json::Value;

use super::{AgentError, AgentRunRequest, ProtocolEventStore, StoreBundle};
use crate::edit::{PatchOperation, PatchParser};
use crate::protocol::{HistoryItemPayload as Item, ToolLifecycleStatus};
use crate::session::{ChangeKind, ToolCallId};
use crate::tool::truncate::{clip_text_head_tail_with_marker, clip_text_with_ellipsis};

pub(super) const MAX_TOKENS: usize = 1_000;
const HEADER: &str = "Work progress from recorded operations (workspace-relative paths, not current state or permission). Shell side effects are unknown.";
const MAX_BYTES: usize = MAX_TOKENS * 4;

#[derive(Default)]
struct File {
    last: usize,
    change: Option<String>,
    failure: Option<String>,
}

#[derive(Default)]
pub(super) struct Progress {
    calls: HashMap<ToolCallId, (String, Vec<String>)>,
    files: HashMap<String, File>,
    commands: VecDeque<(usize, String)>,
    declined: Vec<(usize, String)>,
    operations: usize,
    plan: Option<usize>,
    index: usize,
}

fn path(root: &Utf8Path, file: &Utf8Path) -> String {
    file.strip_prefix(root)
        .unwrap_or(file)
        .as_str()
        .replace('\\', "/")
}

fn targets(name: &str, raw: &str, root: &Utf8Path, cwd: &Utf8Path) -> Vec<String> {
    let Ok(args) = serde_json::from_str::<Value>(raw) else {
        return vec![];
    };
    if matches!(name, "shell" | "shell_start") {
        let cmd = args["command"].as_str().unwrap_or_default();
        let cmd = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
        return vec![clip_text_head_tail_with_marker(&cmd, 156, " ... ")];
    }
    if name == "apply_patch" {
        let Ok(ops) = PatchParser::parse(args["patch_text"].as_str().unwrap_or_default()) else {
            return vec![];
        };
        return ops
            .into_iter()
            .map(|op| {
                let p = match op {
                    PatchOperation::Add { path, .. }
                    | PatchOperation::Update { path, .. }
                    | PatchOperation::Delete { path } => path,
                };
                path(root, &cwd.join(p))
            })
            .collect();
    }
    args["path"]
        .as_str()
        .map(|p| path(root, &cwd.join(p)))
        .into_iter()
        .collect()
}

impl Progress {
    pub(super) fn observe(&mut self, item: &Item, root: &Utf8Path, cwd: &Utf8Path) {
        self.index += 1;
        match item {
            Item::ToolCall {
                call_id,
                tool_name,
                arguments_json,
                ..
            } => {
                self.operations += 1;
                self.calls.insert(
                    *call_id,
                    (
                        tool_name.clone(),
                        targets(tool_name, arguments_json, root, cwd),
                    ),
                );
            }
            Item::FileChange { changes, .. } => {
                for c in changes {
                    let before = c.path_before.as_deref();
                    let after = c.path_after.as_deref();
                    let Some(file) = after.or(before) else {
                        continue;
                    };
                    let name = path(root, file);
                    let change = match c.kind {
                        ChangeKind::Add => "created".into(),
                        ChangeKind::Update => "updated".into(),
                        ChangeKind::Delete => "deleted".into(),
                        ChangeKind::Move => {
                            if let Some(old) = before {
                                let old = path(root, old);
                                self.files.insert(
                                    old.clone(),
                                    File {
                                        last: self.index,
                                        change: Some(format!("moved to {name}")),
                                        failure: None,
                                    },
                                );
                                format!("moved from {old}")
                            } else {
                                "moved".into()
                            }
                        }
                    };
                    self.files.insert(
                        name,
                        File {
                            last: self.index,
                            change: Some(change),
                            failure: None,
                        },
                    );
                }
            }
            Item::ToolOutput {
                call_id,
                status,
                success,
                metadata,
                output_text,
                ..
            } => {
                let Some((name, targets)) = self.calls.remove(call_id) else {
                    return;
                };
                let detail = metadata.get("tool_metadata").unwrap_or(metadata);
                let exit = detail["exit_code"].as_i64();
                let ok = matches!(status, ToolLifecycleStatus::Completed)
                    && *success != Some(false)
                    && detail["success"] != false
                    && exit.is_none_or(|c| c == 0);
                let target = targets.join(", ");
                if *status == ToolLifecycleStatus::Declined {
                    self.declined.push((
                        self.index,
                        format!("declined: {name} {}", clip_text_with_ellipsis(&target, 160)),
                    ));
                    // A declined command never ran. Keep just its deferral entry.
                    return;
                }
                match name.as_str() {
                    "update_plan" if ok => self.plan = Some(self.operations),
                    "shell" | "shell_start" => {
                        let state = match status {
                            ToolLifecycleStatus::Cancelled => "cancelled",
                            _ if !ok => "failed",
                            _ if name == "shell_start" && exit.is_none() => "started",
                            _ => "completed",
                        };
                        let exit = exit.map(|c| format!(" exit={c}")).unwrap_or_default();
                        self.commands
                            .push_back((self.index, format!("{name} {state}{exit}: {target}")));
                        if self.commands.len() > 10 {
                            self.commands.pop_front();
                        }
                    }
                    "apply_patch" | "write"
                        if !ok
                            && matches!(
                                status,
                                ToolLifecycleStatus::Failed | ToolLifecycleStatus::Completed
                            ) =>
                    {
                        let reason = clip_text_with_ellipsis(
                            output_text.lines().next().unwrap_or_default(),
                            144,
                        );
                        for p in targets {
                            let f = self.files.entry(p).or_default();
                            f.last = self.index;
                            f.failure = Some(format!("{name} failed: {reason}"));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    pub(super) fn render(self) -> String {
        let mut entries: Vec<_> = self
            .files
            .into_iter()
            .map(|(p, f)| {
                let state = [f.change, f.failure]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" / then ");
                (f.last, format!("{p}: {state}"))
            })
            .chain(self.commands)
            .chain(self.declined)
            .collect();
        if entries.is_empty() && self.plan.is_none() {
            return String::new();
        }
        entries.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut out = format!("\n\n{HEADER}");
        if let Some(plan) = self.plan {
            out.push_str(&format!(
                "\nPlan last updated {} operations ago; later changes may be missing.",
                self.operations - plan
            ));
        }
        for (i, (_, line)) in entries.iter().enumerate() {
            if out.len() + line.len() + 3 + 48 > MAX_BYTES {
                out.push_str(&format!("\nOmitted older entries: {}", entries.len() - i));
                break;
            }
            out.push_str("\n- ");
            out.push_str(&line.replace(['\n', '\r'], " "));
        }
        out
    }
}

pub(super) fn snapshot(
    store: &StoreBundle,
    request: &AgentRunRequest,
) -> Result<String, AgentError> {
    let workspace = &request.session.workspace;
    let mut progress = Progress::default();
    Position::default().visit_since(store, request, |item| {
        progress.observe(&item.payload, &workspace.root, &workspace.cwd);
    })?;
    Ok(progress.render())
}

/// Canonical history stays append-only even when the active context shrinks.
#[derive(Default, Clone, Copy)]
pub(super) struct Position {
    cursor: Option<i64>,
    count: usize,
}

impl Position {
    pub(super) fn at(request: &AgentRunRequest) -> Self {
        Self {
            cursor: request.context.append_cursor(),
            count: request.context.canonical_count(),
        }
    }

    pub(super) fn visit_since(
        self,
        store: &StoreBundle,
        request: &AgentRunRequest,
        mut visit: impl FnMut(&crate::protocol::HistoryItem),
    ) -> Result<(), AgentError> {
        // Stop at the same boundary as the source selection, even if another
        // steer arrives while the provider is producing its answer.
        let mut remaining = request.context.canonical_count().saturating_sub(self.count);
        let mut cursor = self.cursor;
        while remaining > 0 && !request.run_control.is_cancelled() {
            let page = store
                .protocol_event_store()
                .history_item_cursor_page_for_session(
                    request.session.session.id,
                    cursor,
                    remaining.min(crate::protocol::MAX_PROTOCOL_PAGE_LIMIT),
                )?;
            if page.items.is_empty() || page.next_cursor == cursor {
                return Err(AgentError::Message(
                    "Could not read the selected history for work progress".into(),
                ));
            }
            remaining -= page.items.len();
            cursor = page.next_cursor;
            for item in page.items {
                visit(&item);
            }
        }
        Ok(())
    }
}

pub(super) fn remove_previous(summary: &mut String) {
    if let Some(pos) = summary.rfind(&format!("\n\n{HEADER}")) {
        summary.truncate(pos);
    }
}
