import assert from "node:assert/strict";
import test from "node:test";
import { createPeerProgress, summarizePeer } from "../src/peer-progress.ts";
import {
  latestByPeer,
  mergeTransfer,
  pendingReceives,
  pickAndSend,
  respondToTransfer,
  secondsLeft,
  subscribeTransfers,
  transferStatus,
} from "../src/transfer.ts";

const id = "00000000-0000-0000-0000-000000000001";

function snapshot(sequence, bytes) {
  return {
    sequence,
    records: [
      {
        transferId: id,
        direction: "send",
        peer: {
          deviceId: "A".repeat(52),
          displayName: "Windows · AAAA",
          platform: "windows",
        },
        fileCount: 1,
        firstFileName: "样本.bin",
        acceptedCount: null,
        transferredBytes: bytes,
        totalBytes: "100",
        state: { kind: "sending" },
        startedAt: 1,
      },
    ],
  };
}

function progress(bytes) {
  return { transferId: id, transferredBytes: bytes };
}

test("mergeOutOfOrder", () => {
  const s = snapshot(8, "42");
  assert.deepEqual(mergeTransfer(undefined, { sequence: 0, records: [] }), {
    sequence: 0,
    records: [],
  });
  for (const stale of [
    snapshot(7, "0"),
    snapshot(8, "99"),
    progress("9"),
    { ...progress("90"), transferId: "other" },
  ])
    assert.equal(mergeTransfer(s, stale), s);
  assert.deepEqual(mergeTransfer(s, progress("100")), snapshot(8, "100"));
  assert.deepEqual(mergeTransfer(s, snapshot(9, "40")), snapshot(9, "42"));
  assert.deepEqual(mergeTransfer(s, { sequence: 9, records: [] }), { sequence: 9, records: [] });
  assert.deepEqual(
    mergeTransfer(snapshot(8, "9007199254740992"), progress("9007199254740993")),
    snapshot(8, "9007199254740993"),
  );
});

test("progressAcrossStates", async () => {
  const originalWindow = globalThis.window;
  const target = new EventTarget();
  const commands = [];
  const pending = [];
  target.__TAURI_INTERNALS__ = {
    invoke(command) {
      commands.push(command);
      return new Promise((resolve) => {
        pending.push(resolve);
      });
    },
  };
  globalThis.window = target;
  try {
    const snapshots = [];
    const updates = [];
    const rec = (sequence, bytes, state) => ({
      sequence,
      records: [{ ...snapshot(sequence, bytes).records[0], state }],
    });
    const stop = subscribeTransfers(
      (next) => snapshots.push(next),
      (error) => {
        throw error;
      },
      (record) => updates.push(record),
    );
    await Promise.resolve();
    target.dispatchEvent(
      new CustomEvent("transfers-changed", { detail: rec(8, "0", { kind: "waiting" }) }),
    );
    target.dispatchEvent(new CustomEvent("transfer-progress", { detail: progress("42") }));
    target.dispatchEvent(
      new CustomEvent("transfers-changed", { detail: rec(9, "0", { kind: "sending" }) }),
    );
    target.dispatchEvent(new CustomEvent("transfer-progress", { detail: progress("55") }));
    target.dispatchEvent(new CustomEvent("transfer-progress", { detail: progress("55") }));
    target.dispatchEvent(new CustomEvent("transfer-progress", { detail: progress("54") }));
    target.dispatchEvent(
      new CustomEvent("transfer-progress", { detail: { ...progress("99"), transferId: "other" } }),
    );
    target.dispatchEvent(
      new CustomEvent("transfers-changed", { detail: rec(8, "0", { kind: "waiting" }) }),
    );
    target.dispatchEvent(
      new CustomEvent("transfers-changed", { detail: rec(10, "100", { kind: "completed" }) }),
    );
    target.dispatchEvent(new CustomEvent("transfer-progress", { detail: progress("110") }));
    target.dispatchEvent(
      new CustomEvent("transfers-changed", { detail: { sequence: 11, records: [] } }),
    );
    target.dispatchEvent(new CustomEvent("transfer-progress", { detail: progress("120") }));
    pending.shift()(rec(7, "0", { kind: "waiting" }));
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(
      snapshots.map((s) => [s.sequence, s.records[0]?.transferredBytes]),
      [
        [8, "0"],
        [9, "42"],
        [10, "100"],
        [11, undefined],
      ],
    );
    assert.deepEqual(
      updates.map((r) => [r.state.kind, r.transferredBytes]),
      [
        ["waiting", "42"],
        ["sending", "55"],
      ],
    );
    assert.deepEqual(commands, ["transfer_snapshot"]);
    stop();
  } finally {
    globalThis.window = originalWindow;
  }
});

