import { requireScriptedModes } from "../drivers/manual_live_session.mjs";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { isDeepStrictEqual } from "node:util";
import { DesktopE2eError } from "../core/execution.mjs";
import { waitForObservation } from "../core/deadline.mjs";
import { DesktopCommandProbe, assertExactDesktopCommandSequence } from "../drivers/desktop_command_probe.mjs";
import { startSharedWorkflowProvider } from "../drivers/shared_work_runner_fixture.mjs";
import { WebviewInput } from "../drivers/webview_input.mjs";
import { prepareDesktopFixture } from "./fixture.mjs";
import { acquireInteractiveShell, requestGracefulExit } from "./shell_baseline.mjs";
import { action, trustedClick } from "./hub_browser_enrollment.mjs";
import { submitGuardianPrompt } from "./permission_restart_guardian.mjs";
import { providerChatToolContinuationFixtureConfig, exactTurnOwner } from "./provider_chat_tool_continuation.mjs";
import { invokeDesktopCommand, captureScenarioScreenshot } from "./observations.mjs";

const prompt = "read the guide and write a notice";
const source = "guide.md", output = "notice.md", contents = "受付は正午までです。";
const report = "掲示用の案内を書きました。", final = "案内と掲示を読み直し、正午の締め切りを確認しました。";
const initial = [{ step: "案内の期限を調べる", status: "in_progress" }, { step: "掲示を案内と照合する", status: "pending" }];
const complete = [{ ...initial[0], status: "completed" }, { step: "正午の締め切りを掲示で確認する", status: "completed" }];
const steps = [
  ["plan", "update_plan", { plan: initial }],
  ["source", "read", { path: source }],
  ["notice", "write", { path: output, content: contents }],
  ["check", "read", { path: output }],
  ["finish", "update_plan", { plan: complete }],
  report,
  ["compare-source", "read", { path: source }],
  ["compare-output", "read", { path: output }],
  final,
];

function failure(message, evidence) {
  return new DesktopE2eError("product", "plan-review-mismatch", message, evidence);
}

export function planReviewReply(index) {
  const step = steps[index];
  if (!step) throw new Error("unexpected extra model request");
  if (typeof step === "string") return { delta: { role: "assistant", content: step }, finish: "stop" };
  const [id, name, args] = step;
  return { delta: { role: "assistant", tool_calls: [{ index: 0, id, type: "function",
    function: { name, arguments: JSON.stringify(args) } }] }, finish: "tool_calls" };
}

export function verificationEvidence(request) {
  if (request.tools?.length || !isDeepStrictEqual(request.messages?.map(m => m.role), ["system", "user"])) return null;
  try {
    const input = JSON.parse(request.messages[1].content);
    return Array.isArray(input.materials) ? input.materials.map(row => ({
      source: row.source, text: row.text.replaceAll("\r\n", "\n").trimEnd(), partial: row.partial,
    })) : null;
  } catch { return null; }
}

export function planReviewWireFailures(requests, verification = [], verified = false) {
  if (requests.length !== steps.length) return ["request-count"];
  const errors = [];
  const materials = [[`./${source}`, contents], [`./${output}`, contents], ["依頼", prompt], ["回答案", report]]
    .map(([source, text]) => ({ source, text, partial: false }));
  if (verification.length !== (verified ? 2 : 0)) errors.push("verification-count");
  for (const [i, request] of verification.entries()) {
    const actual = verificationEvidence(request);
    const expected = i === 0 ? materials : materials.slice(0, 3);
    if (actual?.length !== expected.length || expected.some(item => !actual?.some(row => isDeepStrictEqual(row, item)))) {
      errors.push("verification-sources");
    }
  }
  const system = requests[0].messages[0];
  const expectedResults = [];
  const reads = new Set(steps.filter(step => Array.isArray(step) && step[1] === "read").map(step => step[0]));
  for (const [i, { messages }] of requests.entries()) {
    if (system?.role !== "system" || !system.content || !isDeepStrictEqual(messages[0], system)) errors.push("system-changed");
    const users = messages.filter(m => m.role === "user");
    const reviewing = i > steps.indexOf(report);
    if (users[0]?.content !== prompt || users.length !== (reviewing ? 2 : 1)) errors.push("user-history");
    if (reviewing) {
      let review;
      try { review = JSON.parse(users[1]?.content)["提出前の見直し（自動生成）"]; } catch { /* fail below */ }
      if (review?.["元の依頼"] !== prompt
        || !isDeepStrictEqual(review?.["読み取った資料（作業フォルダー基準）"]?.["パス"], [source])
        || !isDeepStrictEqual(review?.["変更したファイル（移動前・削除を含む）"]?.["パス"], [output])
        || messages.filter(m => m.role === "assistant" && m.content === report).length !== 1) errors.push("review-source");
    }
    const results = messages.filter(m => m.role === "tool");
    if (!isDeepStrictEqual(results.map(m => m.tool_call_id), expectedResults)) errors.push("tool-order");
    if (results.some(item => reads.has(item.tool_call_id)
        && (typeof item.content !== "string" || !item.content.includes(contents)))) errors.push("read-content");
    if (Array.isArray(steps[i])) expectedResults.push(steps[i][0]);
  }
  return [...new Set(errors)];
}

