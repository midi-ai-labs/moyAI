import assert from "node:assert/strict";
import test from "node:test";
import { dispatchAction, type ActionContext } from "../src/actions.ts";
import { loadDeviceNetwork, refreshDeviceNetworkJobs, stopDeviceNetworkJob } from "../src/device_network_actions.ts";
import { actionContext } from "./action_context_fixture.ts";
import { desktopState } from "./desktop_state_fixture.ts";
import { acceptDeviceNetworkProjection, devicePeerKey, editDeviceNetworkField, type DeviceNetworkProjection } from "../src/device_network_state.ts";
import { deviceProjection, deviceUiFixture } from "./device_network_fixture.ts";
import { renderDeviceNetwork } from "../src/device_network_render.ts";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
function fixture() {
  const local = deviceUiFixture();
  const view = desktopState({ overlay: "hub" });
  const context = actionContext(view);
  context.uiState.deviceNetwork = local;
  context.uiState.hub.tab = "devices";
  return { context, local, view };
}
async function network(context: ActionContext, action: string, value = "") {
  assert.equal(await dispatchAction("device-network-" + action, context, { index: -1, value }), true, action);
}
async function withContext(invoke: (name: string, args: Record<string, unknown>) => Promise<unknown>, run: (value: ReturnType<typeof fixture>) => Promise<void>) {
  const value = fixture();
  const original = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { configurable: true, value: { __TAURI_INTERNALS__: { invoke } } });
  try { await run(value); }
  finally {
    if (original) Object.defineProperty(globalThis, "window", original);
    else delete (globalThis as Record<string, unknown>).window;
  }
}

test("public configuration import starts approval enrollment without caller name, code or receiver authority", async () => {
  const calls: { name: string; args: Record<string, unknown> }[] = [];
  await withContext(async (name, args) => {
    calls.push({ name, args });
    return deviceProjection({ device_id: null, enrollment: "pending", can_join: false, request_id: "request-a", local_ipv4: "192.168.2.10", generation: "8" });
  }, async ({ context, local }) => {
    acceptDeviceNetworkProjection(local, deviceProjection({ device_id: null, enrollment: "unconfigured", can_join: false }));
    await network(context, "import");
    assert.deepEqual(calls, [{name:"device_network_import", args:{expectedRevision:"3",expectedGeneration:"7"}}]);
    assert.equal(local.projection?.enrollment, "pending");
    assert.match(local.notice, /承認を待っています/);
    assert.equal(local.receiverConfirmed, false);
    assert.equal(local.projection?.receiver.enabled, false);
    assert.equal(local.projection?.peers.some(peer => peer.selected), false);
  });
});

test("a failed file import refreshes its target before retry and never submits a second in-flight request", async () => {
  const recovery = deferred<DeviceNetworkProjection>();
  const calls: { name: string; args: Record<string, unknown> }[] = [];
  await withContext(async (name, args) => {
    calls.push({ name, args });
    if (name === "device_network_projection") return recovery.promise;
    if (calls.length === 1) throw "enrollment_denied";
    return deviceProjection({ revision: "5", generation: "9", device_id: null, enrollment: "pending", request_id: "new" });
  }, async ({ context, local }) => {
    acceptDeviceNetworkProjection(local, deviceProjection({ device_id: null, enrollment: "unconfigured" }));
    const first = network(context, "import");
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(local.pending, "import");
    await network(context, "import");
    assert.deepEqual(calls.map(call => call.name), ["device_network_import", "device_network_projection"]);
    recovery.resolve(deviceProjection({ device_id: null, enrollment: "error", revision: "4", generation: "8" }));
    await first;
    assert.match(local.error, /参加申請/);
    assert.equal(local.pending, null);
    await network(context, "import");
    assert.deepEqual(calls[2], { name: "device_network_import", args: { expectedRevision: "4", expectedGeneration: "8" } });
    assert.equal(calls.length, 3);
    assert.equal(local.error, "");
    assert.match(local.notice, /承認を待っています/);
    assert.equal(local.projection?.enrollment, "pending");
    assert.equal(local.projection?.receiver.enabled, false);
  });
});

