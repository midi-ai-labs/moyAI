import { isDeepStrictEqual } from "node:util";
import { DesktopE2eError } from "../core/execution.mjs";
import { waitForObservation } from "../core/deadline.mjs";
import { DesktopCommandProbe, assertExactDesktopCommandSequence } from "../drivers/desktop_command_probe.mjs";
import { requireScriptedModes } from "../drivers/manual_live_session.mjs";
import { startSharedWorkflowProvider } from "../drivers/shared_work_runner_fixture.mjs";
import { WebviewInput } from "../drivers/webview_input.mjs";
import { prepareDesktopFixture } from "./fixture.mjs";
import { acquireInteractiveShell, requestGracefulExit } from "./shell_baseline.mjs";
import { action, byId, trustedClick } from "./hub_browser_enrollment.mjs";
import { providerChatToolContinuationFixtureConfig } from "./provider_chat_tool_continuation.mjs";
import { invokeDesktopCommand, captureScenarioScreenshot } from "./observations.mjs";

const id = "run.next-prompt", owner = `scenario:${id}`;
const config = '[role="dialog"][aria-labelledby="config-dialog-title"]';
const prompts = ["受付時間を教えてください。", "窓口の場所はどこですか？", "持ち物を教えてください。"];
const replies = ["受付は平日の午前中です。", "窓口は一階です。", "身分証をお持ちください。"];
const late = "担当者を教えてください。";
const fail = (message, evidence) => new DesktopE2eError("product", "next-prompt-mismatch", message, evidence);

export function matchesSuggestionRequest(request, dialogue) {
  const [system, input] = request.messages ?? [];
  if (request.messages?.length !== 2 || system?.role !== "system" || !system.content?.trim()
    || input?.role !== "user" || request.tool_choice != null
    || (request.tools != null && (!Array.isArray(request.tools) || request.tools.length))) return false;
  try {
    return isDeepStrictEqual(JSON.parse(input.content), { conversation: dialogue });
  } catch { return false; }
}

async function observe(cdp) {
  const state = await invokeDesktopCommand(cdp, "desktop_state");
  const screen = await cdp.evaluate(`(() => {
    const prompt = document.querySelector("section.composer #prompt");
    const hint = document.querySelector("#next-prompt-hint");
    return {
      draft: prompt?.value, enabled: !prompt?.disabled, focused: document.activeElement === prompt,
      marker: prompt?.hasAttribute("data-next-prompt"), placeholder: prompt?.placeholder,
      selection: [prompt?.selectionStart, prompt?.selectionEnd],
      hint: hint?.getClientRects().length ? hint.innerText : null,
      ready: document.querySelector('section.composer [data-action="send"]')?.disabled === false,
      checked: document.querySelector('[data-action="toggle-next-prompt"]')?.getAttribute("aria-checked"),
      errors: [...document.querySelectorAll(".fatal, .ui-error-notice, .validation.error")].some(el => el.getClientRects().length)
    };
  })()`);
  return { ...screen, configured: state.next_prompt_enabled, session: state.draft_target.sessionId,
    generation: state.composer_commit_generation, status: state.run_status_key, busy: state.busy,
    settings: state.overlay === "config", pending: state.post_run_refresh_pending,
    answers: state.transcript_rows.filter(row => row.row_kind === "assistant").map(row => row.body) };
}

