//! Read-only file view for the Desktop right pane.
//!
//! The screen asks for a path it showed (an output row, a file change, or a
//! relative link). Rust resolves it inside the current workspace with the same
//! guard the read tool uses, reads it with the read tool's text decoding, and
//! returns the stored diffs of the current chat's changes to that path.

use std::io::Read as _;

use camino::{Utf8Path, Utf8PathBuf};
use serde::Serialize;
use sha2::{Digest as _, Sha256};

use crate::desktop::models::DesktopFileChangeRow;
use crate::session::ChangeKind;
use crate::workspace::{AccessKind, PathGuard, Workspace};

/// Larger files are not shown; the message points to opening them elsewhere.
pub(crate) const MAX_FILE_VIEW_BYTES: u64 = 1024 * 1024;
/// One diff beyond this is cut, with the cut stated in the view.
pub(crate) const MAX_DIFF_VIEW_BYTES: usize = 256 * 1024;
/// Only the latest changes of one path are returned.
pub(crate) const MAX_DIFFS_PER_FILE: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopFileViewStatus {
    Text,
    Binary,
    TooLarge,
    Missing,
    Unavailable,
}

#[derive(Debug, Clone, Serialize)]
pub struct DesktopFileViewChange {
    pub kind: ChangeKind,
    pub action: String,
    pub created_at_ms: i64,
    pub diff_text: String,
    pub diff_truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DesktopFileView {
    /// The path the screen asked for, used as the tab identity.
    pub path: String,
    pub status: DesktopFileViewStatus,
    pub message: String,
    pub text: Option<String>,
    pub encoding: Option<String>,
    pub size_bytes: Option<u64>,
    pub changes: Vec<DesktopFileViewChange>,
    /// True when the file no longer matches the content after the latest
    /// change shown, so the diffs describe an earlier state.
    pub changed_after_latest_change: bool,
    pub omitted_change_count: usize,
}

/// Builds the view. Storage errors leave the diff list empty with a message;
/// they never hide the file text.
pub(crate) fn load_file_view(
    workspace: &Workspace,
    requested_path: &str,
    change_rows: &[DesktopFileChangeRow],
    change_repo: &crate::storage::SqliteChangeRepository,
) -> DesktopFileView {
    let requested = requested_path.trim().replace('\\', "/");
    let mut view = DesktopFileView {
        path: requested.clone(),
        status: DesktopFileViewStatus::Unavailable,
        message: String::new(),
        text: None,
        encoding: None,
        size_bytes: None,
        changes: Vec::new(),
        changed_after_latest_change: false,
        omitted_change_count: 0,
    };
    if requested.is_empty() {
        view.message = "ファイルが指定されていません。".to_string();
        return view;
    }
    let candidate = Utf8PathBuf::from(&requested);
    let absolute = if candidate.is_absolute() {
        candidate
    } else {
        workspace.authority_root().join(candidate)
    };
    let guarded = match PathGuard::require_path(workspace, &absolute, AccessKind::Read) {
        Ok(guarded) => guarded,
        Err(_) => {
            view.message =
                "このファイルは作業フォルダーの外にあるか、保護されているため表示できません。"
                    .to_string();
            return view;
        }
    };

    let mut stored_changes = Vec::new();
    let ids = change_rows
        .iter()
        .filter(|row| row.path == requested)
        .flat_map(|row| row.change_ids.iter().copied())
        .collect::<Vec<_>>();
    match change_repo.changes_by_ids(&ids) {
        Ok(changes) => stored_changes = changes,
        Err(error) => view.message = format!("変更の記録を読み込めませんでした: {error}"),
    }
    if stored_changes.len() > MAX_DIFFS_PER_FILE {
        view.omitted_change_count = stored_changes.len() - MAX_DIFFS_PER_FILE;
        stored_changes.drain(..view.omitted_change_count);
    }
    let latest_after_sha256 = stored_changes
        .last()
        .map(|change| change.after_sha256.clone());
    view.changes = stored_changes
        .into_iter()
        .rev()
        .map(|change| {
            let (diff_text, diff_truncated) = truncate_diff(change.diff_text);
            DesktopFileViewChange {
                kind: change.kind,
                action: change_kind_label(change.kind).to_string(),
                created_at_ms: change.created_at_ms,
                diff_text,
                diff_truncated,
            }
        })
        .collect();

    match read_display_text(&guarded.absolute, &guarded) {
        FileRead::Text {
            text,
            encoding,
            size,
        } => {
            if let Some(expected) = latest_after_sha256 {
                view.changed_after_latest_change =
                    expected.as_deref() != Some(sha256_hex(&text).as_str());
            }
            view.status = DesktopFileViewStatus::Text;
            view.text = Some(text);
            view.encoding = Some(encoding.to_string());
            view.size_bytes = Some(size);
        }
        FileRead::Binary { size } => {
            view.status = DesktopFileViewStatus::Binary;
            view.size_bytes = Some(size);
            set_message(&mut view, "テキストではないため、内容を表示できません。");
        }
        FileRead::TooLarge { size } => {
            view.status = DesktopFileViewStatus::TooLarge;
            view.size_bytes = Some(size);
            set_message(
                &mut view,
                &format!(
                    "{}を超えるファイルは、この画面では表示しません。エディターなどで開いて確認してください。",
                    human_size(MAX_FILE_VIEW_BYTES)
                ),
            );
        }
        FileRead::Missing => {
            view.status = DesktopFileViewStatus::Missing;
            if let Some(Some(_)) = latest_after_sha256 {
                view.changed_after_latest_change = true;
            }
            set_message(
                &mut view,
                "ファイルが見つかりません。削除または移動された可能性があります。",
            );
        }
        FileRead::Failed(reason) => {
            set_message(
                &mut view,
                &format!("ファイルを読み込めませんでした: {reason}"),
            );
        }
    }
    view
}

fn set_message(view: &mut DesktopFileView, message: &str) {
    if view.message.is_empty() {
        view.message = message.to_string();
    } else {
        view.message = format!("{message}\n{}", view.message);
    }
}

enum FileRead {
    Text {
        text: String,
        encoding: &'static str,
        size: u64,
    },
    Binary {
        size: u64,
    },
    TooLarge {
        size: u64,
    },
    Missing,
    Failed(String),
}

fn read_display_text(path: &Utf8Path, guarded: &crate::workspace::GuardedPath) -> FileRead {
    if !path.exists() {
        return FileRead::Missing;
    }
    let mut file = match PathGuard::open_validated_read_file(guarded) {
        Ok(file) => file,
        Err(error) => return FileRead::Failed(error.to_string()),
    };
    let size = match file.metadata() {
        Ok(metadata) if metadata.is_file() => metadata.len(),
        Ok(_) => return FileRead::Failed("フォルダーは表示できません".to_string()),
        Err(error) => return FileRead::Failed(error.to_string()),
    };
    if size > MAX_FILE_VIEW_BYTES {
        return FileRead::TooLarge { size };
    }
    let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or_default());
    if let Err(error) = file
        .by_ref()
        .take(MAX_FILE_VIEW_BYTES + 1)
        .read_to_end(&mut bytes)
    {
        return FileRead::Failed(error.to_string());
    }
    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if size > MAX_FILE_VIEW_BYTES {
        return FileRead::TooLarge { size };
    }
    if content_inspector::inspect(&bytes).is_binary() {
        return FileRead::Binary { size };
    }
    match crate::tool::text_encoding::decode_text(bytes) {
        Ok(decoded) => FileRead::Text {
            text: decoded.text,
            encoding: decoded.encoding.label(),
            size,
        },
        Err(_) => FileRead::Binary { size },
    }
}