test("late import and error recovery cannot follow the user into a different settings screen", async () => {
  for (const failFirst of [false, true]) {
    const response = deferred<DeviceNetworkProjection>();
    const calls: string[] = [];
    await withContext(async name => {
      calls.push(name);
      if (failFirst && name === "device_network_import") throw "enrollment_denied";
      return response.promise;
    }, async ({ context, local, view }) => {
      acceptDeviceNetworkProjection(local, deviceProjection({ device_id: null, enrollment: "unconfigured" }));
      const before = local.projection;
      const first = network(context, "import");
      await new Promise(resolve => setImmediate(resolve));
      assert.equal(local.pending, "import");
      assert.deepEqual(calls, failFirst ? ["device_network_import", "device_network_projection"] : ["device_network_import"]);
      view.overlay = "config";
      response.resolve(deviceProjection({ revision: "4", generation: "8" }));
      await first;
      assert.equal(local.projection, before);
      assert.equal(local.notice, "");
      assert.equal(local.error, "");
      assert.equal(local.pending, null);
    });
  }
});

test("offline reset needs local confirmation only and sends the exact connection owner", async () => {
  const calls: {name: string; args: Record<string, unknown>}[] = [];
  await withContext(async (name, args) => {
    if (name === "desktop_state") return desktopState();
    if (name === "device_execution_projection") return { revision: "1", state: "unconnected", projects: [], review: null, unknown_attempts: [] };
    calls.push({name, args});
    return deviceProjection({revision: "4", generation: "8", hub_url: "", device_id: null, enrollment: "unconfigured", can_join: false});
  }, async ({context, local}) => {
    acceptDeviceNetworkProjection(local, deviceProjection({enrollment:"error", error:"unavailable"}));
    await network(context, "reset"); assert.equal(calls.length, 0);
    editDeviceNetworkField(local, "reset_confirmed", "", true);
    await network(context, "reset");
    assert.deepEqual(calls, [{name:"device_network_reset",args:{expectedRevision:"3",expectedGeneration:"7",confirmed:true}}]);
    assert.equal(local.projection?.hub_url, "");
    assert.equal(local.resetConfirmed, false);
    assert.match(local.notice, /未確認記録は保持/);
  });
});

test("reset with unconfirmed execution keeps its warning after reload without a recovery notice", async () => {
  const projection = deviceProjection({ revision: "4", generation: "8", hub_url: "", device_id: null,
    enrollment: "unconfigured", can_join: false, error: "reset_execution_unconfirmed" });
  await withContext(async name => {
    if (name === "desktop_state") return desktopState();
    if (name === "device_execution_projection") return { revision: "1", state: "unconnected", projects: [], review: null, unknown_attempts: [] };
    if (name === "device_network_jobs") return { incoming: [], outgoing: [] };
    return projection;
  }, async ({ context, local }) => {
    local.resetConfirmed = true;
    await network(context, "reset");
    assert.equal(local.notice, "");
    assert.equal(local.projection?.error, "reset_execution_unconfirmed");
    await loadDeviceNetwork(context);
    assert.equal(local.notice, "");
    assert.equal(local.projection?.error, "reset_execution_unconfirmed");
  });
});

test("legacy target deletion distinguishes same-named IDs and never reenables a retired peer", async () => {
  const calls: Record<string, unknown>[] = [];
  await withContext(async (_name, args) => {
    calls.push(args);
    const p = deviceProjection({revision:"4"}); p.peers[1].selected = true; return p;
  }, async ({context, local}) => {
    local.projection!.peers.forEach(peer => { peer.selected = true; peer.display_name = "WinB"; });
    const old = devicePeerKey(local.projection!.peers[0]);
    await network(context, "delete-peer", old); assert.equal(calls.length, 0);
    editDeviceNetworkField(local, "delete_peer", old, true);
    await network(context, "delete-peer", old);
    assert.deepEqual(calls, [{deviceId:"device-19",profileId:"receiver-19",enabled:false,expectedRevision:"3",expectedGeneration:"7"}]);
    assert.equal(local.projection!.peers[1].selected, true);
    assert.match(local.notice, /実行中の仕事は変更していません/);
  });
});

