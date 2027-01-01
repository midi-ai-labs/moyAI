import assert from "node:assert/strict";
import test from "node:test";
import { acceptDeviceNetworkProjection, createDeviceNetworkUiState, deviceCanJoin, deviceCanStopJob, deviceNetworkError,
  deviceNetworkPresentation, devicePeerKey, editDeviceNetworkField } from "../src/device_network_state.ts";
import { renderDeviceConnectionReset, renderDeviceNetwork } from "../src/device_network_render.ts";
import { actionById } from "../src/actions.ts";
import { renderHubOverlay, renderManagedAiConnection } from "../src/hub_render.ts";
import { createHubUiState } from "../src/hub_state.ts";
import { synchronizeRetainedSettingsSurface } from "../src/settings_surface.ts";
import { deviceProjection, deviceUiFixture } from "./device_network_fixture.ts";

test("endpoint change failures distinguish retained trust, busy execution and an unconfirmed shutdown", () => {
  assert.match(deviceNetworkError("different_hub"), /別Hubや公開CAの変更には対応していません/);
  assert.match(deviceNetworkError("endpoint_change_busy"), /受付を一時停止/);
  assert.match(deviceNetworkError("endpoint_change_runner_unconfirmed"), /安全な終了を確認できません/);
  assert.match(deviceNetworkError("endpoint_change_not_saved"), /接続先は変更していません/);
  assert.match(deviceNetworkError("endpoint_change_not_saved"), /自動再開しません/);
});

test("expired membership offers one reapplication and distinguishes old Hubs and pending applications", () => {
  const local = createDeviceNetworkUiState();
  const render = (enrollment: "membership_expired" | "rejoining" | "rejoin_unsupported") => {
    acceptDeviceNetworkProjection(local, deviceProjection({ device_id: "same-pc", enrollment, can_join: enrollment === "membership_expired" }));
    return renderDeviceNetwork(local);
  };
  const expired = render("membership_expired");
  assert.match(expired, /参加の期限が切れています/);
  assert.match(expired, /id="device-network-rejoin" class="main" data-action="device-network-join"\s*>もう一度参加を申請/);
  const pending = render("rejoining");
  assert.match(pending, /申請を送りました。Hub管理者の許可を待っています/);
  assert.match(pending, /id="device-network-rejoin"[^>]+hidden disabled/);
  const oldHub = render("rejoin_unsupported");
  assert.match(oldHub, /このHubでは再申請できません/);
  assert.match(oldHub, /古い登録の削除.*接続設定をリセット/);
  assert.equal(deviceCanJoin(local), false);
});

test("approval enrollment never grants reception or selects peers automatically", () => {
  const local = createDeviceNetworkUiState();
  acceptDeviceNetworkProjection(local, deviceProjection({ device_id: null, enrollment: "not_enrolled", can_join: true }));
  assert.equal(deviceCanJoin(local), true);
  acceptDeviceNetworkProjection(local, deviceProjection({ device_id: null, enrollment: "pending", can_join: false, request_id: "request-a" }));
  assert.equal(deviceCanJoin(local), false);
  const pendingHtml = renderDeviceNetwork(local);
  assert.match(pendingHtml, /管理者の参加承認待ち/);
  assert.match(pendingHtml, /次はHub管理者が、このPCの参加を承認します/);
  assert.match(pendingHtml, /この画面のまま待てます/);
  assert.doesNotMatch(pendingHtml, /id="device-network-code"|id="device-network-join-confirmed"/);
  assert.equal(local.execution, null);
  assert.match(pendingHtml, /data-action="device-execution-prepare" disabled/);
  acceptDeviceNetworkProjection(local, deviceProjection());
  assert.match(renderDeviceNetwork(local), /Hubに接続できました/);
  assert.deepEqual(local.target, { kind: "temp" });
  assert.equal(local.startOnLaunch, false);
  assert.equal(local.keepWhenHidden, false);
  assert.equal(local.projection!.peers.some(peer => peer.selected), false);
  assert.equal(local.executionAccess, "auto_review");
  assert.equal(local.projection?.receiver.enabled, false);
  assert.doesNotMatch(renderDeviceNetwork(local), /data-action="device-network-(?:receiver-on|select)"/);
});

