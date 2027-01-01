import { fileURLToPath } from "node:url";
import { DesktopE2eError } from "../core/execution.mjs";
import { DesktopCommandProbe, assertExactDesktopCommandSequence } from "../drivers/desktop_command_probe.mjs";
import { WebviewInput } from "../drivers/webview_input.mjs";
import { prepareDesktopFixture } from "./fixture.mjs";
import { action, trustedClick, wait } from "./hub_browser_enrollment.mjs";
import { captureScenarioScreenshot, invokeDesktopCommand } from "./observations.mjs";
import { acquireInteractiveShell, requestGracefulExit } from "./shell_baseline.mjs";

const id = "settings.memory", owner = `scenario:${id}`;
const config = '[role="dialog"][aria-labelledby="config-dialog-title"]';
const view = { request: { op: "view" } };

async function observe(cdp) {
  return cdp.evaluate(`(() => {
    const modals = document.querySelectorAll("dialog.project-memory[open]");
    const memory = modals[0];
    const toggle = memory?.querySelector('[data-memory="toggle"][role="switch"]');
    return {
      count: modals.length,
      settings: Boolean(document.querySelector('${config}')),
      focus: document.activeElement?.dataset.memory ?? document.activeElement?.dataset.action,
      shown: Boolean(toggle?.getClientRects().length),
      checked: toggle?.getAttribute("aria-checked"),
      busy: memory?.getAttribute("aria-busy") === "true",
      status: memory?.querySelector("[role=status]")?.innerText,
      text: memory?.innerText,
    };
  })()`);
}

async function checkMemory(cdp, sink, enabled) {
  const input = new WebviewInput(cdp, { probeId: "memory-input" });
  const commands = new DesktopCommandProbe(cdp, { probeId: "memory-commands", commands: ["project_memory"] });
  const persisted = await invokeDesktopCommand(cdp, "project_memory", view);
  if (persisted.enabled !== enabled || (enabled ? !persisted.revision : persisted.revision !== null)) {
    throw new DesktopE2eError("product", "memory-setting-mismatch", "Memory did not reflect first use or the saved choice", { enabled });
  }
  const click = target => trustedClick(input, cdp, target, sink);
  const check = (label, predicate) => wait(label, () => observe(cdp), predicate, 8_000);
  try {
    await input.installProbe();
    await commands.install();
    await click(action("show-config", "aside.sidebar"));
    await click({ selector: `${config} a[href="#settings-memory"]`, identity: { tag: "A", href: "#settings-memory" } });
    await click(action("memory-settings", config));
    const state = await check("Memory switch, cost and history notice", s => s.count === 1 && s.shown && s.settings
      && s.checked === String(enabled) && s.text.includes("利用料") && s.text.includes("履歴に残ります"));
    await captureScenarioScreenshot({ cdp, sink, name: enabled ? "first-use-on" : "still-off", owner });
    if (state.focus === "close") await input.pressKey("Tab");
    await check("Memory toggle has keyboard focus", s => s.focus === "toggle");
    await input.pressKey("Enter");
    const changed = await check("Toggle saves once and keeps keyboard focus", s =>
      s.shown && !s.busy && s.focus === "toggle" && s.checked === String(!enabled)
        && s.status.includes(enabled ? "オフ" : "オン"));
    await input.pressKey("Escape");
    await check("Escape dismisses only the inner dialog", s =>
      s.count === 0 && s.settings && s.focus === "memory-settings");
    await click(action("close-overlay", config));
    await check("Settings close", s => !s.settings && !s.count);
    // The command observer must not expose note text or any other memory payload.
    const redacted = { command: "project_memory", args: { request: "[redacted]" } };
    assertExactDesktopCommandSequence(await commands.snapshot(), { expected: [redacted, redacted] });
    const saved = await invokeDesktopCommand(cdp, "project_memory", view);
    if (saved.enabled !== !enabled || (enabled ? saved.revision !== null : !saved.revision)) {
      throw new DesktopE2eError("product", "memory-not-saved", "Stored memory choice differs from the switch");
    }
    await sink.record("memory-choice", { enabled, after: changed.checked, status: changed.status }, { phase: "executing", owner });
  } finally {
    try { await commands.remove(); } finally { await input.cleanup(); }
  }
}

export function createMemorySettingsScenario() {
  return {
    id, productOracle: "pass", manualGate: "not_required", databaseRequired: true, requestGracefulExit,
    async prepare({ context, sink, phase }) {
      await prepareDesktopFixture({ context, sink, phase, owner,
        configSourcePath: fileURLToPath(new URL("../fixtures/shell-baseline.config.toml", import.meta.url)) });
    },
    async execute({ context, driver, host, sink }) {
      await acquireInteractiveShell({ context, driver, sink }, { evidenceOwner: owner, screenshotStem: "initial" });
      await checkMemory(driver, sink, true);
      const restarted = await host.restart({ context, scenario: this, sink, driver, phase: "executing" });
      await acquireInteractiveShell({ context, driver: restarted.driver, sink }, { evidenceOwner: owner, screenshotStem: "restarted" });
      await checkMemory(restarted.driver, sink, false);
      return { acquisition: "pass", oracle: "pass", manual: "not_required" };
    },
    async quiesce() { return { input: "pass", resources: [] }; },
    async cleanup() { return { input: "pass", resources: [] }; },
  };
}
