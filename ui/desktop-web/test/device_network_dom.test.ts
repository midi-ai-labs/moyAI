import assert from "node:assert/strict";
import test from "node:test";
import { synchronizeDeviceNetworkControls } from "../src/device_network_dom.ts";
import { renderDeviceNetwork } from "../src/device_network_render.ts";
import { devicePeerKey, editDeviceNetworkField } from "../src/device_network_state.ts";
import { deviceUiFixture } from "./device_network_fixture.ts";

function surface(local: ReturnType<typeof deviceUiFixture>) {
  const html = renderDeviceNetwork(local);
  const inputs = Array.from(html.matchAll(/<input\b[^>]*data-network-field="([^"]+)"[^>]*>/g), ([markup, field]) => ({
    tagName: "INPUT", type: "checkbox", field,
    id: /\bid="([^"]+)"/.exec(markup)?.[1],
    value: /\bvalue="([^"]+)"/.exec(markup)?.[1]?.replaceAll("&quot;", '"'),
    checked: /\bchecked\b/.test(markup),
  }));
  const ownerDocument = { activeElement: null as (typeof inputs)[number] | null };
  const member = { hidden: /data-network-visible="member"[^>]*\bhidden\b/.test(html), open: true };
  const root = {
    ownerDocument,
    querySelector: (selector: string) => inputs.find(control => "#" + control.id === selector) ?? null,
    querySelectorAll(selector: string) {
      if (selector === "[data-network-field]") return inputs;
      if (selector === '[data-network-visible="member"]') return [member];
      return [];
    },
  } as unknown as HTMLElement;
  return { root, inputs, ownerDocument, member };
}

function update(current: ReturnType<typeof surface>, next: ReturnType<typeof surface>) {
  const previous = Object.getOwnPropertyDescriptor(globalThis, "CSS");
  // The selector in this small DOM fixture compares IDs directly.
  Object.defineProperty(globalThis, "CSS", { configurable: true, value: { escape: String } });
  try {
    synchronizeDeviceNetworkControls(current.root, next.root);
  } finally {
    if (previous) Object.defineProperty(globalThis, "CSS", previous);
    else Reflect.deleteProperty(globalThis, "CSS");
  }
}

test("a refresh preserves the focused confirmation and updates the other fields", () => {
  const local = deviceUiFixture();
  const current = surface(local);
  const leave = current.inputs.find(input => input.field === "leave_confirmed")!;
  assert.equal(leave.checked, false);
  current.ownerDocument.activeElement = leave;
  editDeviceNetworkField(local, "leave_confirmed", "", true);
  update(current, surface(local));
  assert.equal(current.ownerDocument.activeElement, leave);
  assert.equal(leave.checked, false);
  current.ownerDocument.activeElement = null;
  update(current, surface(local));
  assert.equal(leave.checked, true);
});

test("retained checkboxes keep their exact saved target across a different display order", () => {
  const local = deviceUiFixture();
  const peers = local.projection!.peers;
  for (const peer of peers) peer.selected = true;
  const key = devicePeerKey(peers[0]);
  const current = surface(local);
  const first = current.inputs.find(control => control.value === key)!;
  const second = current.inputs.find(control => control.value === devicePeerKey(peers[1]))!;
  assert.ok(first.id && second.id && first.id !== second.id);
  peers.reverse();
  editDeviceNetworkField(local, "delete_peer", key, true);
  update(current, surface(local));
  assert.equal(first.checked, true);
  assert.equal(second.checked, false);
});

test("a membership change updates visibility without closing the retained disclosure", () => {
  const local = deviceUiFixture();
  const current = surface(local);
  assert.equal(current.member.hidden, false);
  local.projection!.device_id = null;
  update(current, surface(local));
  assert.equal(current.member.hidden, true);
  assert.equal(current.member.open, true);
  update(current, surface(deviceUiFixture()));
  assert.equal(current.member.hidden, false);
  assert.equal(current.member.open, true);
});