test("failed enrollment retry preserves the command lane and retries only the latest owner without a code", async () => {
  const recovery = deferred<DeviceNetworkProjection>();
  const calls: {name:string;args:Record<string,unknown>}[] = [];
  await withContext(async (name, args) => {
    if (name === "device_network_projection") return recovery.promise;
    calls.push({name,args});
    if (calls.length === 1) throw "enrollment_denied";
    return deviceProjection({ revision: "4", generation: "9", device_id:null, enrollment:"pending", can_join:false });
  }, async ({ context, local }) => {
    acceptDeviceNetworkProjection(local, deviceProjection({ device_id: null, enrollment: "not_enrolled", can_join: true }));
    const first = network(context, "join");
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(local.pending, "join");
    await network(context, "join");
    assert.equal(calls.length, 1);
    recovery.resolve(deviceProjection({ device_id: null, enrollment: "error", can_join: true, generation: "8" }));
    await first;
    assert.equal(local.pending, null);
    assert.match(local.error, /参加申請/);
    await network(context, "join");
    assert.deepEqual(calls[1], {name:"device_network_request_join",args:{expectedRevision:"3",expectedGeneration:"8"}});
    assert.equal(local.projection?.enrollment, "pending");
  });
});

test("stale connection loads cannot replace a newer PC or its current execution choice", async () => {
  const old = deferred<DeviceNetworkProjection>();
  await withContext(async name => name === "device_network_projection" ? old.promise : { incoming: [], outgoing: [] }, async ({ context, local, view }) => {
    const load = loadDeviceNetwork(context);
    acceptDeviceNetworkProjection(local, deviceProjection({ revision: "9", generation: "11", device_id: "new" }));
    editDeviceNetworkField(local, "execution_access", "full_access", false);
    view.overlay = "none";
    old.resolve(deviceProjection());
    await load;
    assert.equal(local.projection?.device_id, "new");
    assert.equal(local.projection?.generation, "11");
    assert.equal(local.executionAccess, "full_access");
    assert.equal(local.pending, null);
  });
});

test("temporary disconnect requires consent for the same connection, then refresh resumes it without enabling a listener", async () => {
  const calls: { name: string; args: unknown }[] = [];
  const disconnected = deviceProjection({ revision: "4", generation: "8", enrollment: "disconnected", can_leave: false });
  disconnected.peers[0].selected = true;
  await withContext(async (name, args) => {
    calls.push({ name, args });
    if (name === "device_network_leave") return disconnected;
    if (name === "device_network_refresh") return { ...disconnected, revision: "5", enrollment: "active", can_leave: true };
    if (name === "device_execution_projection") return { revision: "3", state: "needs_setup", projects: [], review: null, unknown_attempts: [] };
    if (name === "device_network_jobs") return { incoming: [], outgoing: [] };
    throw new Error(name);
  }, async ({ context, local }) => {
    local.projection!.peers[0].selected = true;
    await network(context, "leave");
    assert.equal(calls.length, 0);
    editDeviceNetworkField(local, "leave_confirmed", "", true);
    await network(context, "leave");
    assert.deepEqual(calls, [{ name: "device_network_leave", args: { expectedRevision: "3", expectedGeneration: "7" } }]);
    assert.equal(local.leaveConfirmed, false);
    assert.equal(local.projection?.enrollment, "disconnected");
    assert.match(local.notice, /一時解除/);
    await network(context, "refresh");
    assert.deepEqual(calls.map(c => c.name), [
      "device_network_leave", "device_network_refresh", "device_execution_projection", "device_network_jobs",
    ]);
    assert.equal(local.projection?.enrollment, "active");
    assert.equal(local.projection?.receiver.enabled, false);
    assert.equal(local.projection?.peers[0].selected, true);
    assert.equal(local.execution?.state, "needs_setup");
    assert.doesNotMatch(renderDeviceNetwork(local), /data-action="device-network-(?:receiver-on|select)"/);
  });
});

