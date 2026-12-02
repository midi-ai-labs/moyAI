//! Checks Mermaid diagrams in Markdown files that the agent writes.
//!
//! Desktop draws ```` ```mermaid ```` blocks as diagrams. A diagram that does not
//! parse shows only an error there, so `write` and `apply_patch` check every
//! diagram in the files they changed and add the result to their tool output.
//! The model then sees the failing line and can correct it in the same turn.
//!
//! The check runs Mermaid's own parser (assets/mermaid/mermaid-check.js, built by
//! scripts/build-mermaid-check.mjs) in an embedded QuickJS engine, so Desktop,
//! TUI and Runner give the same answer without a browser or Node.js.

use std::time::{Duration, Instant};

use camino::Utf8Path;

use crate::edit::ChangeSummary;
use crate::workspace::{AccessKind, PathGuard, Workspace};

const CHECK_BUNDLE: &str = include_str!("../assets/mermaid/mermaid-check.js");
const CHECK_FUNCTION: &str = "moyaiMermaidCheck";
/// Bounds one file's check. The engine stops at the deadline instead of
/// holding the turn when a pathological diagram makes the parser slow.
const CHECK_DEADLINE: Duration = Duration::from_secs(10);
const ENGINE_MEMORY_LIMIT_BYTES: usize = 256 * 1024 * 1024;
const ENGINE_THREAD_STACK_BYTES: usize = 64 * 1024 * 1024;
/// QuickJS's own recursion limit, kept below the thread stack.
const ENGINE_STACK_LIMIT_BYTES: usize = 48 * 1024 * 1024;
const MAX_DIAGRAMS_PER_FILE: usize = 64;
const MAX_CHECKED_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_REPORTED_MESSAGE_CHARS: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MermaidBlock {
    /// 1-based line of the first diagram line in the file.
    pub first_line: usize,
    pub source: String,
    /// False when the file ends before the closing fence.
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MermaidCheck {
    Passed { diagram_type: String },
    Failed { message: String },
}

fn lowercase_extension(path: &Utf8Path) -> Option<String> {
    path.extension().map(str::to_ascii_lowercase)
}

fn may_contain_diagrams(path: &Utf8Path) -> bool {
    matches!(
        lowercase_extension(path).as_deref(),
        Some("md" | "markdown" | "mmd" | "mermaid")
    )
}

/// Mermaid blocks of a Markdown document, or the whole text of a `.mmd` file.
pub(crate) fn mermaid_blocks_for_path(path: &Utf8Path, text: &str) -> Vec<MermaidBlock> {
    match lowercase_extension(path).as_deref() {
        Some("mmd" | "mermaid") if !text.trim().is_empty() => vec![MermaidBlock {
            first_line: 1,
            source: text.replace("\r\n", "\n"),
            closed: true,
        }],
        Some("md" | "markdown") => markdown_mermaid_blocks(text),
        _ => Vec::new(),
    }
}

/// Fenced blocks whose info string starts with `mermaid`. The fence rules match
/// Desktop's Markdown renderer (ui/desktop-web/src/markdown.ts): three or more
/// backticks open a block, and a line of at least as many backticks closes it.
pub(crate) fn markdown_mermaid_blocks(text: &str) -> Vec<MermaidBlock> {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, usize, bool, Vec<&str>)> = None;
    for (index, raw_line) in text.split('\n').enumerate() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        if let Some((fence_length, first_line, is_mermaid, lines)) = open.as_mut() {
            let closes = trimmed.len() >= *fence_length && trimmed.bytes().all(|byte| byte == b'`');
            if closes {
                if *is_mermaid {
                    blocks.push(MermaidBlock {
                        first_line: *first_line,
                        source: lines.join("\n"),
                        closed: true,
                    });
                }
                open = None;
            } else {
                lines.push(line);
            }
            continue;
        }
        let fence_length = trimmed.bytes().take_while(|byte| *byte == b'`').count();
        if fence_length >= 3 && !trimmed[fence_length..].contains('`') {
            let info = trimmed[fence_length..].trim();
            let language = info.split_whitespace().next().unwrap_or("");
            open = Some((
                fence_length,
                index + 2,
                language.eq_ignore_ascii_case("mermaid"),
                Vec::new(),
            ));
        }
    }
    if let Some((_, first_line, true, lines)) = open {
        blocks.push(MermaidBlock {
            first_line,
            source: lines.join("\n"),
            closed: false,
        });
    }
    blocks
}

