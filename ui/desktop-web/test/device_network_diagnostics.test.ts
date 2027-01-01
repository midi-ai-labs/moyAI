import assert from "node:assert/strict";
import test from "node:test";
import { dispatchAction, type ActionContext } from "../src/actions.ts";
import { acceptDeviceNetworkProjection, editDeviceNetworkField } from "../src/device_network_state.ts";
import { deviceCanDiagnose, deviceDiagnosticKey, renderDeviceDiagnostic, type DeviceDiagnosticResult } from "../src/device_network_diagnostics.ts";
import { desktopState } from "./desktop_state_fixture.ts";
import { actionContext } from "./action_context_fixture.ts";
import { deviceProjection, deviceUiFixture } from "./device_network_fixture.ts";

function result(overrides: Partial<DeviceDiagnosticResult> = {}): DeviceDiagnosticResult {
  return { scope: "hub", device_id: null, profile_id: null, revision: "3", generation: "7", checked_at: "1788742800000",
    stages: [{ key: "tls", label: "TLS", status: "pass", detail: "本人確認済み", hint: null },
      { key: "firewall", label: "別端末からの到達", status: "skipped", detail: "この端末内だけでは未確認", hint: "Windowsのファイアウォールを確認してください。" }],
    local_ipv4: ["192.168.1.22"], ...overrides };
}
async function withContext(invoke: (name: string, args: Record<string, unknown>) => Promise<unknown>,
  run: (value: { context: ActionContext; local: ReturnType<typeof deviceUiFixture>; view: { overlay: string } }) => Promise<void>) {
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  const local = deviceUiFixture();
  const view = desktopState({ overlay: "hub" });
  const context = actionContext(view);
  context.uiState.deviceNetwork = local;
  Object.defineProperty(globalThis, "window", { configurable: true, value: { __TAURI_INTERNALS__: { invoke } } });
  try { await run({ context, local, view }); }
  finally { if (original) Object.defineProperty(globalThis, "window", original); else delete (globalThis as Record<string, unknown>).window; }
}

async function diagnose(context: ActionContext, scope: "hub" | "gateway") {
  const id = "device-network-diagnose-" + scope;
  assert.equal(await dispatchAction(id, context, { index: -1, value: "" }), true, id);
}

test("Hub and AI connection checks remain separate and never report skipped steps as successes", async () => {
  for (const scope of ["hub", "gateway"] as const) {
    const calls: { name: string; args: unknown }[] = [];
    await withContext(async (name, args) => { calls.push({ name, args }); return result({ scope }); },
      async ({ context, local }) => {
        const other = scope === "gateway" ? "hub" : "gateway";
        await diagnose(context, scope);
        assert.deepEqual(calls, [{ name: "device_network_diagnose", args: { scope, expectedRevision: "3", expectedGeneration: "7" } }]);
        assert.equal(local.projection?.peers.some(peer => peer.selected), false);
        const html = renderDeviceDiagnostic(local, scope);
        assert.match(html, /確認済み/);
        assert.match(html, /未実施/);
        assert.match(html, /ファイアウォール/);
        assert.doesNotMatch(html, /Invalid Date|すべて.*成功/);
        assert.deepEqual(local.diagnostics[deviceDiagnosticKey(scope)].local_ipv4, ["192.168.1.22"]);
        assert.equal(local.diagnostics[deviceDiagnosticKey(other)], undefined);
        assert.doesNotMatch(renderDeviceDiagnostic(local, other), /確認済み|ファイアウォール/);
      });
  }
});

test("an in-flight old diagnosis cannot survive a newer owner and never replaces the current execution choice", async () => {
  let release!: (value: DeviceDiagnosticResult) => void;
  const deferred = new Promise<DeviceDiagnosticResult>(resolve => { release = resolve; });
  let calls = 0;
  await withContext(async () => { ++calls; return deferred; }, async ({ context, local }) => {
    editDeviceNetworkField(local, "execution_access", "full_access", false);
    const first = diagnose(context, "hub");
    assert.equal(deviceCanDiagnose(local, "hub"), false);
    await diagnose(context, "hub");
    assert.equal(calls, 1);
    acceptDeviceNetworkProjection(local, deviceProjection({ generation: "8" }));
    release(result());
    await first;
    assert.deepEqual(local.diagnostics, {});
    assert.equal(local.executionAccess, "full_access");
    assert.equal(local.diagnosticPending, null);
  });
});

test("diagnosis rejects mismatched identity and invalidates previous facts when settings change", async () => {
  await withContext(async () => result({ device_id: "unexpected-device" }), async ({ context, local }) => {
    await diagnose(context, "hub");
    assert.deepEqual(local.diagnostics, {});
    assert.match(local.diagnosticErrors[deviceDiagnosticKey("hub")], /診断対象/);
    local.diagnostics[deviceDiagnosticKey("gateway")] = result({ scope: "gateway" });
    acceptDeviceNetworkProjection(local, deviceProjection({ revision: "4", generation: "8" }));
    assert.deepEqual(local.diagnostics, {});
    assert.deepEqual(local.diagnosticErrors, {});
    assert.doesNotMatch(renderDeviceDiagnostic(local, "gateway"), /ファイアウォール/);
  });
});
