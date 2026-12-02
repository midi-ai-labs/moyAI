use camino::Utf8Path;

use crate::desktop::models::{DesktopArtifactRow, DesktopFileChangeRow};
use crate::protocol::{
    FileChangeEvidence, TurnItem, TurnItemPayload, turn_items_in_projection_order,
};
use crate::session::{ChangeKind, ToolCallId};
pub fn file_change_rows_from_turn_items(turn_items: &[TurnItem]) -> Vec<DesktopFileChangeRow> {
    file_change_rows_from_turn_items_with_roots(turn_items, None, None)
}

#[cfg(test)]
pub(crate) fn file_change_rows_from_turn_items_with_root(
    turn_items: &[TurnItem],
    workspace_root: Option<&Utf8Path>,
) -> Vec<DesktopFileChangeRow> {
    file_change_rows_from_turn_items_with_roots(turn_items, workspace_root, workspace_root)
}

pub(crate) fn file_change_rows_from_turn_items_with_roots(
    turn_items: &[TurnItem],
    storage_root: Option<&Utf8Path>,
    display_root: Option<&Utf8Path>,
) -> Vec<DesktopFileChangeRow> {
    let mut rows = Vec::new();
    for item in turn_items_in_projection_order(turn_items) {
        if let TurnItemPayload::FileChange {
            call_id,
            changes,
            summary,
            ..
        } = &item.payload
        {
            rows.extend(changes.iter().map(|change| {
                file_change_row(
                    *call_id,
                    change,
                    summary.as_str(),
                    storage_root,
                    display_root,
                )
            }));
        }
    }
    dedupe_file_change_rows(rows)
}

fn file_change_row(
    call_id: ToolCallId,
    change: &FileChangeEvidence,
    fallback_summary: &str,
    storage_root: Option<&Utf8Path>,
    display_root: Option<&Utf8Path>,
) -> DesktopFileChangeRow {
    let raw_path = change
        .path_after
        .as_ref()
        .or(change.path_before.as_ref())
        .map(|value| value.to_string());
    let path = raw_path
        .as_deref()
        .map(|value| display_file_change_path(Utf8Path::new(value), storage_root, display_root))
        .unwrap_or_else(|| "(不明なパス)".to_string());
    let label = path
        .rsplit(['/', '\\'])
        .next()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(path.as_str())
        .to_string();
    let raw_summary = if change.summary.trim().is_empty() {
        fallback_summary.trim().to_string()
    } else {
        change.summary.trim().to_string()
    };
    let summary = match (storage_root, display_root) {
        (Some(storage_root), Some(display_root)) => {
            crate::edit::change_tracker::summary_line_from_stored_paths(
                change.kind,
                change.path_before.as_ref(),
                change.path_after.as_ref(),
                storage_root,
                display_root,
            )
        }
        _ => normalize_file_change_summary(&raw_summary, raw_path.as_deref(), &path),
    };
    DesktopFileChangeRow {
        label,
        path,
        kind: change.kind,
        action: change_kind_label(change.kind).to_string(),
        summary,
        tool_call_ids: vec![call_id],
        change_ids: vec![change.change_id],
    }
}

fn display_file_change_path(
    path: &Utf8Path,
    storage_root: Option<&Utf8Path>,
    display_root: Option<&Utf8Path>,
) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else if let Some(storage_root) = storage_root {
        storage_root.join(path)
    } else {
        path.to_path_buf()
    };
    let display_path = display_root
        .and_then(|root| crate::workspace::PathGuard::relative_path_from_root(&absolute, root))
        .filter(|relative| !relative.as_str().trim().is_empty())
        .unwrap_or(absolute);
    display_path.as_str().replace('\\', "/")
}

fn normalize_file_change_summary(
    summary: &str,
    raw_path: Option<&str>,
    display_path: &str,
) -> String {
    let mut normalized = summary.to_string();
    if let Some(raw_path) = raw_path {
        for candidate in file_path_summary_variants(raw_path) {
            normalized = normalized.replace(&candidate, display_path);
        }
    }
    normalized
}

