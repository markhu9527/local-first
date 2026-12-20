import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { statfs, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { compareFiles, offer, writePattern } from "./transfer-acceptance.mjs";

const GIB = 1_073_741_824;
const MIB = 1_048_576;

export function summarize(bytes, elapsedMs, events) {
  if (!(elapsedMs > 0)) throw new Error("elapsedMs must be positive");
  if (!Array.isArray(events) || events.length === 0) throw new Error("events must be non-empty");
  let previous = 0n;
  const limit = BigInt(bytes);
  for (const event of events) {
    const value = BigInt(event.transferredBytes);
    if (value <= previous || value > limit)
      throw new Error("progress bytes must increase within range");
    previous = value;
  }
  const count = events.length;
  const span = count >= 2 ? events[count - 1].at - events[0].at : 0;
  return {
    mibS: bytes / MIB / (elapsedMs / 1000),
    count,
    hz: count < 2 || span === 0 ? null : ((count - 1) * 1000) / span,
  };
}

function median(values) {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

function toMiB(bytes) {
  return bytes / MIB;
}

async function assertTempSpace(needBytes) {
  const info = await statfs(tmpdir());
  const free = Number(info.bavail) * Number(info.bsize);
  if (free < needBytes) {
    throw new Error(`temp volume free ${free} < required ${needBytes}`);
  }
  return free;
}

function samplerScript(a, b, stopPath) {
  const payload = Buffer.from(
    JSON.stringify({
      a: { pid: a.pid, path: a.path, created: a.created },
      b: { pid: b.pid, path: b.path, created: b.created },
      stopPath,
    }),
    "utf8",
  ).toString("base64");
  return `
$ErrorActionPreference = 'Stop'
$cfg = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('${payload}')) | ConvertFrom-Json
function Assert-Owned($target) {
  $process = Get-Process -Id $target.pid -ErrorAction Stop
  $ticks = $process.StartTime.ToUniversalTime().Ticks
  if ([Math]::Abs($ticks - [long]$target.created) -ge 10 -or $process.Path -ne $target.path) {
    throw "process identity changed $($target.pid)"
  }
  return $process
}
$pa = Assert-Owned $cfg.a
$pb = Assert-Owned $cfg.b
$deadline = [Diagnostics.Stopwatch]::StartNew()
while (-not (Test-Path -LiteralPath $cfg.stopPath)) {
  if ($deadline.Elapsed.TotalSeconds -ge 300) { throw 'sampler timeout' }
  foreach ($pair in @(@($cfg.a, $pa), @($cfg.b, $pb))) {
    $target = $pair[0]
    $process = $pair[1]
    $process.Refresh()
    if ($process.HasExited) { throw "process exited $($target.pid)" }
    $ticks = $process.StartTime.ToUniversalTime().Ticks
    if ([Math]::Abs($ticks - [long]$target.created) -ge 10 -or $process.Path -ne $target.path) {
      throw "process identity changed $($target.pid)"
    }
    Write-Output ("{0} {1} {2} {3}" -f [DateTime]::UtcNow.Ticks, $target.pid, $process.WorkingSet64, $process.PeakWorkingSet64)
  }
  Start-Sleep -Milliseconds 50
}
`;
}

export async function startSampler(a, b) {
  assert.ok(a.app?.desktop && b.app?.desktop, "desktop identity");
  const stopPath = join(a.profile, "t11-sampler-stop");
  const script = samplerScript(a.app.desktop, b.app.desktop, stopPath);
  const encoded = Buffer.from(script, "utf16le").toString("base64");
  const child = spawn(
    "powershell.exe",
    ["-NoProfile", "-NonInteractive", "-EncodedCommand", encoded],
    { windowsHide: true, stdio: ["ignore", "pipe", "pipe"] },
  );
  const samples = [];
  let failure;
  const lines = createInterface({ input: child.stdout });
  lines.on("line", (line) => {
    const parts = line.trim().split(/\s+/u);
    if (parts.length !== 4) {
      failure ??= new Error(`bad sampler line ${line}`);
      return;
    }
    samples.push({
      pid: Number(parts[1]),
      at: performance.now(),
      ws: Number(parts[2]),
      peak: Number(parts[3]),
    });
  });
  let stderr = "";
  child.stderr.setEncoding("utf8").on("data", (chunk) => {
    stderr += chunk;
  });
  const exited = new Promise((resolve) => {
    child.on("exit", (code) => resolve(code));
  });
  const started = performance.now();
  while (samples.length < 2 && performance.now() - started < 10_000) {
    if (child.exitCode !== null) break;
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  if (samples.length < 2) {
    child.kill();
    throw new Error(`sampler failed to start: ${stderr || "no samples"}`);
  }
  return {
    samples,
    async stop() {
      await writeFile(stopPath, "stop\n");
      const code = await Promise.race([
        exited,
        new Promise((_, reject) =>
          setTimeout(() => reject(new Error("sampler stop timeout")), 10_000),
        ),
      ]);
      if (failure) throw failure;
      if (code !== 0) throw new Error(`sampler exit ${code}: ${stderr}`);
      if (!samples.length) throw new Error("sampler produced no samples");
    },
  };
}

async function installLoadProbe(cdp) {
  await cdp.evaluate(`(() => {
    window.__t11load = { changed: [], progress: [], views: [] };
    const encoder = new TextEncoder();
    window.__t11changed = (event) => {
      const json = JSON.stringify(event.detail);
      window.__t11load.changed.push({
        at: performance.now(),
        bytes: encoder.encode(json).length,
        sequence: event.detail.sequence,
        records: event.detail.records.map((record) => ({
          transferId: record.transferId,
          deviceId: record.peer.deviceId,
          direction: record.direction,
          state: record.state.kind,
        })),
      });
    };
    window.__t11progress = (event) => {
      const json = JSON.stringify(event.detail);
      window.__t11load.progress.push({
        at: performance.now(),
        transferId: event.detail.transferId,
        transferredBytes: event.detail.transferredBytes,
        bytes: encoder.encode(json).length,
      });
    };
    const readViews = () => {
      const now = performance.now();
      const pins = [...document.querySelectorAll(".peers .pin")].map((pin) => ({
        id: pin.getAttribute("data-device-id"),
        text: pin.querySelector(".pin-status")?.textContent.trim() ?? null,
      }));
      const rows = [...document.querySelectorAll(".device-row")].map((row) => ({
        id: row.getAttribute("data-device-id"),
        text: row.querySelector(".row-status")?.textContent.trim() ?? null,
      }));
      window.__t11load.views.push({ at: now, pins, rows });
    };
    window.__t11obs = new MutationObserver(readViews);
    window.__t11obs.observe(document.body, { subtree: true, childList: true, characterData: true });
    window.addEventListener("transfers-changed", window.__t11changed);
    window.addEventListener("transfer-progress", window.__t11progress);
    readViews();
  })()`);
}

async function readLoadProbe(cdp) {
  return cdp.evaluate("window.__t11load");
}

async function clearLoadProbe(cdp) {
  await cdp.evaluate(`(() => {
    window.__t11obs?.disconnect();
    window.removeEventListener("transfers-changed", window.__t11changed);
    window.removeEventListener("transfer-progress", window.__t11progress);
    delete window.__t11load;
    delete window.__t11changed;
    delete window.__t11progress;
    delete window.__t11obs;
  })()`);
}

function parsePercent(text) {
  const match = /^(↑|↓|⇅) (\d+)%$/u.exec(text ?? "");
  return match ? Number(match[2]) : undefined;
}

function transferWindow(probe, transferId) {
  const started = probe.changed.find((entry) =>
    entry.records.some(
      (record) =>
        record.transferId === transferId &&
        (record.state === "sending" || record.state === "receiving"),
    ),
  );
  const ended = probe.changed.find((entry) =>
    entry.records.some(
      (record) => record.transferId === transferId && record.state === "completed",
    ),
  );
  return started && ended && ended.at >= started.at
    ? { startedAt: started.at, endedAt: ended.at }
    : null;
}

export function measureViews(probe, deviceId, transferId) {
  const window = transferWindow(probe, transferId);
  if (!window) {
    return { insufficient: true, samples: 0, stallMs: null, note: "样本不足" };
  }
  const samples = [];
  for (const view of probe.views ?? []) {
    if (view.at < window.startedAt || view.at > window.endedAt) continue;
    const pin = view.pins.find((entry) => entry.id === deviceId);
    const row = view.rows.find((entry) => entry.id === deviceId);
    const pinPct = parsePercent(pin?.text);
    const rowPct = parsePercent(row?.text);
    if (pinPct === undefined || rowPct === undefined) continue;
    const previous = samples.at(-1);
    if (previous && previous.pin === pin.text && previous.row === row.text) continue;
    samples.push({ at: view.at, pin: pin.text, row: row.text, pinPct, rowPct });
  }
  if (samples.length < 2) {
    return { insufficient: true, samples: samples.length, stallMs: null, note: "样本不足" };
  }
  let stallMs = 0;
  for (let i = 1; i < samples.length; i += 1) {
    stallMs = Math.max(stallMs, samples[i].at - samples[i - 1].at);
  }
  return {
    insufficient: false,
    samples: samples.length,
    stallMs,
    note: null,
    window,
    points: samples,
  };
}

function activeMovingIds(probe, deviceId, at) {
  let latest;
  for (const entry of probe.changed ?? []) {
    if (entry.at <= at) latest = entry;
    else break;
  }
  if (!latest) return "";
  return latest.records
    .filter(
      (record) =>
        (!record.deviceId || record.deviceId === deviceId) &&
        (record.state === "sending" || record.state === "receiving"),
    )
    .map((record) => record.transferId)
    .sort()
    .join(",");
}

export function assertViews(probe, deviceId, transferId) {
  const measured = measureViews(probe, deviceId, transferId);
  assert.equal(measured.insufficient, false, measured.note ?? "样本不足");
  let lastPin;
  let lastRow;
  let lastSet;
  for (const sample of measured.points) {
    const active = activeMovingIds(probe, deviceId, sample.at);
    assert.equal(sample.pin, sample.row);
    assert.ok(sample.pinPct >= 0 && sample.pinPct <= 100);
    assert.ok(sample.rowPct >= 0 && sample.rowPct <= 100);
    if (lastSet === active) {
      if (lastPin !== undefined) assert.ok(sample.pinPct >= lastPin);
      if (lastRow !== undefined) assert.ok(sample.rowPct >= lastRow);
    }
    lastPin = sample.pinPct;
    lastRow = sample.rowPct;
    lastSet = active;
  }
  return measured;
}

export function duplexElapsed({ t0ab, t0ba, t1ab, t1ba }) {
  for (const value of [t0ab, t0ba, t1ab, t1ba]) {
    assert.equal(Number.isFinite(value), true);
  }
  assert.ok(t1ab >= t0ab && t1ba >= t0ba);
  return {
    abElapsedMs: t1ab - t0ab,
    baElapsedMs: t1ba - t0ba,
    combinedElapsedMs: Math.max(t1ab, t1ba) - Math.min(t0ab, t0ba),
    pollMs: 35,
  };
}

function memoryReport(samples, pid, t0, t1, baselineSample) {
  const mine = samples.filter((sample) => sample.pid === pid);
  if (!mine.length) throw new Error(`no samples for pid ${pid}`);
  const window = mine.filter((sample) => sample.at >= t0 && sample.at <= t1);
  if (!window.length) throw new Error(`no transfer-window samples for pid ${pid}`);
  const idle = mine.filter((sample) => sample.at < t0).slice(-10);
  if (idle.length < 10) throw new Error(`need 10 idle samples for pid ${pid}`);
  const windowMax = Math.max(...window.map((sample) => sample.ws));
  const peakAfter = mine[mine.length - 1].peak;
  const gaps = [];
  for (let i = 1; i < mine.length; i += 1) gaps.push(mine[i].at - mine[i - 1].at);
  const span = t1 - t0;
  const quartiles = [0, 1, 2, 3].map((index) => {
    const start = t0 + (span * index) / 4;
    const end = t0 + (span * (index + 1)) / 4;
    const values = window
      .filter((sample) => sample.at >= start && sample.at < end)
      .map((s) => s.ws);
    return values.length ? toMiB(median(values)) : "无样本";
  });
  return {
    pid,
    baseline: toMiB(baselineSample.ws),
    idleMedian: toMiB(median(idle.map((sample) => sample.ws))),
    windowMax: toMiB(windowMax),
    windowDelta: toMiB(windowMax - baselineSample.ws),
    peakStart: toMiB(mine.find((sample) => sample.at >= t0)?.peak ?? mine[0].peak),
    peakAfter: toMiB(peakAfter),
    endWs: toMiB(mine[mine.length - 1].ws),
    windowCount: window.length,
    maxGapMs: gaps.length ? Math.max(...gaps) : 0,
    quartiles,
    windowMaxBytes: windowMax,
    peakAfterBytes: peakAfter,
    baselineBytes: baselineSample.ws,
  };
}

function progressStats(probe, id, deviceId, elapsedMs, totalBytes) {
  const events = probe.progress
    .filter((entry) => entry.transferId === id)
    .map((entry) => ({ at: entry.at, transferredBytes: entry.transferredBytes }));
  const summary = summarize(totalBytes, elapsedMs, events);
  const gaps = [];
  for (let i = 1; i < events.length; i += 1) gaps.push(events[i].at - events[i - 1].at);
  const states = probe.changed.filter((entry) =>
    entry.records.some((record) => record.transferId === id),
  );
  const detailBytes = [
    ...probe.changed.map((entry) => entry.bytes),
    ...probe.progress.filter((entry) => entry.transferId === id).map((entry) => entry.bytes),
  ];
  const views = measureViews(probe, deviceId, id);
  return {
    ...summary,
    firstAt: events[0]?.at ?? null,
    lastAt: events.at(-1)?.at ?? null,
    gaps,
    perSecond: events.length / (elapsedMs / 1000),
    snapshots: probe.changed.length,
    stateChanges: states.length,
    detailBytes,
    stallMs: views.stallMs,
    viewSamples: views.samples,
    viewNote: views.note,
  };
}

function observedComplete(probe, id) {
  return probe.changed.some((entry) =>
    entry.records.some((record) => record.transferId === id && record.state === "completed"),
  );
}

async function waitCachedComplete(cdp, ids, until) {
  return until(
    async () => {
      const probe = await readLoadProbe(cdp);
      const done = ids.every((id) =>
        probe.changed.some((entry) =>
          entry.records.some((record) => record.transferId === id && record.state === "completed"),
        ),
      );
      return done ? probe : undefined;
    },
    "cached completed",
    180_000,
  );
}

async function confirmSnapshot(tools, side, id) {
  const record = (await tools.readTransferSnapshot(side.cdp)).records.find(
    (entry) => entry.transferId === id,
  );
  assert.ok(record, `missing snapshot ${id}`);
  return record;
}

function lastSampleBefore(samples, pid, at) {
  const mine = samples.filter((sample) => sample.pid === pid && sample.at <= at);
  if (!mine.length) throw new Error(`no baseline sample for pid ${pid}`);
  return mine[mine.length - 1];
}

async function runOneWay(tools, direction, round) {
  const { withTransferPair, until, respond } = tools;
  await assertTempSpace(3 * GIB);
  const senderLabel = direction === "A-B" ? "A" : "B";
  const name = `${direction}-${round}.bin`;
  let sample;
  await withTransferPair(
    "release",
    async (label, sourceDir) => {
      if (label !== senderLabel) return [];
      const path = join(sourceDir, name);
      await writePattern(path, GIB, direction === "A-B" ? 31 + round : 41 + round);
      return [path];
    },
    async ({ a, b }) => {
      const from = direction === "A-B" ? a : b;
      const to = direction === "A-B" ? b : a;
      const sampler = await startSampler(a, b);
      try {
        await until(() => {
          const aIdle = sampler.samples.filter((sample) => sample.pid === a.pid);
          const bIdle = sampler.samples.filter((sample) => sample.pid === b.pid);
          return aIdle.length >= 10 && bIdle.length >= 10 ? true : undefined;
        }, "idle samples");
        await installLoadProbe(a.cdp);
        await installLoadProbe(b.cdp);
        const id = await offer(from, to, until);
        const baselineAt = performance.now();
        const t0 = performance.now();
        await respond(to.cdp, id, [0]);
        await waitCachedComplete(from.cdp, [id], until);
        await waitCachedComplete(to.cdp, [id], until);
        const t1 = performance.now();
        await new Promise((resolve) => setTimeout(resolve, 1000));
        const sent = await confirmSnapshot(tools, from, id);
        const got = await confirmSnapshot(tools, to, id);
        assert.notEqual(a.pid, b.pid);
        for (const r of [sent, got]) {
          assert.deepEqual(
            [r.state.kind, r.totalBytes, r.transferredBytes],
            ["completed", "1073741824", "1073741824"],
          );
        }
        const sendProbe = await readLoadProbe(from.cdp);
        const recvProbe = await readLoadProbe(to.cdp);
        assertViews(sendProbe, to.device.deviceId, id);
        assertViews(recvProbe, from.device.deviceId, id);
        await compareFiles(from.files[0], join(to.downloads, name), GIB);
        const elapsedMs = t1 - t0;
        const txMem = memoryReport(
          sampler.samples,
          from.pid,
          t0,
          t1,
          lastSampleBefore(sampler.samples, from.pid, baselineAt),
        );
        const rxMem = memoryReport(
          sampler.samples,
          to.pid,
          t0,
          t1,
          lastSampleBefore(sampler.samples, to.pid, baselineAt),
        );
        const tx = {
          ...txMem,
          ...progressStats(sendProbe, id, to.device.deviceId, elapsedMs, GIB),
        };
        const rx = {
          ...rxMem,
          ...progressStats(recvProbe, id, from.device.deviceId, elapsedMs, GIB),
        };
        for (const side of [tx, rx]) {
          assert.equal(side.pid, side === tx ? from.pid : to.pid);
          assert.ok(side.baseline > 0 && side.windowCount > 0 && side.peakAfter >= side.windowMax);
          assert.ok(side.count > 0 && side.mibS > 0);
        }
        sample = {
          kind: "one-way",
          direction,
          round,
          id,
          pids: [from.pid, to.pid],
          elapsedMs,
          pollMs: 35,
          tx,
          rx,
        };
        console.log("T11_SAMPLE", JSON.stringify(sample));
      } finally {
        await clearLoadProbe(a.cdp).catch(() => undefined);
        await clearLoadProbe(b.cdp).catch(() => undefined);
        await sampler.stop();
      }
    },
  );
  return sample;
}

function oppositeActive(detail) {
  const sending = detail.records.find(
    (record) => record.direction === "send" && record.state === "sending",
  );
  const receiving = detail.records.find(
    (record) => record.direction === "receive" && record.state === "receiving",
  );
  return Boolean(sending && receiving);
}

async function runDuplexLoad(tools) {
  const { withTransferPair, until, respond } = tools;
  await assertTempSpace(5 * GIB);
  let sample;
  await withTransferPair(
    "release",
    async (label, sourceDir) => {
      const path = join(sourceDir, `${label}-duplex.bin`);
      await writePattern(path, GIB, label === "A" ? 51 : 61);
      return [path];
    },
    async ({ a, b }) => {
      const sampler = await startSampler(a, b);
      try {
        await until(() => {
          const aIdle = sampler.samples.filter((sample) => sample.pid === a.pid);
          const bIdle = sampler.samples.filter((sample) => sample.pid === b.pid);
          return aIdle.length >= 10 && bIdle.length >= 10 ? true : undefined;
        }, "idle samples");
        await installLoadProbe(a.cdp);
        await installLoadProbe(b.cdp);
        const [ab, ba] = await Promise.all([offer(a, b, until), offer(b, a, until)]);
        assert.notEqual(ab, ba);
        const baselineAt = performance.now();
        let t0ab;
        let t0ba;
        await Promise.all([
          (async () => {
            t0ab = performance.now();
            await respond(b.cdp, ab, [0]);
          })(),
          (async () => {
            t0ba = performance.now();
            await respond(a.cdp, ba, [0]);
          })(),
        ]);
        await until(
          async () => {
            const [aProbe, bProbe] = await Promise.all([
              readLoadProbe(a.cdp),
              readLoadProbe(b.cdp),
            ]);
            return aProbe.changed.some(oppositeActive) && bProbe.changed.some(oppositeActive)
              ? true
              : undefined;
          },
          "duplex overlap",
          30_000,
        );
        let t1ab;
        let t1ba;
        await until(
          async () => {
            const [aProbe, bProbe] = await Promise.all([
              readLoadProbe(a.cdp),
              readLoadProbe(b.cdp),
            ]);
            if (!t1ab && observedComplete(aProbe, ab) && observedComplete(bProbe, ab)) {
              t1ab = performance.now();
            }
            if (!t1ba && observedComplete(aProbe, ba) && observedComplete(bProbe, ba)) {
              t1ba = performance.now();
            }
            return t1ab && t1ba ? true : undefined;
          },
          "duplex completed",
          180_000,
        );
        const timing = duplexElapsed({ t0ab, t0ba, t1ab, t1ba });
        const t0 = Math.min(t0ab, t0ba);
        const t1 = Math.max(t1ab, t1ba);
        await new Promise((resolve) => setTimeout(resolve, 1000));
        const records = {
          aOut: await confirmSnapshot(tools, a, ab),
          aIn: await confirmSnapshot(tools, a, ba),
          bOut: await confirmSnapshot(tools, b, ba),
          bIn: await confirmSnapshot(tools, b, ab),
        };
        for (const r of Object.values(records)) {
          assert.deepEqual(
            [r.state.kind, r.totalBytes, r.transferredBytes],
            ["completed", "1073741824", "1073741824"],
          );
        }
        await compareFiles(a.files[0], join(b.downloads, "A-duplex.bin"), GIB);
        await compareFiles(b.files[0], join(a.downloads, "B-duplex.bin"), GIB);
        const aProbe = await readLoadProbe(a.cdp);
        const bProbe = await readLoadProbe(b.cdp);
        assertViews(aProbe, b.device.deviceId, ab);
        assertViews(aProbe, b.device.deviceId, ba);
        assertViews(bProbe, a.device.deviceId, ba);
        assertViews(bProbe, a.device.deviceId, ab);
        const sides = {
          aTx: {
            ...memoryReport(
              sampler.samples,
              a.pid,
              t0,
              t1,
              lastSampleBefore(sampler.samples, a.pid, baselineAt),
            ),
            ...progressStats(aProbe, ab, b.device.deviceId, timing.abElapsedMs, GIB),
          },
          aRx: {
            ...memoryReport(
              sampler.samples,
              a.pid,
              t0,
              t1,
              lastSampleBefore(sampler.samples, a.pid, baselineAt),
            ),
            ...progressStats(aProbe, ba, b.device.deviceId, timing.baElapsedMs, GIB),
          },
          bTx: {
            ...memoryReport(
              sampler.samples,
              b.pid,
              t0,
              t1,
              lastSampleBefore(sampler.samples, b.pid, baselineAt),
            ),
            ...progressStats(bProbe, ba, a.device.deviceId, timing.baElapsedMs, GIB),
          },
          bRx: {
            ...memoryReport(
              sampler.samples,
              b.pid,
              t0,
              t1,
              lastSampleBefore(sampler.samples, b.pid, baselineAt),
            ),
            ...progressStats(bProbe, ab, a.device.deviceId, timing.abElapsedMs, GIB),
          },
        };
        for (const side of Object.values(sides)) {
          assert.ok(side.baseline > 0 && side.windowCount > 0 && side.peakAfter >= side.windowMax);
          assert.ok(side.count > 0 && side.mibS > 0);
        }
        sample = {
          kind: "duplex",
          ab,
          ba,
          pids: [a.pid, b.pid],
          elapsedMs: timing.combinedElapsedMs,
          abElapsedMs: timing.abElapsedMs,
          baElapsedMs: timing.baElapsedMs,
          pollMs: timing.pollMs,
          ...sides,
        };
        console.log("T11_SAMPLE", JSON.stringify(sample));
      } finally {
        await clearLoadProbe(a.cdp).catch(() => undefined);
        await clearLoadProbe(b.cdp).catch(() => undefined);
        await sampler.stop();
      }
    },
  );
  return sample;
}

function summarizeDirection(samples) {
  const rates = samples.map((sample) => sample.tx.mibS);
  const sorted = [...rates].sort((a, b) => a - b);
  return {
    n: rates.length,
    min: sorted[0],
    median: median(sorted),
    max: sorted[sorted.length - 1],
    raw: rates,
  };
}

export async function runLoad(tools) {
  const oneWay = [];
  for (const direction of ["A-B", "B-A"]) {
    for (let round = 1; round <= 3; round += 1) {
      oneWay.push(await runOneWay(tools, direction, round));
    }
  }
  const duplex = await runDuplexLoad(tools);
  console.log(
    "T11_LOAD_SUMMARY",
    JSON.stringify({
      oneWay: {
        "A-B": summarizeDirection(oneWay.filter((sample) => sample.direction === "A-B")),
        "B-A": summarizeDirection(oneWay.filter((sample) => sample.direction === "B-A")),
      },
      duplex: {
        elapsedMs: duplex.elapsedMs,
        abElapsedMs: duplex.abElapsedMs,
        baElapsedMs: duplex.baElapsedMs,
        pollMs: duplex.pollMs,
        ab: duplex.aTx.mibS,
        ba: duplex.bTx.mibS,
      },
    }),
  );
}
