import { waitForObservation } from "../core/deadline.mjs";
import { DesktopE2eError } from "../core/execution.mjs";
import { WebviewInput, assertTrustedProbeSequence } from "../drivers/webview_input.mjs";
import { captureScenarioScreenshot } from "./observations.mjs";
import { createProviderChatToolContinuationScenario } from "./provider_chat_tool_continuation.mjs";
import { requestGracefulExit } from "./shell_baseline.mjs";

const ID = "shell.update-preparation";
const OWNER = `scenario:${ID}`;
const FILE = { selector: '#titlebar-file-menu-trigger[data-action="show-file-menu"]', identity: { tag: "BUTTON", id: "titlebar-file-menu-trigger", action: "show-file-menu" } };
const PREPARE = { selector: '#titlebar-file-menu button[data-action="prepare-update"]', identity: { tag: "BUTTON", action: "prepare-update" } };
const CANCEL = { selector: 'section.desktop-update-notice button[data-action="cancel-update-preparation"]', identity: { tag: "BUTTON", action: "cancel-update-preparation" } };
export const WAITING_LOCAL_TASK = "このPCで実行中の依頼: 1件";
export const NO_NEW_WORK = "準備中は新しい依頼を送信できません。";

async function observe(cdp) {
  return cdp.evaluate(`(async () => {
    const projection = await window.__TAURI_INTERNALS__.invoke('desktop_state');
    const notice = document.querySelector('section.desktop-update-notice');
    const visible = node => node instanceof HTMLElement && node.getBoundingClientRect().height > 0 && getComputedStyle(node).display !== 'none';
    return {
      preparation: projection.update_preparation ?? null,
      run_status_key: projection.run_status_key,
      busy: projection.busy,
      exit_requested: projection.exit_requested,
      notice_visible: visible(notice),
      notice_title: notice?.querySelector('#desktop-update-notice-title')?.textContent.trim() ?? null,
      waits: [...(notice?.querySelectorAll('li') ?? [])].map(item => item.textContent.trim()),
      notes: [...(notice?.querySelectorAll('.desktop-update-note') ?? [])].map(item => item.textContent.trim()),
      file_menu_open: projection.overlay === 'file_menu',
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
  await sink.record("update-preparation-click", { name, target, probe }, { phase: "executing", owner: OWNER });
}

async function expect(cdp, label, accept, code) {
  try {
    return (await waitForObservation({ label, timeoutMs: 15_000, pollMs: 50, retrySampleErrors: false,
      sample: () => observe(cdp), accept })).value;
  } catch (error) {
    if (error?.code !== "observation-timeout" || error?.evidence?.last_error) throw error;
    throw new DesktopE2eError("product", code, label, error.evidence);
  }
}

// S15 while a request runs: the notice names the waiting request and the
// request keeps running. S16: cancelling removes the notice.
export function waitingForRunningRequest(view) {
  return view?.notice_visible === true && view.notice_title === "更新の準備中"
    && view.preparation?.local_tasks === 1 && view.waits.includes(WAITING_LOCAL_TASK)
    && view.notes.includes(NO_NEW_WORK) && view.run_status_key === "running" && view.busy === true
    && view.exit_requested === false && view.file_menu_open === false;
}

export function preparationCancelled(view) {
  return view?.notice_visible === false && view.preparation === null
    && view.run_status_key === "running" && view.exit_requested === false;
}

async function prepare(cdp, input, sink) {
  await clickOnce(input, FILE, sink, "open-file-menu");
  await expect(cdp, "File menu opens", view => view.file_menu_open, "update-preparation-menu-closed");
  await clickOnce(input, PREPARE, sink, "prepare-update");
}

export function createShellUpdatePreparationScenario() {
  let exitedByPreparation = false;
  return createProviderChatToolContinuationScenario({ profile: {
    id: ID, owner: OWNER,
    // The idle preparation already ended Desktop through its ordinary exit, so
    // cleanup has nothing left to ask; any other path asks as usual.
    requestGracefulExit: driver => exitedByPreparation
      ? { requested: true, method: "update-preparation", reason: "Desktop exited after the idle update preparation" }
      : requestGracefulExit(driver),
    async observeHeld({ cdp, input, sink }) {
      await prepare(cdp, input, sink);
      const waiting = await expect(cdp, "Preparation waits for the running request", waitingForRunningRequest, "update-preparation-not-waiting");
      await sink.record("update-preparation-waiting", waiting, { phase: "executing", owner: OWNER });
      await captureScenarioScreenshot({ cdp, sink, name: "update-preparation-waiting", owner: OWNER });
      await clickOnce(input, CANCEL, sink, "cancel-update-preparation");
      const cancelled = await expect(cdp, "Cancel removes the notice and keeps the request", preparationCancelled, "update-preparation-not-cancelled");
      await sink.record("update-preparation-cancelled", cancelled, { phase: "executing", owner: OWNER });
    },
    // S15 with nothing running: preparation ends the app by its ordinary exit.
    async afterTerminal({ cdp, sink }) {
      const input = new WebviewInput(cdp, { probeId: "update-preparation-idle" });
      await input.installProbe();
      try {
        await prepare(cdp, input, sink);
      } finally {
        await input.cleanup().catch(() => {});
      }
      const exited = await waitForObservation({ label: "Idle preparation exits Desktop", timeoutMs: 20_000, pollMs: 200,
        sample: async () => { try { return { alive: true, view: await observe(cdp) }; } catch { return { alive: false }; } },
        accept: value => value.alive === false });
      exitedByPreparation = true;
      await sink.record("update-preparation-idle-exit", { desktop_closed_connection: !exited.value.alive }, { phase: "executing", owner: OWNER });
    },
  } });
}
