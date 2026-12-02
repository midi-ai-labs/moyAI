import assert from "node:assert/strict";
import test from "node:test";

import { renderMarkdown, workspaceFileLinkPath } from "../src/markdown.ts";
import {
  beginFileViewLoad,
  closeFileViewTab,
  createFileViewUiState,
  failFileViewLoad,
  finishFileViewLoad,
  MAX_FILE_VIEW_TABS,
  reconcileFileViewOwner,
  type DesktopFileView,
} from "../src/file_view_state.ts";
import { mermaidSvgWidth } from "../src/mermaid_render.ts";
import { renderFileViewPane, renderUnifiedDiff } from "../src/render_file_view.ts";
import { renderPaneTabs } from "../src/render_pane_tabs.ts";

import {
  closePaneTab,
  createUiLocalState,
  openAgentPane,
  openSideChatPane,
  reconcileAgentPaneState,
  showOutputPane,
} from "../src/ui_state.ts";

const NO_PANE_TABS = { sideChat: false, agents: false };
const withFiles = (fileView: Parameters<typeof renderPaneTabs>[0]["fileView"]) => ({ fileView, paneTabs: NO_PANE_TABS });

const owner = (sessionId: string | null = "s1", workspacePath = "C:/work") => ({
  workspace_path: workspacePath,
  draft_target: { sessionId } as never,
  side_chat: { owner_session_id: null } as never,
});

function view(path: string, overrides: Partial<DesktopFileView> = {}): DesktopFileView {
  return {
    path,
    status: "text",
    message: "",
    text: "line one\nline two\n",
    encoding: "utf-8",
    size_bytes: 18,
    changes: [],
    changed_after_latest_change: false,
    omitted_change_count: 0,
    ...overrides,
  };
}

test("closed mermaid blocks become diagrams and unclosed ones stay code", () => {
  const closed = renderMarkdown("Intro\n\n```mermaid\nflowchart LR\n  A --> B\n```\n");
  assert.match(closed, /<figure class="md-mermaid" data-mermaid-key="m\d+" data-mermaid-state="pending"/);
  assert.match(closed, /flowchart LR\n  A --&gt; B/);

  const streaming = renderMarkdown("```mermaid\nflowchart LR\n  A --> B");
  assert.doesNotMatch(streaming, /md-mermaid/);
  assert.match(streaming, /<pre class="md-code"><code>flowchart LR/);

  const other = renderMarkdown("```ts\nconst a = 1;\n```");
  assert.doesNotMatch(other, /md-mermaid/);

  const sameSource = renderMarkdown("```Mermaid title\nflowchart LR\n  A --> B\n```");
  assert.equal(
    sameSource.match(/data-mermaid-key="(m\d+)"/)?.[1],
    closed.match(/data-mermaid-key="(m\d+)"/)?.[1],
    "the same diagram source reuses one cache key",
  );
});

test("a drawn diagram reports its width so wide diagrams can scroll instead of shrinking", () => {
  assert.equal(mermaidSvgWidth('<svg id="a" width="100%" style="max-width: 1798px;" viewBox="-8 -8 1797.5 459"><g/></svg>'), 1798);
  assert.equal(mermaidSvgWidth('<svg viewBox="0,0,640,200"><svg viewBox="0 0 9 9"/></svg>'), 640);
  assert.equal(mermaidSvgWidth("<svg><g/></svg>"), null);
  assert.equal(mermaidSvgWidth('<svg viewBox="0 0 0 10"></svg>'), null);
});
test("relative links open file tabs; web links and schemes keep their behavior", () => {
  const html = renderMarkdown("[設計](docs/design.md) [外部](https://example.com) [危険](javascript:alert(1))", {
    linkBase: "",
  });
  assert.match(html, /<a href="#" class="md-file-link" data-action="open-file-view" data-value="docs\/design\.md"/);
  assert.match(html, /<a href="https:\/\/example\.com" data-markdown-web-link/);
  assert.doesNotMatch(html, /javascript:/);

  assert.equal(workspaceFileLinkPath("../api/spec.md#section", "docs/design"), "docs/api/spec.md");
  assert.equal(workspaceFileLinkPath("./img%20one.png", "docs"), "docs/img one.png");
  assert.equal(workspaceFileLinkPath("src/main.rs:42", ""), "src/main.rs");
  assert.equal(workspaceFileLinkPath("../../outside.md", "docs"), "../outside.md");
  assert.equal(workspaceFileLinkPath("C:\\work\\a.md", ""), "C:/work/a.md");
  assert.equal(workspaceFileLinkPath("mailto:a@example.com", ""), null);
  assert.equal(workspaceFileLinkPath("#heading", ""), null);
  assert.equal(workspaceFileLinkPath("//host/share", ""), null);
});

