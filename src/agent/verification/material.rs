use super::*;
use crate::edit::{PatchOperation, PatchParser};
use std::io::Read;
use std::time::SystemTime;

#[derive(Clone)]
pub(super) struct Material {
    pub text: String,
    pub hash: String,
    pub first: usize,
    pub partial: bool,
}

impl Material {
    pub fn new(text: String) -> Self {
        let hash = hash_bytes(text.as_bytes());
        Self {
            text,
            hash,
            first: 1,
            partial: false,
        }
    }

    // A second handle may invalidate visible data, never expand the range sent to the model.
    pub fn observed(
        workspace: &Workspace,
        result: &ToolResult,
        previous: &Sources,
    ) -> Option<(String, Self)> {
        let m = &result.metadata;
        let start = usize::try_from(m["start_line"].as_u64()?).ok()?;
        let end = usize::try_from(m["end_line"].as_u64()?).ok()?;
        if start == 0 || end < start || result.truncated_output_path.is_some() {
            return None;
        }
        let path = relative(workspace, m["path"].as_str()?)?;
        let lines = result
            .output_text
            .lines()
            .enumerate()
            .map(|(i, row)| row.strip_prefix(&format!("{}: ", start + i)))
            .collect::<Option<Vec<_>>>()?;
        if lines.len() != end - start + 1 {
            return None;
        }
        let mut doc = Self::read(workspace, &path)?;
        if !doc
            .text
            .lines()
            .skip(start - 1)
            .take(lines.len())
            .eq(lines.iter().copied())
        {
            return None;
        }
        doc.keep_visible(start, end, previous.get(&path));
        Some((path, doc))
    }

    // A page boundary can split one argument across reads. Never fill a gap
    // with lines from the file handle or combine different file versions.
    fn keep_visible(&mut self, mut start: usize, mut end: usize, previous: Option<&Self>) {
        if let Some(old) = previous.filter(|old| old.hash == self.hash) {
            if !old.partial {
                return;
            }
            let after = old.first + old.text.lines().count();
            if start <= after && old.first <= end + 1 {
                start = start.min(old.first);
                end = end.max(after - 1);
            }
        }
        if start != 1 || end != self.text.lines().count() {
            self.first = start;
            self.partial = true;
            self.text = self
                .text
                .split_inclusive('\n')
                .skip(start - 1)
                .take(end - start + 1)
                .collect();
        }
    }

    pub fn locate(&self, quote: &str) -> Option<usize> {
        if quote.trim().is_empty() || quote.len() > 2048 {
            return None;
        }
        let text = self.text.replace("\r\n", "\n");
        let q = quote.replace("\r\n", "\n");
        let mut matches = text.match_indices(&q);
        if let Some((offset, _)) = matches.next() {
            return matches
                .next()
                .is_none()
                .then(|| self.first + text[..offset].matches('\n').count());
        }
        // A model may join non-adjacent rows. Require whole, unambiguous
        // lines in the visible version, never a bag of words or numbers.
        let mut rest = q.trim();
        let mut first = None;
        let mut count = 0;
        while !rest.is_empty() {
            let mut rows = text
                .trim_start_matches('\u{feff}')
                .lines()
                .enumerate()
                .filter_map(|(i, line)| {
                    if line.trim().is_empty() {
                        return None;
                    }
                    let tail = rest.strip_prefix(line)?;
                    if tail.is_empty() {
                        return Some((i, tail));
                    }
                    let tail = tail
                        .strip_prefix(" / ")
                        .or_else(|| tail.strip_prefix([' ', '\n']))?;
                    Some((i, tail))
                });
            let (i, tail) = rows.next()?;
            if rows.next().is_some() {
                return None;
            }
            first.get_or_insert(self.first + i);
            count += 1;
            rest = tail.trim_start();
        }
        first.filter(|_| count >= 2)
    }

    pub fn from_visible(workspace: &Workspace, path: &str, visible: &str) -> Option<Self> {
        let current = Self::read(workspace, path)?;
        if current.text.lines().eq(visible.lines()) {
            Some(current)
        } else {
            None
        }
    }
    pub(super) fn restore(workspace: &Workspace, saved: &Value) -> Option<(String, Self)> {
        let path = saved["path"].as_str()?;
        if relative(workspace, path)?.as_str() != path {
            return None;
        }
        let mut doc = Self::read(workspace, path)?;
        if doc.hash != saved["hash"].as_str()? {
            return None;
        }
        if saved["partial"].as_bool()? {
            let first = usize::try_from(saved["first_line"].as_u64()?).ok()?;
            let len = usize::try_from(saved["lines"].as_u64()?).ok()?;
            let end = first.checked_sub(1)?.checked_add(len)?;
            if len == 0 || end > doc.text.lines().count() {
                return None;
            }
            doc.keep_visible(first, end, None);
        }
        Some((path.into(), doc))
    }
    fn read(workspace: &Workspace, path: &str) -> Option<Self> {
        Self::read_if(workspace, path, |_| true)
    }

