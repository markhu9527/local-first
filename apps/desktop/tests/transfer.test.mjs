import assert from "node:assert/strict";
import test from "node:test";
import { createInstance } from "i18next";
import { en } from "../src/i18n/locales/en.ts";
import { zhCN } from "../src/i18n/locales/zh-CN.ts";
import { createPanelProgress } from "../src/panel-progress.ts";
import { createPeerProgress, summarizePeer } from "../src/peer-progress.ts";
import {
  acceptText,
  canCancel,
  cancelActionsByPeer,
  cancelTransfer,
  cancelTransfers,
  canRetry,
  canReveal,
  copyText,
  dismissTransfer,
  latestByPeer,
  transferStatus as localizedStatus,
  mergeTransfer,
  pendingReceives,
  pickAndSend,
  readClipboard,
  receiveChoice,
  respondToTransfer,
  retryIdsByPeer,
  retryTransfers,
  revealTransfer,
  secondsLeft,
  sendClipboard,
  sendText,
  splitTransfers,
  subscribeTransfers,
} from "../src/transfer.ts";

const i18n = createInstance();
await i18n.init({ lng: "zh-CN", resources: { "zh-CN": { translation: zhCN } } });
const transferStatus = (record) => localizedStatus(i18n.t, record);

const id = "00000000-0000-0000-0000-000000000001";

function snapshot(sequence, bytes) {
  return {
    sequence,
    records: [
      {
        transferId: id,
        kind: "files",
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

test("lockedTarget sends the full device ID and original text in a single call", async () => {
  const originalWindow = globalThis.window;
  const calls = [];
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke(command, args) {
        calls.push([command, args]);
        return Promise.resolve(id);
      },
    },
  };
  try {
    const deviceId = `AAAA${"B".repeat(47)}A`;
    const text = "\t甲🙂\n";
    assert.equal(await sendText(deviceId, text), id);
    assert.deepEqual(calls, [["transfer_send_text", { deviceId, text }]]);
  } finally {
    globalThis.window = originalWindow;
  }
});

test("clipboardCalls keep the direct send body out of IPC", async () => {
  const originalWindow = globalThis.window;
  const calls = [];
  const text = "\t甲🙂\r\n";
  const deviceId = "A".repeat(52);
  const replies = [id, text, undefined];
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke(command, args) {
        calls.push([command, args]);
        return Promise.resolve(replies.shift());
      },
    },
  };
  try {
    assert.equal(await sendClipboard(deviceId), id);
    assert.deepEqual(calls, [["transfer_send_clipboard", { deviceId }]]);
    assert.equal(await readClipboard(), text);
    await copyText(text);
    assert.deepEqual(calls.slice(1), [
      ["transfer_read_clipboard", {}],
      ["transfer_copy_text", { text }],
    ]);
  } finally {
    globalThis.window = originalWindow;
  }
});

test("clipboardCalls distinguish missing text, read failure and copy failure in both languages", () => {
  for (const { errors } of [zhCN, en]) {
    const messages = [
      errors.noClipboardText,
      errors.clipboardReadFailed,
      errors.clipboardWriteFailed,
    ];
    assert.ok(messages.every(Boolean));
    assert.equal(new Set(messages).size, 3);
  }
});

test("textValidationErrors explain the size limit and avoid file-only wording", () => {
  for (const { errors } of [zhCN, en]) {
    assert.ok(errors.emptyText);
    assert.match(errors.textTooLarge, /1 MiB/);
    assert.doesNotMatch(errors.peerOffline, /文件|files/i);
  }
});

test("partialDelivery", () => {
  const r = { ...snapshot(1, "42").records[0], fileCount: 3, acceptedCount: 2 };
  const done = { ...r, state: { kind: "completed" } };
  assert.equal(transferStatus(r), "↑ 42%");
  assert.equal(
    transferStatus({ ...r, direction: "receive", state: { kind: "receiving" } }),
    "↓ 42%",
  );
  assert.equal(transferStatus(done), "已送达 2/3 个文件");
  for (const acceptedCount of [3, null])
    assert.equal(transferStatus({ ...done, acceptedCount }), "已送达");
  assert.equal(transferStatus({ ...done, direction: "receive" }), "已接收");
});

