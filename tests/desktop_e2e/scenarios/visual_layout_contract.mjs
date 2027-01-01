import { waitForObservation } from "../core/deadline.mjs";
import { DesktopE2eError } from "../core/execution.mjs";
import { WebviewInput } from "../drivers/webview_input.mjs";
import { captureScenarioScreenshot } from "./observations.mjs";
import {
  acquireInteractiveShell,
  prepareShellBaseline,
  quiesceShellBaseline,
  requestGracefulExit,
} from "./shell_baseline.mjs";

// What users see of the stylesheet, measured in the real WebView: motion,
// state shapes, wrapping and narrow layouts. Markup that needs product state
// (agents, setup buttons) is placed in a probe container outside the app root;
// these checks are about the cascade, not about reaching the controls.
const ID = "visual.layout-contract";
const OWNER = `scenario:${ID}`;
const PROBE_ID = "e2e-style-probe";
const LONG = "agent_" + "x".repeat(160);
const TOGGLE = { selector: ".topbar .output-toggle", identity: { tag: "BUTTON", action: "toggle-artifact-pane" } };

const PROBE_MARKUP = `
  <div class="nav-row-wrap selected" data-probe="selected-row"><span class="task-activity-indicator" data-task-activity="running" data-probe="selected-running"></span></div>
  <div class="nav-row-wrap" data-probe="background-row"><span class="task-activity-indicator" data-task-activity="running" data-probe="background-running"></span></div>
  <div class="nav-row-wrap selected"><span class="task-activity-indicator" data-task-activity="finalizing" data-probe="finalizing"></span></div>
  <div class="nav-row-wrap selected"><span class="task-activity-indicator" data-task-activity="attention" data-probe="attention"></span></div>
  <div class="ui-error-notice" hidden data-probe="hidden-notice">hidden</div>
  <div style="width:240px"><div class="agent-inspector-list"><div class="sub-agent-list-card"><div class="agent-job-copy"><strong data-probe="list-name">${LONG}</strong></div></div></div></div>
  <div style="width:240px"><div class="agent-pane-identity"><strong data-probe="detail-name">${LONG}</strong></div></div>
  <div style="width:240px"><div class="sub-agent-list-card"><div class="agent-job-copy"><strong data-probe="compact-name">${LONG}</strong></div></div></div>
  <div style="width:260px"><div class="agent-execution-scroll" data-probe="execution"><article class="message"><div class="markdown-body"><p data-probe="execution-text">${LONG}</p><pre data-probe="execution-pre"><code>${LONG}</code></pre></div></article></div></div>
  <div style="width:300px" data-probe="agent-title-box"><div class="agent-pane-title"><button class="pin">‹</button><h2>${LONG}</h2><div class="pane-actions" data-probe="agent-title-actions"><button>×</button></div></div></div>
  <div><button class="send" data-probe="icon-send">送</button><button class="send wide-send" data-probe="wide-send">変更を保存して送信</button></div>`;

async function measure(cdp) {
  return cdp.evaluate(`(() => {
    let box = document.getElementById(${JSON.stringify(PROBE_ID)});
    if (!box) {
      box = document.createElement('div');
      box.id = ${JSON.stringify(PROBE_ID)};
      box.style.cssText = 'position:fixed;left:0;top:0;width:640px;opacity:0;pointer-events:none;z-index:-1';
      box.innerHTML = ${JSON.stringify(PROBE_MARKUP)};
      document.body.appendChild(box);
    }
    const node = name => box.querySelector('[data-probe="' + name + '"]');
    const style = name => getComputedStyle(node(name));
    const shape = name => { const s = style(name); return [s.borderRadius, s.borderStyle, s.transform].join('|'); };
    const fits = name => { const n = node(name); return n.scrollWidth <= n.clientWidth + 1; };
    const lines = name => { const n = node(name); const h = parseFloat(getComputedStyle(n).lineHeight) || 16; return Math.round(n.getBoundingClientRect().height / h); };
    const inside = (inner, outer) => { const a = node(inner).getBoundingClientRect(), b = node(outer).getBoundingClientRect(); return a.right <= b.right + 1 && a.left >= b.left - 1; };
    const seconds = value => Math.max(...value.split(',').map(part => part.trim().endsWith('ms') ? parseFloat(part) / 1000 : parseFloat(part)));
    return {
      motion: {
        selected_running: style('selected-running').animationName,
        background_running: style('background-running').animationName,
        finalizing: style('finalizing').animationName,
        attention_iterations: style('attention').animationIterationCount,
        button_transition_s: seconds(getComputedStyle(node('wide-send')).transitionDuration),
      },
      shapes: [shape('selected-running'), shape('finalizing'), shape('attention')],
      forced_color_adjust: style('selected-running').forcedColorAdjust,
      hidden_notice_display: style('hidden-notice').display,
      wraps: {
        list_name_fits: fits('list-name'), list_name_lines: lines('list-name'),
        detail_name_fits: fits('detail-name'), detail_name_lines: lines('detail-name'),
        compact_name_lines: lines('compact-name'), compact_name_overflow: style('compact-name').textOverflow,
        execution_text_fits: fits('execution-text') && node('execution').scrollWidth <= node('execution').clientWidth + 1,
        execution_pre_scrolls: style('execution-pre').overflowX === 'auto' && inside('execution-pre', 'execution'),
        agent_actions_inside: inside('agent-title-actions', 'agent-title-box'),
      },
      send: { wide_fits: fits('wide-send'), wide_wider_than_icon: node('wide-send').getBoundingClientRect().width > node('icon-send').getBoundingClientRect().width },
    };
  })()`);
}