test("a different Hub or device never inherits leave, reset, or saved peer deletion consent", async () => {
  for (const change of [{ hub_url: "https://localhost:9473" }, { device_id: "other-pc" }]) {
    const calls: string[] = [];
    await withContext(async name => { calls.push(name); throw new Error(name); }, async ({ context, local }) => {
      const original = local.projection!;
      original.peers[0].selected = true;
      const key = devicePeerKey(original.peers[0]);
      editDeviceNetworkField(local, "leave_confirmed", "", true);
      editDeviceNetworkField(local, "reset_confirmed", "", true);
      editDeviceNetworkField(local, "delete_peer", key, true);
      const refreshed = { ...original, revision: "4" };
      acceptDeviceNetworkProjection(local, refreshed);
      assert.deepEqual([local.leaveConfirmed, local.resetConfirmed, local.deletePeerKey], [true, true, key]);
      acceptDeviceNetworkProjection(local, { ...refreshed, ...change, revision: "5", generation: "8" });
      await network(context, "leave");
      await network(context, "reset");
      await network(context, "delete-peer", key);
      assert.deepEqual(calls, []);
      assert.deepEqual([local.leaveConfirmed, local.resetConfirmed, local.deletePeerKey], [false, false, ""]);
      assert.match(renderDeviceNetwork(local), /data-action="device-network-leave" disabled/);
    });
  }
});

test("a saved peer can be removed offline, but a newly announced peer cannot be enabled by a stale action", async () => {
  const calls: unknown[] = [];
  await withContext(async (name, args) => { calls.push({ name, args }); return deviceProjection({ revision: "4" }); }, async ({ context, local }) => {
    const peer = local.projection!.peers[0];
    const key = devicePeerKey(peer);
    editDeviceNetworkField(local, "delete_peer", key, true);
    await network(context, "delete-peer", key);
    for (const action of ["receiver-on", "receiver-off", "select"]) {
      assert.equal(await dispatchAction("device-network-" + action, context, { index: 0, value: key }), false);
    }
    assert.equal(calls.length, 0);
    peer.selected = true;
    peer.can_use = false;
    local.projection!.enrollment = "disconnected";
    editDeviceNetworkField(local, "delete_peer", key, true);
    await network(context, "delete-peer", JSON.stringify([peer.device_id, "other-profile"]));
    await network(context, "delete-peer", key);
    assert.deepEqual(calls, [{ name: "device_network_select", args: {
      deviceId: "device-19", profileId: "receiver-19", enabled: false, expectedRevision: "3", expectedGeneration: "7",
    } }]);
  });
});

test("saving a deletion leaves its target visible and blocks duplicate activation until the receipt", async () => {
  const saved = deferred<DeviceNetworkProjection>();
  let calls = 0;
  await withContext(async () => { calls++; return saved.promise; }, async ({ context, local }) => {
    const peer = local.projection!.peers[0];
    peer.selected = true;
    const key = devicePeerKey(peer);
    editDeviceNetworkField(local, "delete_peer", key, true);
    const first = network(context, "delete-peer", key);
    assert.equal(local.pending, "select");
    assert.equal(local.selectionKey, key);
    assert.equal(local.projection!.peers[0].selected, true);
    assert.match(renderDeviceNetwork(local), /data-action="device-network-delete-peer"[^>]*disabled/);
    await network(context, "delete-peer", key);
    assert.equal(calls, 1);
    saved.resolve(deviceProjection({ revision: "4", generation: "8" }));
    await first;
    assert.equal(local.pending, null);
    assert.equal(local.deletePeerKey, "");
    assert.equal(local.projection!.peers[0].selected, false);
    assert.match(local.notice, /保存済み利用先を削除しました/);
    assert.doesNotMatch(renderDeviceNetwork(local), /data-action="device-network-delete-peer"/);
  });
});

