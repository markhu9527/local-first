import assert from "node:assert/strict";
import { mkdtemp, open, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { compareFiles } from "./transfer-acceptance.mjs";
import { assertViews, duplexElapsed, measureViews, summarize } from "./transfer-load.mjs";

const SAMPLE = 1_048_577;

async function fill(path, bytes, seed) {
  const handle = await open(path, "w");
  try {
    const chunk = Buffer.alloc(Math.min(bytes, 1024 * 1024));
    let written = 0;
    while (written < bytes) {
      const n = Math.min(chunk.length, bytes - written);
      for (let i = 0; i < n; i += 1) chunk[i] = ((seed + written + i) % 251) + 1;
      let offset = 0;
      while (offset < n) {
        const { bytesWritten } = await handle.write(chunk, offset, n - offset, written + offset);
        assert.ok(bytesWritten > 0);
        offset += bytesWritten;
      }
      written += n;
    }
  } finally {
    await handle.close();
  }
}

async function flip(path, offset) {
  const handle = await open(path, "r+");
  try {
    const buf = Buffer.alloc(1);
    const { bytesRead } = await handle.read(buf, 0, 1, offset);
    assert.equal(bytesRead, 1);
    buf[0] ^= 0xff;
    const { bytesWritten } = await handle.write(buf, 0, 1, offset);
    assert.equal(bytesWritten, 1);
  } finally {
    await handle.close();
  }
}

test("byte comparison", async () => {
  const dir = await mkdtemp(join(tmpdir(), "local-first-t11-cmp-"));
  try {
    const src = join(dir, "src.bin");
    const copy = join(dir, "copy.bin");
    const changed = join(dir, "changed.bin");
    const short = join(dir, "short.bin");
    const longer = join(dir, "longer.bin");
    const empty = join(dir, "empty.bin");
    const emptyCopy = join(dir, "empty-copy.bin");
    await fill(src, SAMPLE, 7);
    await fill(copy, SAMPLE, 7);
    await fill(changed, SAMPLE, 7);
    await fill(short, SAMPLE - 1, 7);
    await fill(longer, SAMPLE + 1, 7);
    await writeFile(empty, Buffer.alloc(0));
    await writeFile(emptyCopy, Buffer.alloc(0));

    await compareFiles(src, copy, SAMPLE);
    await flip(changed, 65_536);
    await assert.rejects(compareFiles(src, changed, SAMPLE), /offset/);
    await flip(changed, 65_536);
    await compareFiles(src, changed, SAMPLE);
    await flip(changed, 1_048_576);
    await assert.rejects(compareFiles(src, changed, SAMPLE), /offset/);
    await flip(changed, 1_048_576);
    await compareFiles(src, changed, SAMPLE);
    await assert.rejects(compareFiles(src, short, SAMPLE), /size/);
    await assert.rejects(compareFiles(src, longer, SAMPLE), /size/);
    await compareFiles(empty, emptyCopy, 0);
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("progress clock", () => {
  const G = 1_073_741_824;
  const first = { at: 10, transferredBytes: "65536" };
  const second = { at: 260, transferredBytes: "131072" };
  assert.deepEqual(summarize(G, 2000, [first, second]), { mibS: 512, count: 2, hz: 4 });
  assert.equal(summarize(G, 2000, [first]).hz, null);
  assert.throws(() => summarize(G, 2000, [second, { ...first, at: 510 }]));
  assert.throws(() => summarize(G, 0, [first]));
  assert.throws(() => summarize(G, 2000, []));
});

function view(at, id, pin, row = pin) {
  return {
    at,
    pins: [{ id, text: pin }],
    rows: [{ id, text: row }],
  };
}

test("progress stall window", () => {
  const deviceId = "DEVICE";
  const probe = {
    views: [
      view(10, deviceId, "等待对方确认"),
      view(100, deviceId, "↑ 10%"),
      view(180, deviceId, "↑ 10%"),
      view(350, deviceId, "↑ 40%"),
      view(600, deviceId, "已送达"),
      view(5600, deviceId, null),
    ],
    changed: [
      {
        at: 90,
        records: [{ transferId: "t1", direction: "send", state: "sending" }],
      },
      {
        at: 600,
        records: [{ transferId: "t1", direction: "send", state: "completed" }],
      },
    ],
  };
  const measured = measureViews(probe, deviceId, "t1");
  assert.equal(measured.insufficient, false);
  assert.ok(measured.stallMs < 1000, `stall ${measured.stallMs} includes post-complete DOM`);
  assert.ok(measured.samples >= 2);
  assertViews(probe, deviceId, "t1");
});

test("progress samples required", () => {
  const deviceId = "DEVICE";
  const probe = {
    views: [view(10, deviceId, "等待对方确认"), view(20, "OTHER", "↑ 10%")],
    changed: [
      {
        at: 10,
        records: [{ transferId: "t1", direction: "send", state: "sending" }],
      },
      {
        at: 40,
        records: [{ transferId: "t1", direction: "send", state: "completed" }],
      },
    ],
  };
  const measured = measureViews(probe, deviceId, "t1");
  assert.equal(measured.insufficient, true);
  assert.equal(measured.stallMs, null);
  assert.throws(() => assertViews(probe, deviceId, "t1"));
});

function duplexRecord(transferId, direction, state, bytes) {
  return {
    transferId,
    deviceId: "DEVICE",
    direction,
    state,
    transferredBytes: String(bytes ?? 100),
  };
}

function duplexProbe() {
  const steps = [
    [0, 0, 0],
    [10, 40, 20],
    [15, 100, 80],
    [16, null, 80],
    [19, null, 95],
    [21, null, null],
  ];
  const labels = ["⇅ 0%", "⇅ 30%", "⇅ 90%", "↓ 80%", "↓ 95%", "完成"];
  return {
    views: steps.map(([t], index) => view(t + 0.1, "DEVICE", labels[index])),
    changed: steps.map(([t, ab, ba]) => ({
      at: t,
      records: [
        duplexRecord("ab", "send", ab === null ? "completed" : "sending", ab),
        duplexRecord("ba", "receive", ba === null ? "completed" : "receiving", ba),
      ],
    })),
  };
}

test("duplex set change allows drop", () => {
  const probe = duplexProbe();
  assertViews(probe, "DEVICE", "ba");
  assertViews(probe, "DEVICE", "ab");
});

test("fixed set rejects rollback", () => {
  const probe = {
    views: [view(10.1, "DEVICE", "↓ 40%"), view(20.1, "DEVICE", "↓ 10%")],
    changed: [
      {
        at: 10,
        records: [duplexRecord("ba", "receive", "receiving", 40)],
      },
      {
        at: 20,
        records: [duplexRecord("ba", "receive", "receiving", 10)],
      },
      {
        at: 30,
        records: [duplexRecord("ba", "receive", "completed", 100)],
      },
    ],
  };
  assert.throws(() => assertViews(probe, "DEVICE", "ba"));
});

test("fixed set rejects pin row mismatch", () => {
  const probe = {
    views: [view(10.1, "DEVICE", "↓ 40%", "↓ 41%"), view(20.1, "DEVICE", "↓ 50%", "↓ 50%")],
    changed: [
      {
        at: 10,
        records: [duplexRecord("ba", "receive", "receiving", 40)],
      },
      {
        at: 20,
        records: [duplexRecord("ba", "receive", "receiving", 50)],
      },
      {
        at: 30,
        records: [duplexRecord("ba", "receive", "completed", 100)],
      },
    ],
  };
  assert.throws(() => assertViews(probe, "DEVICE", "ba"));
});

test("duplex per-transfer elapsed", () => {
  const timing = duplexElapsed({
    t0ab: 1000,
    t0ba: 1040,
    t1ab: 2300,
    t1ba: 2500,
  });
  assert.equal(timing.abElapsedMs, 1300);
  assert.equal(timing.baElapsedMs, 1460);
  assert.equal(timing.combinedElapsedMs, 1500);
  assert.notEqual(timing.abElapsedMs, timing.baElapsedMs);
  assert.equal(timing.pollMs, 35);
});