async function layout(cdp) {
  return cdp.evaluate(`(() => {
    const toggle = document.querySelector('.topbar .output-toggle');
    const frame = document.querySelector('.app-frame');
    const composer = document.querySelector('.composer');
    const pane = document.querySelector('.artifact-pane');
    const rect = node => node ? node.getBoundingClientRect().toJSON() : null;
    return { width: innerWidth, toggle_display: toggle ? getComputedStyle(toggle).display : null,
      collapsed: frame?.classList.contains('artifact-collapsed') ?? null, composer: rect(composer), pane: rect(pane) };
  })()`);
}

async function waitForDrawer(cdp, collapsed) {
  const label = collapsed ? "drawer closed" : "drawer visible";
  try {
    return (await waitForObservation({
      label, timeoutMs: 5000, pollMs: 60, sample: () => layout(cdp), retrySampleErrors: false,
      accept: value => value.collapsed === collapsed && value.composer?.width > 0
        && (collapsed ? !value.pane || value.pane.width === 0 : value.pane?.width > 0),
    })).value;
  } catch (error) {
    if (error.code !== "observation-timeout") throw error;
    throw fail(collapsed ? "drawer-not-closed" : "drawer-not-open", error.evidence);
  }
}

const draft = "選択中の下書き";

export function draftPreserved(sample) {
  return sample.same_node === true && sample.focused === true && sample.text === draft
    && sample.start === draft.length - 1 && sample.end === draft.length;
}

export function paletteFailures(sample, scheme) {
  const failures = [];
  if (!sample.matches) failures.push("scheme-not-applied");
  if (!draftPreserved(sample)) failures.push("draft-or-selection-lost");
  for (const name of ["prompt", "send", "settings", "output"]) {
    const pair = sample.pairs[name];
    if (!pair || !pair.every(Number.isFinite) || pair.length !== 2) {
      failures.push(name + "-not-painted");
      continue;
    }
    const [text, surface] = pair;
    if ((Math.max(text, surface) + 0.05) / (Math.min(text, surface) + 0.05) < 4.5)
      failures.push(name + "-contrast");
    const darkText = name === "send" ? scheme === "dark" : scheme === "light";
    if ((text < surface) !== darkText) failures.push(name + "-scheme");
  }
  return failures;
}