/// Parses each source with Mermaid. An `Err` means the checker itself could not
/// run; per-diagram syntax errors are `MermaidCheck::Failed`.
pub(crate) fn check_sources(sources: &[&str]) -> Result<Vec<MermaidCheck>, String> {
    // Chevrotain-based grammars (pie, gitGraph, ...) recurse deeply while they
    // are built, so the engine gets its own thread with a large stack.
    let owned = sources
        .iter()
        .map(|source| source.to_string())
        .collect::<Vec<_>>();
    std::thread::Builder::new()
        .name("mermaid-check".to_string())
        .stack_size(ENGINE_THREAD_STACK_BYTES)
        .spawn(move || {
            let borrowed = owned.iter().map(String::as_str).collect::<Vec<_>>();
            check_sources_on_current_thread(&borrowed)
        })
        .map_err(|error| format!("Mermaid checker start failed: {error}"))?
        .join()
        .map_err(|_| "Mermaid checker stopped unexpectedly".to_string())?
}

fn check_sources_on_current_thread(sources: &[&str]) -> Result<Vec<MermaidCheck>, String> {
    use rquickjs::{CatchResultExt, Context, Function, Promise, Runtime};

    let runtime =
        Runtime::new().map_err(|error| format!("Mermaid checker start failed: {error}"))?;
    runtime.set_memory_limit(ENGINE_MEMORY_LIMIT_BYTES);
    runtime.set_max_stack_size(ENGINE_STACK_LIMIT_BYTES);
    let deadline = Instant::now() + CHECK_DEADLINE;
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&runtime)
        .map_err(|error| format!("Mermaid checker start failed: {error}"))?;
    context.with(|ctx| {
        ctx.eval::<(), _>(CHECK_BUNDLE)
            .catch(&ctx)
            .map_err(|error| format!("Mermaid checker could not load: {error}"))?;
        let check: Function = ctx
            .globals()
            .get(CHECK_FUNCTION)
            .catch(&ctx)
            .map_err(|error| format!("Mermaid checker could not load: {error}"))?;
        let mut results = Vec::with_capacity(sources.len());
        for source in sources {
            let promise: Promise = check
                .call((*source,))
                .catch(&ctx)
                .map_err(|error| checker_stopped(deadline, error))?;
            let json: String = promise
                .finish()
                .catch(&ctx)
                .map_err(|error| checker_stopped(deadline, error))?;
            results.push(parse_check_result(&json)?);
        }
        Ok(results)
    })
}

fn checker_stopped(deadline: Instant, error: impl std::fmt::Display) -> String {
    if Instant::now() >= deadline {
        format!(
            "Mermaid check stopped after {} seconds",
            CHECK_DEADLINE.as_secs()
        )
    } else {
        format!("Mermaid checker failed: {error}")
    }
}

fn parse_check_result(json: &str) -> Result<MermaidCheck, String> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| format!("Mermaid checker returned invalid JSON: {error}"))?;
    if value.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        Ok(MermaidCheck::Passed {
            diagram_type: value
                .get("diagramType")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
        })
    } else {
        Ok(MermaidCheck::Failed {
            message: value
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Mermaid could not parse the diagram")
                .to_string(),
        })
    }
}

