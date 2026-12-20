import assert from "node:assert/strict";
import { readdir, readFile, writeFile } from "node:fs/promises";
import { basename, join } from "node:path";

export async function preparePairFiles(label, sourceDir) {
  if (label === "B") return [];
  const files = [];
  for (let i = 1; i <= 8; i += 1) {
    const path = join(sourceDir, `文${i}.bin`);
    await writeFile(path, Buffer.alloc(i, i));
    files.push(path);
  }
  return files;
}

export async function verifyFilePair({ a, b, port, until }) {
  for (const key of ["pid", "debugPort", "transferPort", "profile", "downloads"])
    assert.notEqual(a[key], b[key]);
  assert.notEqual(a.device.deviceId, b.device.deviceId);
  assert.notEqual(a.device.instanceId, b.device.instanceId);
  assert.equal(new Set([a.debugPort, b.debugPort, a.transferPort, b.transferPort]).size, 4);
  assert.deepEqual(await readdir(a.downloads), []);
  assert.deepEqual(await readdir(b.downloads), []);
  assert.ok(port > 0);
  await runPairTransfer(a, b, until, [0, 1, 2, 3, 4, 5, 6, 7]);
}

async function runPairTransfer(from, to, until, indices) {
  const selected = await from.cdp.evaluate(
    `document.querySelector(".device-row")?.getAttribute("aria-pressed")`,
  );
  if (selected !== "true") {
    await from.cdp.evaluate(`document.querySelector(".device-row")?.click()`);
  }
  await until(async () => {
    const ready = await from.cdp.evaluate(
      `(() => {
        const button = document.querySelector(".radar-header .send-button");
        return Boolean(button && !button.disabled);
      })()`,
    );
    return ready || undefined;
  }, "send button ready");
  const before = await to.cdp.evaluate(
    `window.__TAURI_INTERNALS__.invoke("transfer_snapshot")`,
  );
  const known = new Set(before.records.map((record) => record.transferId));
  await from.cdp.evaluate(`document.querySelector(".radar-header .send-button")?.click()`);
  const pending = await until(async () => {
    const dialogOpen = await to.cdp.evaluate(`document.querySelectorAll("dialog[open]").length`);
    const snapshot = await to.cdp.evaluate(
      `window.__TAURI_INTERNALS__.invoke("transfer_snapshot")`,
    );
    const record = snapshot.records.find(
      (entry) => entry.pending && !known.has(entry.transferId),
    );
    return dialogOpen === 1 && record ? record : undefined;
  }, "incoming receive dialog", 22_000);
  const id = pending.transferId;
  assert.equal(pending.peer.deviceId, from.device.deviceId);
  const title = await to.cdp.evaluate(
    `document.querySelector("#dialog-title")?.textContent.trim()`,
  );
  assert.match(title, new RegExp(`^Windows · ${from.device.deviceId.slice(0, 4)} 想发送 `));
  await to.cdp.evaluate(`document.querySelector("dialog[open] .send-button")?.click()`);
  const paths = indices.map((i) => from.files[i]);
  const total = String(
    (
      await Promise.all(paths.map(async (path) => (await readFile(path)).length))
    ).reduce((sum, size) => sum + size, 0),
  );
  const done = await until(async () => {
    const sentSnap = await from.cdp.evaluate(
      `window.__TAURI_INTERNALS__.invoke("transfer_snapshot")`,
    );
    const receivedSnap = await to.cdp.evaluate(
      `window.__TAURI_INTERNALS__.invoke("transfer_snapshot")`,
    );
    const sent = sentSnap.records.find((record) => record.transferId === id);
    const received = receivedSnap.records.find((record) => record.transferId === id);
    const sendText = await from.cdp.evaluate(
      `document.querySelector(".device-row .row-status")?.textContent.trim()`,
    );
    const receiveText = await to.cdp.evaluate(
      `document.querySelector(".device-row .row-status")?.textContent.trim()`,
    );
    return sent?.state?.kind === "completed" && received?.state?.kind === "completed"
      ? { sent, received, sendText, receiveText }
      : undefined;
  }, "pair transfer completed", 22_000);
  const { sent, received, sendText, receiveText } = done;
  assert.deepEqual([sent.transferId, received.transferId], [id, id]);
  assert.deepEqual(
    [sent.peer.deviceId, received.peer.deviceId],
    [to.device.deviceId, from.device.deviceId],
  );
  assert.deepEqual([sent.direction, received.direction], ["send", "receive"]);
  for (const r of [sent, received]) {
    assert.deepEqual(
      [r.state.kind, r.fileCount, r.acceptedCount, r.totalBytes, r.transferredBytes],
      ["completed", from.files.length, indices.length, total, total],
    );
    assert.equal("pending" in r, false);
  }
  assert.deepEqual([sendText, receiveText, total], ["已送达", "已接收", "36"]);
  assert.deepEqual((await readdir(to.downloads)).sort(), paths.map((p) => basename(p)).sort());
  for (const p of paths) assert.deepEqual(await readFile(join(to.downloads, basename(p))), await readFile(p));
}
