import assert from "node:assert/strict";
import { mkdir, open, readdir, rename, stat, writeFile } from "node:fs/promises";
import { basename, join } from "node:path";

const CHUNK = 1024 * 1024;
const SAMPLE = 65_539;
const DUPLEX = 134_217_728;
const LIVE = 268_435_456;
const GIB = 1_073_741_824;

function fillChunk(buffer, length, seed, start) {
  for (let i = 0; i < length; i += 1) {
    const offset = start + i;
    const block = Math.floor(offset / CHUNK);
    buffer[i] = ((seed + block * 17 + offset * 31) % 255) + 1;
  }
}

async function writeAll(handle, buffer, length, position) {
  let written = 0;
  while (written < length) {
    const { bytesWritten } = await handle.write(
      buffer,
      written,
      length - written,
      position + written,
    );
    if (bytesWritten <= 0) throw new Error(`short write at ${position + written}`);
    written += bytesWritten;
  }
}

async function readSome(handle, buffer, length, position) {
  let read = 0;
  while (read < length) {
    const { bytesRead } = await handle.read(buffer, read, length - read, position + read);
    if (bytesRead === 0) break;
    read += bytesRead;
  }
  return read;
}

export async function writePattern(path, bytes, seed) {
  assert.ok(Number.isInteger(bytes) && bytes >= 0, "bytes");
  const handle = await open(path, "w");
  try {
    const buffer = Buffer.alloc(Math.min(CHUNK, Math.max(bytes, 1)));
    let written = 0;
    while (written < bytes) {
      const n = Math.min(CHUNK, bytes - written);
      fillChunk(buffer, n, seed, written);
      await writeAll(handle, buffer, n, written);
      written += n;
    }
  } finally {
    await handle.close();
  }
}

export async function compareFiles(source, saved, bytes) {
  const [sourceStat, savedStat] = await Promise.all([stat(source), stat(saved)]);
  if (sourceStat.size !== bytes || savedStat.size !== bytes) {
    throw new Error(
      `size mismatch: expected ${bytes}, source ${sourceStat.size}, saved ${savedStat.size}`,
    );
  }
  const left = await open(source, "r");
  const right = await open(saved, "r");
  try {
    const a = Buffer.alloc(CHUNK);
    const b = Buffer.alloc(CHUNK);
    let offset = 0;
    while (offset < bytes) {
      const want = Math.min(CHUNK, bytes - offset);
      const gotA = await readSome(left, a, want, offset);
      const gotB = await readSome(right, b, want, offset);
      if (gotA !== want || gotB !== want) {
        throw new Error(`size mismatch at offset ${offset}: source ${gotA}, saved ${gotB}`);
      }
      for (let i = 0; i < want; i += 1) {
        if (a[i] !== b[i]) throw new Error(`byte mismatch at offset ${offset + i}`);
      }
      offset += want;
    }
    const extraA = Buffer.alloc(1);
    const extraB = Buffer.alloc(1);
    const moreA = await left.read(extraA, 0, 1, bytes);
    const moreB = await right.read(extraB, 0, 1, bytes);
    if (moreA.bytesRead !== 0 || moreB.bytesRead !== 0) {
      throw new Error(`size mismatch: extra bytes after ${bytes}`);
    }
  } finally {
    await left.close();
    await right.close();
  }
}

async function snapshot(cdp) {
  return cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')");
}

function recordOf(snap, id) {
  return snap.records.find((record) => record.transferId === id);
}

async function invokeCatch(cdp, command, args) {
  return cdp.evaluate(
    `window.__TAURI_INTERNALS__.invoke(${JSON.stringify(command)}, ${JSON.stringify(args)}).catch(error => error.code)`,
  );
}

async function rowText(cdp) {
  return cdp.evaluate(`document.querySelector(".device-row .row-status")?.textContent.trim()`);
}

async function dialogCount(cdp) {
  return cdp.evaluate(`document.querySelectorAll("dialog[open]").length`);
}

async function listDir(dir) {
  return (await readdir(dir)).sort();
}

function assertNoTemp(names) {
  assert.equal(
    names.some((name) => name.endsWith(".lfpart") || name.includes(".lfpart")),
    false,
    `temp leftover ${names.join(",")}`,
  );
}

async function assertIsolated(a, b) {
  for (const key of ["pid", "debugPort", "transferPort", "profile", "downloads"]) {
    assert.notEqual(a[key], b[key], key);
  }
  assert.notEqual(a.device.deviceId, b.device.deviceId);
  assert.notEqual(a.device.instanceId, b.device.instanceId);
  assert.equal(new Set([a.debugPort, b.debugPort, a.transferPort, b.transferPort]).size, 4);
}

