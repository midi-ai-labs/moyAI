import path from "node:path";
import { readFile } from "node:fs/promises";
import { waitForObservation } from "../core/deadline.mjs";
import { DesktopE2eError } from "../core/execution.mjs";
import { normalizeHubBrowserOptions, startHubBrowserResource, openHubRegister, openHubView } from "../drivers/hub_browser_resource.mjs";
import { WebviewInput, assertTrustedProbeSequence } from "../drivers/webview_input.mjs";
import { snapshotOwnedTopLevelWindows, selectFreshOwnedRootWindow, openFilePathInOwnedNativeDialog,
  probeExactOwnedWindow, closeOwnedWindowForCleanup, captureOwnedWindowPng } from "../drivers/windows_native_input.mjs";
import { acquireInteractiveShell, prepareShellBaseline, requestGracefulExit } from "./shell_baseline.mjs";
import { captureScenarioScreenshot, invokeDesktopCommand } from "./observations.mjs";

const OWNER = "scenario:hub.browser-enrollment";
const DIALOG = '[role="dialog"][data-modal="hub"]';
const fail = (message, evidence) => new DesktopE2eError("product", "hub-browser-enrollment-mismatch", message, evidence);
export const byId = (id, tag = "BUTTON") => ({ selector: `[id=${JSON.stringify(id)}]`, identity: { tag, id } });
export const action = (name, scope = DIALOG) => ({ selector: `${scope} button[data-action="${name}"]`, identity: { tag: "BUTTON", action: name } });
export const hubSettingsCloseTarget = action("close-overlay", `${DIALOG} .hub-modal-footer`);

export function enrollmentAccepted(network, snapshot) {
  return network?.enrollment === "active" && typeof network.device_id === "string"
    && snapshot?.devices?.filter(device => device.device_id === network.device_id).length === 1;
}
export function independentSelectionsAccepted(hub, mainId, sideId, approveId) {
  return [mainId, sideId, approveId].every(value => typeof value === "string" && value.length > 0)
    && new Set([mainId, sideId, approveId]).size === 3 && hub?.status === "connected" && [
    ["main", mainId], ["side_chat", sideId], ["approve", approveId],
  ].every(([context, model]) => hub[`${context}_confirmation`] === "confirmed"
    && hub[`${context}_mode`] === "hub"
    && hub[`${context}_review`]?.selection?.preferred_model_id === model
    && JSON.stringify(hub[`${context}_review`]?.selection?.allowed_model_ids) === JSON.stringify([model]));
}
export function connectedShellAccepted(value, mainId, sideId, approveId) {
  const state = value?.state;
  // An enrolled device keeps polling for Hub heartbeats even while its shell is idle.
  return independentSelectionsAccepted(state?.hub, mainId, sideId, approveId)
    && state?.device_network?.enrollment === "active" && state?.overlay === "none"
    && state?.run_status_key === "idle" && state?.busy === false && state?.provider_loading === false
    && state?.confirmation_visible === false && state?.background_mutation_pending === false
    && state?.pending_async_operations?.length === 0 && state?.navigation_loading === false
    && state?.navigation_admission_open === true && state?.can_submit === true
    && value?.prompt_enabled === true && value?.prompt_center_hit === true && value?.blocking_dialogs === 0;
}

async function observeConnectedShell(cdp) {
  return cdp.evaluate(`(async () => {
    const state = await window.__TAURI_INTERNALS__.invoke('desktop_state');
    const prompts = document.querySelectorAll('textarea#prompt');
    const prompt = prompts.length === 1 ? prompts[0] : null;
    const rect = prompt?.getBoundingClientRect();
    return { state,
      prompt_enabled: prompt !== null && !prompt.disabled && !prompt.readOnly && prompt.closest('[hidden], [inert], [aria-hidden="true"]') === null,
      prompt_center_hit: Boolean(rect?.width && rect?.height && document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2) === prompt),
      blocking_dialogs: [...document.querySelectorAll('[data-modal], [role="dialog"], [role="alertdialog"]')].filter(node => {
        const rect = node.getBoundingClientRect(), style = getComputedStyle(node);
        return rect.width > 0 && rect.height > 0 && style.display !== 'none' && style.visibility !== 'hidden';
      }).length,
    };
  })()`);
}