/// The report for one file, or `None` when the file has no diagrams.
pub(crate) fn report_for_text(display_path: &str, path: &Utf8Path, text: &str) -> Option<String> {
    let blocks = mermaid_blocks_for_path(path, text);
    if blocks.is_empty() {
        return None;
    }
    let checked = blocks.len().min(MAX_DIAGRAMS_PER_FILE);
    let parsable = blocks[..checked]
        .iter()
        .filter(|block| block.closed)
        .map(|block| block.source.as_str())
        .collect::<Vec<_>>();
    let parsed = match check_sources(&parsable) {
        Ok(results) => results,
        Err(error) => {
            return Some(format!(
                "Mermaid check for {display_path} could not run: {error}. The diagrams were not checked."
            ));
        }
    };
    let mut parsed = parsed.into_iter();
    let mut failures = Vec::new();
    for block in &blocks[..checked] {
        let detail = if block.closed {
            match parsed.next() {
                Some(MermaidCheck::Failed { message }) => {
                    Some(absolute_error_lines(block, &message))
                }
                _ => None,
            }
        } else {
            Some("the ```mermaid block has no closing fence.".to_string())
        };
        if let Some(detail) = detail {
            failures.push(format!(
                "- Diagram starting at line {}: {}",
                block.first_line,
                truncate_chars(&detail, MAX_REPORTED_MESSAGE_CHARS)
            ));
        }
    }
    let unchecked = blocks.len() - checked;
    let unchecked_note = if unchecked > 0 {
        format!(
            " {unchecked} more diagram(s) after the first {MAX_DIAGRAMS_PER_FILE} were not checked."
        )
    } else {
        String::new()
    };
    if failures.is_empty() {
        return Some(format!(
            "Mermaid check for {display_path}: {checked} diagram(s) parsed.{unchecked_note}"
        ));
    }
    Some(format!(
        "Mermaid check for {display_path}: {} of {checked} diagram(s) failed to parse. Desktop shows these as errors instead of diagrams.{unchecked_note}\n{}\nFix them and check the file again.",
        failures.len(),
        failures.join("\n")
    ))
}

/// Mermaid's "Parse error on line N" counts lines inside the diagram. Adds the
/// file line so the model can edit the right place.
fn absolute_error_lines(block: &MermaidBlock, message: &str) -> String {
    let one_line = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some(rest) = one_line.strip_prefix("Parse error on line ") else {
        return one_line;
    };
    let digits = rest
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    // An error at the end of the diagram is reported one line past its last line.
    let last_line = block
        .source
        .trim_end_matches('\n')
        .split('\n')
        .count()
        .max(1);
    match digits.parse::<usize>() {
        Ok(line) if line > 0 => format!(
            "file line {}: {}",
            block.first_line + line.min(last_line) - 1,
            one_line
        ),
        _ => one_line,
    }
}

fn truncate_chars(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    let mut truncated = value.chars().take(limit).collect::<String>();
    truncated.push('…');
    truncated
}