test("unified diffs show removed lines red, added lines green, with line numbers", () => {
  const html = renderUnifiedDiff([
    "--- docs/a.md",
    "+++ docs/a.md",
    "@@ -1,3 +1,3 @@",
    " keep",
    "-old <b>",
    "+new",
    " tail",
    "\\ No newline at end of file",
  ].join("\n"));
  assert.doesNotMatch(html, /docs\/a\.md/, "file headers are omitted");
  assert.match(html, /<tr class="diff-context"><td class="diff-old">1<\/td><td class="diff-new">1<\/td>/);
  assert.match(html, /<tr class="diff-del"><td class="diff-old">2<\/td><td class="diff-new"><\/td><td class="diff-sign" aria-label="削除">-<\/td><td class="diff-text">old &lt;b&gt;<\/td>/);
  assert.match(html, /<tr class="diff-add"><td class="diff-old"><\/td><td class="diff-new">2<\/td>/);
  assert.match(html, /<tr class="diff-context"><td class="diff-old">3<\/td><td class="diff-new">3<\/td>/);
  assert.match(html, /diff-meta/);
  assert.match(renderUnifiedDiff(""), /内容の変更はありません/);
});

test("only the latest load of the same chat and tab is shown", () => {
  const fileView = createFileViewUiState();
  const first = beginFileViewLoad(fileView, owner(), ".\\docs\\a.md", "content")!;
  assert.equal(first.path, "docs/a.md");
  const second = beginFileViewLoad(fileView, owner(), "docs/a.md", "changes")!;

  assert.equal(finishFileViewLoad(fileView, first, view("docs/a.md")), false, "a superseded answer is ignored");
  assert.equal(fileView.tabs[0].status, "loading");
  assert.equal(fileView.tabs[0].mode, "changes");
  assert.equal(finishFileViewLoad(fileView, second, view("docs/a.md")), true);
  assert.equal(fileView.tabs[0].status, "ready");

  const third = beginFileViewLoad(fileView, owner(), "docs/a.md", null)!;
  assert.equal(fileView.tabs[0].mode, "changes", "reload keeps the mode");
  assert.ok(fileView.tabs[0].view, "reload keeps the previous content while loading");
  reconcileFileViewOwner(fileView, owner("s2"));
  assert.equal(fileView.tabs.length, 0, "another chat closes the tabs");
  assert.equal(failFileViewLoad(fileView, third, "late"), false, "a late answer for the old chat is ignored");
});

test("an answer for a different path is shown as an error", () => {
  const fileView = createFileViewUiState();
  const request = beginFileViewLoad(fileView, owner(), "a.md", "content")!;
  assert.equal(finishFileViewLoad(fileView, request, view("b.md")), true);
  assert.equal(fileView.tabs[0].status, "error");
});

test("tabs are limited and closing moves to a neighbouring tab", () => {
  const fileView = createFileViewUiState();
  for (let index = 0; index <= MAX_FILE_VIEW_TABS; index += 1) {
    beginFileViewLoad(fileView, owner(), `f${index}.txt`, "content");
  }
  assert.equal(fileView.tabs.length, MAX_FILE_VIEW_TABS);
  assert.equal(fileView.tabs[0].path, "f1.txt", "the oldest tab closed");
  assert.equal(fileView.activePath, `f${MAX_FILE_VIEW_TABS}.txt`);
  assert.equal(closeFileViewTab(fileView, `f${MAX_FILE_VIEW_TABS}.txt`), `f${MAX_FILE_VIEW_TABS - 1}.txt`);
  while (fileView.tabs.length > 0) closeFileViewTab(fileView, fileView.tabs[0].path);
  assert.equal(fileView.activePath, null);
});