// The scripted batch returns no checks. Showing a verified result would be misleading.
export function reviewFeedbackMatches(enabled, transcript, visible) {
  const expected = enabled ? ["形式検証の結果\n形式検証の実施を確認できません。"] : [];
  if (!Array.isArray(transcript) || !Array.isArray(visible)) return false;
  const rows = transcript.filter(row => row.row_kind === "system");
  return isDeepStrictEqual(rows.map(row => row.body), expected) && visible.length === rows.length
    && rows.every(({ title, body }, i) => title?.startsWith("警告") && visible[i]?.title === title
      && visible[i]?.body?.replace(/\s+/gu, "") === body.replace(/\s+/gu, ""));
}

export function meterMatches(meter, entries) {
  if (!meter || !(meter.used > 0) || meter.free < 0 || meter.limit !== meter.used + meter.free
    || !Array.isArray(meter.parts) || !meter.parts.every(([, count]) => Number.isSafeInteger(count) && count >= 0)) return false;
  return meter.parts.reduce((sum, [, count]) => sum + count, 0) === meter.used
    && isDeepStrictEqual(entries, [...meter.parts, ["空き容量", meter.free]]);
}

async function observe(cdp) {
  const state = await invokeDesktopCommand(cdp, "desktop_state");
  const screen = await cdp.evaluate(`(() => {
    const one = selector => document.querySelector(selector);
    const all = selector => Array.from(document.querySelectorAll(selector));
    const old = one('#thread .earlier-report summary');
    const shownText = el => el?.getClientRects().length && getComputedStyle(el).visibility === 'visible'
      ? el.innerText.trim() : null;
    return {
      open: one('header.topbar .output-toggle')?.getAttribute('aria-expanded'),
      count: one('header.topbar .output-toggle')?.innerText,
      steps: all('.output-plan-section li').map(li=>({step:li.querySelector('.plan-step-copy').innerText,status:li.dataset.planStatus})),
      files: all('.artifact-row-copy small').map(el=>el.innerText),
      meter: all('#token-breakdown dl > div').map(el=>[el.querySelector('dt').innerText,Number(el.querySelector('dd').innerText.replaceAll(',', ''))]),
      answers: all('#thread article.message.assistant').map(el=>el.innerText.trim()),
      feedback: all('#thread article.message.system').map(el => ({
        title: shownText(el.querySelector('h2')), body: shownText(el.querySelector('.markdown-body')),
      })),
      previous: old?.dataset.focusKey, expanded: old?.parentElement.open,
      errors: all('.fatal, .ui-error-notice, .validation.error').filter(el=>el.getClientRects().length).length,
      mode: one('button[data-action="formal-verification"]')?.getAttribute('aria-checked')
    };
  })()`);
  return { state, screen };
}