test("polls preserve a choice for this PC and cannot roll back the network owner", () => {
  const local = deviceUiFixture();
  editDeviceNetworkField(local, "execution_access", "full_access", false);
  const next = deviceProjection({ revision: "4", generation: "8" });
  assert.equal(acceptDeviceNetworkProjection(local, next), true);
  for (const previous of [deviceProjection(), { ...next, revision: "3" }, { ...next, generation: "7" }]) {
    assert.equal(acceptDeviceNetworkProjection(local, previous), false);
    assert.equal(local.projection, next);
    assert.equal(local.executionAccess, "full_access");
  }
  assert.match(renderDeviceNetwork(local), /<option value="full_access" selected/);
});

test("only the current PC review can authorize execution, irrespective of old receiver consent", () => {
  const local = deviceUiFixture();
  const saved = local.projection!.receiver;
  saved.enabled = true;
  saved.confirmed = true;
  local.execution = { revision: "4", state: "needs_setup", projects: [], review: null, directory: null,
    access_mode: null, accepting: false, can_pause: false, can_resume: false, unknown_attempts: [], error: null };
  assert.doesNotMatch(renderDeviceNetwork(local), /data-action="device-execution-enable"/);
  local.execution.review = { id: "preview", directory: "C:/Chosen", access_mode: "auto_review" };
  const reviewed = renderDeviceNetwork(local);
  assert.match(reviewed, /C:[/\\]Chosen/);
  assert.match(reviewed, /data-action="device-execution-enable" (?!disabled)/);
  editDeviceNetworkField(local, "execution_access", "full_access", false);
  assert.match(renderDeviceNetwork(local), /data-action="device-execution-enable" disabled/);
  assert.equal(local.execution.accepting, false);
  acceptDeviceNetworkProjection(local, deviceProjection({ generation: "8", device_id: "new-pc" }));
  assert.equal(local.execution, null);
  assert.doesNotMatch(renderDeviceNetwork(local), /Chosen|data-action="device-execution-enable"/);
});

test("earlier connection settings grant no new mode, listener or saved execution directory", () => {
  const local = deviceUiFixture();
  const next = deviceProjection();
  Object.assign(next.receiver, { enabled: true, confirmed: true, access_mode: "full_access", model_mode: "direct",
    target: next.targets[1].target, bind_ip: "192.168.10.22", port: 7443, start_on_launch: true });
  acceptDeviceNetworkProjection(local, next);
  assert.equal(local.executionAccess, "auto_review");
  assert.equal(local.execution, null);
  const html = renderDeviceNetwork(local);
  assert.match(html, /<option value="auto_review" selected/);
  assert.doesNotMatch(html, /192\.168\.10\.22|7443|C:\/work\/project-a|data-network-field="(?:bind_ip|port|receiver_confirmed|target)"/);
  assert.doesNotMatch(html, /data-action="device-execution-(?:enable|remove-autostart)"/);
});

