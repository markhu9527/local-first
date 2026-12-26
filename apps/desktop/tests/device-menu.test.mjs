import assert from "node:assert/strict";
import test from "node:test";
import { deviceMenuItems, nextMenuIndex, placeDeviceMenu } from "../src/device-menu-model.ts";
import { cancelActionsByPeer, retryIdsByPeer } from "../src/transfer.ts";

const named = (deviceId) => ({
  deviceId,
  displayName: "Windows · K7QD",
  platform: "windows",
});

function record(transferId, peer, extra) {
  return {
    transferId,
    kind: "files",
    direction: extra.direction ?? "send",
    peer,
    fileCount: 1,
    firstFileName: "样本.bin",
    acceptedCount: null,
    transferredBytes: extra.transferredBytes ?? "0",
    totalBytes: "100",
    state: extra.state,
    startedAt: extra.startedAt ?? 1,
    ...(extra.pending ? { pending: extra.pending } : {}),
  };
}

test("menuUsesAllEligibleRecords", () => {
  const a = `${"A".repeat(4)}${"B".repeat(47)}A`;
  const b = `${"A".repeat(4)}${"C".repeat(47)}Q`;
  const peerA = named(a);
  const peerB = named(b);
  const records = [
    record("w", peerB, { state: { kind: "waiting" } }),
    record("r", peerB, { direction: "receive", state: { kind: "receiving" } }),
    record("d", peerB, { state: { kind: "rejected", reason: "declined" } }),
    record("f", peerB, { state: { kind: "failed", reason: "io" } }),
    record("pending", peerB, {
      direction: "receive",
      state: { kind: "waiting" },
      pending: { files: [{ index: 0, name: "样本.bin", size: "1" }], expiresAt: 60_000 },
    }),
    record("invalid", peerB, { state: { kind: "rejected", reason: "invalid" } }),
    record("done", peerB, { state: { kind: "completed" }, transferredBytes: "100" }),
    record("a-send", peerA, { state: { kind: "sending" }, transferredBytes: "42" }),
    record("a-fail", peerA, { state: { kind: "failed", reason: "connect" } }),
  ];
  const state = {
    cancelActions: cancelActionsByPeer(records),
    retryIds: retryIdsByPeer(records),
    sending: false,
    cancelling: new Set(),
    resending: new Set(),
  };
  const items = deviceMenuItems(b, state);
  assert.deepEqual(items, [
    { key: "send", labelKey: "pick", disabled: false },
    { key: "cancel", labelKey: "cancelBoth", disabled: false, ids: ["w", "r"] },
    { key: "retry", labelKey: "retry", disabled: false, ids: ["d", "f"] },
  ]);
  const busy = { ...state, sending: true, cancelling: new Set([b]), resending: new Set([b]) };
  assert.deepEqual(
    deviceMenuItems(b, busy).map((i) => i.disabled),
    [true, true, true],
  );
  assert.deepEqual(
    deviceMenuItems(a, busy).map((i) => i.disabled),
    [true, false, false],
  );
  assert.deepEqual(
    deviceMenuItems("empty", state).map((i) => [i.labelKey, i.disabled]),
    [
      ["pick", false],
      ["cancelSend", true],
      ["retry", true],
    ],
  );
});

test("skipDisabledAndWrap", () => {
  const items = [
    { key: "send", labelKey: "pick", disabled: false },
    { key: "cancel", labelKey: "cancelBoth", disabled: false, ids: ["w", "r"] },
    { key: "retry", labelKey: "retry", disabled: false, ids: ["d", "f"] },
  ];
  const two = items.map((item) => (item.key === "cancel" ? { ...item, disabled: true } : item));
  const none = items.map((item) => ({ ...item, disabled: true }));
  assert.deepEqual(
    [
      nextMenuIndex(two, -1, 1),
      nextMenuIndex(two, 0, 1),
      nextMenuIndex(two, 2, 1),
      nextMenuIndex(two, 0, -1),
      nextMenuIndex(none, 0, 1),
    ],
    [0, 2, 0, 2, -1],
  );
});

test("clampToViewport", () => {
  const place = (anchor) =>
    placeDeviceMenu(anchor, { width: 176, height: 136 }, { width: 320, height: 400 });
  assert.deepEqual(place({ x: 34, y: 44 }), { x: 34, y: 44 });
  assert.deepEqual(place({ x: 0, y: 0 }), { x: 8, y: 8 });
  assert.deepEqual(place({ x: 319, y: 399 }), { x: 136, y: 256 });
  assert.deepEqual(place({ left: 12, right: 120, top: 50 }), { x: 132, y: 50 });
  assert.deepEqual(place({ left: 260, right: 305, top: 32 }), { x: 72, y: 32 });
});