function logCase(name, payload) {
  console.log(`T11 ${name}`, JSON.stringify(payload));
}

export async function offer(from, to, until) {
  const before = await snapshot(from.cdp);
  const known = new Set(before.records.map((record) => record.transferId));
  const args = { deviceId: to.device.deviceId };
  await from.cdp.evaluate(
    `window.__TAURI_INTERNALS__.invoke("transfer_pick_and_send", ${JSON.stringify(args)})`,
  );
  return until(async () => {
    const sentSnap = await snapshot(from.cdp);
    const recvSnap = await snapshot(to.cdp);
    const sent = sentSnap.records.find(
      (record) =>
        record.transferId &&
        !known.has(record.transferId) &&
        record.direction === "send" &&
        record.peer.deviceId === to.device.deviceId &&
        record.state.kind === "waiting",
    );
    if (!sent) return undefined;
    const received = recordOf(recvSnap, sent.transferId);
    const dialogs = await dialogCount(to.cdp);
    return received?.direction === "receive" &&
      received.state.kind === "waiting" &&
      received.pending &&
      dialogs === 1
      ? sent.transferId
      : undefined;
  }, `${from.label} offer waiting`);
}

async function waitRecord(cdp, id, predicate, description, timeout, until) {
  return until(
    async () => {
      const record = recordOf(await snapshot(cdp), id);
      return record && predicate(record) ? record : undefined;
    },
    description,
    timeout,
  );
}

async function waitRow(cdp, text, until, timeout = 12_000) {
  return until(async () => ((await rowText(cdp)) === text ? text : undefined), text, timeout);
}

async function waitCancelTexts(localCdp, remoteCdp, until, localPanelId) {
  const localText = localPanelId
    ? await until(async () => {
        const text = await localCdp.evaluate(
          `document.querySelector(${JSON.stringify(`[data-transfer-id="${localPanelId}"] .t-status`)})?.textContent.trim()`,
        );
        return text === "已取消" ? text : undefined;
      }, "local panel cancelled")
    : await waitRow(localCdp, "已取消", until);
  const remoteText = await waitRow(remoteCdp, "对方已取消", until);
  return [localText, remoteText];
}

async function emptyDownloads(a, b) {
  const left = await listDir(a.downloads);
  const right = await listDir(b.downloads);
  assertNoTemp(left);
  assertNoTemp(right);
  assert.deepEqual(left, []);
  assert.deepEqual(right, []);
  return { a: left, b: right };
}

async function prepareSample(label, sourceDir, name, bytes, seed) {
  if (label !== "A") return [];
  const path = join(sourceDir, name);
  await writePattern(path, bytes, seed);
  return [path];
}

async function runWithdraw(tools) {
  const { withTransferPair, until } = tools;
  await withTransferPair(
    "debug-exe",
    (label, sourceDir) => prepareSample(label, sourceDir, "撤回.bin", SAMPLE, 3),
    async ({ a, b }) => {
      await assertIsolated(a, b);
      const id = await offer(a, b, until);
      const sentWait = await waitRecord(
        a.cdp,
        id,
        (r) => r.state.kind === "waiting",
        "A waiting",
        12_000,
        until,
      );
      const gotWait = await waitRecord(
        b.cdp,
        id,
        (r) => r.state.kind === "waiting" && r.pending,
        "B waiting",
        12_000,
        until,
      );
      assert.equal(await waitRow(a.cdp, "等待对方确认", until), "等待对方确认");
      assert.equal(await waitRow(b.cdp, "请求发送", until), "请求发送");
      const denied = await invokeCatch(b.cdp, "transfer_cancel", { transferId: id });
      const still = recordOf(await snapshot(b.cdp), id);
      assert.equal(still.pending !== undefined, true);
      assert.equal(await dialogCount(b.cdp), 1);
      await a.cdp.evaluate(
        `window.__TAURI_INTERNALS__.invoke("transfer_cancel", ${JSON.stringify({ transferId: id })})`,
      );
      const local = await waitRecord(
        a.cdp,
        id,
        (r) => r.state.kind === "cancelled",
        "A cancelled",
        12_000,
        until,
      );
      const remote = await waitRecord(
        b.cdp,
        id,
        (r) => r.state.kind === "cancelled",
        "B cancelled",
        12_000,
        until,
      );
      const late = await invokeCatch(b.cdp, "transfer_respond", { transferId: id, indices: [0] });
      await until(
        async () => ((await dialogCount(b.cdp)) === 0 ? true : undefined),
        "dialog closed",
      );
      const dialogs = await dialogCount(b.cdp);
      const [localText, remoteText] = await waitCancelTexts(a.cdp, b.cdp, until);
      assert.deepEqual([denied, late, dialogs], ["cancelDenied", "requestExpired", 0]);
      assert.deepEqual(
        [local.state, remote.state],
        [
          { kind: "cancelled", by: "local", reason: "user" },
          { kind: "cancelled", by: "peer", reason: "user" },
        ],
      );
      assert.deepEqual([localText, remoteText], ["已取消", "对方已取消"]);
      const dirs = await emptyDownloads(a, b);
      logCase("withdraw", {
        pids: [a.pid, b.pid],
        id,
        sentWait: sentWait.state,
        gotWait: gotWait.state,
        local: local.state,
        remote: remote.state,
        dirs,
      });
    },
  );
}

