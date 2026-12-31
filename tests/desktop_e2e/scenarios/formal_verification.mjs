import { waitForObservation } from "../core/deadline.mjs";
import { WebviewInput, assertTrustedProbeSequence } from "../drivers/webview_input.mjs";
import { captureScenarioScreenshot } from "./observations.mjs";
import { acquireInteractiveShell, scenario as baseline } from "./shell_baseline.mjs";

const owner = "scenario:shell.formal-verification";

async function observe(cdp) {
  return cdp.evaluate(`(async () => {
    const state = await window.__TAURI_INTERNALS__.invoke("desktop_state");
    const control = document.querySelector('button[data-action="formal-verification"]');
    const modal = document.querySelector('[data-modal="formal-verification"]');
    return {
      mode: state.formal_verification,
      draftPreserved: document.querySelector("section.composer textarea#prompt")?.value === "原稿を確認してください。",
      checked: control?.getAttribute("aria-checked"),
      label: control?.innerText.trim(),
      visible: !!control?.getClientRects().length && control.getBoundingClientRect().bottom <= innerHeight,
      workspace: state.draft_target.workspacePath,
      generation: state.draft_target.ownerGeneration,
      session: state.draft_target.sessionId,
      notice: modal?.innerText ?? "",
      canEnable: !!modal?.querySelector('button[data-action="enable-verification"]'),
    };
  })()`);
}

export function createFormalVerificationScenario() {
  let cleanup = { input: "pass", resources: [] };
  return Object.freeze({
    ...baseline,
    id: "shell.formal-verification",
    productOracle: "pass",
    async cleanup() { return cleanup; },
    async execute({ context, driver: cdp, sink }) {
      await acquireInteractiveShell({ context, driver: cdp, sink }, { evidenceOwner: owner, screenshotStem: "initial" });
      const input = new WebviewInput(cdp, { probeId: "verification-mode" });
      async function click(action, suffix = "") {
        const afterSequence = (await input.snapshotProbe()).sequence;
        const identity = { tag: "BUTTON", action };
        await input.click({ selector: 'button[data-action="' + action + '"]' + suffix, identity });
        assertTrustedProbeSequence(await input.snapshotProbe(afterSequence), {
          afterSequence,
          expected: ["pointerdown", "pointerup", "click"].map(type => ({
            type, identity, button: 0, buttons: type === "pointerdown" ? 1 : 0,
          })),
        });
      }
      async function check(label, mode, accept = value => !value.notice) {
        const result = await waitForObservation({
          label, timeoutMs: 7000, pollMs: 50, sample: () => observe(cdp),
          accept: value => value.mode === mode && value.checked === String(mode)
            && value.visible && value.label.includes("形式検証") && value.label.includes("実験") && accept(value),
          retrySampleErrors: false,
        });
        await sink.record("verification-state", { label, ...result.value }, { phase: "executing", owner });
        await captureScenarioScreenshot({ cdp, sink, name: label, owner });
        return result.value;
      }
      try {
        await input.installProbe();
        const initial = await check("off", false);
        const box = { selector: "section.composer textarea#prompt", identity: { tag: "TEXTAREA", id: "prompt" } };
        await input.click(box);
        await input.insertText(box, "原稿を確認してください。");
        const sameDraft = v => !v.notice && v.draftPreserved && v.session === initial.session;
        await click("formal-verification");
        const prompt = value => value.canEnable && value.notice.includes("時間") && value.notice.includes("OFF")
          && value.notice.includes("Z3") && value.notice.includes("Lean");
        await check("confirmation", false, prompt);
        await click("cancel-local-confirm");
        await check("cancelled", false, sameDraft);
        await click("formal-verification");
        await check("confirmed", false, prompt);
        await click("enable-verification");
        await check("enabled", true, sameDraft);
        await click("formal-verification");
        await check("locked", true, v => !v.canEnable && v.notice.includes("OFFにできません"));
        await click("cancel-local-confirm");
        await check("still-enabled", true, sameDraft);
        await click("new-chat", '[data-value="local"]');
        await check("new-chat", false, v => !v.notice && v.session === null && (v.workspace !== initial.workspace || v.generation !== initial.generation));
        return { acquisition: "pass", oracle: "pass", manual: "not_required" };
      } finally {
        const result = await input.cleanup();
        cleanup = { input: "pass", resources: [{ owner: "webview-input", pass: true, result }] };
      }
    },
  });
}
