import assert from "node:assert/strict";
import { readdir, readFile, writeFile } from "node:fs/promises";
import { basename, join } from "node:path";

export async function preparePairFiles(label, sourceDir) {
  if (label === "B") {
    const sample = join(sourceDir, "样本.bin");
    const skipped = join(sourceDir, "跳过.bin");
    const empty = join(sourceDir, "空.txt");
    await writeFile(sample, Buffer.from(Array.from({ length: 65539 }, (_, i) => i % 251)));
    await writeFile(skipped, Buffer.alloc(1_048_576));
    await writeFile(empty, Buffer.alloc(0));
    return [sample, skipped, empty];
  }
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
  await runPairTransfer(b, a, until, [0, 2]);
}

async function readChoice(cdp) {
  return cdp.evaluate(`(() => {
    const dialog = document.querySelector("dialog[open]");
    if (!dialog) return undefined;
    const all = dialog.querySelector(".receive-all input");
    const list = dialog.querySelector(".file-list");
    return {
      allChecked: all?.checked ?? false,
      allIndeterminate: all?.indeterminate ?? false,
      selectedHint: dialog.querySelector(".receive-all .size")?.textContent.trim(),
      acceptText: dialog.querySelector(".send-button")?.textContent.trim(),
      acceptDisabled: dialog.querySelector(".send-button")?.disabled ?? true,
      rows: [...dialog.querySelectorAll(".receive-file input")].map((input) => input.checked),
      allLabel: dialog.querySelector(".receive-all .name")?.textContent.trim(),
      scrollHeight: list?.scrollHeight ?? 0,
      clientHeight: list?.clientHeight ?? 0,
    };
  })()`);
}

async function waitChoice(cdp, until, predicate, description) {
  return until(async () => {
    const choice = await readChoice(cdp);
    return choice && predicate(choice) ? choice : undefined;
  }, description);
}

async function installProgressProbe(cdp, id) {
  await cdp.evaluate(`(() => {
    const id = ${JSON.stringify(id)};
    window.__t04 = { active: null, progress: [] };
    window.__t04Changed = (event) => {
      const record = event.detail.records.find((entry) => entry.transferId === id);
      if (
        !window.__t04.active &&
        record &&
        (record.state.kind === "sending" || record.state.kind === "receiving")
      )
        window.__t04.active = record;
    };
    window.__t04Progress = (event) => {
      if (event.detail.transferId === id) window.__t04.progress.push(event.detail);
    };
    window.addEventListener("transfers-changed", window.__t04Changed);
    window.addEventListener("transfer-progress", window.__t04Progress);
  })()`);
}