async function runDeclineRetry(tools) {
  const { withTransferPair, until, respond } = tools;
  await withTransferPair(
    "debug-exe",
    (label, sourceDir) => prepareSample(label, sourceDir, "样本.bin", SAMPLE, 5),
    async ({ a, b }) => {
      await assertIsolated(a, b);
      const original = Buffer.from("keep-original");
      await writeFile(join(b.downloads, "样本.bin"), original);
      const old = await offer(a, b, until);
      await b.cdp.evaluate(`document.querySelector("dialog[open] .ghost-button")?.click()`);
      const sent = await waitRecord(
        a.cdp,
        old,
        (r) => r.state.kind === "rejected",
        "A declined",
        12_000,
        until,
      );
      const got = await waitRecord(
        b.cdp,
        old,
        (r) => r.state.kind === "rejected",
        "B declined",
        12_000,
        until,
      );
      assert.deepEqual(sent.state, { kind: "rejected", reason: "declined" });
      assert.deepEqual(got.state, { kind: "rejected", reason: "declined" });
      assert.equal(await waitRow(a.cdp, "对方已拒绝", until), "对方已拒绝");
      assert.equal(await waitRow(b.cdp, "已拒绝", until), "已拒绝");
      assert.deepEqual(await listDir(b.downloads), ["样本.bin"]);
      assert.deepEqual(await listDir(a.downloads), []);
      const next = await a.cdp.evaluate(
        `window.__TAURI_INTERNALS__.invoke("transfer_retry", ${JSON.stringify({ transferId: old })})`,
      );
      assert.notEqual(next, old);
      await until(async () => {
        const recv = recordOf(await snapshot(b.cdp), next);
        const dialogs = await dialogCount(b.cdp);
        return recv?.pending && dialogs === 1 ? recv : undefined;
      }, "retry incoming");
      const senderAfterRetry = await snapshot(a.cdp);
      const receiverAfterRetry = await snapshot(b.cdp);
      assert.deepEqual(
        senderAfterRetry.records.map((r) => r.transferId),
        [next],
      );
      assert.deepEqual(
        receiverAfterRetry.records.map((r) => r.transferId),
        [old, next],
      );
      await respond(b.cdp, next, [0]);
      const sentDone = await waitRecord(
        a.cdp,
        next,
        (r) => r.state.kind === "completed",
        "retry sent",
        22_000,
        until,
      );
      const gotDone = await waitRecord(
        b.cdp,
        next,
        (r) => r.state.kind === "completed",
        "retry received",
        22_000,
        until,
      );
      assert.deepEqual(
        [
          sentDone.state.kind,
          gotDone.state.kind,
          sentDone.transferredBytes,
          gotDone.transferredBytes,
        ],
        ["completed", "completed", "65539", "65539"],
      );
      await compareFiles(a.files[0], join(b.downloads, "样本 (1).bin"), SAMPLE);
      const again = await offer(a, b, until);
      await respond(b.cdp, again, [0]);
      await waitRecord(
        a.cdp,
        again,
        (r) => r.state.kind === "completed",
        "second sent",
        22_000,
        until,
      );
      await waitRecord(
        b.cdp,
        again,
        (r) => r.state.kind === "completed",
        "second received",
        22_000,
        until,
      );
      await compareFiles(a.files[0], join(b.downloads, "样本 (2).bin"), SAMPLE);
      const kept = await open(join(b.downloads, "样本.bin"), "r");
      try {
        const buf = Buffer.alloc(original.length);
        const { bytesRead } = await kept.read(buf, 0, original.length, 0);
        assert.equal(bytesRead, original.length);
        assert.deepEqual(buf, original);
      } finally {
        await kept.close();
      }
      const names = await listDir(b.downloads);
      assert.deepEqual(names.sort(), ["样本.bin", "样本 (1).bin", "样本 (2).bin"].sort());
      assertNoTemp(names);
      assert.deepEqual(await listDir(a.downloads), []);
      logCase("declineRetry", {
        pids: [a.pid, b.pid],
        old,
        next,
        again,
        names,
        bytes: SAMPLE,
      });
    },
  );
}