test("subscribeBeforeRead", async () => {
  const originalWindow = globalThis.window;
  const target = new EventTarget();
  const commands = [];
  const pending = [];
  target.__TAURI_INTERNALS__ = {
    invoke(command) {
      commands.push(command);
      return new Promise((resolve) => {
        pending.push(resolve);
      });
    },
  };
  globalThis.window = target;
  try {
    const seen = [];
    const stopFirst = subscribeTransfers(
      (next) => seen.push(next),
      (error) => {
        throw error;
      },
    );
    stopFirst();
    const stop = subscribeTransfers(
      (next) => seen.push(next),
      (error) => {
        throw error;
      },
    );
    await Promise.resolve();
    target.dispatchEvent(new CustomEvent("transfers-changed", { detail: snapshot(8, "42") }));
    target.dispatchEvent(new CustomEvent("transfer-progress", { detail: progress("50") }));
    pending.shift()(snapshot(7, "0"));
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(commands, ["transfer_snapshot"]);
    assert.deepEqual(seen, [snapshot(8, "42"), snapshot(8, "50")]);
    stop();
    target.dispatchEvent(new CustomEvent("transfers-changed", { detail: snapshot(9, "60") }));
    target.dispatchEvent(new CustomEvent("transfer-progress", { detail: progress("70") }));
    assert.equal(seen.length, 2);

    const restored = [];
    const stopReload = subscribeTransfers(
      (next) => restored.push(next),
      (error) => {
        throw error;
      },
    );
    await Promise.resolve();
    pending.shift()(snapshot(8, "50"));
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(restored, [snapshot(8, "50")]);
    stopReload();
  } finally {
    globalThis.window = originalWindow;
  }
});

test("pickOnlyUsesDeviceId", async () => {
  const originalWindow = globalThis.window;
  const calls = [];
  const replies = [null, id];
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke(command, args) {
        calls.push([command, args]);
        return Promise.resolve(replies.shift());
      },
    },
  };
  try {
    const deviceId = "A".repeat(52);
    assert.equal(await pickAndSend(deviceId), null);
    assert.equal(await pickAndSend(deviceId), id);
    assert.deepEqual(calls, Array(2).fill(["transfer_pick_and_send", { deviceId }]));
  } finally {
    globalThis.window = originalWindow;
  }
});

test("sendLabels", () => {
  const r = snapshot(1, "42").records[0];
  const label = (state) => transferStatus({ ...r, state });
  assert.equal(label({ kind: "connecting" }), "连接中");
  assert.equal(label({ kind: "waiting" }), "等待对方确认");
  assert.equal(transferStatus(r), "↑ 42%");
  assert.equal(label({ kind: "completed" }), "已送达");
  for (const [reason, text] of Object.entries({
    declined: "对方已拒绝",
    timeout: "对方未响应",
    busy: "对方正忙",
    invalid: "对方无法接收这些文件",
  }))
    assert.equal(label({ kind: "rejected", reason }), text);
  for (const [reason, text] of Object.entries({
    connect: "无法连接对方",
    storage: "读取文件失败",
    peerStorage: "对方保存失败",
    io: "连接中断",
    protocol: "连接中断",
    decisionTimeout: "对方未响应",
    decisionDropped: "连接中断",
    unknown: "连接中断",
  }))
    assert.equal(label({ kind: "failed", reason }), text);
  for (const [by, reason, text] of [
    ["local", "user", "已取消"],
    ["peer", "user", "对方已取消"],
    ["peer", "shutdown", "对方已退出"],
  ])
    assert.equal(label({ kind: "cancelled", by, reason }), text);
});

test("latestAndBytes", () => {
  const r = snapshot(1, "42").records[0];
  const next = { ...r, transferId: "next", transferredBytes: "0" };
  const other = { ...r, transferId: "other", peer: { ...r.peer, deviceId: "B".repeat(52) } };
  const latest = latestByPeer([{ ...r, transferredBytes: "99" }, next, other]);
  assert.equal(latest.get(r.peer.deviceId), next);
  assert.equal(latest.get(other.peer.deviceId), other);
  assert.equal(transferStatus({ ...next, totalBytes: "0" }), "↑ 0%");
  assert.equal(
    transferStatus({
      ...r,
      transferredBytes: "9007199254740992",
      totalBytes: "9007199254740993",
    }),
    "↑ 99%",
  );
});