async function takeProgressProbe(cdp) {
  return cdp.evaluate(`(() => {
    const probe = window.__t04 ?? { active: null, progress: [] };
    window.removeEventListener("transfers-changed", window.__t04Changed);
    window.removeEventListener("transfer-progress", window.__t04Progress);
    delete window.__t04;
    delete window.__t04Changed;
    delete window.__t04Progress;
    return probe;
  })()`);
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
  const before = await to.cdp.evaluate(`window.__TAURI_INTERNALS__.invoke("transfer_snapshot")`);
  const known = new Set(before.records.map((record) => record.transferId));
  await from.cdp.evaluate(`document.querySelector(".radar-header .send-button")?.click()`);
  const pending = await until(
    async () => {
      const dialogOpen = await to.cdp.evaluate(`document.querySelectorAll("dialog[open]").length`);
      const snapshot = await to.cdp.evaluate(
        `window.__TAURI_INTERNALS__.invoke("transfer_snapshot")`,
      );
      const record = snapshot.records.find(
        (entry) => entry.pending && !known.has(entry.transferId),
      );
      return dialogOpen === 1 && record ? record : undefined;
    },
    "incoming receive dialog",
    22_000,
  );
  const id = pending.transferId;
  assert.equal(pending.peer.deviceId, from.device.deviceId);
  const title = await to.cdp.evaluate(
    `document.querySelector("#dialog-title")?.textContent.trim()`,
  );
  assert.equal(title, `来自 Windows · ${from.device.deviceId.slice(0, 4)}`);

  const full = indices.length === from.files.length;
  if (full) {
    const choice = await waitChoice(
      to.cdp,
      until,
      (current) => current.rows.length === from.files.length,
      "default checked receive rows",
    );
    assert.ok(choice.scrollHeight > choice.clientHeight && choice.clientHeight <= 168);
    assert.equal(choice.rows.filter(Boolean).length, 8);
    assert.equal(choice.allLabel, "全选");
    await to.cdp.evaluate(`document.querySelector("dialog[open] .send-button")?.click()`);
  } else {
    await installProgressProbe(from.cdp, id);
    await installProgressProbe(to.cdp, id);
    const initialChoice = await waitChoice(
      to.cdp,
      until,
      (current) => current.rows.length === 3,
      "partial receive dialog",
    );
    const initial = [
      initialChoice.allChecked,
      initialChoice.allIndeterminate,
      initialChoice.selectedHint,
      initialChoice.acceptText,
      initialChoice.acceptDisabled,
    ];
    assert.deepEqual(initial, [true, false, "已选 3/3 · 1.0 MiB", "接收", false]);
    await to.cdp.evaluate(`document.querySelector(".receive-all input")?.click()`);
    const noneChoice = await waitChoice(
      to.cdp,
      until,
      (current) => current.rows.every((checked) => !checked),
      "cleared receive selection",
    );
    const none = [
      noneChoice.allChecked,
      noneChoice.allIndeterminate,
      noneChoice.selectedHint,
      noneChoice.acceptText,
      noneChoice.acceptDisabled,
    ];
    assert.deepEqual(none, [false, false, "已选 0/3 · 0 B", "接收", true]);
    await to.cdp.evaluate(`document.querySelector("dialog[open] .send-button")?.click()`);
    const afterDisabledClick = (
      await to.cdp.evaluate(`window.__TAURI_INTERNALS__.invoke("transfer_snapshot")`)
    ).records.find((record) => record.transferId === id);
    assert.deepEqual(
      [afterDisabledClick.transferId, afterDisabledClick.state.kind],
      [id, "waiting"],
    );
    await to.cdp.evaluate(`document.querySelector(".receive-all input")?.click()`);
    const restoredChoice = await waitChoice(
      to.cdp,
      until,
      (current) => current.rows.every(Boolean),
      "restored full selection",
    );
    const restored = [
      restoredChoice.allChecked,
      restoredChoice.allIndeterminate,
      restoredChoice.selectedHint,
      restoredChoice.acceptText,
      restoredChoice.acceptDisabled,
    ];
    assert.deepEqual(restored, initial);
    await to.cdp.evaluate(`document.querySelectorAll(".receive-file input")[1]?.click()`);
    const partialChoice = await waitChoice(
      to.cdp,
      until,
      (current) => current.rows[1] === false && current.rows[0] && current.rows[2],
      "partial receive selection",
    );
    const partial = [
      partialChoice.allChecked,
      partialChoice.allIndeterminate,
      partialChoice.selectedHint,
      partialChoice.acceptText,
      partialChoice.acceptDisabled,
    ];
    assert.deepEqual(partial, [false, true, "已选 2/3 · 64.0 KiB", "接收 2 个", false]);
    assert.deepEqual(partialChoice.rows, [true, false, true]);
    await to.cdp.evaluate(`document.querySelector("dialog[open] .send-button")?.click()`);
  }

  const paths = indices.map((i) => from.files[i]);
  const total = String(
    (await Promise.all(paths.map(async (path) => (await readFile(path)).length))).reduce(
      (sum, size) => sum + size,
      0,
    ),
  );
  const done = await until(
    async () => {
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
    },
    "pair transfer completed",
    22_000,
  );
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
  if (full) {
    assert.deepEqual([sendText, receiveText, total], ["已送达", "已接收", "36"]);
  } else {
    const sendProbe = await takeProgressProbe(from.cdp);
    const receiveProbe = await takeProgressProbe(to.cdp);
    for (const [probe, kind] of [
      [sendProbe, "sending"],
      [receiveProbe, "receiving"],
    ]) {
      const active = probe.active;
      assert.ok(active, `missing first ${kind} snapshot`);
      assert.deepEqual(
        [active.fileCount, active.acceptedCount, active.totalBytes],
        [3, 2, "65539"],
      );
      assert.ok(
        probe.progress.length > 0 &&
          probe.progress.every((entry) => BigInt(entry.transferredBytes) <= 65539n),
      );
    }
    assert.deepEqual([sendText, receiveText, total], ["已送达 2/3 个文件", "已接收", "65539"]);
    assert.deepEqual((await readdir(to.downloads)).sort(), ["样本.bin", "空.txt"].sort());
  }
  assert.deepEqual((await readdir(to.downloads)).sort(), paths.map((p) => basename(p)).sort());
  for (const p of paths)
    assert.deepEqual(await readFile(join(to.downloads, basename(p))), await readFile(p));
}
