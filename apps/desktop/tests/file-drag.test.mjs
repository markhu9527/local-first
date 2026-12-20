import assert from "node:assert/strict";
import test from "node:test";
import { sendDrop } from "../src/file-drag.ts";

const id = "00000000-0000-0000-0000-000000000001";

test("sendDropOnlyIds", async () => {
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
    const deviceId = "A".repeat(52);
    assert.equal(await sendDrop(41, deviceId), id);
    assert.deepEqual(calls, [["transfer_send_drop", { dropId: 41, deviceId }]]);
  } finally {
    globalThis.window = originalWindow;
  }
});