test("receiveQueue", () => {
  const base = snapshot(1, "42").records[0];
  const pending = {
    files: [{ index: 0, name: "样本.bin", size: "42" }],
    expiresAt: 60_000,
  };
  const a = {
    ...base,
    transferId: "a",
    direction: "receive",
    state: { kind: "waiting" },
    pending,
  };
  const b = { ...a, transferId: "b" };
  const out = { ...base, direction: "send", state: { kind: "waiting" } };
  assert.deepEqual(pendingReceives([out, a, b]), [a, b]);
  assert.deepEqual(pendingReceives([{ ...a, pending: undefined }, b]), [b]);
  assert.deepEqual(
    [6000, 59999, 60001].map((t) => secondsLeft(60000, t)),
    [54, 1, 0],
  );
});

test("respondUsesIndices", async () => {
  const originalWindow = globalThis.window;
  const calls = [];
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke(command, args) {
        calls.push([command, args]);
        return Promise.resolve();
      },
    },
  };
  try {
    await respondToTransfer("a", [7, 2]);
    await respondToTransfer("b", []);
    assert.deepEqual(calls, [
      ["transfer_respond", { transferId: "a", indices: [7, 2] }],
      ["transfer_respond", { transferId: "b", indices: [] }],
    ]);
  } finally {
    globalThis.window = originalWindow;
  }
});

test("receiveLabels", () => {
  const base = snapshot(1, "42").records[0];
  const a = {
    ...base,
    transferId: "a",
    direction: "receive",
    state: { kind: "waiting" },
    pending: {
      files: [{ index: 0, name: "样本.bin", size: "42" }],
      expiresAt: 60_000,
    },
  };
  const label = (state) => transferStatus({ ...a, state });
  assert.equal(label({ kind: "waiting" }), "请求发送");
  assert.equal(label({ kind: "receiving" }), "↓ 42%");
  assert.equal(
    transferStatus({ ...a, transferredBytes: "100", state: { kind: "receiving" } }),
    "↓ 100%",
  );
  assert.equal(label({ kind: "completed" }), "已接收");
  assert.equal(label({ kind: "rejected", reason: "declined" }), "已拒绝");
  assert.equal(label({ kind: "rejected", reason: "timeout" }), "已超时");
  for (const [reason, text] of Object.entries({
    decisionTimeout: "已超时",
    storage: "保存失败",
    peerStorage: "对方读取文件失败",
    io: "连接中断",
    protocol: "连接中断",
  }))
    assert.equal(label({ kind: "failed", reason }), text);
  for (const [by, reason, text] of [
    ["local", "user", "已取消"],
    ["peer", "user", "对方已取消"],
    ["peer", "shutdown", "对方已退出"],
  ])
    assert.equal(label({ kind: "cancelled", by, reason }), text);
});

function peerRecords() {
  const base = snapshot(1, "80").records[0];
  const out = { ...base, transferId: "out", transferredBytes: "80", totalBytes: "100" };
  const inc = {
    ...base,
    transferId: "inc",
    direction: "receive",
    state: { kind: "receiving" },
    transferredBytes: "30",
    totalBytes: "300",
    fileCount: 3,
    acceptedCount: 2,
  };
  const wait = {
    ...base,
    transferId: "wait",
    direction: "receive",
    state: { kind: "waiting" },
    transferredBytes: "0",
  };
  const error = {
    ...base,
    transferId: "error",
    state: { kind: "rejected", reason: "declined" },
    startedAt: 1,
    endedAt: 10000,
  };
  const done = {
    ...base,
    transferId: "done",
    direction: "receive",
    state: { kind: "completed" },
    startedAt: 1,
    endedAt: 10000,
  };
  const local = {
    ...base,
    transferId: "local",
    state: { kind: "cancelled", by: "local", reason: "user" },
    startedAt: 1,
    endedAt: 10000,
  };
  const next = {
    ...base,
    transferId: "next",
    state: { kind: "completed" },
    startedAt: 10001,
    endedAt: 10002,
  };
  return { out, inc, wait, error, done, local, next };
}