export function createPlanReviewScenario(verified = false) {
  const id = verified ? "run.plan-review-verified" : "run.plan-review", owner = `scenario:${id}`;
  const verification = [], work = [];
  let provider, accepted = false;
  const running = Promise.withResolvers();
  return {
    id, productOracle: "pass", manualGate: "not_required", databaseRequired: true, requestGracefulExit,
    async prepare({ context, sink, phase }) {
      provider = await startSharedWorkflowProvider({ reply: async request => {
        if (verified && !request.tools?.length) {
          verification.push(request);
          if (work.length !== steps.indexOf(report) + 1 || verification.length > 2) throw new Error("unexpected verification phase");
          const result = verification.length === 1 ? { material: true, targets: [], selected: ["./guide.md", "./notice.md"] }
            : { checks: [], unresolved: [] };
          return { delta: { role: "assistant", content: JSON.stringify(result) }, finish: "stop" };
        }
        const i = work.length;
        work.push(request);
        if (i === 1) await running.promise;
        return planReviewReply(i);
      } });
      await prepareDesktopFixture({ context, sink, phase, owner,
        configText: providerChatToolContinuationFixtureConfig(provider.baseUrl),
        sentinelName: source, sentinelText: contents });
    },
    async execute({ context, driver: cdp, sink }) {
      await acquireInteractiveShell({ context, driver: cdp, sink }, { evidenceOwner: owner, screenshotStem: "initial" });
      const input = new WebviewInput(cdp, { probeId: "plan-review-input" });
      const commands = new DesktopCommandProbe(cdp, { probeId: "plan-review-commands", commands: ["submit_prompt", "answer_permission", "cancel_run"] });
      const check = async (label, accept) => {
        let last;
        try {
          await waitForObservation({ label, timeoutMs: 15_000, pollMs: 100, retrySampleErrors: false,
            sample: () => observe(cdp), accept: value => {
              last = value;
              if (provider.failures.length || value.screen.errors || value.state.confirmation_visible) throw failure(label, value);
              return accept(value);
            } });
        } catch (error) {
          if (error.code !== "observation-timeout") throw error;
          throw failure(label, { last, requests: provider.requests.length, failures: provider.failures });
        }
        await sink.record(label, last, { phase: "executing", owner });
        return last;
      };
      const toggle = () => trustedClick(input, cdp, action("toggle-artifact-pane", "header.topbar"), sink);
      try {
        await input.installProbe();
        await commands.install();
        await check("review-ready", ({ state, screen }) => state.access_label === "auto_review"
          && state.formal_verification === false && screen.mode === "false" && screen.open === "false");
        if (verified) {
          await trustedClick(input, cdp, action("formal-verification", ".composer"), sink);
          await trustedClick(input, cdp, action("enable-verification", '[data-modal="formal-verification"]'), sink);
          await check("review-verified", ({ state, screen }) => state.formal_verification === true && screen.mode === "true"
            && state.access_label === "auto_review" && !state.busy);
        }
        await requireScriptedModes(cdp, verified);
        const sent = await submitGuardianPrompt({ cdp, input, commands, prompt });
        const first = await check("initial-plan", ({ state, screen }) => state.busy && provider.requests.length === 2
          && isDeepStrictEqual(state.plan?.steps, initial) && screen.open === "false");
        const turn = exactTurnOwner(first.state, "turn");
        if (!turn) throw failure("missing initial turn identity", first);
        await toggle();
        await check("active-plan", ({ screen }) => screen.open === "true" && isDeepStrictEqual(screen.steps, initial));
        await captureScenarioScreenshot({ cdp, sink, name: "active-plan", owner });
        await toggle();
        await check("user-closed-pane", ({ screen }) => screen.open === "false");
        running.resolve();
        const done = await check("completed-review", ({ state, screen }) => !state.busy && state.run_status_key === "completed"
          && state.formal_verification === verified && screen.mode === String(verified) && state.access_label === "auto_review"
          && isDeepStrictEqual(exactTurnOwner(state, "idle"), turn) && screen.open === "false"
          && isDeepStrictEqual(state.plan?.steps, complete)
          && state.artifact_rows.length === 1 && state.artifact_rows[0].path.endsWith(output) && screen.count === "出力 1"
          && isDeepStrictEqual(state.transcript_rows.filter(row => row.row_kind === "assistant").map(row => row.body), [report, final])
          && reviewFeedbackMatches(verified, state.transcript_rows, screen.feedback)
          && screen.previous && screen.expanded === false && screen.answers.at(-1)?.includes(final));
        const wire = planReviewWireFailures(work, verification, verified);
        await sink.record("review-requests", { main: work.length, verified,
          verification: verification.map(verificationEvidence), wire }, { phase: "executing", owner });
        if (wire.length || (await readFile(path.join(context.paths.workspace, output), "utf8")).trim() !== contents) {
          throw failure("review input or saved result changed", { wire });
        }
        await trustedClick(input, cdp, { selector: "#thread .earlier-report summary",
          identity: { tag: "SUMMARY", focusKey: done.screen.previous } }, sink);
        await check("earlier-report", ({ screen }) => screen.expanded && screen.answers[0]?.includes(report)
          && screen.answers.at(-1)?.includes(final));
        await toggle();
        await check("completed-plan", ({ screen }) => isDeepStrictEqual(screen.steps, complete)
          && screen.files.some(name => name.endsWith(output)) && screen.expanded);
        await trustedClick(input, cdp, action("toggle-token-meter", ".composer"), sink);
        await check("usage-parts", ({ state, screen }) => meterMatches(state.token_meter_details, screen.meter)
          && screen.expanded && screen.open === "true");
        await captureScenarioScreenshot({ cdp, sink, name: "review-and-usage", owner });
        assertExactDesktopCommandSequence(await commands.snapshot(), { expected: [sent.expected] });
        accepted = true;
        return { acquisition: "pass", oracle: "pass", manual: "not_required" };
      } finally {
        running.resolve();
        try { await commands.remove(); } finally { await input.cleanup(); }
      }
    },
    async quiesce() {
      running.resolve();
      await provider?.close();
      const failures = accepted ? planReviewWireFailures(work, verification, verified) : [];
      return { input: failures.length || provider?.failures.length ? "fail" : "pass",
        resources: [{ kind: "scripted-review", requests: provider?.requests.length, errors: provider?.failures, failures }] };
    },
    async cleanup() { return { input: "pass", resources: [] }; },
  };
}