test("textActions", () => {
  const state = { kind: "failed", reason: "io" };
  const f = { ...snapshot(1, "0").records[0], state };
  const t = {
    transferId: "t",
    kind: "text",
    direction: "send",
    peer: f.peer,
    transferredBytes: "0",
    totalBytes: "12",
    state,
    startedAt: 2,
  };
  const r = {
    ...t,
    transferId: "r",
    direction: "receive",
    state: { kind: "completed" },
    transferredBytes: "12",
  };
  assert.deepEqual(retryIdsByPeer([f, t]).get(f.peer.deviceId), [f.transferId]);
  assert.equal(canReveal(r), false);
  assert.equal(transferStatus(r), "已接收");
  assert.equal(canCancel({ ...r, state: { kind: "receiving" } }), true);
  assert.equal(transferStatus({ ...r, direction: "send" }), "已送达");
  assert.equal(canRetry({ ...t, state: { kind: "rejected", reason: "declined" } }), false);
  assert.equal(
    canRetry({ ...t, state: { kind: "cancelled", by: "local", reason: "user" } }),
    false,
  );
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

test("choiceUsesOriginalIndices", () => {
  const files = [
    { index: 7, name: "同名.bin", size: "9007199254740993" },
    { index: 2, name: "同名.bin", size: "8" },
    { index: 90, name: "同名.bin", size: "2" },
  ];
  const choose = (...ids) => receiveChoice(files, new Set(ids));
  assert.deepEqual(choose(2, 90, 7), {
    indices: [7, 2, 90],
    selectedBytes: "9007199254741003",
    all: true,
    mixed: false,
  });
  assert.deepEqual(choose(90, 7), {
    indices: [7, 90],
    selectedBytes: "9007199254740995",
    all: false,
    mixed: true,
  });
  assert.deepEqual(choose(), {
    indices: [],
    selectedBytes: "0",
    all: false,
    mixed: false,
  });
});

test("acceptText sends exactly one decision without the body or a second clipboard call", async () => {
  const originalWindow = globalThis.window;
  const calls = [];
  const view = { kind: "view", text: "\t甲\n", copyFailed: false };
  const replies = [{ kind: "copied" }, view, { ...view, copyFailed: true }];
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke(command, args) {
        calls.push([command, args]);
        return Promise.resolve(replies.shift());
      },
    },
  };
  try {
    assert.deepEqual(await acceptText(id, "copy"), { kind: "copied" });
    assert.deepEqual(await acceptText("b", "view"), view);
    assert.deepEqual(await acceptText("c", "copy"), { ...view, copyFailed: true });
    assert.deepEqual(calls, [
      ["transfer_accept_text", { transferId: id, action: "copy" }],
      ["transfer_accept_text", { transferId: "b", action: "view" }],
      ["transfer_accept_text", { transferId: "c", action: "copy" }],
    ]);
  } finally {
    globalThis.window = originalWindow;
  }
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

test("retryScopeByDevice", () => {
  const r = snapshot(1, "42").records[0];
  const cases = [
    [{ kind: "rejected", reason: "declined" }, true],
    [{ kind: "rejected", reason: "timeout" }, true],
    [{ kind: "rejected", reason: "busy" }, true],
    [{ kind: "rejected", reason: "invalid" }, false],
    [{ kind: "cancelled", by: "local", reason: "user" }, true],
    [{ kind: "cancelled", by: "peer", reason: "user" }, true],
    [{ kind: "cancelled", by: "peer", reason: "shutdown" }, true],
    [{ kind: "failed", reason: "connect" }, true],
    [{ kind: "failed", reason: "storage" }, true],
    [{ kind: "failed", reason: "peerStorage" }, true],
    [{ kind: "failed", reason: "io" }, true],
    [{ kind: "failed", reason: "protocol" }, true],
    [{ kind: "failed", reason: "decisionTimeout" }, true],
    [{ kind: "failed", reason: "decisionDropped" }, true],
    [{ kind: "failed", reason: "unknown" }, true],
    [{ kind: "connecting" }, false],
    [{ kind: "waiting" }, false],
    [{ kind: "sending" }, false],
    [{ kind: "receiving" }, false],
    [{ kind: "completed" }, false],
  ];
  for (const [state, allowed] of cases) {
    assert.equal(canRetry({ ...r, state }), allowed);
    assert.equal(canRetry({ ...r, direction: "receive", state }), false);
  }
  const a = r.peer.deviceId;
  const b = "B".repeat(52);
  const records = [
    { ...r, transferId: "a1", state: { kind: "rejected", reason: "declined" } },
    { ...r, transferId: "a2", state: { kind: "cancelled", by: "local", reason: "user" } },
    { ...r, transferId: "a3", state: { kind: "failed", reason: "connect" } },
    {
      ...r,
      transferId: "recv",
      direction: "receive",
      state: { kind: "rejected", reason: "declined" },
    },
    { ...r, transferId: "run", state: { kind: "sending" } },
    { ...r, transferId: "done", state: { kind: "completed" } },
    {
      ...r,
      transferId: "b1",
      peer: { ...r.peer, deviceId: b },
      state: { kind: "rejected", reason: "busy" },
    },
  ];
  assert.deepEqual(
    retryIdsByPeer(records),
    new Map([
      [a, ["a1", "a2", "a3"]],
      [b, ["b1"]],
    ]),
  );
  assert.equal(latestByPeer(records).get(a).state.kind, "completed");
});

test("retryContinuesAfterError", async () => {
  const originalWindow = globalThis.window;
  const calls = [];
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke(command, args) {
        calls.push([command, args]);
        if (args.transferId === "a1")
          return Promise.reject({ code: "fileUnreadable", fileName: "空.txt" });
        return Promise.resolve(`new-${args.transferId}`);
      },
    },
  };
  try {
    assert.deepEqual(await retryTransfers(["a1", "a2", "a3"]), [
      { code: "fileUnreadable", fileName: "空.txt" },
    ]);
    assert.deepEqual(
      calls,
      ["a1", "a2", "a3"].map((transferId) => ["transfer_retry", { transferId }]),
    );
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

test("cancelScopeByDevice", () => {
  const base = snapshot(1, "42").records[0];
  const table = [
    ["send", { kind: "connecting" }, true],
    ["send", { kind: "waiting" }, true],
    ["send", { kind: "sending" }, true],
    ["send", { kind: "receiving" }, false],
    ["send", { kind: "completed" }, false],
    ["send", { kind: "rejected", reason: "declined" }, false],
    ["send", { kind: "cancelled", by: "local", reason: "user" }, false],
    ["send", { kind: "failed", reason: "io" }, false],
    ["receive", { kind: "connecting" }, false],
    ["receive", { kind: "waiting" }, false],
    ["receive", { kind: "sending" }, false],
    ["receive", { kind: "receiving" }, true],
    ["receive", { kind: "completed" }, false],
    ["receive", { kind: "rejected", reason: "declined" }, false],
    ["receive", { kind: "cancelled", by: "local", reason: "user" }, false],
    ["receive", { kind: "failed", reason: "io" }, false],
  ];
  for (const [direction, state, allowed] of table) {
    assert.equal(canCancel({ ...base, direction, state }), allowed);
  }
  const a = `${"A".repeat(4)}${"B".repeat(47)}A`;
  const b = `${"A".repeat(4)}${"C".repeat(47)}Q`;
  const named = (deviceId) => ({
    deviceId,
    displayName: "Windows · AAAA",
    platform: "windows",
  });
  const records = [
    {
      ...base,
      transferId: "connect",
      direction: "send",
      peer: named(a),
      state: { kind: "connecting" },
    },
    { ...base, transferId: "wait", direction: "send", peer: named(a), state: { kind: "waiting" } },
    {
      ...base,
      transferId: "send",
      direction: "send",
      peer: named(a),
      transferredBytes: "100",
      totalBytes: "100",
      state: { kind: "sending" },
    },
    {
      ...base,
      transferId: "receive",
      direction: "receive",
      peer: named(a),
      state: { kind: "receiving" },
    },
    {
      ...base,
      transferId: "pending",
      direction: "receive",
      peer: named(a),
      state: { kind: "waiting" },
      pending: { files: [{ index: 0, name: "样本.bin", size: "42" }], expiresAt: 60_000 },
    },
    {
      ...base,
      transferId: "cancelled",
      direction: "send",
      peer: named(a),
      state: { kind: "cancelled", by: "local", reason: "user" },
    },
    {
      ...base,
      transferId: "done",
      direction: "send",
      peer: named(a),
      state: { kind: "completed" },
    },
    {
      ...base,
      transferId: "other",
      direction: "receive",
      peer: named(b),
      state: { kind: "receiving" },
    },
  ];
  assert.deepEqual(
    cancelActionsByPeer(records),
    new Map([
      [a, { ids: ["connect", "wait", "send", "receive"], labelKey: "cancelBoth" }],
      [b, { ids: ["other"], labelKey: "cancelReceive" }],
    ]),
  );
  assert.deepEqual(cancelActionsByPeer(records.slice(0, 3)).get(a), {
    ids: ["connect", "wait", "send"],
    labelKey: "cancelSend",
  });
  assert.equal(cancelActionsByPeer(records.slice(4)).has(a), false);
});

test("cancelBatchIsBounded", async () => {
  const originalWindow = globalThis.window;
  const calls = [];
  let release;
  globalThis.window = {
    __TAURI_INTERNALS__: {
      invoke(command, args) {
        calls.push([command, args]);
        if (args.transferId === "one")
          return new Promise((resolve) => {
            release = resolve;
          });
        if (args.transferId === "two") return Promise.reject({ code: "cancelDenied" });
        return Promise.resolve();
      },
    },
  };
  try {
    const ids = ["one", "two", "three"];
    const result = cancelTransfers(ids);
    ids.push("late");
    assert.deepEqual(
      calls,
      ["one", "two", "three"].map((transferId) => ["transfer_cancel", { transferId }]),
    );
    release();
    assert.deepEqual(await result, [{ code: "cancelDenied" }]);
    assert.equal(calls.length, 3);
    await cancelTransfer("solo");
    assert.deepEqual(calls.at(-1), ["transfer_cancel", { transferId: "solo" }]);
  } finally {
    globalThis.window = originalWindow;
  }
});

test("cancelTerminalWins", () => {
  const ended = snapshot(2, "42");
  ended.records[0].state = { kind: "cancelled", by: "peer", reason: "user" };
  assert.equal(mergeTransfer(ended, progress("99")), ended);
  assert.equal(mergeTransfer(ended, snapshot(1, "50")), ended);
  assert.equal(transferStatus(ended.records[0]), "对方已取消");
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

test("panelCommands", async () => {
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
    const { error } = peerRecords();
    assert.equal(summarizePeer([{ ...error, hadLaterSend: true }], 70000), undefined);
    assert.equal(summarizePeer([error], 70000).kind, "error");
    assert.equal(canRetry({ ...error, hadLaterSend: true }), true);
    await revealTransfer(id);
    await dismissTransfer(id);
    await dismissTransfer();
    assert.deepEqual(calls, [
      ["transfer_reveal", { transferId: id }],
      ["transfer_dismiss", { transferId: id }],
      ["transfer_dismiss", {}],
    ]);
  } finally {
    globalThis.window = originalWindow;
  }
});

test("panelGroups", () => {
  const { out, inc, wait, error, done } = peerRecords();
  const sending = { ...out, startedAt: 1 };
  const receiving = { ...inc, startedAt: 2 };
  const waiting = { ...wait, startedAt: 2 };
  const failed = { ...error };
  const finished = { ...done };
  const connecting = {
    ...out,
    transferId: "c",
    peer: { ...out.peer, deviceId: `${"A".repeat(51)}Q`, displayName: "同名" },
    state: { kind: "connecting" },
    transferredBytes: "0",
    startedAt: 3,
  };
  const list = [sending, receiving, waiting, failed, finished, connecting];
  const { active, ended } = splitTransfers(Object.freeze(list));
  assert.deepEqual(active, [connecting, waiting, receiving, sending]);
  assert.deepEqual(ended, [finished, failed]);
  assert.deepEqual(
    [canReveal(finished), canReveal(receiving), canReveal({ ...finished, direction: "send" })],
    [true, false, false],
  );
});

test("panelDeltas", async () => {
  const originalWindow = globalThis.window;
  const target = new EventTarget();
  const pending = [];
  let reads = 0;
  target.__TAURI_INTERNALS__ = {
    invoke() {
      reads += 1;
      return new Promise((resolve) => {
        pending.push(resolve);
      });
    },
  };
  globalThis.window = target;
  const { out, inc, wait, error, done } = peerRecords();
  const sending = { ...out, startedAt: 1 };
  const receiving = { ...inc, startedAt: 2 };
  const waiting = { ...wait, startedAt: 2 };
  const connecting = {
    ...out,
    transferId: "c",
    peer: { ...out.peer, deviceId: `${"A".repeat(51)}Q`, displayName: "同名" },
    state: { kind: "connecting" },
    transferredBytes: "0",
    startedAt: 3,
  };
  const list = [sending, receiving, waiting, error, done, connecting];
  const store = createPanelProgress();
  let outCalls = 0;
  let incCalls = 0;
  let bCalls = 0;
  let headerCalls = 0;
  const stopOut = store.subscribe("out", () => {
    outCalls += 1;
  });
  const stopInc = store.subscribe("inc", () => {
    incCalls += 1;
  });
  const stopB = store.subscribe("c", () => {
    bCalls += 1;
  });
  const stopHeader = store.subscribe(null, () => {
    headerCalls += 1;
  });
  try {
    const stop = subscribeTransfers(
      (next) => store.replace(next.records),
      (error) => {
        throw error;
      },
      (record) => store.update(record),
    );
    await Promise.resolve();
    target.dispatchEvent(
      new CustomEvent("transfers-changed", { detail: { sequence: 8, records: list } }),
    );
    const ring = [store.percent()];
    outCalls = 0;
    incCalls = 0;
    bCalls = 0;
    headerCalls = 0;
    target.dispatchEvent(
      new CustomEvent("transfer-progress", {
        detail: { transferId: "out", transferredBytes: "90" },
      }),
    );
    ring.push(store.percent());
    target.dispatchEvent(
      new CustomEvent("transfer-progress", {
        detail: { transferId: "inc", transferredBytes: "210" },
      }),
    );
    ring.push(store.percent());
    target.dispatchEvent(
      new CustomEvent("transfer-progress", {
        detail: { transferId: "inc", transferredBytes: "30" },
      }),
    );
    target.dispatchEvent(
      new CustomEvent("transfer-progress", {
        detail: { transferId: "missing", transferredBytes: "9" },
      }),
    );
    target.dispatchEvent(
      new CustomEvent("transfers-changed", { detail: { sequence: 7, records: list } }),
    );
    pending.shift()({ sequence: 8, records: list });
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(ring, [27, 30, 75]);
    assert.deepEqual([outCalls, incCalls, bCalls, headerCalls, reads], [1, 1, 0, 2, 1]);
    assert.equal(store.get("inc").transferredBytes, "210");
    const waitingOnly = (() => {
      const isolated = createPanelProgress();
      isolated.replace([waiting]);
      return isolated.percent();
    })();
    const zeroTotal = (() => {
      const isolated = createPanelProgress();
      isolated.replace([{ ...sending, transferredBytes: "0", totalBytes: "0" }]);
      return isolated.percent();
    })();
    const huge = (() => {
      const isolated = createPanelProgress();
      isolated.replace([
        { ...sending, transferredBytes: "9007199254740992", totalBytes: "9007199254740993" },
      ]);
      return isolated.percent();
    })();
    const fullStillSending = (() => {
      const isolated = createPanelProgress();
      isolated.replace([{ ...sending, transferredBytes: "100", totalBytes: "100" }]);
      return isolated.percent();
    })();
    assert.deepEqual([waitingOnly, zeroTotal, huge, fullStillSending], [null, 0, 99, 100]);
    target.dispatchEvent(
      new CustomEvent("transfers-changed", {
        detail: {
          sequence: 9,
          records: [{ ...receiving, transferId: "inc2" }],
        },
      }),
    );
    target.dispatchEvent(
      new CustomEvent("transfer-progress", {
        detail: { transferId: "inc", transferredBytes: "220" },
      }),
    );
    assert.equal(store.get("inc"), undefined);
    stop();
  } finally {
    stopOut();
    stopInc();
    stopB();
    stopHeader();
    store.dispose();
    globalThis.window = originalWindow;
  }
});

test("recentRate", () => {
  let now = 0;
  const store = createPanelProgress(() => now);
  const { out } = peerRecords();
  const sending = { ...out, transferredBytes: "0", totalBytes: "10000" };
  store.replace([sending]);
  const rates = [store.rate("out")];
  now = 500;
  store.update({ ...sending, transferredBytes: "1024" });
  rates.push(store.rate("out"));
  now = 2000;
  store.update({ ...sending, transferredBytes: "4096" });
  rates.push(store.rate("out"));
  store.replace([{ ...sending, transferredBytes: "4096" }]);
  now = 2500;
  store.update({ ...sending, transferredBytes: "7168" });
  rates.push(store.rate("out"));
  now = 4500;
  rates.push(store.rate("out"));
  store.replace([{ ...sending, transferredBytes: "7168", state: { kind: "completed" } }]);
  const endedRate = store.rate("out");
  store.replace([{ ...sending, transferId: "out2", transferredBytes: "0" }]);
  const newRate = store.rate("out2");
  store.dispose();
  assert.deepEqual(rates, [null, 2048n, 2048n, 3072n, 0n]);
  assert.deepEqual(
    [endedRate, newRate, store.get("out"), store.percent()],
    [null, null, undefined, null],
  );
});