export async function wait(label, sample, accept, timeoutMs = 30_000) {
  try { return (await waitForObservation({ label, sample, accept, timeoutMs, pollMs: 100, retrySampleErrors: false })).value; }
  catch (error) {
    if (error?.code === "observation-timeout" && !error.evidence?.last_error) throw fail(label, error.evidence);
    throw error;
  }
}
async function waitForAvailableControl(cdp, target) {
  await wait("Desktop control is available", () => cdp.evaluate(`(() => {
    const nodes = document.querySelectorAll(${JSON.stringify(target.selector)});
    return nodes.length === 1 && !nodes[0].disabled && nodes[0].closest('[hidden]') === null;
  })()`), value => value === true, 10_000);
}
export async function trustedFocus(input, cdp, target) {
  await waitForAvailableControl(cdp, target);
  // Keyboard navigation lets the product bring off-screen settings into view.
  // Completed histories can contain more than 100 controls. Allow one traversal
  // of the current document's potential tab stops, plus browser/reentry steps.
  const navigationBudget = await cdp.evaluate(`document.querySelectorAll('a[href],button,input,select,textarea,summary,iframe,[tabindex],[contenteditable]').length + 4`);
  // A just-edited option can be after the message box in DOM order. Walk back
  // toward that visible field instead of cycling through every later control.
  const reverse = await cdp.evaluate(`(() => {
    const target = document.querySelectorAll(${JSON.stringify(target.selector)})[0];
    const active = document.activeElement;
    return Boolean(active && active !== target && (active.compareDocumentPosition?.(target) & 2));
  })()`);
  async function pressTab() {
    if (!reverse) return input.pressKey("Tab");
    await input.keyDown("Shift");
    try { await input.pressKey("Tab"); } finally { await input.keyUp("Shift"); }
  }
  let focused = false, reentered = false;
  const visited = [];
  for (let count = 0; count <= navigationBudget; ++count) {
    const observation = await cdp.evaluate(`(() => { const nodes = document.querySelectorAll(${JSON.stringify(target.selector)});
      return { count: nodes.length, focused: nodes.length === 1 && document.activeElement === nodes[0],
        active: [document.activeElement?.tagName, document.activeElement?.id, document.activeElement?.dataset?.action, document.activeElement?.dataset?.value].filter(Boolean).join(" ") }; })()`);
    visited.push(observation.active);
    if (observation.count !== 1) throw fail("Desktop control is not unique", { target, observation });
    if (observation.focused) {
      const { observation: geometry } = await input.observeExactTarget(target);
      if ((!geometry.center_in_viewport || !geometry.center_in_scroll_clip) && !reentered) {
        // Native Tab can reveal only a textarea's first caret line. Visit the
        // adjacent control beyond the clipped edge, then return once by keyboard.
        reentered = true;
        const below = geometry.center.y >= geometry.scroll_clip.bottom;
        if (below) await input.pressKey("Tab");
        await input.keyDown("Shift");
        try { await input.pressKey("Tab"); } finally { await input.keyUp("Shift"); }
        if (!below) await input.pressKey("Tab");
        continue;
      }
      focused = true; break;
    }
    if (count === navigationBudget) break;
    // Buttons are unavailable while the Hub answers. A person sees that and waits;
    // scripted keys would pass the target in a few milliseconds.
    await waitForAvailableControl(cdp, target);
    await pressTab();
  }
  if (!focused) throw new DesktopE2eError("harness", "hub-browser-focus-unreachable", "Desktop control cannot be reached by keyboard", { target, navigationBudget, visited });
}
export async function trustedClick(input, cdp, target, sink) {
  await waitForAvailableControl(cdp, target);
  const { observation } = await input.observeExactTarget(target);
  // Only off-screen controls need keyboard navigation to reveal them. Pointer
  // acquisition already verifies the exact visible, enabled, stable hit target.
  if (observation.center_in_viewport === false || observation.center_in_scroll_clip === false)
    await trustedFocus(input, cdp, target);
  const start = (await input.snapshotProbe()).sequence;
  await input.click(target, { stableHitSamples: 3 });
  const probe = assertTrustedProbeSequence(await input.snapshotProbe(start), { afterSequence: start, expected: [
    { type: "pointerdown", identity: target.identity, button: 0, buttons: 1 },
    { type: "pointerup", identity: target.identity, button: 0, buttons: 0 },
    { type: "click", identity: target.identity, button: 0, buttons: 0 },
  ] });
  await sink.record("hub-browser-desktop-trusted-click", { target, probe }, { phase: "executing", owner: OWNER });
}

