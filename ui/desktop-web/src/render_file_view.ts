import { renderMarkdown } from "./markdown.ts";
import { renderMermaidBlock } from "./mermaid_render.ts";
import { escapeHtml } from "./utils.ts";
import { renderPaneTabs, type PaneTabsPresentation } from "./render_pane_tabs.ts";
import type {
  DesktopFileView,
  DesktopFileViewChange,
  FileViewTab,
} from "./file_view_state.ts";

function fileLabel(path: string): string {
  return path.split("/").filter(Boolean).at(-1) ?? path;
}

function extension(path: string): string {
  const name = fileLabel(path).toLowerCase();
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot + 1) : "";
}

function folderOf(path: string): string {
  const slash = path.lastIndexOf("/");
  return slash > 0 ? path.slice(0, slash) : "";
}

export function renderFileViewPane(
  tabs: PaneTabsPresentation,
  paneActions: string,
  sideChatAvailable = true,
): string {
  const presentation = tabs.fileView;
  const tab = presentation.tabs.find((candidate) => candidate.path === presentation.activePath) ?? null;
  if (!tab) return "";
  return `
    <aside class="ui artifact-pane file-view-pane" data-pane-mode="file" aria-labelledby="file-view-heading">
      <div class="pane-title">
        <h2 id="file-view-heading">ファイル</h2>
        <div class="pane-actions">${paneActions}</div>
      </div>
      ${renderPaneTabs(tabs, "file", { sideChatAvailable })}
      ${renderFileToolbar(tab)}
      <div class="file-view-scroll" data-file-view-path="${escapeHtml(tab.path)}" data-file-view-mode="${tab.mode}" data-focus-key="file-view-content" role="region" aria-label="${escapeHtml(`${tab.path} の${tab.mode === "changes" ? "変更" : "内容"}`)}" tabindex="0">
        ${renderFileViewBody(tab)}
      </div>
    </aside>
  `;
}

function renderFileToolbar(tab: FileViewTab): string {
  const changeCount = tab.view?.changes.length ?? 0;
  const modeButton = (mode: "content" | "changes", label: string, action: string) => `
    <button type="button" class="segment${tab.mode === mode ? " active" : ""}" aria-pressed="${tab.mode === mode}" data-action="${action}" data-value="${escapeHtml(tab.path)}">${label}</button>`;
  const details = [
    tab.view?.encoding && tab.view.encoding !== "utf-8" ? tab.view.encoding : "",
    tab.view?.size_bytes !== null && tab.view?.size_bytes !== undefined ? formatSize(tab.view.size_bytes) : "",
  ].filter(Boolean).join(" · ");
  return `
    <div class="file-view-toolbar">
      <div class="file-view-path" title="${escapeHtml(tab.path)}"><strong>${escapeHtml(fileLabel(tab.path))}</strong><small>${escapeHtml(tab.path)}${details ? ` · ${escapeHtml(details)}` : ""}</small></div>
      <div class="file-view-modes" role="group" aria-label="表示する内容">
        ${modeButton("content", "内容", "show-file-content")}
        ${modeButton("changes", changeCount > 0 ? `変更 ${changeCount}` : "変更", "show-file-changes")}
      </div>
      <button type="button" class="compact-button" data-action="reload-file-view" data-value="${escapeHtml(tab.path)}" ${tab.status === "loading" ? "disabled" : ""}>${tab.status === "loading" ? "読み込み中…" : "再読み込み"}</button>
    </div>`;
}

function renderFileViewBody(tab: FileViewTab): string {
  if (tab.status === "error") {
    return `<p class="file-view-message error" role="alert">${escapeHtml(tab.error)}</p>`;
  }
  const view = tab.view;
  if (!view) return `<p class="file-view-message">読み込んでいます…</p>`;
  return tab.mode === "changes" ? renderChanges(view) : renderContent(view);
}