    // Shell output has no per-file change summary. Match only the cited
    // workspace file, never walk the directory or admit a pre-existing input.
    pub(super) fn generated(
        workspace: &Workspace,
        path: &str,
        intervals: &[(SystemTime, SystemTime)],
    ) -> Option<Self> {
        Self::read_if(workspace, path, |f| {
            let Ok(meta) = f.metadata() else {
                return false;
            };
            let (Ok(created), Ok(modified)) = (meta.created(), meta.modified()) else {
                return false;
            };
            meta.is_file()
                && intervals.iter().any(|&(start, end)| {
                    start <= created && created <= end && start <= modified && modified <= end
                })
        })
    }

    fn read_if(
        workspace: &Workspace,
        path: &str,
        accept: impl FnOnce(&std::fs::File) -> bool,
    ) -> Option<Self> {
        let guard =
            PathGuard::require_path(workspace, Utf8Path::new(path), AccessKind::Read).ok()?;
        if !guard.inside_workspace {
            return None;
        }
        let f = PathGuard::open_validated_read_file(&guard).ok()?;
        if !accept(&f) {
            return None;
        }
        let mut text = String::new();
        const MAX_FILE: usize = 2 * 1024 * 1024;
        if f.take(MAX_FILE as u64 + 1).read_to_string(&mut text).ok()? > MAX_FILE {
            return None;
        }
        Some(Self::new(text))
    }
    pub fn current(&self, workspace: &Workspace, path: &str) -> bool {
        Self::read(workspace, path).is_some_and(|m| m.hash == self.hash)
    }
}
pub(super) fn invalidated(workspace: &Workspace, previous: &str) -> Option<Vec<String>> {
    #[derive(serde::Deserialize)]
    struct Reference {
        path: String,
        hash: String,
    }
    let paths: Vec<Reference> = serde_json::from_str(previous).ok()?;
    if paths.len() > 64 {
        return None;
    }
    Some(
        paths
            .into_iter()
            .filter_map(|entry| {
                if relative(workspace, &entry.path).as_ref() == Some(&entry.path)
                    && Material::read(workspace, &entry.path).is_some_and(|m| m.hash == entry.hash)
                {
                    None
                } else {
                    Some(entry.path)
                }
            })
            .collect(),
    )
}

pub(super) fn relative(workspace: &Workspace, name: &str) -> Option<String> {
    let guard = PathGuard::require_path(workspace, Utf8Path::new(name), AccessKind::Read).ok()?;
    guard
        .inside_workspace
        .then(|| guard.relative_to_root.as_str().replace('\\', "/"))
}