// Scenario-owned, bounded observation of public Hub DTOs. Keep original invoke
// arguments, receiver, returned promise and thrown errors completely unchanged.
async function installModelCommandObservation(cdp) {
  await cdp.evaluate(`(() => {
    const key = Symbol.for('moyai.e2e.hub-model-command-observation');
    if (window[key]) throw new Error('Hub command observation already installed');
    const bridge = window.__TAURI_INTERNALS__, original = bridge.invoke, rows = [];
    let sequence = 0;
    function record(row) { rows.push(row); if (rows.length > 96) rows.shift(); }
    function wrapped(...args) {
      const name = args[0], observed = ['hub_save_review','hub_refresh','desktop_state'].includes(name);
      const order = observed ? ++sequence : 0;
      const result = Reflect.apply(original, this, args);
      if (observed) Promise.resolve(result).then(value => {
        const hub = name === 'desktop_state' ? value?.hub : value;
        if (!hub) return;
        try { record({order,name,context:args[1]?.context ?? null,expectedSettingsRevision:args[1]?.expectedSettingsRevision ?? null,
          outcome:'resolved',hub:structuredClone(hub)}); } catch {}
      }, () => record({order,name,outcome:'rejected'}));
      return result;
    }
    bridge.invoke = wrapped;
    window[key] = { finish() { if (bridge.invoke === wrapped) bridge.invoke = original; delete window[key]; return rows; } };
  })()`);
}

async function finishModelCommandObservation(cdp, sink) {
  const rows = await cdp.evaluate(`(() => { const value = window[Symbol.for('moyai.e2e.hub-model-command-observation')]; return value ? value.finish() : []; })()`);
  await sink.record("hub-model-command-observation", { rows, capacity:96 }, { phase:"executing", owner:OWNER });
}

export async function chooseModel(input, cdp, name, modelId, sink) {
  const section = name === "main" ? "provider" : name === "side_chat" ? "side-chat" : "approve";
  const href = `#settings-${section}`;
  await trustedClick(input, cdp, { selector: `.settings-nav a[href="${href}"]`, identity: { tag: "A", href } }, sink);
  const target = byId(`ai-${name}-model`, "SELECT");
  const values = await cdp.evaluate(`Array.from(document.querySelector(${JSON.stringify(target.selector)}).options).filter(o => !o.disabled).map(o => o.value)`);
  const index = values.indexOf(modelId);
  if (index < 0) throw fail("Registered model is absent from dropdown", { name, modelId });
  await trustedClick(input, cdp, target, sink); await input.pressKey("Home");
  for (let i = 0; i < index; i++) await input.pressKey("ArrowDown");
  await input.pressKey("Enter");
  await wait("Model dropdown retains the chosen model", () => cdp.evaluate(`document.querySelector(${JSON.stringify(target.selector)})?.value`), value => value === modelId);
}

async function waitModelSaveState(cdp, name, enabled) {
  const route = name === "side_chat" ? "side" : name;
  await wait(`Desktop ${name} model save is ${enabled ? "enabled" : "disabled"}`, () => cdp.evaluate(
    `document.querySelector('[data-ai-connection="${name}"] button[data-action="hub-save-${route}"]')?.disabled`), value => value === !enabled);
}