test("the file pane renders Markdown, numbered text, changes and notices", () => {
  const markdownTab = {
    path: "docs/plan.md",
    mode: "content" as const,
    status: "ready" as const,
    error: "",
    generation: 1,
    view: view("docs/plan.md", { text: "# Plan\n\nSee [api](../api.md).\n\n```mermaid\ngraph TD\nA-->B\n```\n" }),
  };
  const pane = renderFileViewPane(withFiles({ tabs: [markdownTab], activePath: "docs/plan.md" }), "");
  assert.match(pane, /data-pane-mode="file"/);
  assert.match(pane, /class="markdown-body file-markdown"/);
  assert.match(pane, /data-value="api\.md"/, "links resolve from the file's folder");
  assert.match(pane, /md-mermaid/);

  const codeTab = { ...markdownTab, path: "src/a.rs", view: view("src/a.rs", { text: "fn main() {}\n<x>\n" }) };
  const code = renderFileViewPane(withFiles({ tabs: [codeTab], activePath: "src/a.rs" }), "");
  assert.match(code, /<ol class="file-lines"><li><code>fn main\(\) \{\}<\/code><\/li><li><code>&lt;x&gt;<\/code><\/li><\/ol>/);

  const changesTab = {
    ...markdownTab,
    mode: "changes" as const,
    view: view("docs/plan.md", {
      changed_after_latest_change: true,
      changes: [{ kind: "update", action: "更新", created_at_ms: 0, diff_text: "@@ -1 +1 @@\n-a\n+b\n", diff_truncated: true }],
    }),
  };
  const changes = renderFileViewPane(withFiles({ tabs: [changesTab], activePath: "docs/plan.md" }), "");
  assert.match(changes, /変更 1/);
  assert.match(changes, /最後の変更の後に、ファイルが変更されています/);
  assert.match(changes, /diff-add/);
  assert.match(changes, /途中までを表示しています/);

  const empty = renderFileViewPane(withFiles({ tabs: [{ ...changesTab, view: view("docs/plan.md") }], activePath: "docs/plan.md" }), "");
  assert.match(empty, /このファイルの変更は記録されていません/);

  const denied = renderFileViewPane(withFiles({
    tabs: [{ ...markdownTab, view: view("../x", { status: "unavailable", text: null, message: "表示できません。" }) }],
    activePath: "docs/plan.md",
  }), "");
  assert.match(denied, /表示できません。/);
  assert.doesNotMatch(denied, /file-lines|markdown-body/);
});

test("the tab strip lists Output, Sub Agents, Side Chat and each file", () => {
  assert.equal(renderPaneTabs(withFiles({ tabs: [], activePath: null }), "output"), "", "Output alone needs no strip");
  const files = {
    tabs: [{ path: "docs/a.md", mode: "content" as const, status: "ready" as const, view: null, error: "", generation: 1 }],
    activePath: "docs/a.md",
  };
  const strip = renderPaneTabs({ fileView: files, paneTabs: { sideChat: true, agents: true } }, "side_chat");
  const order = [...strip.matchAll(/role="tab" aria-selected="(true|false)" data-action="([a-z-]+)"/g)]
    .map((match) => `${match[2]}:${match[1]}`);
  assert.deepEqual(order, [
    "show-output-pane:false",
    "show-agent-pane:false",
    "show-side-chat-pane:true",
    "select-file-tab:false",
  ]);
  assert.match(strip, /data-action="show-agent-pane" data-value="" data-focus-key="agents-pane-tab">サブエージェント</);
  assert.match(strip, /data-action="close-pane-tab" data-value="agents"/);
  assert.match(strip, /data-action="close-pane-tab" data-value="side_chat" title="サイドチャットのタブを閉じる（会話と下書きは残ります）"/);
  assert.match(strip, /data-action="select-file-tab" data-value="docs\/a\.md" title="docs\/a\.md">a\.md</);
  assert.match(strip, /data-action="close-file-tab" data-value="docs\/a\.md"/);

  const unavailable = renderPaneTabs({ fileView: files, paneTabs: { sideChat: true, agents: false } }, "output", {
    sideChatAvailable: false,
  });
  assert.match(unavailable, /data-action="show-side-chat-pane" disabled/);
  assert.doesNotMatch(unavailable, /show-agent-pane/);
});

test("Side Chat and Sub Agent tabs stay open until closed or the chat changes", () => {
  const ui = createUiLocalState();
  const rows = [{ agent_path: "/root/a", started_order: 1 }] as never;
  const state = { ...owner(), agent_activity_rows: rows } as never;
  reconcileAgentPaneState(ui, state);

  assert.equal(openSideChatPane(ui, owner() as never), true);
  assert.deepEqual(ui.paneTabs, { sideChat: true, agents: false });
  assert.equal(openAgentPane(ui, state, ""), true);
  assert.deepEqual(ui.paneTabs, { sideChat: true, agents: true });
  assert.equal(ui.artifactPaneMode, "agents");

  showOutputPane(ui);
  assert.deepEqual(ui.paneTabs, { sideChat: true, agents: true }, "switching to Output keeps both tabs");

  ui.artifactPaneMode = "side_chat";
  assert.equal(closePaneTab(ui, "side_chat"), true);
  assert.equal(ui.artifactPaneMode, "output", "closing the shown tab returns to Output");
  assert.equal(closePaneTab(ui, "side_chat"), false);
  assert.equal(closePaneTab(ui, "agents"), true);
  assert.equal(ui.artifactPaneMode, "output");

  openAgentPane(ui, state, "");
  reconcileAgentPaneState(ui, { ...owner(), agent_activity_rows: [] } as never);
  assert.equal(ui.paneTabs.agents, false, "no Sub Agents left closes their tab");

  openSideChatPane(ui, owner() as never);
  reconcileAgentPaneState(ui, { ...owner("s2"), agent_activity_rows: rows } as never);
  assert.deepEqual(ui.paneTabs, { sideChat: false, agents: false }, "another chat closes both tabs");
});