/// Reads back each file the tool added or changed and checks its diagrams.
/// Returns the text to append to the tool output, or `None` when no changed
/// file has diagrams. A file that cannot be read back is skipped: the write
/// itself already succeeded, and the check must not turn it into a failure.
pub(crate) async fn report_for_changes(
    workspace: &Workspace,
    summaries: &[ChangeSummary],
) -> Option<String> {
    let mut files = Vec::new();
    for summary in summaries {
        let Some(stored) = summary.path_after.as_ref() else {
            continue;
        };
        let absolute = if stored.is_absolute() {
            stored.clone()
        } else {
            workspace.root.join(stored)
        };
        if !may_contain_diagrams(&absolute) {
            continue;
        }
        let Ok(guarded) = PathGuard::require_path(workspace, &absolute, AccessKind::Read) else {
            continue;
        };
        let Ok((text, _)) = crate::tool::write_support::read_text_file_with_identity(
            &guarded,
            MAX_CHECKED_FILE_BYTES,
        ) else {
            continue;
        };
        let display = PathGuard::relative_path_from_root(&absolute, workspace.authority_root())
            .filter(|relative| !relative.as_str().is_empty())
            .unwrap_or_else(|| absolute.clone());
        files.push((display.as_str().replace('\\', "/"), absolute, text));
    }
    if files.is_empty() {
        return None;
    }
    let reports = tokio::task::spawn_blocking(move || {
        files
            .iter()
            .filter_map(|(display, path, text)| report_for_text(display, path, text))
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_else(|error| vec![format!("Mermaid check could not run: {error}")]);
    (!reports.is_empty()).then(|| reports.join("\n"))
}

/// Appends the diagram check to a successful `write` or `apply_patch` result.
pub(crate) async fn append_report(result: &mut crate::tool::ToolResult, workspace: &Workspace) {
    if let Some(report) = report_for_changes(workspace, &result.change_summaries).await {
        result.output_text = format!("{}\n\n{report}", result.output_text.trim_end());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_mermaid_fences_like_the_desktop_renderer() {
        let text = "# Title\n\n```mermaid\nflowchart LR\n  A --> B\n```\n\n````Mermaid title\nsequenceDiagram\n```\nA->>B: hi\n````\n\n```ts\nconst a = 1;\n```\n";
        let blocks = markdown_mermaid_blocks(text);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].first_line, 4);
        assert_eq!(blocks[0].source, "flowchart LR\n  A --> B");
        assert!(blocks[0].closed);
        assert_eq!(blocks[1].first_line, 9);
        assert_eq!(blocks[1].source, "sequenceDiagram\n```\nA->>B: hi");
    }

    #[test]
    fn reports_an_unclosed_fence_without_parsing_it() {
        let blocks = markdown_mermaid_blocks("```mermaid\r\nflowchart LR\r\n  A --> B\r\n");
        assert_eq!(
            blocks,
            vec![MermaidBlock {
                first_line: 2,
                source: "flowchart LR\n  A --> B\n".to_string(),
                closed: false,
            }]
        );
        let report = report_for_text(
            "doc.md",
            Utf8Path::new("doc.md"),
            "```mermaid\nflowchart LR\n",
        )
        .expect("report");
        assert!(report.contains("1 of 1 diagram(s) failed"), "{report}");
        assert!(report.contains("no closing fence"), "{report}");
    }

    #[test]
    fn mermaid_parser_accepts_common_diagrams_and_rejects_broken_ones() {
        let results = check_sources(&[
            "flowchart LR\n  A[開始] --> B{判定}\n  B -->|はい| C[完了]",
            "sequenceDiagram\n  participant U as 利用者\n  U->>S: 依頼",
            "stateDiagram-v2\n  [*] --> Idle",
            "erDiagram\n  USER ||--o{ ORDER : places",
            "classDiagram\n  class Repo",
            "pie\n  \"a\": 1",
            "flowchart LR\n  A -->",
            "not a diagram",
        ])
        .expect("checker runs");
        assert!(
            matches!(&results[0], MermaidCheck::Passed { diagram_type } if diagram_type == "flowchart-v2")
        );
        for result in &results[1..6] {
            assert!(matches!(result, MermaidCheck::Passed { .. }), "{result:?}");
        }
        assert!(
            matches!(&results[6], MermaidCheck::Failed { message } if message.starts_with("Parse error on line"))
        );
        assert!(
            matches!(&results[7], MermaidCheck::Failed { message } if message.contains("No diagram type detected"))
        );
    }

    /// Every diagram type must load in QuickJS; a missing global shows up here
    /// as a failure instead of a false "syntax error" for the model.
    #[test]
    fn every_bundled_diagram_type_parses_in_the_embedded_engine() {
        let samples = [
            "gantt\n  title Plan\n  dateFormat YYYY-MM-DD\n  section A\n  Task :a1, 2026-01-01, 3d",
            "journey\n  title Day\n  section Work\n    Write: 5: Me",
            "gitGraph\n  commit\n  branch dev\n  commit",
            "mindmap\n  root\n    child",
            "timeline\n  title History\n  2025 : Start",
            "quadrantChart\n  title Q\n  x-axis Low --> High\n  y-axis Low --> High\n  A: [0.3, 0.6]",
            "requirementDiagram\n  requirement r1 {\n    id: 1\n    text: t\n  }",
            "sankey-beta\n  A,B,10",
            "xychart-beta\n  x-axis [a, b]\n  y-axis 0 --> 10\n  bar [1, 2]",
            "block-beta\n  columns 2\n  a b",
            "packet-beta\n  0-15: \"Source\"",
            "architecture-beta\n  service api(server)[API]",
            "kanban\n  todo[Todo]\n    t1[Task]",
            "C4Context\n  Person(u, \"User\")",
            "info",
            "radar-beta\n  axis a, b, c\n  curve x{1, 2, 3}",
            "treemap-beta\n  \"Root\"\n    \"Leaf\": 10",
        ];
        let results = check_sources(&samples).expect("checker runs");
        for (sample, result) in samples.iter().zip(results) {
            assert!(
                matches!(result, MermaidCheck::Passed { .. }),
                "{sample}: {result:?}"
            );
        }
    }

    #[test]
    fn report_points_at_the_file_line_of_a_parse_error() {
        let text = "# Doc\n\n```mermaid\nflowchart LR\n  A --> B\n```\n\n```mermaid\nflowchart TD\n  A -->\n```\n";
        let report = report_for_text("docs/design.md", Utf8Path::new("docs/design.md"), text)
            .expect("report");
        assert!(
            report.starts_with("Mermaid check for docs/design.md: 1 of 2 diagram(s) failed"),
            "{report}"
        );
        assert!(
            report.contains("Diagram starting at line 9: file line 10: Parse error on line"),
            "{report}"
        );

        let passed = report_for_text(
            "a.md",
            Utf8Path::new("a.md"),
            "```mermaid\ngraph TD\nA-->B\n```",
        )
        .expect("report");
        assert_eq!(passed, "Mermaid check for a.md: 1 diagram(s) parsed.");
        assert_eq!(
            report_for_text("a.md", Utf8Path::new("a.md"), "no diagrams"),
            None
        );
        assert_eq!(
            report_for_text("a.rs", Utf8Path::new("a.rs"), "```mermaid\ngraph TD\n```"),
            None
        );
    }

    #[tokio::test]
    async fn changed_markdown_is_read_back_and_other_files_are_skipped() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = camino::Utf8PathBuf::from_path_buf(temp.path().join("workspace")).expect("utf8");
        std::fs::create_dir_all(root.join("docs")).expect("docs");
        let outside =
            camino::Utf8PathBuf::from_path_buf(temp.path().join("outside.md")).expect("utf8");
        std::fs::write(
            root.join("docs/flow.md"),
            "```mermaid\nflowchart LR\n  A -->\n```\n",
        )
        .expect("md");
        std::fs::write(
            root.join("notes.txt"),
            "```mermaid\nflowchart LR\n  A -->\n```\n",
        )
        .expect("txt");
        std::fs::write(&outside, "```mermaid\nflowchart LR\n  A -->\n```\n").expect("outside");
        let workspace = crate::workspace::WorkspaceDiscovery::discover_fixed_root(
            &root,
            &crate::config::ResolvedConfig::default(),
        )
        .expect("workspace");
        let summary = |path: camino::Utf8PathBuf| ChangeSummary {
            change_id: crate::session::ChangeId::new(),
            kind: crate::session::ChangeKind::Add,
            path_before: None,
            path_after: Some(path),
        };

        let report = report_for_changes(
            &workspace,
            &[
                summary("docs/flow.md".into()),
                summary("notes.txt".into()),
                summary(outside),
            ],
        )
        .await
        .expect("report for the Markdown file");
        assert!(
            report.starts_with("Mermaid check for docs/flow.md: 1 of 1 diagram(s) failed"),
            "{report}"
        );
        assert_eq!(report.matches("Mermaid check for").count(), 1, "{report}");
    }

    #[test]
    fn a_whole_mmd_file_is_one_diagram() {
        let report = report_for_text(
            "flow.mmd",
            Utf8Path::new("flow.mmd"),
            "flowchart LR\n  A --> B\n",
        )
        .expect("report");
        assert_eq!(report, "Mermaid check for flow.mmd: 1 diagram(s) parsed.");
    }
}
