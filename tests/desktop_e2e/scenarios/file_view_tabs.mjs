import { execFile } from "node:child_process";
import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { promisify } from "node:util";

import { waitForObservation } from "../core/deadline.mjs";
import { DesktopE2eError } from "../core/execution.mjs";
import { WebviewInput, assertTrustedProbeSequence } from "../drivers/webview_input.mjs";
import { captureScenarioScreenshot } from "./observations.mjs";
import {
  createProviderChatToolContinuationScenario,
  exactChatToolContinuationLedger,
  exactTurnOwner,
  observeChatToolContinuationSurface,
  terminalSettled,
} from "./provider_chat_tool_continuation.mjs";

const ID = "file-view.tabs-diff-mermaid";
const OWNER = `scenario:${ID}`;
const OUTPUT_MAX_BYTES = 2048;
export const FILE_VIEW_PROMPT = "Fix the broken state diagram in design.md.";
export const FILE_VIEW_DESIGN = [
  "# Design",
  "",
  "```mermaid",
  "flowchart LR",
  "  U[\"User\"] --> A[\"API\"]",
  "```",
  "",
  "```mermaid",
  "stateDiagram-v2",
  "  [*] --> PENDING",
  "  PENDING -->",
  "```",
  "",
].join("\n");
const PATCH = [
  "*** Begin Patch",
  "*** Update File: design.md",
  "@@",
  "   [*] --> PENDING",
  "-  PENDING -->",
  "+  PENDING --> DONE",
  "*** End Patch",
].join("\n");
// One diagram that renders, one that cannot, a link to the edited file and a
// link to a file that does not exist.
export const FILE_VIEW_RESPONSE = [
  "Fixed the state diagram in [design.md](design.md).",
  "",
  "```mermaid",
  "flowchart LR",
  "  S[\"Start\"] --> D[\"Done\"]",
  "```",
  "",
  "```mermaid",
  "flowchart LR",
  "  S[Start] -->",
  "```",
  "",
  "See [missing.md](missing.md) for the API.",
].join("\n");
const RELOADED_LINE = "RELOADED_BY_E2E";

const rows = (projection, kind) => (projection?.transcript_rows ?? []).filter(row => row.row_kind === kind);
const button = (action, value) => ({
  selector: value === undefined ? `button[data-action="${action}"]` : `button[data-action="${action}"][data-value="${value}"]`,
  identity: { tag: "BUTTON", action },
});
const link = value => ({ selector: `a.md-file-link[data-action="open-file-view"][data-value="${value}"]`, identity: { tag: "A", action: "open-file-view" } });

function failure(code, message, evidence) {
  return new DesktopE2eError("product", code, message, evidence);
}

export function fileViewCall() {
  return { prompt: FILE_VIEW_PROMPT, name: "apply_patch", arguments: { patch_text: PATCH },
    outputMarker: "Mermaid check for design.md: 2 diagram(s) parsed.", outputMaxBytes: OUTPUT_MAX_BYTES,
    responseText: FILE_VIEW_RESPONSE };
}

function blockingFailure(surface) {
  return surface?.visible_fatal_count > 0 || surface?.visible_recoverable_error_count > 0
    || surface?.visible_validation_error_count > 0 || surface?.projection?.startup?.status === "failed"
    || ["failed", "cancelled", "incomplete"].includes(surface?.projection?.run_status_key)
    || surface?.projection?.confirmation_visible === true;
}

export function fileViewHeldFailures(sample) {
  const projection = sample?.surface?.projection;
  const failures = [];
  if (!exactChatToolContinuationLedger(sample?.ledger, ["completed", "held"], OUTPUT_MAX_BYTES)) failures.push("ledger-not-held");
  if (projection?.run_status_key !== "running" || projection?.busy !== true || exactTurnOwner(projection, "turn") === null) failures.push("run-not-held");
  if (rows(projection, "assistant").length !== 0) failures.push("assistant-before-release");
  return failures;
}