async function checkSchemes(input, cdp, sink) {
  const target = { selector: "section.composer #prompt", identity: { tag: "TEXTAREA", id: "prompt" } };
  await input.click(target);
  await input.insertText(target, draft);
  await input.keyDown("Shift");
  try { await input.pressKey("ArrowLeft"); } finally { await input.keyUp("Shift"); }
  // Keep the original reference on our own temporary probe, outside the app.
  const before = await cdp.evaluate(`(() => {
    const prompt = document.querySelector("#prompt");
    document.getElementById(${JSON.stringify(PROBE_ID)}).editor = prompt;
    return { same_node: !!prompt, focused: document.activeElement === prompt, text: prompt?.value,
      start: prompt?.selectionStart, end: prompt?.selectionEnd };
  })()`);
  if (!draftPreserved(before)) throw fail("draft-selection-not-established", { before });
  for (const scheme of ["light", "dark"]) {
    await cdp.call("Emulation.setEmulatedMedia", { features: [
      { name: "prefers-color-scheme", value: scheme }, { name: "forced-colors", value: "none" },
    ] });
    const sample = await cdp.evaluate(`(async () => {
      await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      const canvas = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
      function luminance(css) {
        canvas.clearRect(0, 0, 1, 1);
        canvas.fillStyle = css;
        canvas.fillRect(0, 0, 1, 1);
        const [r,g,b,a] = canvas.getImageData(0, 0, 1, 1).data;
        if (a !== 255) return null;
        const linear = n => n <= 0.04045 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4;
        return 0.2126 * linear(r / 255) + 0.7152 * linear(g / 255) + 0.0722 * linear(b / 255);
      }
      function pair(selector) {
        const node = document.querySelector(selector);
        if (!node?.getClientRects().length || node.disabled) return null;
        let back = node;
        while (back && getComputedStyle(back).backgroundColor === "rgba(0, 0, 0, 0)") back = back.parentElement;
        return back ? [luminance(getComputedStyle(node).color), luminance(getComputedStyle(back).backgroundColor)] : null;
      }
      const prompt = document.querySelector("#prompt");
      return { matches: matchMedia("(prefers-color-scheme: ${scheme})").matches,
        same_node: prompt === document.getElementById(${JSON.stringify(PROBE_ID)}).editor,
        active_tag: document.activeElement?.tagName, active_id: document.activeElement?.id,
        text: prompt?.value, start: prompt?.selectionStart, end: prompt?.selectionEnd, focused: document.activeElement === prompt,
        pairs: { prompt: pair("#prompt"), send: pair('section.composer [data-action="send"]'),
          settings: pair('aside.sidebar [data-action="show-config"]'), output: pair(".topbar .output-toggle") } };
    })()`);
    await sink.record("visual-" + scheme, sample, { phase: "executing", owner: OWNER });
    await captureScenarioScreenshot({ cdp, sink, name: "visual-" + scheme, owner: OWNER });
    const failures = paletteFailures(sample, scheme);
    if (failures.length) throw fail(failures[0], { failures, scheme, sample });
  }
}

export function motionFailures(normal, reduced) {
  const failures = [];
  if (normal.motion.selected_running === "none") failures.push("running-indicator-does-not-move");
  if (normal.motion.background_running !== "none") failures.push("background-row-indicator-moves");
  if (reduced.motion.selected_running !== "none" || reduced.motion.finalizing !== "none") failures.push("reduced-motion-still-animates");
  if (!["1", "none"].includes(reduced.motion.attention_iterations)) failures.push("reduced-motion-repeats");
  if (reduced.motion.button_transition_s > 0.001) failures.push("reduced-motion-transition");
  return failures;
}

export function staticFailures(sample) {
  const failures = [];
  if (new Set(sample.shapes).size !== 3) failures.push("task-states-share-a-shape");
  if (sample.hidden_notice_display !== "none") failures.push("hidden-notice-visible");
  const w = sample.wraps;
  if (!w.list_name_fits || w.list_name_lines < 2) failures.push("list-name-not-wrapped");
  if (!w.detail_name_fits || w.detail_name_lines < 2) failures.push("detail-name-not-wrapped");
  if (w.compact_name_lines !== 1 || w.compact_name_overflow !== "ellipsis") failures.push("compact-name-not-one-line");
  if (!w.execution_text_fits) failures.push("execution-text-overflows");
  if (!w.execution_pre_scrolls) failures.push("execution-code-overflows");
  if (!w.agent_actions_inside) failures.push("agent-actions-outside-pane");
  if (!sample.send.wide_fits || !sample.send.wide_wider_than_icon) failures.push("wide-send-clipped");
  return failures;
}

export function narrowFailures(wide, narrow, opened) {
  const failures = [];
  if (wide.toggle_display === "none") failures.push("output-toggle-hidden-when-wide");
  if (narrow.toggle_display === "none") failures.push("output-toggle-hidden-when-narrow");
  if (opened.collapsed !== false || !opened.pane || !opened.composer) failures.push("drawer-not-open");
  else if (opened.composer.right > opened.pane.left + 1) failures.push("composer-under-drawer");
  return failures;
}