// Reconstruct only bytes already supplied to the model or visible in
// the edit. A successful tool result and a matching fresh read are required
// before the planned text may become evidence.
pub(super) fn planned(
    w: &Workspace,
    call: &PreparedModelToolCall,
    known: &BTreeMap<String, Material>,
) -> BTreeMap<String, Option<String>> {
    let mut targets = BTreeMap::new();
    let mut add = |path: &str, text: Option<String>| {
        if let Some(p) = relative(w, path) {
            targets.insert(p, text.filter(|s| s.len() <= MAX_BYTES));
        }
    };
    match call.tool {
        ToolName::Write => {
            if let Some(path) = call.arguments["path"].as_str() {
                add(
                    path,
                    call.arguments["content"]
                        .as_str()
                        .filter(|s| s.len() <= MAX_BYTES)
                        .map(str::to_owned),
                );
            }
        }
        ToolName::ApplyPatch => {
            if let Some(ops) = call.arguments["patch_text"]
                .as_str()
                .and_then(|s| PatchParser::parse(s).ok())
            {
                for op in ops {
                    match op {
                        PatchOperation::Add { path, contents } => {
                            add(path.as_str(), Some(contents))
                        }
                        PatchOperation::Delete { path } => add(path.as_str(), None),
                        PatchOperation::Update {
                            path,
                            move_to,
                            hunks,
                        } => {
                            let text = relative(w, path.as_str())
                                .and_then(|p| known.get(&p))
                                .filter(|m| !m.partial)
                                .and_then(|m| PatchParser::apply_to_text(&m.text, &hunks).ok());
                            if let Some(dest) = move_to {
                                add(path.as_str(), None);
                                add(dest.as_str(), text);
                            } else {
                                add(path.as_str(), text);
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    targets
}

pub(super) fn section<'a>(text: &'a str, heading: Option<&str>) -> Option<&'a str> {
    let Some(heading) = heading else {
        return Some(text);
    };
    if heading.is_empty() {
        return None;
    }
    let mut start = None;
    let mut end = None;
    let mut depth = 0;
    let mut offset = 0;
    let mut fence = None;
    for line in text.split_inclusive('\n') {
        let s = line.trim();
        let marker = if s.starts_with("```") {
            Some('`')
        } else if s.starts_with("~~~") {
            Some('~')
        } else {
            None
        };
        if let Some(m) = marker {
            if fence == Some(m) {
                fence = None;
            } else if fence.is_none() {
                fence = Some(m);
            }
        } else if fence.is_none() {
            let n = s.bytes().take_while(|b| *b == b'#').count();
            if (1..=6).contains(&n) && s[n..].starts_with(' ') {
                if n <= depth && end.is_none() {
                    end = Some(offset);
                }
                if s[n..].trim() == heading {
                    if start.is_some() {
                        return None;
                    }
                    start = Some(offset);
                    depth = n;
                }
            }
        }
        offset += line.len();
    }
    Some(&text[start?..end.unwrap_or(text.len())])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn earlier_lines_are_not_visible_after_a_version_change_or_a_gap() {
        let mut old = Material::new("old\nsecond\nthird\n".into());
        old.keep_visible(1, 1, None);
        let mut changed = Material::new("new\nsecond\nthird\n".into());
        changed.keep_visible(2, 2, Some(&old));
        assert_eq!(changed.locate("new"), None);
        assert_eq!(changed.locate("second"), Some(2));

        let mut last = Material::new("old\nsecond\nthird\n".into());
        last.keep_visible(3, 3, Some(&old));
        assert_eq!(last.locate("second"), None);
        assert_eq!(last.locate("third"), Some(3));
    }

    #[test]
    fn joined_citations_need_unambiguous_visible_rows() {
        let mut doc = Material::new("\u{feff}name,value\r\na,10\r\nb,11\r\nc,20\r\na,10".into());
        for join in [" / ", " ", "\n"] {
            assert_eq!(doc.locate(&format!("name,value{join}c,20")), Some(1));
        }
        assert_eq!(doc.locate("a,10 / c,20"), None);
        assert_eq!(doc.locate("name,value b,12"), None);
        assert_eq!(doc.locate("b,11 / c,2"), None);
        doc.keep_visible(1, 2, None);
        assert_eq!(doc.locate("name,value c,20"), None);
    }

    #[test]
    fn shell_evidence_is_limited_to_new_workspace_outputs() {
        use crate::{config::ResolvedConfig, workspace::WorkspaceDiscovery};
        let root = tempfile::tempdir().unwrap();
        let path = Utf8Path::from_path(root.path()).unwrap();
        let w = WorkspaceDiscovery::discover_fixed_root(path, &ResolvedConfig::default()).unwrap();
        let file = path.join("report.txt");
        std::fs::write(file.as_std_path(), "data").unwrap();
        let meta = std::fs::metadata(&file).unwrap();
        let start = meta.created().unwrap();
        let end = meta.modified().unwrap().max(start);
        let interval = [(start.min(meta.modified().unwrap()), end)];
        assert!(Material::generated(&w, "report.txt", &interval).is_some());
        assert!(
            Material::generated(
                &w,
                "report.txt",
                &[(
                    end + std::time::Duration::from_secs(1),
                    end + std::time::Duration::from_secs(2)
                )]
            )
            .is_none()
        );
        let other = tempfile::NamedTempFile::new().unwrap();
        assert!(
            Material::generated(
                &w,
                other.path().to_str().unwrap(),
                &[(SystemTime::UNIX_EPOCH, SystemTime::now())]
            )
            .is_none()
        );
    }

    #[test]
    fn reentry_checks_content_not_name_or_file_length() {
        use crate::{config::ResolvedConfig, workspace::WorkspaceDiscovery};
        let root = tempfile::tempdir().unwrap();
        let path = Utf8Path::from_path(root.path()).unwrap();
        let workspace =
            WorkspaceDiscovery::discover_fixed_root(path, &ResolvedConfig::default()).unwrap();
        let file = path.join("agreement.md");
        std::fs::write(&file, "first").unwrap();
        let doc = Material::from_visible(&workspace, "agreement.md", "first").unwrap();
        let previous = json!([{"path":"agreement.md","hash":doc.hash}]).to_string();
        assert!(invalidated(&workspace, &previous).unwrap().is_empty());
        std::fs::write(&file, "other").unwrap();
        assert_eq!(
            invalidated(&workspace, &previous).unwrap(),
            ["agreement.md"]
        );
        assert!(!doc.current(&workspace, "agreement.md"));
        assert!(Material::from_visible(&workspace, "agreement.md", "first").is_none());
        std::fs::remove_file(&file).unwrap();
        assert_eq!(
            invalidated(&workspace, &previous).unwrap(),
            ["agreement.md"]
        );
        assert!(invalidated(&workspace, "not an array").is_none());
    }
    #[test]
    fn unique_heading_keeps_children_but_excludes_siblings_and_fenced_text() {
        let text = "# 容量\n上限\n## 補足\n詳細\n# 期間\n```\n# 容量\n```";
        assert_eq!(
            section(text, Some("容量")),
            Some("# 容量\n上限\n## 補足\n詳細\n")
        );
        assert!(section("# 容量\n# 容量", Some("容量")).is_none());
        assert!(section(text, Some("端末")).is_none());
    }
}
