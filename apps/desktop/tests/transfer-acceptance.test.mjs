import assert from "node:assert/strict";
import { mkdtemp, open, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { compareFiles } from "./transfer-acceptance.mjs";
import { summarize } from "./transfer-load.mjs";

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