function renderContent(view: DesktopFileView): string {
  const message = view.message
    ? `<p class="file-view-message${view.status === "text" ? "" : " notice"}">${escapeHtml(view.message)}</p>`
    : "";
  if (view.status !== "text" || view.text === null) return message;
  const kind = extension(view.path);
  if (kind === "md" || kind === "markdown") {
    return `${message}<div class="markdown-body file-markdown">${renderMarkdown(view.text, { linkBase: folderOf(view.path) })}</div>`;
  }
  if (kind === "mmd" || kind === "mermaid") {
    return `${message}<div class="markdown-body file-markdown">${renderMermaidBlock(view.text.replace(/\r\n/g, "\n").trimEnd())}</div>`;
  }
  return `${message}${renderNumberedText(view.text)}`;
}

function renderNumberedText(text: string): string {
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  if (lines.length > 1 && lines.at(-1) === "") lines.pop();
  return `<ol class="file-lines">${lines.map((line) => `<li><code>${line ? escapeHtml(line) : " "}</code></li>`).join("")}</ol>`;
}

function renderChanges(view: DesktopFileView): string {
  const notices: string[] = [];
  if (view.message) notices.push(view.message);
  if (view.changed_after_latest_change) {
    notices.push("このチャットの最後の変更の後に、ファイルが変更されています。下の変更は、以前の内容に対するものです。");
  }
  const noticeMarkup = notices.map((notice) => `<p class="file-view-message notice">${escapeHtml(notice)}</p>`).join("");
  if (view.changes.length === 0) {
    return `${noticeMarkup}<p class="file-view-message">このチャットでは、このファイルの変更は記録されていません。</p>`;
  }
  const omitted = view.omitted_change_count > 0
    ? `<p class="file-view-message">古い変更 ${view.omitted_change_count} 件は表示していません。</p>`
    : "";
  return `${noticeMarkup}${view.changes.map(renderChange).join("")}${omitted}`;
}

function renderChange(change: DesktopFileViewChange): string {
  const time = new Date(change.created_at_ms).toLocaleString("ja-JP", {
    month: "numeric",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
  return `
    <section class="file-change" aria-label="${escapeHtml(`${change.action} ${time}`)}">
      <h3><span class="file-change-action" data-change-kind="${escapeHtml(change.kind)}">${escapeHtml(change.action)}</span><time>${escapeHtml(time)}</time></h3>
      ${renderUnifiedDiff(change.diff_text)}
      ${change.diff_truncated ? '<p class="file-view-message">差分が長いため、途中までを表示しています。</p>' : ""}
    </section>`;
}

/**
 * Renders a unified diff with old and new line numbers. Removed lines are red
 * and added lines green; file header lines are omitted because the tab already
 * names the file.
 */
export function renderUnifiedDiff(diff: string): string {
  const rows: string[] = [];
  let oldLine = 0;
  let newLine = 0;
  let inHunk = false;
  for (const line of diff.replace(/\r\n/g, "\n").split("\n")) {
    const hunk = line.match(/^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@(.*)$/);
    if (hunk) {
      oldLine = Number(hunk[1]);
      newLine = Number(hunk[2]);
      inHunk = true;
      rows.push(`<tr class="diff-hunk"><td colspan="4">${escapeHtml(line)}</td></tr>`);
      continue;
    }
    if (!inHunk) continue;
    const sign = line[0];
    const text = escapeHtml(line.slice(1)) || " ";
    if (sign === "+") {
      rows.push(`<tr class="diff-add"><td class="diff-old"></td><td class="diff-new">${newLine++}</td><td class="diff-sign" aria-label="追加">+</td><td class="diff-text">${text}</td></tr>`);
    } else if (sign === "-") {
      rows.push(`<tr class="diff-del"><td class="diff-old">${oldLine++}</td><td class="diff-new"></td><td class="diff-sign" aria-label="削除">-</td><td class="diff-text">${text}</td></tr>`);
    } else if (sign === " ") {
      rows.push(`<tr class="diff-context"><td class="diff-old">${oldLine++}</td><td class="diff-new">${newLine++}</td><td class="diff-sign"></td><td class="diff-text">${text}</td></tr>`);
    } else if (sign === "\\") {
      rows.push(`<tr class="diff-meta"><td colspan="4">${escapeHtml(line)}</td></tr>`);
    }
  }
  if (rows.length === 0) return '<p class="file-view-message">内容の変更はありません。</p>';
  return `<table class="file-diff"><tbody>${rows.join("")}</tbody></table>`;
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