export function createNextPromptScenario() {
  const gates = Array.from({ length: 5 }, () => Promise.withResolvers());
  const release = () => gates.forEach(gate => gate.resolve());
  const history = [];
  let provider, accepted = false;
  return {
    id, productOracle: "pass", manualGate: "not_required", databaseRequired: true, requestGracefulExit,
    async prepare({ context, sink, phase }) {
      provider = await startSharedWorkflowProvider({ reply: async request => {
        const index = provider.requests.length - 1, turn = Math.floor(index / 2);
        if (index >= gates.length) throw new Error("unexpected generation");
        let content;
        if (index % 2 === 0) {
          if (!request.tools?.length || request.messages.filter(m => m.role === "user").at(-1)?.content !== prompts[turn]) {
            throw new Error("unexpected submitted request");
          }
          content = replies[turn];
          history.push({ author: "user", text: prompts[turn] }, { author: "assistant", text: content });
        } else {
          if (!matchesSuggestionRequest(request, history)) throw new Error("suggestion received extra context or tools");
          content = turn === 0 ? prompts[1] : late;
        }
        await gates[index].promise;
        return { delta: { role: "assistant", content }, finish: "stop" };
      } });
      await prepareDesktopFixture({ context, sink, phase, owner, configText: providerChatToolContinuationFixtureConfig(provider.baseUrl) });
    },
    async execute({ context, driver: cdp, sink }) {
      await acquireInteractiveShell({ context, driver: cdp, sink }, { evidenceOwner: owner, screenshotStem: "initial" });
      const input = new WebviewInput(cdp, { probeId: "next-prompt-input" });
      const commands = new DesktopCommandProbe(cdp, { probeId: "next-prompt-settings",
        commands: ["set_next_prompt_enabled", "suggest_next_prompt"] });
      let session;
      const check = async (label, predicate) => {
        const { value } = await waitForObservation({ label, timeoutMs: 12000, pollMs: 75, retrySampleErrors: false,
          sample: () => observe(cdp), accept: screen => {
            if (screen.errors || (session && screen.session !== session) || provider.failures.length) {
              throw fail(label, { screen, errors: provider.failures });
            }
            return predicate(screen);
          } });
        await sink.record(label, value, { phase: "executing", owner });
        return value;
      };
      const click = target => trustedClick(input, cdp, target, sink);
      const toggle = async enabled => {
        await click(action("show-config", "aside.sidebar"));
        await check("setting-before-change", s => s.settings && s.checked === String(!enabled) && s.configured === !enabled);
        await click({ selector: `${config} a[href="#settings-desktop"]`, identity: { tag: "A", href: "#settings-desktop" } });
        await click(action("toggle-next-prompt", config));
        await check("setting-applied", s => s.checked === String(enabled) && s.configured === enabled);
        await click(action("close-overlay", config));
        await check("settings-closed", s => !s.settings && s.configured === enabled);
      };
      const target = byId("prompt", "TEXTAREA");
      const type = async text => { await click(target); await input.insertText(target, text); };
      const send = async turn => {
        const index = turn * 2;
        await check("draft-ready", s => s.draft === prompts[turn] && s.ready && !s.hint && !s.busy);
        if (provider.requests.length !== index) throw fail("the suggestion was submitted without Send");
        await requireScriptedModes(cdp);
        await click(action("send", "section.composer"));
        const running = await check("main-running", s => s.busy && provider.requests.length === index + 1 && s.session);
        session ??= running.session;
        gates[index].resolve();
        return check("main-finished", s => !s.busy && !s.pending && s.status === "completed"
          && isDeepStrictEqual(s.answers, replies.slice(0, turn + 1))
          && provider.requests.length === index + (turn === 2 ? 1 : 2));
      };

      try {
        await input.installProbe();
        await commands.install();
        await toggle(true);
        await type(prompts[0]);
        const first = await send(0);
        gates[1].resolve();
        await check("suggestion-visible", s => !s.draft && !s.ready && s.marker
          && s.placeholder === prompts[1] && s.hint?.includes("Tab"));
        await captureScenarioScreenshot({ cdp, sink, name: "suggestion", owner });
        await click(target);
        await input.pressKey("Tab");
        await check("tab-accepted-without-submitting", s => s.draft === prompts[1] && !s.hint
          && s.focused && s.selection.every(offset => offset === prompts[1].length));
        const second = await send(1);
        if (first.generation === second.generation) throw fail("two submissions shared a generation");

        // Release the second suggestion only once the user has started typing something else.
        await type(prompts[2]);
        gates[3].resolve();
        await check("late-suggestion-preserves-input", s => s.placeholder === late && s.draft === prompts[2]
          && !s.hint && s.focused && s.selection.every(offset => offset === prompts[2].length));
        await input.pressKey("Tab");
        await check("tab-navigates", s => !s.focused && s.draft === prompts[2] && !s.hint);
        await toggle(false);
        await send(2);
        await check("no-suggestion-when-off", s => !s.draft && !s.ready && !s.marker && !s.hint && !s.configured);
        const suggestion = { command: "suggest_next_prompt", args: { sessionId: session } };
        assertExactDesktopCommandSequence(await commands.snapshot(), { expected: [
          { command: "set_next_prompt_enabled", args: { enabled: true } }, suggestion, suggestion,
          { command: "set_next_prompt_enabled", args: { enabled: false } },
        ] });
        accepted = true;
        return { acquisition: "pass", oracle: "pass", manual: "not_required" };
      } finally {
        release();
        try { await commands.remove(); } finally { await input.cleanup(); }
      }
    },
    async quiesce() {
      release();
      await provider?.close();
      return { input: provider?.failures.length || (accepted && provider.requests.length !== gates.length) ? "fail" : "pass",
        resources: [{ kind: "scripted-next-prompt", requests: provider?.requests.length, errors: provider?.failures }] };
    },
    async cleanup() { return { input: "pass", resources: [] }; },
  };
}