export function createHubBrowserEnrollmentScenario(options = {}) {
  const settings = normalizeHubBrowserOptions(options);
  const state = { resource: null, input: null, nativeOwner: null, nativeCandidate: null, nativeBefore: null,
    importDispatched: false, inputFailures: [], close: null };
  return Object.freeze({
    id: "hub.browser-enrollment", productOracle: "pass", manualGate: "not_required", databaseRequired: true,
    async prepare(args) {
      await prepareShellBaseline(args);
      state.resource = await startHubBrowserResource({ ...args, options: settings });
    },
    async execute({ context, runtime, driver: initialCdp, sink, host }) {
      let cdp = initialCdp;
      const resource = state.resource, { page, hub, provider } = resource;
      await acquireInteractiveShell({ context, driver: cdp, sink }, { evidenceOwner: OWNER, screenshotStem: "hub-browser-desktop-shell" });
      let input = state.input = new WebviewInput(cdp, { probeId: "hub-browser-enrollment" });
      try {
      await input.installProbe();
      await page.goto(hub.url);
      await page.locator("#management-status").filter({ hasText: "Hub本体に接続中" }).waitFor();
      await page.locator('nav a[href="#models"]').click();
      await openHubRegister(page); await page.locator("#endpoint").fill(provider.url);
      provider.setModels(["fixture-alpha", "fixture-beta", "fixture-gamma"]);
      await page.locator("#profile").selectOption("openai_compatible_chat");
      await page.locator("#discover").click();
      await page.locator('#model option[value="fixture-alpha"]').waitFor({ state: "attached" });
      for (const [model, label, tools] of [["fixture-alpha", "Enrollment Main", true], ["fixture-beta", "Enrollment Side", true], ["fixture-gamma", "Enrollment Approve", false]]) {
        await openHubRegister(page); await page.locator("#model").selectOption(model);
        await page.locator("#label").fill(label);
        await page.locator("#allow-tools").setChecked(tools);
        await page.locator("#register").click();
        await page.locator("#model-rows tr").filter({ hasText: label }).waitFor();
      }
      const registered = await hub.command("hub_snapshot");
      const models = registered.store.catalog.models;
      if (models.length !== 3 || new Set(models.map(model => model.label)).size !== 3
        || models.find(model => model.label === "Enrollment Approve")?.capabilities.includes("tools") !== false) {
        throw fail("Hub must contain three browser-registered models including a text-only Approve model", { models });
      }
      await resource.screenshot("hub-browser-registered-models");
      await page.locator('nav a[href="#device-network"]').click();
      await page.locator("#network-ip").fill("127.0.0.1");
      await page.locator("#network-port").fill(String(hub.networkPort));
      await page.locator("#network-start").click();
      await page.locator("#network-stop").waitFor({ state: "visible" });
      await hub.observeNetwork();
      await enrollDesktopFromHubBrowser({ resource, context, runtime, cdp, input, sink, nativeState: state });
      await installModelCommandObservation(cdp);
      await trustedClick(input, cdp, action("show-config", '[data-surface="hub"]'), sink);
      const connected = await wait("Enrollment automatically connects the model catalog", () => invokeDesktopCommand(cdp, "hub_projection"), value => value.status === "connected" && value.catalog?.models.length === 3);
      await wait("Desktop displays the unified readonly connection and model dropdowns", () => cdp.evaluate(`(() => {
        const selects = [...document.querySelectorAll('select[data-hub-field$=":choice"]')];
        const endpoints = [...document.querySelectorAll('.ai-connection input[readonly]')];
        return selects.length === 3 && selects.every(row => !row.disabled) && endpoints.length === 6
          && !document.querySelector('#hub-token');
      })()`), Boolean);
      await trustedClick(input, cdp, action("hub-refresh", '[data-ai-connection="main"]'), sink);
      await wait("Model refresh finishes in the same form", () => cdp.evaluate(`!document.querySelector('[data-ai-connection="main"] button[data-action="hub-refresh"]')?.disabled`), Boolean);
      await captureScenarioScreenshot({ cdp, sink, name: "hub-models-visible-refresh", owner: OWNER });
      await wait("Unconfigured Approve visibly inherits Main", () => cdp.evaluate(`document.querySelector('[data-ai-connection="approve"] [data-settings-passive="ai-approve-inheritance"]')?.textContent`), text => text?.includes("Approveは未設定"));
      const selected = Object.fromEntries([["main", "Enrollment Main"], ["side_chat", "Enrollment Side"], ["approve", "Enrollment Approve"]].map(([name, label]) => {
        const matches = connected.catalog.models.filter(model => model.label === label);
        if (matches.length !== 1) throw fail("Desktop catalog does not match browser registration", { label });
        return [name, matches[0].id];
      }));
      for (const name of ["main", "side_chat", "approve"]) {
        await chooseModel(input, cdp, name, selected[name], sink);
        const route = name === "side_chat" ? "side" : name;
        await sink.record("hub-model-before-save", { context: name, hub: await invokeDesktopCommand(cdp, "hub_projection"),
          form: await cdp.evaluate(`(() => { const form = document.querySelector('[data-ai-connection="${name}"]'); return { text: form?.innerText, buttons: [...(form?.querySelectorAll('button') ?? [])].map(button => ({action:button.dataset.action,disabled:button.disabled})), value: form?.querySelector('select')?.value }; })()`),
        }, { phase: "executing", owner: OWNER });
        await captureScenarioScreenshot({ cdp, sink, name: `hub-model-${name}-before-save`, owner: OWNER });
        await trustedClick(input, cdp, action(`hub-save-${route}`, `[data-ai-connection="${name}"]`), sink);
        await wait(`Desktop ${name} saves an independent explicit model`, () => invokeDesktopCommand(cdp, "hub_projection"), value => value[`${name}_confirmation`] === "confirmed"
          && value[`${name}_uses_default`] === false && value[`${name}_review`]?.selection.preferred_model_id === selected[name]);
        if (name === "approve") await wait("Saved Approve removes its inheritance notice without closing Settings",
          () => cdp.evaluate(`Boolean(document.querySelector('[data-settings-passive="ai-approve-inheritance"]'))`), value => !value);
      }
      for (const name of ["main", "side_chat", "approve"]) {
        const alternative = selected[name === "main" ? "side_chat" : "main"];
        await chooseModel(input, cdp, name, alternative, sink);
        await waitModelSaveState(cdp, name, true);
        await chooseModel(input, cdp, name, selected[name], sink);
        await waitModelSaveState(cdp, name, false);
      }
      const beforeReconnect = await invokeDesktopCommand(cdp, "hub_projection");
      await page.locator('nav a[href="#device-network"]').click();
      await page.locator("#network-stop").click();
      await wait("Hub network stops without closing Desktop settings", () => hub.observeNetwork(), value => !value.server.running);
      await wait("Desktop observes the stopped Hub", () => cdp.evaluate(`document.querySelector('#ai-main-model')?.disabled`), value => value === true, 45_000);
      await page.locator("#network-start").click();
      await wait("Hub network restarts on the same saved endpoint", () => hub.observeNetwork(), value => value.server.running);
      const afterReconnect = await wait("Desktop reconnects without an explicit model refresh", () => invokeDesktopCommand(cdp, "hub_projection"),
        value => BigInt(value.connection_generation) > BigInt(beforeReconnect.connection_generation)
          && independentSelectionsAccepted(value, selected.main, selected.side_chat, selected.approve), 45_000);
      await wait("Reconnected settings display three editable models", () => cdp.evaluate(`['main','side_chat','approve'].every(name => document.querySelector('#ai-'+name+'-model')?.disabled === false)`), Boolean);
      await sink.record("hub-model-reverted-reconnect", { before: beforeReconnect, after: afterReconnect, explicit_model_refresh: false }, { phase: "executing", owner: OWNER });
      for (const name of ["main", "side_chat", "approve"]) {
        const route = name === "side_chat" ? "side" : name;
        const alternative = selected[name === "main" ? "side_chat" : "main"];
        for (const modelId of [alternative, selected[name]]) {
          await chooseModel(input, cdp, name, modelId, sink);
          await waitModelSaveState(cdp, name, true);
          if (modelId === alternative) await captureScenarioScreenshot({ cdp, sink, name: `hub-model-${name}-after-reconnect`, owner: OWNER });
          await trustedClick(input, cdp, action(`hub-save-${route}`, `[data-ai-connection="${name}"]`), sink);
          const saved = await wait(`Desktop ${name} saves after reverting and reconnecting`, () => invokeDesktopCommand(cdp, "hub_projection"),
            value => value[`${name}_confirmation`] === "confirmed" && value[`${name}_uses_default`] === false
              && value[`${name}_review`]?.selection.preferred_model_id === modelId);
          await sink.record("hub-model-after-reconnect-saved", { context: name, model_id: modelId, review: saved[`${name}_review`] }, { phase: "executing", owner: OWNER });
        }
      }
      const accepted = await wait("Desktop Main, Sub and Approve independently use Hub selections", () => invokeDesktopCommand(cdp, "hub_projection"), value => independentSelectionsAccepted(value, selected.main, selected.side_chat, selected.approve)
        && value.approve_review.selection.required_capabilities.length === 0);
      await captureScenarioScreenshot({ cdp, sink, name: "hub-browser-desktop-model-selection", owner: OWNER });
      await resource.screenshot("hub-browser-approved-device");
      await sink.record("hub-browser-independent-model-selection", { hub_id: accepted.hub_id, revision: accepted.catalog.revision,
        main: accepted.main_review, side_chat: accepted.side_chat_review, approve: accepted.approve_review }, { phase: "executing", owner: OWNER });
      if (resource.pageErrors().length) throw fail("Hub browser reported page errors", resource.pageErrors());
      await trustedClick(input, cdp, action("close-overlay", ".settings-modal"), sink);
      const shell = await wait("The enrolled Desktop returns to an interactive shell", () => observeConnectedShell(cdp),
        value => connectedShellAccepted(value, selected.main, selected.side_chat, selected.approve));
      await sink.record("hub-browser-enrolled-shell", { device_id: shell.state.device_network.device_id,
        async_polling_required: shell.state.async_polling_required, pending_async_operations: shell.state.pending_async_operations,
        prompt_enabled: shell.prompt_enabled, prompt_center_hit: shell.prompt_center_hit, blocking_dialogs: shell.blocking_dialogs,
      }, { phase: "executing", owner: OWNER });
      await captureScenarioScreenshot({ cdp, sink, name: "hub-browser-desktop-finished", owner: OWNER });
      await finishModelCommandObservation(cdp, sink);
      await input.cleanup(); state.input = null;
      const restarted = await host.restart({ context, scenario: this, sink, driver: cdp, phase: "executing" });
      cdp = restarted.driver;
      const coldShell = await wait("Cold enrolled Desktop returns to its interactive shell", () => observeConnectedShell(cdp),
        value => connectedShellAccepted(value, selected.main, selected.side_chat, selected.approve));
      await sink.record("hub-browser-cold-shell", { async_polling_required: coldShell.state.async_polling_required,
        pending_async_operations: coldShell.state.pending_async_operations, prompt_enabled: coldShell.prompt_enabled,
        prompt_center_hit: coldShell.prompt_center_hit, blocking_dialogs: coldShell.blocking_dialogs,
      }, { phase: "executing", owner: OWNER });
      await captureScenarioScreenshot({ cdp, sink, name: "hub-browser-cold-shell", owner: OWNER });
      input = state.input = new WebviewInput(cdp, { probeId: "hub-browser-enrollment-g2" });
      await input.installProbe();
      await installModelCommandObservation(cdp);
      const restored = await wait("Cold Desktop reconfirms the three saved model selections", () => invokeDesktopCommand(cdp, "hub_projection"),
        value => independentSelectionsAccepted(value, selected.main, selected.side_chat, selected.approve));
      for (const name of ["main", "side_chat", "approve"]) {
        if (restored.hub_id !== accepted.hub_id || JSON.stringify(restored[`${name}_review`]) !== JSON.stringify(accepted[`${name}_review`])
          || restored[`${name}_uses_default`] !== false) throw fail("Cold Desktop changed the saved role selection", { name, before: accepted, restored });
      }
      await trustedClick(input, cdp, action("show-config", "aside.sidebar"), sink);
      const restoredForm = await wait("Cold Settings visibly restores each independent model", () => cdp.evaluate(`(() => {
        const selected = ${JSON.stringify(selected)}, choices = Object.fromEntries(Object.keys(selected).map(name => [name, document.querySelector('#ai-' + name + '-model')?.value]));
        return { choices, inherited: Boolean(document.querySelector('[data-settings-passive="ai-approve-inheritance"]')),
          ready: Object.keys(selected).every(name => choices[name] === selected[name]) };
      })()`), value => value.ready && !value.inherited);
      await sink.record("hub-browser-cold-model-selection", { restart: restarted.restart, hub_id: restored.hub_id,
        main: restored.main_review, side_chat: restored.side_chat_review, approve: restored.approve_review,
        text_only_approve: true, form: restoredForm }, { phase: "executing", owner: OWNER });
      await captureScenarioScreenshot({ cdp, sink, name: "hub-browser-cold-model-selection", owner: OWNER });
      await trustedClick(input, cdp, action("close-overlay", ".settings-modal"), sink);
      await wait("Cold Settings closes before the next sidebar action", () => observeConnectedShell(cdp),
        value => connectedShellAccepted(value, selected.main, selected.side_chat, selected.approve));
      await trustedClick(input, cdp, action("show-hub", "aside.sidebar"), sink);
      await trustedClick(input, cdp, byId("hub-tab-devices"), sink);
      const sharedShortcut = await wait("Connected device panel has rendered its shared-work shortcut", async () =>
        (await input.observeExactTarget(byId("device-network-open-shared"))).observation, value => value.visible);
      if (!sharedShortcut.center_in_viewport || !sharedShortcut.center_in_scroll_clip) {
        throw fail("Connected Desktop exposes the shared-work shortcut without scrolling", sharedShortcut);
      }
      await captureScenarioScreenshot({ cdp, sink, name: "hub-connection-next-steps", owner: OWNER });
      await trustedClick(input, cdp, byId("device-network-open-shared"), sink);
      const sharedEntry = await wait("Connection card opens shared work without reimport or password login", () => cdp.evaluate(`(async () => {
        const state = await window.__TAURI_INTERNALS__.invoke('desktop_state');
        const shared = await window.__TAURI_INTERNALS__.invoke('shared_work_projection');
        const login = document.querySelector('#shared-username');
        return { overlay: state.overlay, hub_project_open: state.hub_project_open, connected: shared.connected, principal: shared.principal,
          login_visible: Boolean(login && login.getClientRects().length && !login.closest('[hidden], [inert]')) };
      })()`), value => value.hub_project_open === true && value.overlay === "none" && value.connected && value.principal && !value.login_visible);
      await sink.record("hub-connection-shared-entry", sharedEntry, { phase: "executing", owner: OWNER });
      await captureScenarioScreenshot({ cdp, sink, name: "hub-connection-shared-ready", owner: OWNER });
      return { acquisition: "pass", oracle: "pass", manual: "not_required" };
      } finally {
        try { await finishModelCommandObservation(cdp,sink); } catch { state.inputFailures.push("model-command-observation-cleanup-failed"); }
        try { await input.cleanup(); } catch (error) { state.inputFailures.push(error?.code ?? "input-cleanup-failed"); }
        state.input = null;
      }
    },
    requestGracefulExit: cdp => requestHubEnrollmentExit(cdp, state),
    async quiesce() {
      if (state.input) {
        try { await state.input.cleanup(); } catch (error) { state.inputFailures.push(error?.code ?? "input-cleanup-failed"); }
        state.input = null;
      }
      state.close ??= state.resource ? await state.resource.close() : { pass: true, started: false };
      return { input: state.close.pass && state.inputFailures.length === 0 ? "pass" : "fail",
        resources: [{ kind: "hub-browser", close: state.close, input_failures: state.inputFailures }] };
    },
    async cleanup() { return { input: state.close?.pass && state.inputFailures.length === 0 ? "pass" : "fail", resources: [] }; },
  });
}

