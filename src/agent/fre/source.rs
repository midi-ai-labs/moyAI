use super::*;
use crate::workspace::{AccessKind, PathGuard, Workspace};
use std::io::Read;

// The model sees only the exact lines already returned by read. Reopening a
// guarded handle is solely for invalidation, never for extracting new content.
pub(super) struct Source {
    pub path: Option<Utf8PathBuf>,
    pub hash: String,
    pub text: String,
    pub current: bool,
}

impl Source {
    pub fn instruction(text: String) -> Self {
        Self {
            hash: hash_bytes(text.as_bytes()),
            path: None,
            text,
            current: true,
        }
    }

    pub fn read(result: &ToolResult) -> Option<Self> {
        let m = &result.metadata;
        if m["start_line"] != 1
            || m["truncated"] != false
            || m["end_line"] != m["total_lines"]
            || m["size_bytes"].as_u64()? > MAX_BYTES as u64
            || result.truncated_output_path.is_some()
        {
            return None;
        }
        let hash = m["content_sha256"].as_str()?.to_owned();
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let path = Some(Utf8PathBuf::from(m["path"].as_str()?));
        let mut lines = vec![];
        for (i, row) in result.output_text.lines().enumerate() {
            lines.push(row.strip_prefix(&format!("{}: ", i + 1))?);
        }
        if lines.len() != m["total_lines"].as_u64()? as usize {
            return None;
        }
        Some(Self {
            path,
            hash,
            text: lines.join("\n"),
            current: true,
        })
    }

    pub fn valid(&self, workspace: &Workspace) -> bool {
        let Some(path) = &self.path else { return true };
        let Ok(guard) = PathGuard::require_path(workspace, path, AccessKind::Read) else {
            return false;
        };
        if !guard.inside_workspace {
            return false;
        }
        let Ok(f) = PathGuard::open_validated_read_file(&guard) else {
            return false;
        };
        let mut bytes = Vec::new();
        f.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes).is_ok()
            && hash_bytes(&bytes) == self.hash
    }

    pub fn name(&self) -> &str {
        self.path
            .as_ref()
            .map(|p| p.file_name().unwrap_or("資料"))
            .unwrap_or("依頼")
    }
}