fn file_path_summary_variants(path: &str) -> Vec<String> {
    let mut variants = Vec::new();
    for candidate in [
        path.to_string(),
        path.replace('\\', "/"),
        path.replace('/', "\\"),
    ] {
        if !candidate.is_empty() && !variants.contains(&candidate) {
            variants.push(candidate);
        }
    }
    variants
}

pub(crate) fn artifact_rows_from_file_changes(
    rows: &[DesktopFileChangeRow],
) -> Vec<DesktopArtifactRow> {
    let mut artifacts = rows
        .iter()
        .filter(|row| !matches!(row.kind, ChangeKind::Delete))
        .map(|row| DesktopArtifactRow {
            label: row.label.clone(),
            path: row.path.clone(),
            kind: "ファイル".to_string(),
            action: change_kind_label(row.kind).to_string(),
        })
        .collect::<Vec<_>>();
    artifacts.sort_by(|left, right| left.path.cmp(&right.path));
    artifacts.dedup_by(|left, right| left.path == right.path);
    artifacts
}

fn dedupe_file_change_rows(rows: Vec<DesktopFileChangeRow>) -> Vec<DesktopFileChangeRow> {
    let mut deduped: Vec<DesktopFileChangeRow> = Vec::new();
    for row in rows {
        if let Some(existing) = deduped
            .iter_mut()
            .find(|existing| existing.path == row.path)
        {
            existing.kind = merged_file_change_kind(existing.kind, row.kind);
            existing.action = change_kind_label(existing.kind).to_string();
            if !row.summary.trim().is_empty() {
                existing.summary = row.summary;
            }
            for call_id in row.tool_call_ids {
                if !existing.tool_call_ids.contains(&call_id) {
                    existing.tool_call_ids.push(call_id);
                }
            }
            for change_id in row.change_ids {
                if !existing.change_ids.contains(&change_id) {
                    existing.change_ids.push(change_id);
                }
            }
        } else {
            deduped.push(row);
        }
    }
    deduped
}

fn merged_file_change_kind(existing: ChangeKind, incoming: ChangeKind) -> ChangeKind {
    match (existing, incoming) {
        // A path that no longer exists must never remain projected as an available Add artifact.
        (_, ChangeKind::Delete) => ChangeKind::Delete,
        // Recreating a previously deleted path is an update to the path's net state.
        (ChangeKind::Delete, ChangeKind::Add) => ChangeKind::Update,
        // Later evidence owns the current move state.
        (_, ChangeKind::Move) => ChangeKind::Move,
        // Updates to a path created in this turn remain an Add net change.
        (ChangeKind::Add, ChangeKind::Update) => ChangeKind::Add,
        (_, ChangeKind::Add) => ChangeKind::Add,
        _ => ChangeKind::Update,
    }
}

pub(crate) fn format_file_change_summary(rows: &[DesktopFileChangeRow]) -> String {
    if rows.is_empty() {
        return "ファイル変更はまだありません。".to_string();
    }
    let added = rows
        .iter()
        .filter(|row| matches!(row.kind, ChangeKind::Add))
        .count();
    let updated = rows
        .iter()
        .filter(|row| matches!(row.kind, ChangeKind::Update))
        .count();
    let deleted = rows
        .iter()
        .filter(|row| matches!(row.kind, ChangeKind::Delete))
        .count();
    let moved = rows
        .iter()
        .filter(|row| matches!(row.kind, ChangeKind::Move))
        .count();
    let mut lines = vec![format!(
        "{}件のファイル変更（追加{} / 更新{} / 削除{} / 移動{}）",
        rows.len(),
        added,
        updated,
        deleted,
        moved
    )];
    lines.extend(rows.iter().take(8).map(|row| {
        let action = change_kind_label(row.kind);
        if row.summary.trim().is_empty() {
            format!("- [{}] {}", action, row.path)
        } else {
            format!("- [{}] {} - {}", action, row.path, row.summary)
        }
    }));
    lines.join("\n")
}