export async function importDesktopHubParticipationFile({ context, runtime, cdp, input, sink, nativeState: state, importPath, entry = "hub" }) {
  if (!["hub", "initial-setup", "shared-work"].includes(entry)) throw new TypeError("Unknown Hub participation GUI entry");
  if (entry === "hub") {
    if ((await invokeDesktopCommand(cdp, "desktop_state")).overlay !== "hub") await trustedClick(input, cdp, action("show-hub", "aside.sidebar"), sink);
    await trustedClick(input, cdp, byId("hub-tab-devices"), sink);
  }
  await wait("Desktop is ready to import Hub config", () => invokeDesktopCommand(cdp, "device_network_projection"), value => value.enrollment === "unconfigured");
  state.nativeOwner = { executionRoot: context.root, ownerPath: runtime.desktop_owner_path, expectedOwner: runtime.desktop_owner };
  state.nativeBefore = await snapshotOwnedTopLevelWindows(state.nativeOwner);
  state.importDispatched = true;
  await trustedClick(input, cdp, entry === "shared-work" ? action("shared-import", ".shared-work") : byId(entry === "initial-setup" ? "initial-setup-hub" : "device-network-import"), sink);
  const native = await wait("Exact Desktop native config picker", async () => {
    const windows = await snapshotOwnedTopLevelWindows(state.nativeOwner);
    try { return selectFreshOwnedRootWindow(state.nativeBefore, windows, runtime.desktop_owner, { expectedClassName: "#32770" }); }
    catch (error) { if (error?.code === "native-window-cardinality" && error.evidence?.fresh_windows?.length === 0) return null; throw error; }
  }, Boolean);
  state.nativeCandidate = native;
  const nativeCapture = await captureOwnedWindowPng({ ...state.nativeOwner, candidate: native });
  if (nativeCapture.available) await sink.writeBytes("screenshots/hub-browser-native-config-picker.png", nativeCapture.bytes);
  const selection = await openFilePathInOwnedNativeDialog({ ...state.nativeOwner, candidate: native, selectedPath: importPath });
  await wait("Desktop native config picker closed", () => probeExactOwnedWindow({ ...state.nativeOwner, candidate: native }), value => !value.live);
  state.nativeCandidate = null; state.importDispatched = false;
  await sink.record("hub-browser-native-config-import", { selection, path: importPath }, { phase: "executing", owner: OWNER });
}