export function fileViewTerminalFailures(sample) {
  const surface = sample?.surface, projection = surface?.projection;
  const failures = [];
  if (!exactChatToolContinuationLedger(sample?.ledger, ["completed", "completed"], OUTPUT_MAX_BYTES)) failures.push("ledger-not-terminal");
  if (!terminalSettled(surface) || blockingFailure(surface)) failures.push("terminal-not-settled");
  const assistants = rows(projection, "assistant");
  if (assistants.length !== 1 || assistants[0].body !== FILE_VIEW_RESPONSE) failures.push("assistant-not-exact");
  if (!(projection?.transcript_rows ?? []).some(row => (row.file_changes ?? []).some(change => change.path === "design.md"))) failures.push("file-change-row-missing");
  if (rows(projection, "error").length !== 0) failures.push("error-row-present");
  return failures;
}

// Everything the file pane and the answer show, read from the real DOM.
async function observeFileView(cdp) {
  return cdp.evaluate(`(() => {
    const visible = node => { if (!(node instanceof HTMLElement)) return false; const r = node.getBoundingClientRect(), s = getComputedStyle(node);
      return r.width > 0 && r.height > 0 && s.display !== 'none' && s.visibility !== 'hidden'; };
    const pane = document.querySelector('.file-view-pane');
    const scroll = pane?.querySelector('.file-view-scroll');
    const tabs = [...document.querySelectorAll('.pane-tabs [role="tab"]')].map(tab => ({
      label: tab.textContent.trim(), action: tab.dataset.action, value: tab.dataset.value ?? null, selected: tab.getAttribute('aria-selected') === 'true' }));
    const color = selector => { const node = scroll?.querySelector(selector); return node ? getComputedStyle(node).backgroundColor : null; };
    const answer = [...document.querySelectorAll('main.conversation #thread article.message.assistant')].at(-1);
    return {
      pane_visible: visible(pane),
      path: scroll?.dataset.fileViewPath ?? null,
      mode: scroll?.dataset.fileViewMode ?? null,
      tabs,
      output_tab_selected: tabs.some(tab => tab.action === 'show-output-pane' && tab.selected),
      file_tab_count: tabs.filter(tab => tab.action === 'select-file-tab').length,
      diff: { added: [...(scroll?.querySelectorAll('tr.diff-add .diff-text') ?? [])].map(cell => cell.textContent),
        removed: [...(scroll?.querySelectorAll('tr.diff-del .diff-text') ?? [])].map(cell => cell.textContent),
        added_color: color('tr.diff-add'), removed_color: color('tr.diff-del'),
        numbered: [...(scroll?.querySelectorAll('tr.diff-add .diff-new') ?? [])].every(cell => /^\\d+$/.test(cell.textContent)) },
      content_diagrams: { ready: scroll?.querySelectorAll('.md-mermaid[data-mermaid-state="ready"] svg').length ?? 0,
        error: scroll?.querySelectorAll('.md-mermaid[data-mermaid-state="error"]').length ?? 0 },
      content_text: scroll?.innerText ?? '',
      error_message: scroll?.querySelector('.file-view-message.error')?.textContent.trim() ?? null,
    notice_message: scroll?.querySelector('.file-view-message.notice')?.textContent.trim() ?? null,
      answer_diagrams: { ready: answer?.querySelectorAll('.md-mermaid[data-mermaid-state="ready"] svg').length ?? 0,
        error: [...(answer?.querySelectorAll('.md-mermaid[data-mermaid-state="error"] .md-mermaid-error') ?? [])].map(node => node.textContent) },
      change_open_visible: visible(document.querySelector('button[data-action="open-file-changes"][data-value="design.md"]')),
    };
  })()`);
}