// The history fallback focuses the conversation itself. Its focus ring must be
// visible and drawn inside the scrolling box, which clips anything outside.
async function threadFocusOutline(cdp) {
  await cdp.call("DOM.enable");
  await cdp.call("CSS.enable");
  const { root } = await cdp.call("DOM.getDocument", { depth: 0 });
  const { nodeId } = await cdp.call("DOM.querySelector", { nodeId: root.nodeId, selector: "#thread" });
  if (!nodeId) return { present: false };
  await cdp.call("CSS.forcePseudoState", { nodeId, forcedPseudoClasses: ["focus-visible"] });
  try {
    return { present: true, ...await cdp.evaluate(`(() => { const s = getComputedStyle(document.getElementById('thread'));
      return { style: s.outlineStyle, width: parseFloat(s.outlineWidth), offset: parseFloat(s.outlineOffset) }; })()`) };
  } finally {
    await cdp.call("CSS.forcePseudoState", { nodeId, forcedPseudoClasses: [] });
    await cdp.call("CSS.disable").catch(() => {});
  }
}

export function focusFailures(focus) {
  if (!focus.present) return ["thread-missing"];
  if (focus.style === "none" || !(focus.width >= 2)) return ["thread-focus-invisible"];
  return focus.offset <= -focus.width ? [] : ["thread-focus-clipped"];
}

function fail(code, evidence) {
  return new DesktopE2eError("product", code, `visual layout contract failed: ${code}`, evidence);
}

export function createVisualLayoutContractScenario() {
  return Object.freeze({
    id: ID,
    productOracle: "pass",
    manualGate: "not_required",
    databaseRequired: true,
    prepare: prepareShellBaseline,
    requestGracefulExit,
    quiesce: quiesceShellBaseline,
    async cleanup() { return { input: "pass", resources: [] }; },
    async execute({ context, driver: cdp, sink }) {
      await acquireInteractiveShell({ context, driver: cdp, sink }, { evidenceOwner: OWNER, screenshotStem: "visual-shell-ready" });
      const record = (name, value) => sink.record(name, value, { phase: "executing", owner: OWNER });
      try {
        await cdp.call("Emulation.setEmulatedMedia", { features: [{ name: "prefers-reduced-motion", value: "no-preference" }] });
        const normal = await measure(cdp);
        await cdp.call("Emulation.setEmulatedMedia", { features: [{ name: "prefers-reduced-motion", value: "reduce" }] });
        const reduced = await measure(cdp);
        await cdp.call("Emulation.setEmulatedMedia", { features: [{ name: "forced-colors", value: "active" }] });
        const forced = await measure(cdp);
        await cdp.call("Emulation.setEmulatedMedia", { features: [] });
        await record("visual-style-measurements", { normal, reduced, forced_color_adjust: forced.forced_color_adjust });
        const focus = await threadFocusOutline(cdp);
        await record("visual-thread-focus", focus);
        const failures = [...motionFailures(normal, reduced), ...staticFailures(normal), ...focusFailures(focus)];
        if (forced.forced_color_adjust !== "none") failures.push("forced-colors-recolors-indicator");
        if (failures.length) throw fail(failures[0], { failures, normal, reduced });

        await cdp.call("Emulation.setDeviceMetricsOverride", { width: 1400, height: 900, deviceScaleFactor: 0, mobile: false });
        const wide = await layout(cdp);
        await cdp.call("Emulation.setDeviceMetricsOverride", { width: 1100, height: 800, deviceScaleFactor: 0, mobile: false });
        const narrow = await layout(cdp);
        // Open the drawer through the real toggle when it is collapsed.
        const input = new WebviewInput(cdp, { probeId: "visual-layout" });
        await input.installProbe();
        let opened;
        try {
          if (narrow.collapsed) await input.click(TOGGLE);
          opened = await waitForDrawer(cdp, false);
          await captureScenarioScreenshot({ cdp, sink, name: "visual-narrow-drawer", owner: OWNER });
          if (narrow.collapsed) {
            await input.click(TOGGLE);
            const closed = await waitForDrawer(cdp, true);
            await record("visual-drawer-closed", closed);
          }
          await checkSchemes(input, cdp, sink);
        } finally {
          await input.cleanup();
        }
        await record("visual-layout-measurements", { wide, narrow, opened });
        const layoutFailures = narrowFailures(wide, narrow, opened);
        if (layoutFailures.length) throw fail(layoutFailures[0], { failures: layoutFailures, wide, narrow, opened });
      } finally {
        await cdp.call("Emulation.setEmulatedMedia", { features: [] }).catch(() => {});
        await cdp.call("Emulation.clearDeviceMetricsOverride").catch(() => {});
        await cdp.evaluate(`document.getElementById(${JSON.stringify(PROBE_ID)})?.remove()`).catch(() => {});
      }
      return { acquisition: "pass", oracle: "pass", manual: "not_required" };
    },
  });
}