/** GUI enrollment shared by combined Desktop scenarios; nativeState owns interrupted picker cleanup. */
export async function enrollDesktopFromHubBrowser({ resource, context, runtime, cdp, input, sink, nativeState: state, entry = "hub", onEnrollmentError = null }) {
  const { page, hub } = resource;
  await openHubView(page, "device-network");
  const downloading = page.waitForEvent("download");
  await page.locator("#network-save-config").click();
  const download = await downloading;
  if (download.suggestedFilename() !== "hub-config.moyai-join") throw fail("Unexpected Hub config download filename", {});
  const importPath = path.join(context.paths.workspace, "hub-config.moyai-join");
  await download.saveAs(importPath);
  const config = await readFile(importPath, "utf8");
  if (!config.includes("BEGIN CERTIFICATE") || config.includes("PRIVATE KEY") || !config.includes(`127.0.0.1:${hub.networkPort}`)) {
    throw fail("Downloaded participation config must contain this Hub URL and public CA only", {});
  }
  await importDesktopHubParticipationFile({ context, runtime, cdp, input, sink, nativeState: state, importPath, entry });
  const requested = await wait("Desktop finishes its enrollment request", () => invokeDesktopCommand(cdp, "device_network_projection"), value => value.enrollment === "error" || value.enrollment === "pending" && value.request_id);
  if (requested.enrollment === "error") {
    if (!onEnrollmentError) throw fail("Desktop enrollment was rejected", { error: requested.error });
    await onEnrollmentError(requested);
  }
  const pending = await wait("Desktop displays pending enrollment before approval", () => invokeDesktopCommand(cdp, "device_network_projection"), value => value.enrollment === "pending" && value.request_id);
  await wait("Desktop visible approval pending status", () => cdp.evaluate(`document.querySelector('[data-settings-passive="device-network-enrollment"]')?.textContent`), value => value?.includes("承認待ち"));
  await captureScenarioScreenshot({ cdp, sink, name: "hub-browser-desktop-pending", owner: OWNER });
  await page.locator('nav a[href="#clients"]').click();
  const row = page.locator(`[data-id="request:${pending.request_id}"]`);
  await row.waitFor();
  const request = (await hub.observeNetwork()).join_requests.find(value => value.request_id === pending.request_id);
  await resource.screenshot("hub-browser-pending-device");
  await row.locator("button[data-network-action]").click();
  await page.locator("#join-project-save").click();
  await page.locator("#join-project-dialog").waitFor({ state: "hidden" });
  const active = await wait("Approved Desktop enrolls without a code or restart", async () => ({
    network: await invokeDesktopCommand(cdp, "device_network_projection"), snapshot: await hub.observeNetwork(),
  }), value => enrollmentAccepted(value.network, value.snapshot), 45_000);
  await wait("Desktop visible enrolled status", () => cdp.evaluate(entry === "shared-work"
    ? `Boolean(document.querySelector('.shared-work [data-shared-region="account"]')?.getClientRects().length) && !document.querySelector('.shared-work [data-shared-region="connection"]')`
    : `document.querySelector('[data-settings-passive="device-network-enrollment"]')?.textContent?.includes('Hubに接続済み')`), value => value === true);
  await sink.record("hub-browser-desktop-approved", { device_id: active.network.device_id,
    request_id: pending.request_id, hub_device_count: active.snapshot.devices.length }, { phase: "executing", owner: OWNER });
  const device = active.snapshot.devices.find(value => value.device_id === active.network.device_id);
  return { network: active.network, requestId: pending.request_id, keySha256: request?.key_sha256, certificateSha256: device?.certificate_sha256 };
}

export async function requestHubEnrollmentExit(cdp, state) {
  // An interrupted native picker must be settled before requesting the ordinary Desktop exit.
  if (state.importDispatched && state.nativeOwner) {
    try {
      const current = await snapshotOwnedTopLevelWindows(state.nativeOwner);
      let candidate = state.nativeCandidate;
      if (!candidate) {
        try { candidate = selectFreshOwnedRootWindow(state.nativeBefore, current, state.nativeOwner.expectedOwner, { expectedClassName: "#32770" }); }
        catch (error) { if (error?.code !== "native-window-cardinality" || error.evidence?.fresh_windows?.length !== 0) throw error; }
      }
      if (candidate && (await probeExactOwnedWindow({ ...state.nativeOwner, candidate })).live) await closeOwnedWindowForCleanup({ ...state.nativeOwner, candidate });
      state.nativeCandidate = null; state.importDispatched = false;
    } catch { return { requested: false, reason: "hub-browser-native-dialog-cleanup-failed" }; }
  }
  return requestGracefulExit(cdp);
}