async function runTimeout(tools) {
  const { withTransferPair, until } = tools;
  await withTransferPair(
    "debug-exe",
    (label, sourceDir) => prepareSample(label, sourceDir, "超时.bin", SAMPLE, 9),
    async ({ a, b }) => {
      await assertIsolated(a, b);
      const id = await offer(a, b, until);
      const waiting = await waitRecord(
        b.cdp,
        id,
        (r) => r.pending && r.state.kind === "waiting",
        "timeout waiting",
        12_000,
        until,
      );
      assert.equal(waiting.pending.expiresAt - waiting.startedAt, 60_000);
      const firstLeft = await until(async () => {
        const text = await b.cdp.evaluate(
          `document.querySelector(".receive-countdown")?.textContent.trim()`,
        );
        const value = Number((text ?? "").match(/(\d+)/)?.[1]);
        return value > 0 ? value : undefined;
      }, "countdown start");
      await until(async () => {
        const text = await b.cdp.evaluate(
          `document.querySelector(".receive-countdown")?.textContent.trim()`,
        );
        const value = Number((text ?? "").match(/(\d+)/)?.[1]);
        return value > 0 && value < firstLeft ? value : undefined;
      }, "countdown decreased");
      const timed = await until(
        async () => {
          const sent = recordOf(await snapshot(a.cdp), id);
          const got = recordOf(await snapshot(b.cdp), id);
          if (sent?.state?.kind === "failed" && sent.state.reason === "decisionTimeout") {
            return { anomaly: true, sent, got };
          }
          return sent?.state?.kind === "rejected" && got?.state?.kind === "rejected"
            ? { anomaly: false, sent, got }
            : undefined;
        },
        "timeout settled",
        75_000,
      );
      if (timed.anomaly) {
        logCase("timeout-anomaly", { id, sent: timed.sent, got: timed.got });
        throw new Error("sender decisionTimeout fallback is not a normal timeout receipt");
      }
      const { sent, got } = timed;
      assert.ok(got.endedAt - got.startedAt >= 59_000 && got.endedAt - got.startedAt < 65_000);
      for (const r of [sent, got])
        assert.deepEqual(r.state, { kind: "rejected", reason: "timeout" });
      const sendText = await waitRow(a.cdp, "对方未响应", until);
      const receiveText = await waitRow(b.cdp, "已超时", until);
      const toast = await until(async () => {
        const text = await b.cdp.evaluate(
          `document.querySelector(".receive-toast")?.textContent.trim()`,
        );
        return text === "已超时，自动拒绝" ? text : undefined;
      }, "timeout toast");
      const dialogs = await dialogCount(b.cdp);
      assert.equal("pending" in got, false);
      assert.deepEqual(
        [sendText, receiveText, toast, dialogs],
        ["对方未响应", "已超时", "已超时，自动拒绝", 0],
      );
      const dirs = await emptyDownloads(a, b);
      logCase("timeout", {
        pids: [a.pid, b.pid],
        id,
        elapsed: got.endedAt - got.startedAt,
        dirs,
      });
    },
  );
}

async function installChanged(cdp) {
  await cdp.evaluate(`(() => {
    window.__t11Snaps = [];
    window.__t11Changed = (event) => {
      window.__t11Snaps.push(event.detail);
    };
    window.addEventListener("transfers-changed", window.__t11Changed);
  })()`);
}

async function takeChanged(cdp) {
  return cdp.evaluate(`(() => {
    const snaps = window.__t11Snaps ?? [];
    window.removeEventListener("transfers-changed", window.__t11Changed);
    delete window.__t11Snaps;
    delete window.__t11Changed;
    return snaps;
  })()`);
}

function oppositeActive(detail) {
  const sending = detail.records.find(
    (record) => record.direction === "send" && record.state.kind === "sending",
  );
  const receiving = detail.records.find(
    (record) => record.direction === "receive" && record.state.kind === "receiving",
  );
  return sending && receiving ? { sending, receiving } : undefined;
}

