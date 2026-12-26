import assert from "node:assert/strict";
import test from "node:test";
import { applyPrefill, receiveQueue, settleReceipt, textBytes } from "../src/text-flow.ts";
import { pendingReceives, secondsLeft } from "../src/transfer.ts";

function offer(transferId, startedAt = 1000) {
  return {
    transferId,
    kind: "text",
    direction: "receive",
    peer: { deviceId: "A".repeat(52), displayName: "Windows · AAAA", platform: "windows" },
    transferredBytes: "0",
    totalBytes: "5",
    state: { kind: "waiting" },
    startedAt,
    pending: { expiresAt: startedAt + 60_000 },
  };
}

test("latePrefill ignores edits, cancellation and a previous session on the same device", () => {
  const draft = { token: 2, peer: offer("a").peer, text: "", dirty: false, selection: [0, 0] };
  const dirty = { ...draft, dirty: true, text: "" };
  assert.equal(applyPrefill(dirty, dirty.token, "迟到"), dirty);
  assert.equal(applyPrefill(draft, draft.token - 1, "上一笔"), draft);
  assert.equal(applyPrefill(undefined, draft.token, "已关闭"), undefined);
  assert.deepEqual(applyPrefill(draft, draft.token, "  甲🙂\n"), {
    ...draft,
    text: "  甲🙂\n",
    selection: [6, 6],
  });
});

test("byteLimit counts UTF-8 bytes including whitespace, emoji and trailing newlines", () => {
  assert.equal(textBytes(""), 0);
  assert.equal(textBytes(" "), 1);
  assert.equal(textBytes("甲🙂\n"), 8);
  assert.equal(textBytes("\t\r\n"), 3);
  const limit = "🙂".repeat(262_144);
  assert.equal(textBytes(limit), 1_048_576);
  assert.equal(textBytes(`${limit}!`), 1_048_577);
});

test("receiptOnce only delivers a result to its own receiving operation", () => {
  const a = { token: 1, phase: "receiving", record: offer("a") };
  const b = { token: 2, phase: "receiving", record: offer("b") };
  const fallback = { kind: "view", text: "\t甲\n", copyFailed: true };
  assert.equal(settleReceipt(b, 1, fallback), b);
  assert.equal(settleReceipt(a, 1, { kind: "copied" }), undefined);
  const reading = settleReceipt(a, 1, fallback);
  assert.deepEqual(reading, { ...a, phase: "view", text: "\t甲\n", copyFailed: true });
  assert.equal(settleReceipt(reading, 1, { kind: "copied" }), reading);
  assert.equal(settleReceipt(undefined, 1, fallback), undefined);
  const view = { kind: "view", text: "   \r\n", copyFailed: false };
  assert.equal(settleReceipt(reading, 1, view), reading);
  assert.deepEqual(settleReceipt(b, 2, view), {
    ...b,
    phase: "view",
    text: "   \r\n",
    copyFailed: false,
  });
});

test("mixed file and text offers keep arrival order and their original deadlines", () => {
  const a = offer("a");
  const files = {
    ...offer("files"),
    kind: "files",
    fileCount: 1,
    firstFileName: "a.txt",
    acceptedCount: null,
    pending: { expiresAt: 61_000, files: [{ index: 7, name: "a.txt", size: "5" }] },
  };
  const b = offer("b", 2000);
  assert.deepEqual(pendingReceives([a, files, b]), [a, files, b]);
  const accepted = { ...a, state: { kind: "receiving" }, pending: undefined };
  assert.deepEqual(pendingReceives([accepted, files, b]), [files, b]);
  assert.equal(secondsLeft(61_000, 60_999), 1);
  assert.equal(secondsLeft(61_000, 61_000), 0);
});

test("receiptOnce skips answered and expired rows until a fresh snapshot arrives", () => {
  const a = offer("a");
  const b = offer("b", 3000);
  const c = offer("c", 2000);
  const pending = pendingReceives([a, b, c]);
  assert.equal(receiveQueue(pending, new Set(), 60_999, "a").head, b);
  const answered = new Set(["a"]);
  assert.deepEqual(receiveQueue(pending, answered, 60_999), {
    head: b,
    count: 2,
    expiresAt: 62_000,
  });
  assert.deepEqual(receiveQueue(pending, answered, 62_000), {
    head: b,
    count: 1,
    expiresAt: 63_000,
  });
  assert.equal(receiveQueue(pending, answered, 63_000).count, 0);
  answered.add("b");
  assert.equal(receiveQueue(pending, answered, 60_999).head, c);
  assert.equal(receiveQueue([a, b], answered, 60_999).head, undefined);
});