test("weightedDirections", () => {
  const { out, inc, wait, error, done } = peerRecords();
  const at = (records, now = 10000) => summarizePeer(records, now);
  assert.deepEqual(at([out, inc, wait, error, done]), { kind: "moving", arrow: "⇅", percent: 27 });
  assert.deepEqual(at([inc]), { kind: "moving", arrow: "↓", percent: 10 });
  assert.deepEqual(at([out, { ...inc, direction: "send", state: { kind: "sending" } }]), {
    kind: "moving",
    arrow: "↑",
    percent: 27,
  });
  assert.equal(at([{ ...out, transferredBytes: "0", totalBytes: "0" }]).percent, 0);
  assert.equal(
    at([{ ...out, transferredBytes: "9007199254740992", totalBytes: "9007199254740993" }]).percent,
    99,
  );
  assert.deepEqual(at([{ ...out, transferredBytes: "101" }]), {
    kind: "moving",
    arrow: "↑",
    percent: 100,
  });
});

test("priorityAndExpiry", () => {
  const { wait, error, done, local, next, out } = peerRecords();
  const at = (records, now = 10000) => summarizePeer(records, now);
  assert.equal(at([error, done, wait]).record, wait);
  assert.equal(at([error, done]).record, error);
  assert.equal(at([error, done], 70000).record, error);
  assert.equal(at([error, next], 10003).record, next);
  assert.equal(at([error, next], 15002), undefined);
  assert.equal(at([{ ...error, endedAt: 10003 }, next], 15002).kind, "error");
  assert.equal(at([done], 14999).kind, "done");
  assert.equal(at([done], 15000), undefined);
  assert.equal(at([local], 12999).kind, "local");
  assert.equal(at([local], 13000), undefined);
  assert.equal(at([{ ...error, direction: "receive" }]).kind, "local");
  for (const state of [
    { kind: "rejected", reason: "timeout" },
    { kind: "failed", reason: "io" },
    ...["user", "shutdown"].map((reason) => ({ kind: "cancelled", by: "peer", reason })),
  ])
    assert.equal(at([{ ...out, state, endedAt: 10000 }], 70000).kind, "error");
});

test("onlyOnePeerNotified", (t) => {
  t.mock.timers.enable({ apis: ["Date", "setTimeout"], now: 10000 });
  const { out, inc, done, local } = peerRecords();
  const A = "A".repeat(52);
  const B = `${"A".repeat(51)}Q`;
  const named = (record, deviceId, transferId) => ({
    ...record,
    transferId,
    peer: { ...record.peer, deviceId, displayName: "同名" },
  });
  const aOut = named(out, A, "out");
  const aInc = named(inc, A, "inc");
  const aDone = named(done, A, "done");
  const aLocal = named(local, A, "local");
  const other = named(out, B, "other");
  const store = createPeerProgress();
  store.replace([aOut, other]);
  let pin = 0;
  let row = 0;
  let b = 0;
  const stopPin = store.subscribe(A, () => {
    pin += 1;
  });
  const stopRow = store.subscribe(A, () => {
    row += 1;
  });
  const stopB = store.subscribe(B, () => {
    b += 1;
  });
  const previousB = store.get(B);
  try {
    store.update({ ...aOut, transferredBytes: "90" });
    assert.deepEqual([pin, row, b], [1, 1, 0]);
    assert.equal(store.get(B), previousB);
    store.replace([aDone, other]);
    t.mock.timers.tick(4000);
    const reloaded = createPeerProgress();
    reloaded.replace([aDone]);
    assert.equal(reloaded.get(A).expiresAt, 15000);
    store.replace([{ ...aDone }, other]);
    t.mock.timers.tick(1000);
    assert.equal(store.get(A), undefined);
    assert.equal(reloaded.get(A), undefined);
    reloaded.dispose();
    store.replace([{ ...aLocal, endedAt: 15000 }, other]);
    t.mock.timers.tick(2999);
    assert.equal(store.get(A).kind, "local");
    store.replace([aInc, other]);
    t.mock.timers.tick(1);
    assert.equal(store.get(A).arrow, "↓");
    store.replace([other]);
    assert.equal(store.get(A), undefined);
    const connecting = named(
      { ...aOut, state: { kind: "connecting" }, transferredBytes: "0" },
      A,
      "flow",
    );
    store.replace([connecting, other]);
    store.replace([{ ...connecting, state: { kind: "waiting" } }, other]);
    assert.equal(store.get(A).record.state.kind, "waiting");
  } finally {
    stopPin();
    stopRow();
    stopB();
    store.dispose();
    t.mock.timers.reset();
  }
});