pub fn format_artifact_preview(
    artifact: Option<&DesktopArtifactRow>,
    changes: &[DesktopFileChangeRow],
) -> String {
    let Some(artifact) = artifact else {
        return "アーティファクトは選択されていません。".to_string();
    };
    let mut lines = vec![
        format!("アーティファクト: {}", artifact.label),
        format!("パス: {}", artifact.path),
        format!("種別: {}", artifact.kind),
        format!("操作: {}", artifact.action),
    ];
    if let Some(change) = changes.iter().find(|change| change.path == artifact.path) {
        if !change.summary.trim().is_empty() {
            lines.push(String::new());
            lines.push(change.summary.clone());
        }
    }
    lines.push(String::new());
    lines.push(
        "変更内容は会話の作業履歴から確認できます。この画面からファイルの変更を元に戻すことはできません。"
            .to_string(),
    );
    lines.join("\n")
}

fn change_kind_label(kind: ChangeKind) -> &'static str {
    match kind {
        ChangeKind::Add => "追加",
        ChangeKind::Update => "更新",
        ChangeKind::Delete => "削除",
        ChangeKind::Move => "移動",
    }
}

#[cfg(test)]
mod tests {
    use camino::Utf8PathBuf;

    use super::*;

    fn row(kind: ChangeKind, summary: &str) -> DesktopFileChangeRow {
        DesktopFileChangeRow {
            label: "result.txt".to_string(),
            path: "result.txt".to_string(),
            kind,
            action: change_kind_label(kind).to_string(),
            summary: summary.to_string(),
            tool_call_ids: vec![ToolCallId::new()],
            change_ids: vec![crate::session::ChangeId::new()],
        }
    }

    #[test]
    fn add_then_delete_projects_the_destructive_terminal_state() {
        let rows = dedupe_file_change_rows(vec![
            row(ChangeKind::Add, "created"),
            row(ChangeKind::Delete, "removed"),
        ]);

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, ChangeKind::Delete);
        assert_eq!(rows[0].summary, "removed");
        assert!(artifact_rows_from_file_changes(&rows).is_empty());
    }

    #[test]
    fn delete_then_recreate_projects_an_available_update() {
        let rows = dedupe_file_change_rows(vec![
            row(ChangeKind::Delete, "removed"),
            row(ChangeKind::Add, "recreated"),
        ]);

        assert_eq!(rows[0].kind, ChangeKind::Update);
        assert_eq!(artifact_rows_from_file_changes(&rows).len(), 1);
    }

    #[test]
    fn project_relative_change_path_projects_from_nested_workspace_authority() {
        let storage_root = Utf8PathBuf::from("C:/workspace/aaa");
        let display_root = storage_root.join("bbb");

        assert_eq!(
            display_file_change_path(
                Utf8Path::new("bbb/ccc/result.txt"),
                Some(&storage_root),
                Some(&display_root),
            ),
            "ccc/result.txt"
        );
        assert_eq!(
            display_file_change_path(
                Utf8Path::new("sibling/outside.txt"),
                Some(&storage_root),
                Some(&display_root),
            ),
            "C:/workspace/aaa/sibling/outside.txt"
        );

        let change_id = crate::session::ChangeId::new();
        let row = file_change_row(
            ToolCallId::new(),
            &FileChangeEvidence {
                change_id,
                kind: ChangeKind::Move,
                path_before: Some(camino::Utf8PathBuf::from("bbb/old.txt")),
                path_after: Some(camino::Utf8PathBuf::from("bbb/ccc/new.txt")),
                summary: "Moved bbb/old.txt -> bbb/ccc/new.txt".to_string(),
            },
            "Moved bbb/old.txt -> bbb/ccc/new.txt",
            Some(&storage_root),
            Some(&display_root),
        );
        assert_eq!(row.summary, "Moved old.txt -> ccc/new.txt");
    }
}