test("a failed deletion refreshes the saved peer and retries only with the refreshed revision", async () => {
  const sent: Record<string, unknown>[] = [];
  await withContext(async (name, args) => {
    if (name === "device_network_select") {
      sent.push(args);
      if (sent.length === 1) throw "storage_error";
      return deviceProjection({ revision: "5", generation: "8" });
    }
    const refreshed = deviceProjection({ revision: "4", generation: "8" });
    refreshed.peers[0].selected = true;
    return refreshed;
  }, async ({ context, local }) => {
    const peer = local.projection!.peers[0];
    peer.selected = true;
    const key = devicePeerKey(peer);
    editDeviceNetworkField(local, "delete_peer", key, true);
    await network(context, "delete-peer", key);
    assert.equal(local.pending, null);
    assert.equal(local.projection?.peers[0].selected, true);
    assert.match(local.error, /端末設定を保存できませんでした/);
    assert.equal(local.notice, "");
    await network(context, "delete-peer", key);
    assert.deepEqual(sent, [
      { deviceId: "device-19", profileId: "receiver-19", enabled: false, expectedRevision: "3", expectedGeneration: "7" },
      { deviceId: "device-19", profileId: "receiver-19", enabled: false, expectedRevision: "4", expectedGeneration: "8" },
    ]);
    assert.equal(local.error, "");
    assert.equal(local.projection?.peers[0].selected, false);
  });
});

test("a late saved peer removal cannot announce success in another view or erase a newer selection", async () => {
  for (const change of ["close", "replace"]) {
    const saved = deferred<DeviceNetworkProjection>();
    await withContext(async () => saved.promise, async ({ context, local, view }) => {
      const peer = local.projection!.peers[0];
      peer.selected = true;
      const key = devicePeerKey(peer);
      editDeviceNetworkField(local, "delete_peer", key, true);
      const first = network(context, "delete-peer", key);
      if (change === "close") view.overlay = "none";
      else {
        const newest = deviceProjection({ revision: "7", generation: "9", device_id: "other" });
        newest.peers[0].selected = true;
        acceptDeviceNetworkProjection(local, newest);
      }
      saved.resolve(deviceProjection({ revision: "4", generation: "8" }));
      await first;
      assert.equal(local.pending, null);
      assert.equal(local.projection?.peers[0].selected, true);
      assert.equal(local.notice, "");
    });
  }
});

test("late job polling cannot overwrite exact cancellation and missing acknowledgement remains unconfirmed", async () => {
  const oldJobs = deferred<ReturnType<typeof deviceUiFixture>["jobs"]>();
  const calls: { name: string; args: Record<string, unknown> }[] = [];
  await withContext(async (name, args) => {
    calls.push({ name, args });
    if (name === "device_network_jobs") return oldJobs.promise;
    return { ...deviceUiFixture().jobs.outgoing[0], state: "unknown", stop_status: "unconfirmed", can_stop: true };
  }, async ({ context, local }) => {
    const poll = refreshDeviceNetworkJobs(context);
    await stopDeviceNetworkJob(context, "outgoing:reference-a");
    assert.equal(local.jobs.outgoing[0].stop_status, "unconfirmed");
    oldJobs.resolve(deviceUiFixture().jobs);
    await poll;
    assert.equal(local.jobs.outgoing[0].stop_status, "unconfirmed");
    assert.deepEqual(calls[1], { name: "device_network_cancel", args: { referenceId: "reference-a" } });
  });
});

test("incoming stop stays scoped to the managed receiver and retains route metadata", async () => {
  const calls: Record<string, unknown>[] = [];
  await withContext(async (_name, args) => {
    calls.push(args);
    const row = deviceUiFixture().jobs.incoming[0];
    return { ...row, state: "cancelling", network: null };
  }, async ({ context, local }) => {
    await stopDeviceNetworkJob(context, "incoming:job-00");
    assert.deepEqual(calls, [{ profileId: "receiver-00", jobId: "job-00" }]);
    assert.deepEqual(local.jobs.incoming[0].network?.device_path, ["device-19", "device-00"]);
    local.jobs.incoming[0].profile_id = "manual-profile";
    await stopDeviceNetworkJob(context, "incoming:job-00");
    assert.equal(calls.length, 1);
  });
});