async function runDuplex(tools) {
  const { withTransferPair, until, respond, readDeviceProgress } = tools;
  await withTransferPair(
    "debug-exe",
    async (label, sourceDir) => {
      const path = join(sourceDir, `${label}-duplex.bin`);
      await writePattern(path, DUPLEX, label === "A" ? 11 : 22);
      return [path];
    },
    async ({ a, b }) => {
      await assertIsolated(a, b);
      await installChanged(a.cdp);
      await installChanged(b.cdp);
      const [ab, ba] = await Promise.all([offer(a, b, until), offer(b, a, until)]);
      assert.notEqual(ab, ba);
      await Promise.all([respond(b.cdp, ab, [0]), respond(a.cdp, ba, [0])]);
      const overlap = await until(
        async () => {
          const [aSnaps, bSnaps] = await Promise.all([
            a.cdp.evaluate("window.__t11Snaps ?? []"),
            b.cdp.evaluate("window.__t11Snaps ?? []"),
          ]);
          const aHit = aSnaps.map(oppositeActive).find(Boolean);
          const bHit = bSnaps.map(oppositeActive).find(Boolean);
          if (!aHit || !bHit) return undefined;
          const aSnap = await snapshot(a.cdp);
          const bSnap = await snapshot(b.cdp);
          const aOut = recordOf(aSnap, ab);
          const aIn = recordOf(aSnap, ba);
          const bOut = recordOf(bSnap, ba);
          const bIn = recordOf(bSnap, ab);
          if (
            aOut?.state.kind === "sending" &&
            aIn?.state.kind === "receiving" &&
            bOut?.state.kind === "sending" &&
            bIn?.state.kind === "receiving"
          ) {
            return { aOut, aIn, bOut, bIn };
          }
          return undefined;
        },
        "duplex overlap",
        30_000,
      );
      const { aOut, aIn, bOut, bIn } = overlap;
      assert.deepEqual(
        [aOut.state.kind, aIn.state.kind, bOut.state.kind, bIn.state.kind],
        ["sending", "receiving", "sending", "receiving"],
      );
      for (const [side, peer] of [
        [a, b],
        [b, a],
      ]) {
        const view = await until(async () => {
          const current = await readDeviceProgress(side.cdp, peer.device.deviceId);
          return current.pin && /^⇅ \d+%$/u.test(current.pin) ? current : undefined;
        }, `${side.label} duplex progress`);
        assert.match(view.pin, /^⇅ \d+%$/u);
        assert.equal(view.row, view.pin);
      }
      const ended = await until(
        async () => {
          const records = [
            recordOf(await snapshot(a.cdp), ab),
            recordOf(await snapshot(a.cdp), ba),
            recordOf(await snapshot(b.cdp), ba),
            recordOf(await snapshot(b.cdp), ab),
          ];
          return records.every((record) => record?.state.kind === "completed")
            ? records
            : undefined;
        },
        "duplex completed",
        180_000,
      );
      for (const r of ended) {
        assert.deepEqual(
          [r.state.kind, r.totalBytes, r.transferredBytes],
          ["completed", "134217728", "134217728"],
        );
      }
      await compareFiles(a.files[0], join(b.downloads, "A-duplex.bin"), DUPLEX);
      await compareFiles(b.files[0], join(a.downloads, "B-duplex.bin"), DUPLEX);
      assert.deepEqual(await listDir(a.downloads), ["B-duplex.bin"]);
      assert.deepEqual(await listDir(b.downloads), ["A-duplex.bin"]);
      await takeChanged(a.cdp);
      await takeChanged(b.cdp);
      logCase("duplex", {
        pids: [a.pid, b.pid],
        ab,
        ba,
        bytes: DUPLEX,
        dirs: { a: await listDir(a.downloads), b: await listDir(b.downloads) },
      });
    },
  );
}

async function publishedAndPart(downloads, id) {
  const names = await readdir(downloads);
  const published = names.includes("完成.bin");
  const part = names.find((name) => name.startsWith(`.${id}-1-`) && name.endsWith(".lfpart"));
  if (!published || !part) return undefined;
  const size = (await stat(join(downloads, part))).size;
  return size > 0 && size < LIVE ? { part, size } : undefined;
}