async function clickOnce(input, locator, sink, name) {
  const start = (await input.snapshotProbe()).sequence;
  const target = await input.click(locator);
  const probe = assertTrustedProbeSequence(await input.snapshotProbe(start), {
    afterSequence: start,
    expected: [
      { type: "pointerdown", identity: locator.identity, button: 0, buttons: 1 },
      { type: "pointerup", identity: locator.identity, button: 0, buttons: 0 },
      { type: "click", identity: locator.identity, button: 0, buttons: 0 },
    ],
  });
  await sink.record("file-view-trusted-click", { name, target, probe }, { phase: "executing", owner: OWNER });
}

async function expectView(cdp, label, accept, code) {
  try {
    return (await waitForObservation({ label, timeoutMs: 15_000, pollMs: 50, retrySampleErrors: false,
      sample: () => observeFileView(cdp), accept })).value;
  } catch (error) {
    if (error?.code !== "observation-timeout" || error?.evidence?.last_error) throw error;
    throw failure(code, label, error.evidence);
  }
}

const red = value => /^(?:rgba?\(|color\(srgb )([\d.]+)[, ]+([\d.]+)[, ]+([\d.]+)/.exec(value ?? "")?.slice(1).map(Number) ?? null;
const reddish = value => { const c = red(value); return c !== null && c[0] > c[1] && c[0] > c[2]; };
const greenish = value => { const c = red(value); return c !== null && c[1] > c[0] && c[1] > c[2]; };

export function changesViewReady(view) {
  return view?.pane_visible === true && view.path === "design.md" && view.mode === "changes"
    && view.diff.removed.join("|") === "  PENDING -->" && view.diff.added.join("|") === "  PENDING --> DONE"
    && view.diff.numbered === true && reddish(view.diff.removed_color) && greenish(view.diff.added_color)
    && view.tabs.some(tab => tab.action === "select-file-tab" && tab.value === "design.md" && tab.selected);
}

export function contentViewReady(view, { reloaded = false } = {}) {
  return view?.pane_visible === true && view.path === "design.md" && view.mode === "content"
    && view.content_diagrams.ready === 2 && view.content_diagrams.error === 0
    && view.content_text.includes(RELOADED_LINE) === reloaded;
}

async function exercise({ context, cdp, sink }) {
  const input = new WebviewInput(cdp, { probeId: "file-view-tabs" });
  let primaryError = null;
  try {
    await input.installProbe();
    // H10 answer: the broken diagram explains itself, the valid one renders. The
    // change row follows once the window shows the finished turn.
    const answer = await expectView(cdp, "answer renders one diagram, explains the broken one and lists the change",
      view => view.answer_diagrams.ready === 1 && view.answer_diagrams.error.length === 1
        && view.answer_diagrams.error[0].startsWith("Mermaidの図を表示できません。") && view.change_open_visible, "file-view-answer-diagrams");
    await sink.record("file-view-answer", answer.answer_diagrams, { phase: "executing", owner: OWNER });
    await captureScenarioScreenshot({ cdp, sink, name: "file-view-answer", owner: OWNER });

    // H11: the change row opens the Changes tab with red and green lines.
    await clickOnce(input, button("open-file-changes", "design.md"), sink, "open-file-changes");
    const changes = await expectView(cdp, "Changes tab shows the patch", changesViewReady, "file-view-changes-mismatch");
    await sink.record("file-view-changes", changes, { phase: "executing", owner: OWNER });
    await captureScenarioScreenshot({ cdp, sink, name: "file-view-changes", owner: OWNER });

    // H12 / H13: switch between content and changes of the same file.
    await clickOnce(input, button("show-file-content", "design.md"), sink, "show-file-content");
    await expectView(cdp, "Content shows both diagrams rendered", view => contentViewReady(view), "file-view-content-mismatch");
    await captureScenarioScreenshot({ cdp, sink, name: "file-view-content", owner: OWNER });
    await clickOnce(input, button("show-file-changes", "design.md"), sink, "show-file-changes");
    await expectView(cdp, "Changes come back for the same file", changesViewReady, "file-view-changes-return");
    await clickOnce(input, button("show-file-content", "design.md"), sink, "show-file-content-again");
    await expectView(cdp, "Content is shown again", view => contentViewReady(view), "file-view-content-return");

    // H14: a change on disk appears after reload, in the same tab.
    const file = path.join(context.paths.workspace, "design.md");
    await writeFile(file, `${await readFile(file, "utf8")}\n${RELOADED_LINE}\n`);
    await clickOnce(input, button("reload-file-view", "design.md"), sink, "reload-file-view");
    const reloaded = await expectView(cdp, "Reload shows the new line in the same tab",
      view => contentViewReady(view, { reloaded: true }) && view.file_tab_count === 1, "file-view-reload-mismatch");
    await sink.record("file-view-reloaded", { path: reloaded.path, tabs: reloaded.tabs }, { phase: "executing", owner: OWNER });

    // H10 links: a link to a missing file opens a tab that says so.
    await clickOnce(input, link("missing.md"), sink, "open-missing-link");
    const missing = await expectView(cdp, "Missing link opens a not-found tab",
      // A missing file is a notice in the tab, not a load error.
    view => view.path === "missing.md" && view.file_tab_count === 2 && view.error_message === null
      && /ファイルが見つかりません/.test(view.notice_message ?? ""),
      "file-view-missing-mismatch");
    await sink.record("file-view-missing", { notice: missing.notice_message, tabs: missing.tabs }, { phase: "executing", owner: OWNER });
    await captureScenarioScreenshot({ cdp, sink, name: "file-view-missing", owner: OWNER });

    // H15: selecting a tab shows that file only.
    await clickOnce(input, button("select-file-tab", "design.md"), sink, "select-file-tab");
    await expectView(cdp, "Selecting the first tab shows design.md", view => view.path === "design.md" && view.file_tab_count === 2, "file-view-select-mismatch");
    // The link to the open file reuses its tab.
    await clickOnce(input, link("design.md"), sink, "open-design-link");
    await expectView(cdp, "Link to an open file keeps two tabs", view => view.path === "design.md" && view.file_tab_count === 2, "file-view-link-duplicate");

    // H16: closing tabs one by one; the last one returns to Output.
    await clickOnce(input, button("close-file-tab", "missing.md"), sink, "close-missing-tab");
    await expectView(cdp, "Closing one tab keeps the other", view => view.file_tab_count === 1 && view.path === "design.md", "file-view-close-one");
    await clickOnce(input, button("close-file-tab", "design.md"), sink, "close-last-tab");
    const closed = await expectView(cdp, "Closing the last file tab returns to Output",
      view => view.file_tab_count === 0 && view.path === null, "file-view-close-last");
    await sink.record("file-view-closed", { tabs: closed.tabs }, { phase: "executing", owner: OWNER });
    await captureScenarioScreenshot({ cdp, sink, name: "file-view-closed", owner: OWNER });
  } catch (error) {
    primaryError = error;
    throw error;
  } finally {
    try { await input.cleanup(); } catch (error) { if (primaryError === null) throw error; }
  }
}

export function createFileViewTabsScenario() {
  return createProviderChatToolContinuationScenario({ profile: {
    id: ID, owner: OWNER, prompt: FILE_VIEW_PROMPT,
    call: fileViewCall,
    sentinelName: "design.md", sentinelText: FILE_VIEW_DESIGN,
    blockingFailure, heldFailures: fileViewHeldFailures,
    terminalFailures: sample => fileViewTerminalFailures(sample),
    async afterTerminal({ context, cdp, sink }) {
      await exercise({ context, cdp, sink });
    },
    prepareWorkspace: prepareStandaloneWorkspace,
  } });
}

// The workspace sits inside the checkout's folders. A git repository of its own
// makes it the project root, so relative links resolve inside the workspace.
export async function prepareStandaloneWorkspace(context) {
  await promisify(execFile)("git", ["init", "--quiet", context.paths.workspace], { windowsHide: true });
}