test("the approval list for execution has exactly the two supported values and ignores retired or unknown input", () => {
  const local = deviceUiFixture();
  const selector = renderDeviceNetwork(local).match(/<select [^>]*data-network-field="execution_access"[^>]*>(.*?)<\/select>/s)![1];
  assert.deepEqual([...selector.matchAll(/<option value="([^"]+)"/g)].map(match => match[1]), ["auto_review", "full_access"]);
  for (const invalid of ["default", "normal", "", "arbitrary"]) {
    editDeviceNetworkField(local, "execution_access", invalid, false);
    assert.equal(local.executionAccess, "auto_review");
  }
  local.executionPending = "prepare";
  editDeviceNetworkField(local, "execution_access", "full_access", false);
  assert.equal(local.executionAccess, "auto_review");
});

test("only a saved peer with the confirmed device and publication IDs offers removal", () => {
  const local = deviceUiFixture();
  const [saved, announced] = local.projection!.peers;
  saved.selected = true;
  saved.online = false;
  saved.can_use = false;
  saved.reason = "not_available_or_not_allowed";
  announced.device_id = saved.device_id;
  for (const key of [devicePeerKey(announced), JSON.stringify(["other", saved.profile_id])]) {
    editDeviceNetworkField(local, "delete_peer", key, true);
    assert.equal(local.deletePeerKey, "");
    assert.match(renderDeviceNetwork(local), /data-action="device-network-delete-peer"[^>]*disabled/);
  }
  editDeviceNetworkField(local, "delete_peer", devicePeerKey(saved), true);
  const html = renderDeviceNetwork(local);
  assert.equal([...html.matchAll(/data-action="device-network-delete-peer"/g)].length, 1);
  assert.doesNotMatch(html, /data-action="device-network-delete-peer"[^>]*disabled/);
  assert.match(html, /receiver-19/);
  assert.doesNotMatch(html, /receiver-20|not_available_or_not_allowed/);
  assert.match(html, /操作・実行に使うPCはHub管理者が設定/);
});

test("a different saved publication never inherits a checked deletion, even with the same label", () => {
  const local = deviceUiFixture();
  const [old] = local.projection!.peers;
  old.selected = true;
  editDeviceNetworkField(local, "delete_peer", devicePeerKey(old), true);
  assert.equal(local.deletePeerKey, devicePeerKey(old));
  const replacement = { ...old, profile_id: "other" };
  acceptDeviceNetworkProjection(local, deviceProjection({ revision: "4", peers: [replacement] }));
  assert.equal(local.deletePeerKey, "");
  const html = renderDeviceNetwork(local);
  assert.match(html, /data-action="device-network-delete-peer"[^>]*disabled/);
  assert.doesNotMatch(html, /data-network-field="delete_peer"[^>]*checked|receiver-19/);
});

test("retired receiver and individual peer controls stay absent even with old saved settings", () => {
  const local = deviceUiFixture();
  assert.ok(local.projection);
  local.projection.receiver.enabled = true;
  local.projection.peers[0].selected = true;
  const html = renderDeviceNetwork(local);
  assert.doesNotMatch(html, /data-action="device-network-(?:receiver-on|receiver-off|select)"/);
  assert.match(html, /id="device-execution"/);
});

test("successful participation feedback is a notice while local and projected failures retain their error tone", () => {
  const local = deviceUiFixture();
  const feedback = () => renderDeviceNetwork(local).match(/<div id="device-network-feedback"([^>]*)>([^<]*)<\/div>/)!;
  local.notice = "Hubに参加しました。公開対象と権限を確認してください。";
  assert.match(feedback()[1], /data-error="false"/);
  assert.equal(feedback()[2], local.notice);
  local.error = "Hubの参加申請の状態を確認してください。";
  assert.match(feedback()[1], /data-error="true"/);
  assert.equal(feedback()[2], local.error);
  local.error = "";
  local.projection!.error = "policy_denied";
  assert.match(feedback()[1], /data-error="true"/);
  assert.notEqual(feedback()[2], local.notice);
  local.projection!.error = null;
  assert.match(feedback()[1], /data-error="false"/);
  assert.equal(feedback()[2], local.notice);
  local.notice = "";
  assert.match(feedback()[1], /\bhidden\b/);
});

test("temporary disconnect preserves registration and selected targets with an explicit reconnect action", () => {
  const local = deviceUiFixture();
  local.projection!.peers[0].selected = true;
  local.projection!.enrollment = "disconnected";
  const html = renderDeviceNetwork(local);
  assert.match(html, /id="device-network-refresh"[^>]*>再接続・最新情報を取得</);
  assert.match(html, /PCの登録を保持して接続を解除/);
  assert.match(html, /同じ設定で再接続/);
  assert.match(html, /data-action="device-network-leave"[^>]*>接続を一時解除</);
  assert.doesNotMatch(html, /参加を解除/);
  assert.match(html, /id="device-network-join"[^>]*disabled/);
  assert.equal(local.projection!.device_id, "device-00");
  assert.equal(local.projection!.peers[0].selected, true);
});

test("reset reports its result next to the action in either settings surface", () => {
  const local = deviceUiFixture();
  const feedback = () => renderDeviceConnectionReset(local).match(/<div id="device-network-reset-feedback"([^>]*)>([^<]*)<\/div>/)!;
  assert.match(feedback()[1], /\bhidden\b/);
  local.notice = "接続設定をリセットしました。履歴・成果物・未確認記録は保持しています。";
  assert.equal(feedback()[2], local.notice);
  assert.doesNotMatch(feedback()[1], /\bhidden\b/);
  assert.match(feedback()[1], /data-settings-passive="device-network-reset-feedback"/);
  assert.ok(local.projection);
  local.projection.error = "reset_autostart_unconfirmed";
  assert.match(feedback()[1], /data-error="true"/);
  assert.equal(feedback()[2], deviceNetworkError("reset_autostart_unconfirmed"));
  local.error = "保存先を確認してください。";
  assert.equal(feedback()[2], local.error);
});

test("saved jobs retain exact cancellation identities without reintroducing job actions in Hub settings", () => {
  const local = deviceUiFixture();
  assert.equal(deviceCanStopJob(local, "outgoing:reference-a"), true);
  assert.equal(deviceCanStopJob(local, "outgoing:task-00"), false);
  assert.equal(deviceCanStopJob(local, "incoming:job-00"), true);
  local.jobs.incoming[0].profile_id = "other-profile";
  assert.equal(deviceCanStopJob(local, "incoming:job-00"), false);
  for (const id of ["device-network-stop-job", "device-network-artifacts", "device-network-export-artifacts"]) {
    assert.equal(actionById(id), undefined);
  }
  assert.doesNotMatch(renderDeviceNetwork(local), /data-action="device-network-(?:stop-job|artifacts|export-artifacts)"|data-network-job-id=/);
});

test("joined devices link to the single AI settings form; leaving stays discoverable while revoked", () => {
  const local = deviceUiFixture();
  const hub = createHubUiState();
  const html = renderHubOverlay(hub, deviceNetworkPresentation(local));
  assert.match(html, /data-action="show-config">AIの接続/);
  assert.doesNotMatch(html, /hub-manual-connection|hub-token/);
  assert.doesNotMatch(html, /class="modal-backdrop"[^>]*data-action/);
  local.projection!.enrollment = "revoked";
  const revoked = renderDeviceNetwork(local);
  assert.doesNotMatch(revoked.match(/<details class="device-network-leave"[^>]*>/)![0], /\bhidden\b/);
});

test("pending approval updates the connected model help through retained settings without replacing the execution choice", () => {
  function retainedHelp(html: string) {
    const match = html.match(/<p[^>]*class="hub-help"([^>]*data-settings-passive="ai-main-status"[^>]*)>([^<]*)<\/p>/)!;
    const attributes = new Map([...match[1].matchAll(/([\w-]+)="([^"]*)"/g)].map(item => [item[1], item[2]]));
    const region = {
      textContent: match[2], dataset: { settingsPassive: attributes.get("data-settings-passive") },
      hasAttribute: (name: string) => attributes.has(name),
      querySelectorAll: () => [],
      isEqualNode: (next: { textContent: string }) => region.textContent === next.textContent,
      replaceWith(next: { textContent: string }) { region.textContent = next.textContent; },
    };
    return { region, setAttribute() {}, querySelector: () => null,
      contains: (node: unknown) => node === region,
      querySelectorAll: (selector: string) => selector === "[data-settings-passive]" && region.dataset.settingsPassive ? [region] : [] };
  }
  const local = deviceUiFixture();
  acceptDeviceNetworkProjection(local, deviceProjection({ enrollment: "pending", device_id: null }));
  editDeviceNetworkField(local, "execution_access", "full_access", false);
  const hub = createHubUiState();
  const current = retainedHelp(renderManagedAiConnection(hub, "main", deviceNetworkPresentation(local)));
  assert.match(current.region.textContent, /参加承認を待っています/);
  acceptDeviceNetworkProjection(local, deviceProjection({ generation: "8" }));
  const next = retainedHelp(renderManagedAiConnection(hub, "main", deviceNetworkPresentation(local)));
  synchronizeRetainedSettingsSurface(current as unknown as HTMLElement, next as unknown as HTMLElement, false);
  assert.match(current.region.textContent, /再接続を待っています/);
  assert.doesNotMatch(current.region.textContent, /参加承認を待っています/);
  assert.equal(local.executionAccess, "full_access");
});

test("saved deletion stays on the checked publication when same-named peers change order", () => {
  function controls(html: string) {
    return [...html.matchAll(/<button\b([^>]*)>([\s\S]*?)<\/button>/g)].map(match => {
      const attrs = new Map([...match[1].matchAll(/([\w-]+)="([^"]*)"/g)].map(item => [item[1], item[2]]));
      return { tagName: "BUTTON", innerHTML: match[2], disabled: /\bdisabled\b/.test(match[1]), hidden: false,
        getAttribute: (name: string) => attrs.get(name) ?? null, hasAttribute: (name: string) => attrs.has(name),
        setAttribute: (name: string, value: string) => attrs.set(name, value), removeAttribute: (name: string) => attrs.delete(name) };
    });
  }
  function modal(buttons: ReturnType<typeof controls>) {
    return { setAttribute() {}, querySelector: () => null,
      querySelectorAll: (selector: string) => selector === "button, input, select, textarea" ? buttons : [] } as unknown as HTMLElement;
  }
  const local = deviceUiFixture();
  const [saved, other] = local.projection!.peers;
  saved.selected = true;
  other.selected = true;
  other.display_name = saved.display_name;
  other.name = saved.name;
  editDeviceNetworkField(local, "delete_peer", devicePeerKey(saved), true);
  const render = () => controls(renderDeviceNetwork(local));
  const current = render();
  const removal = (profile: string) => current.find(button =>
    button.getAttribute("data-action") === "device-network-delete-peer"
    && button.getAttribute("data-value")?.includes(profile))!;
  assert.equal(removal(saved.profile_id).disabled, false);
  assert.equal(removal(other.profile_id).disabled, true);
  acceptDeviceNetworkProjection(local, deviceProjection({revision: "4", peers: [other, saved]}));
  synchronizeRetainedSettingsSurface(modal(current), modal(render()), false);
  assert.equal(removal(saved.profile_id).disabled, false);
  assert.equal(removal(other.profile_id).disabled, true);
  editDeviceNetworkField(local, "delete_peer", devicePeerKey(saved), false);
  synchronizeRetainedSettingsSurface(modal(current), modal(render()), false);
  assert.equal(removal(saved.profile_id).disabled, true);
  assert.equal(removal(other.profile_id).disabled, true);
});

test("administrator stop and credential revocation stay distinct and neither restores old execution permission", () => {
  const local = deviceUiFixture();
  local.execution = { revision: "3", state: "ready", projects: [], review: null, directory: "C:/Chosen",
    access_mode: "auto_review", accepting: true, can_pause: true, can_resume: false, unknown_attempts: [], error: null };
  acceptDeviceNetworkProjection(local,deviceProjection({enrollment:"stopped",error:"device_stopped",generation:"8"}));
  assert.match(renderDeviceNetwork(local),/管理者が利用を停止中/);
  assert.equal(local.execution, null);
  assert.doesNotMatch(renderDeviceNetwork(local), /Chosen|data-action="device-execution-pause"/);
  acceptDeviceNetworkProjection(local,deviceProjection({enrollment:"revoked",error:"device_revoked",generation:"9"}));
  assert.match(renderDeviceNetwork(local),/このPCの認証が失効しています/);
  assert.equal(local.execution, null);
  acceptDeviceNetworkProjection(local,deviceProjection({enrollment:"active",generation:"10"}));
  assert.match(local.notice,/承認され、接続しました/);
  assert.equal(local.execution, null);
  assert.equal(local.receiverConfirmed,false);
});