async function runLive(tools, who, bytes) {
  const { withTransferPair, until, respond } = tools;
  let missed;
  await withTransferPair(
    "debug-exe",
    async (label, sourceDir) => {
      if (label !== "A") return [];
      const done = join(sourceDir, "完成.bin");
      const live = join(sourceDir, "在途.bin");
      await writePattern(done, 4, 1);
      await writePattern(live, bytes, 8);
      return [done, live];
    },
    async ({ a, b }) => {
      await assertIsolated(a, b);
      const id = await offer(a, b, until);
      await respond(b.cdp, id, [0, 1]);
      const live = await until(
        async () => {
          const sent = recordOf(await snapshot(a.cdp), id);
          const got = recordOf(await snapshot(b.cdp), id);
          if (sent?.state.kind === "completed" || got?.state.kind === "completed") {
            return { missed: true, sent, got, names: await listDir(b.downloads) };
          }
          if (sent?.state.kind !== "sending" || got?.state.kind !== "receiving") return undefined;
          const part = await publishedAndPart(b.downloads, id);
          return part ? { missed: false, sent, got, part } : undefined;
        },
        `${who} live window`,
        60_000,
      );
      if (live.missed) {
        missed = live;
        logCase(`${who}-miss`, {
          id,
          bytes,
          names: live.names,
          sent: live.sent?.state,
          got: live.got?.state,
        });
        return;
      }
      const canceller = who === "senderLive" ? a : b;
      const local = who === "senderLive" ? a : b;
      const remote = who === "senderLive" ? b : a;
      await canceller.cdp.evaluate(
        `window.__TAURI_INTERNALS__.invoke("transfer_cancel", ${JSON.stringify({ transferId: id })})`,
      );
      const localRec = await waitRecord(
        local.cdp,
        id,
        (r) => r.state.kind === "cancelled",
        `${who} local cancelled`,
        22_000,
        until,
      );
      const remoteRec = await waitRecord(
        remote.cdp,
        id,
        (r) => r.state.kind === "cancelled",
        `${who} remote cancelled`,
        22_000,
        until,
      );
      const [localText, remoteText] = await waitCancelTexts(local.cdp, remote.cdp, until);
      assert.deepEqual(
        [localRec.state, remoteRec.state],
        [
          { kind: "cancelled", by: "local", reason: "user" },
          { kind: "cancelled", by: "peer", reason: "user" },
        ],
      );
      assert.deepEqual([localText, remoteText], ["已取消", "对方已取消"]);
      await until(async () => {
        const names = await listDir(b.downloads);
        return names.length === 1 && names[0] === "完成.bin" ? names : undefined;
      }, `${who} cleanup`);
      assert.deepEqual(await readdir(b.downloads), ["完成.bin"]);
      await compareFiles(a.files[0], join(b.downloads, "完成.bin"), 4);
      assert.deepEqual(await listDir(a.downloads), []);
      logCase(who, {
        pids: [a.pid, b.pid],
        id,
        bytes,
        part: live.part,
        dirs: { a: await listDir(a.downloads), b: await listDir(b.downloads) },
      });
    },
  );
  return missed;
}

async function runLiveWithRetry(tools, who) {
  let bytes = LIVE;
  for (let attempt = 0; attempt < 3; attempt += 1) {
    const missed = await runLive(tools, who, bytes);
    if (!missed) return;
    bytes *= 2;
  }
  throw new Error(`${who} completed before cancel`);
}

async function installProgress(cdp, id) {
  await cdp.evaluate(`(() => {
    const id = ${JSON.stringify(id)};
    window.__t11Progress = [];
    window.__t11ProgressFn = (event) => {
      if (event.detail.transferId === id) {
        window.__t11Progress.push({ at: performance.now(), transferredBytes: event.detail.transferredBytes });
      }
    };
    window.addEventListener("transfer-progress", window.__t11ProgressFn);
  })()`);
}