fn truncate_diff(diff: String) -> (String, bool) {
    if diff.len() <= MAX_DIFF_VIEW_BYTES {
        return (diff, false);
    }
    let mut end = MAX_DIFF_VIEW_BYTES;
    while !diff.is_char_boundary(end) {
        end -= 1;
    }
    let end = diff[..end].rfind('\n').map_or(end, |newline| newline + 1);
    (diff[..end].to_string(), true)
}

fn sha256_hex(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn human_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{} MB", bytes / (1024 * 1024))
    } else {
        format!("{} KB", bytes / 1024)
    }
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
    use super::*;
    use crate::edit::ChangeTracker;
    use crate::session::ToolCallId;

    struct Fixture {
        _temp: tempfile::TempDir,
        root: Utf8PathBuf,
        outside: Utf8PathBuf,
        workspace: Workspace,
        store: crate::storage::SqliteStore,
    }

    fn fixture() -> Fixture {
        let temp = tempfile::tempdir().expect("tempdir");
        let base = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("utf8");
        let root = base.join("workspace");
        std::fs::create_dir_all(root.join("docs")).expect("docs");
        let outside = base.join("secret.txt");
        std::fs::write(&outside, "outside").expect("outside");
        let workspace = crate::workspace::WorkspaceDiscovery::discover_fixed_root(
            &root,
            &crate::config::ResolvedConfig::default(),
        )
        .expect("workspace");
        let data_dir = base.join("data");
        std::fs::create_dir_all(&data_dir).expect("data dir");
        let store = crate::storage::SqliteStore::open(&crate::storage::StoragePaths {
            database_path: data_dir.join("moyai.sqlite3"),
            truncation_dir: data_dir.join("truncation"),
            data_dir,
        })
        .expect("store");
        store.migrate().expect("migrate");
        Fixture {
            _temp: temp,
            root,
            outside,
            workspace,
            store,
        }
    }

    fn row(path: &str, change_ids: Vec<crate::session::ChangeId>) -> DesktopFileChangeRow {
        DesktopFileChangeRow {
            label: path.rsplit('/').next().unwrap_or(path).to_string(),
            path: path.to_string(),
            kind: ChangeKind::Update,
            action: "更新".to_string(),
            summary: String::new(),
            tool_call_ids: Vec::new(),
            change_ids,
        }
    }

    async fn record(
        store: &crate::storage::SqliteStore,
        path: &str,
        before: Option<&str>,
        after: Option<&str>,
    ) -> crate::session::ChangeId {
        let mut change = ChangeTracker
            .build_change(
                ToolCallId::new(),
                before.map(|_| Utf8Path::new(path)),
                after.map(|_| Utf8Path::new(path)),
                before,
                after,
            )
            .expect("change");
        change.created_at_ms += i64::from(after.map_or(0, |text| text.len() as i32));
        // The view only reads stored changes; the tool-call rows they normally
        // reference are outside this test, so the fixture writes them directly.
        let connection = rusqlite::Connection::open(&store.paths().database_path).expect("db");
        connection
            .execute_batch("PRAGMA foreign_keys = OFF;")
            .expect("pragma");
        connection
            .execute(
                "INSERT INTO file_changes (id, tool_call_id, change_kind, path_before, path_after, before_sha256, after_sha256, diff_text, summary_text, created_at_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                rusqlite::params![
                    change.id.to_string(),
                    change.tool_call_id.to_string(),
                    change.kind.as_str(),
                    change.path_before.as_ref().map(|value| value.as_str()),
                    change.path_after.as_ref().map(|value| value.as_str()),
                    change.before_sha256.as_deref(),
                    change.after_sha256.as_deref(),
                    change.diff_text,
                    change.summary,
                    change.created_at_ms,
                ],
            )
            .expect("insert");
        change.id
    }

    #[tokio::test]
    async fn shows_text_and_the_chats_diffs_newest_first() {
        let f = fixture();
        std::fs::write(f.root.join("docs/plan.md"), "# Plan\nstep two\n").expect("file");
        let first = record(&f.store, "docs/plan.md", None, Some("# Plan\n")).await;
        let second = record(
            &f.store,
            "docs/plan.md",
            Some("# Plan\n"),
            Some("# Plan\nstep two\n"),
        )
        .await;
        let unrelated = record(&f.store, "other.md", None, Some("x\n")).await;

        let view = load_file_view(
            &f.workspace,
            "docs/plan.md",
            &[
                row("docs/plan.md", vec![first, second]),
                row("other.md", vec![unrelated]),
            ],
            &f.store.change_repo(),
        );

        assert_eq!(view.status, DesktopFileViewStatus::Text);
        assert_eq!(view.text.as_deref(), Some("# Plan\nstep two\n"));
        assert_eq!(view.encoding.as_deref(), Some("utf-8"));
        assert_eq!(view.changes.len(), 2);
        assert_eq!(view.changes[0].action, "更新");
        assert!(view.changes[0].diff_text.contains("+step two"));
        assert_eq!(view.changes[1].action, "追加");
        assert!(!view.changed_after_latest_change);
    }

    #[tokio::test]
    async fn marks_diffs_as_older_than_the_file_after_an_outside_edit() {
        let f = fixture();
        std::fs::write(f.root.join("a.txt"), "edited by hand\n").expect("file");
        let id = record(&f.store, "a.txt", None, Some("written by agent\n")).await;

        let view = load_file_view(
            &f.workspace,
            "a.txt",
            &[row("a.txt", vec![id])],
            &f.store.change_repo(),
        );

        assert_eq!(view.status, DesktopFileViewStatus::Text);
        assert!(view.changed_after_latest_change);
    }

    #[tokio::test]
    async fn refuses_paths_outside_the_workspace() {
        let f = fixture();
        for path in [f.outside.as_str(), "../secret.txt", "docs/../../secret.txt"] {
            let view = load_file_view(&f.workspace, path, &[], &f.store.change_repo());
            assert_eq!(view.status, DesktopFileViewStatus::Unavailable, "{path}");
            assert!(view.text.is_none(), "{path}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn refuses_a_link_that_leaves_the_workspace() {
        let f = fixture();
        let link = f.root.join("docs/link.txt");
        if std::os::windows::fs::symlink_file(&f.outside, &link).is_err() {
            // Creating symlinks needs Developer Mode or elevation.
            return;
        }
        let view = load_file_view(&f.workspace, "docs/link.txt", &[], &f.store.change_repo());
        assert_ne!(view.status, DesktopFileViewStatus::Text);
        assert!(view.text.is_none());
    }

    #[tokio::test]
    async fn reports_missing_binary_and_large_files_without_content() {
        let f = fixture();
        std::fs::write(f.root.join("image.bin"), [0u8, 159, 146, 150, 0, 1, 2]).expect("bin");
        std::fs::write(
            f.root.join("big.txt"),
            "a".repeat(usize::try_from(MAX_FILE_VIEW_BYTES).unwrap() + 1),
        )
        .expect("big");
        let deleted = record(&f.store, "gone.md", Some("old\n"), None).await;

        let missing = load_file_view(
            &f.workspace,
            "gone.md",
            &[row("gone.md", vec![deleted])],
            &f.store.change_repo(),
        );
        assert_eq!(missing.status, DesktopFileViewStatus::Missing);
        assert_eq!(missing.changes.len(), 1);
        assert!(missing.changes[0].diff_text.contains("-old"));

        let binary = load_file_view(&f.workspace, "image.bin", &[], &f.store.change_repo());
        assert_eq!(binary.status, DesktopFileViewStatus::Binary);
        assert!(binary.text.is_none());

        let large = load_file_view(&f.workspace, "big.txt", &[], &f.store.change_repo());
        assert_eq!(large.status, DesktopFileViewStatus::TooLarge);
        assert!(large.text.is_none());
    }

    #[test]
    fn cuts_a_long_diff_at_a_line_boundary() {
        let diff = "+line\n".repeat(MAX_DIFF_VIEW_BYTES);
        let (cut, truncated) = truncate_diff(diff);
        assert!(truncated);
        assert!(cut.len() <= MAX_DIFF_VIEW_BYTES);
        assert!(cut.ends_with('\n'));
    }
}
