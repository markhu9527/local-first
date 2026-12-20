import assert from "node:assert/strict";
import test from "node:test";
import { mergeTransfer, pickAndSend, subscribeTransfers } from "../src/transfer.ts";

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