async function runOfflinePanel(tools) {
  const { withTransferPair, until, respond, readSnapshot, replaceNetworkState } = tools;
  let bytes = GIB;
  for (let attempt = 0; attempt < 3; attempt += 1) {
    let missed = false;
    await withTransferPair(
      "debug-exe",
      async (label, sourceDir) => {
        if (label !== "B") return [];
        const path = join(sourceDir, "离线.bin");
        await writePattern(path, bytes, 13);
        return [path];
      },
      async ({ a, b, port }) => {
        await assertIsolated(a, b);
        assert.ok(a.statePath, "A network state file");
        const id = await offer(b, a, until);
        await installProgress(a.cdp, id);
        await respond(a.cdp, id, [0]);
        const moving = await until(
          async () => {
            const sent = recordOf(await snapshot(b.cdp), id);
            const got = recordOf(await snapshot(a.cdp), id);
            if (sent?.state.kind === "completed" || got?.state.kind === "completed") {
              return { missed: true };
            }
            return sent?.state.kind === "sending" && got?.state.kind === "receiving"
              ? { missed: false }
              : undefined;
          },
          "offline transfer moving",
          60_000,
        );
        if (moving.missed) {
          missed = true;
          logCase("offlinePanel-miss", { id, bytes });
          return;
        }
        await replaceNetworkState(a.statePath, "offline 1");
        await until(
          async () => {
            const snap = await readSnapshot(a.cdp);
            return Array.isArray(snap.peers) && snap.peers.length === 0 ? snap : undefined;
          },
          "A peers cleared",
          8_000,
        );
        assert.deepEqual((await readSnapshot(a.cdp)).peers, []);
        const gone = await until(async () => {
          const pins = await a.cdp.evaluate(
            `document.querySelectorAll(${JSON.stringify(`.pin[data-device-id="${b.device.deviceId}"]`)}).length`,
          );
          const rows = await a.cdp.evaluate(
            `document.querySelectorAll(${JSON.stringify(`.device-row[data-device-id="${b.device.deviceId}"]`)}).length`,
          );
          return pins === 0 && rows === 0 ? true : undefined;
        }, "A device chrome gone");
        assert.equal(gone, true);
        await a.cdp.evaluate(`document.querySelector(".transfers-button")?.click()`);
        const peerText = await until(async () => {
          const text = await a.cdp.evaluate(
            `document.querySelector(${JSON.stringify(`[data-transfer-id="${id}"] .t-peer`)})?.textContent.trim()`,
          );
          return text?.includes(b.device.displayName) ? text : undefined;
        }, "panel keeps peer name");
        assert.match(
          peerText,
          new RegExp(b.device.displayName.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")),
        );
        const first = await until(async () => {
          const events = await a.cdp.evaluate("window.__t11Progress ?? []");
          return events.length ? events[events.length - 1] : undefined;
        }, "progress after listen");
        const second = await until(
          async () => {
            const current = recordOf(await snapshot(a.cdp), id);
            if (current?.state.kind === "completed") return { missed: true };
            const events = await a.cdp.evaluate("window.__t11Progress ?? []");
            const later = events.find(
              (entry) => BigInt(entry.transferredBytes) > BigInt(first.transferredBytes),
            );
            const { amount, status, direction } = await a.cdp.evaluate(`(() => {
              const row = document.querySelector(${JSON.stringify(`[data-transfer-id="${id}"]`)});
              return {
                amount: row?.querySelector(".t-amount")?.textContent.trim(),
                status: row?.querySelector(".t-status")?.textContent.trim(),
                direction: row?.querySelector(".dir")?.getAttribute("aria-label"),
              };
            })()`);
            return later && amount && direction === "接收" && /^\d+%$/.test(status)
              ? { later, amount, status }
              : undefined;
          },
          "offline progress continues",
          20_000,
        );
        if (second.missed) {
          missed = true;
          logCase("offlinePanel-miss", {
            id,
            bytes,
            reason: "completed before two progress events",
          });
          return;
        }
        await a.cdp.evaluate(
          `document.querySelector(${JSON.stringify(`[data-transfer-id="${id}"] button[data-act=cancel]`)})?.click()`,
        );
        const local = await waitRecord(
          a.cdp,
          id,
          (r) => r.state.kind === "cancelled",
          "A panel cancelled",
          22_000,
          until,
        );
        const remote = await waitRecord(
          b.cdp,
          id,
          (r) => r.state.kind === "cancelled",
          "B sees cancel",
          22_000,
          until,
        );
        const [localText, remoteText] = await waitCancelTexts(a.cdp, b.cdp, until, id);
        assert.deepEqual(
          [local.state, remote.state],
          [
            { kind: "cancelled", by: "local", reason: "user" },
            { kind: "cancelled", by: "peer", reason: "user" },
          ],
        );
        assert.deepEqual([localText, remoteText], ["已取消", "对方已取消"]);
        const dirs = await emptyDownloads(a, b);
        logCase("offlinePanel", {
          pids: [a.pid, b.pid],
          id,
          bytes,
          port,
          note: "simulated network state triggered real discovery clear and TCP transfer",
          progress: [first.transferredBytes, second.later.transferredBytes],
          dirs,
        });
      },
      { monitorA: true },
    );
    if (!missed) return;
    bytes *= 2;
  }
  throw new Error("offlinePanel completed before cancel");
}

async function runMoved(tools) {
  const { withTransferPair, until, respond } = tools;
  await withTransferPair(
    "debug-exe",
    async (label, sourceDir) => {
      if (label !== "A") return [];
      const files = [];
      for (const [name, seed] of [
        ["先.bin", 1],
        ["中.bin", 2],
        ["后.bin", 3],
      ]) {
        const path = join(sourceDir, name);
        await writePattern(path, 32, seed);
        files.push(path);
      }
      return files;
    },
    async ({ a, b }) => {
      await assertIsolated(a, b);
      const id = await offer(a, b, until);
      const pending = recordOf(await snapshot(b.cdp), id);
      await respond(b.cdp, id, [1, 2]);
      const got = await waitRecord(
        b.cdp,
        id,
        (r) => r.state.kind === "completed",
        "partial moved receive",
        22_000,
        until,
      );
      await waitRecord(
        a.cdp,
        id,
        (r) => r.state.kind === "completed",
        "partial moved send",
        22_000,
        until,
      );
      assert.equal(got.firstFileName, pending.pending.files[1].name);
      assert.equal(got.firstFileName, "中.bin");
      await compareFiles(a.files[1], join(b.downloads, "中.bin"), 32);
      await compareFiles(a.files[2], join(b.downloads, "后.bin"), 32);
      const keep = join(b.profile, "moved-keep");
      await mkdir(keep);
      await rename(join(b.downloads, "中.bin"), join(keep, "中.bin"));
      await rename(join(b.downloads, "后.bin"), join(keep, "后.bin"));
      assert.deepEqual(await listDir(b.downloads), []);
      const sidebar = await until(async () => {
        const count = await b.cdp.evaluate(
          `document.querySelectorAll('.device-list button[aria-label="在文件夹中显示"]').length`,
        );
        return count === 1 ? count : undefined;
      }, "sidebar reveal available");
      assert.equal(sidebar, 1);
      await b.cdp.evaluate(
        `document.querySelector('.device-list button[aria-label="在文件夹中显示"]')?.click()`,
      );
      const sidebarError = await until(async () => {
        const text = await b.cdp.evaluate(
          `document.querySelector(".send-error")?.textContent.trim()`,
        );
        return text ? text : undefined;
      }, "sidebar moved error");
      await b.cdp.evaluate(`document.querySelector(".transfers-button")?.click()`);
      await until(async () => {
        const count = await b.cdp.evaluate(
          `document.querySelectorAll(${JSON.stringify(`[data-transfer-id="${id}"] button[data-act=reveal]`)}).length`,
        );
        return count === 1 ? count : undefined;
      }, "panel reveal available");
      await b.cdp.evaluate(
        `document.querySelector(${JSON.stringify(`[data-transfer-id="${id}"] button[data-act=reveal]`)})?.click()`,
      );
      const panelError = await until(async () => {
        const text = await b.cdp.evaluate(
          `document.querySelector(".panel-error")?.textContent.trim()`,
        );
        return text ? text : undefined;
      }, "panel moved error");
      assert.deepEqual([sidebarError, panelError], ["文件已被移走或删除", "文件已被移走或删除"]);
      assert.equal(sidebarError.includes("\\") || sidebarError.includes("/"), false);
      assert.equal(panelError.includes("\\") || panelError.includes("/"), false);
      const remain = Math.max(0, got.endedAt + 5_000 - Date.now() + 50);
      await until(() => Date.now() >= got.endedAt + 5_000, "reveal window elapsed", remain + 2_000);
      const after = await b.cdp.evaluate(`(() => ({
        sidebar: document.querySelectorAll('.device-list button[aria-label="在文件夹中显示"]').length,
        panel: document.querySelectorAll(${JSON.stringify(`[data-transfer-id="${id}"] button[data-act=reveal]`)}).length,
      }))()`);
      assert.deepEqual(after, { sidebar: 0, panel: 1 });
      logCase("moved", {
        pids: [a.pid, b.pid],
        id,
        firstFileName: got.firstFileName,
        sidebarError,
        panelError,
        keep: [basename(join(keep, "中.bin")), basename(join(keep, "后.bin"))],
      });
    },
  );
}

export async function runFlows(tools) {
  const steps = [
    ["withdraw", () => runWithdraw(tools)],
    ["declineRetry", () => runDeclineRetry(tools)],
    ["timeout", () => runTimeout(tools)],
    ["duplex", () => runDuplex(tools)],
    ["senderLive", () => runLiveWithRetry(tools, "senderLive")],
    ["receiverLive", () => runLiveWithRetry(tools, "receiverLive")],
    ["offlinePanel", () => runOfflinePanel(tools)],
    ["moved", () => runMoved(tools)],
  ];
  for (const [name, run] of steps) {
    try {
      await run();
    } catch (error) {
      console.error(`T11 ${name} failed`, error);
      throw error;
    }
  }
}
