import assert from "node:assert/strict";
import test from "node:test";
import { sendDrop, subscribeFileDrag } from "../src/file-drag.ts";

const id = "00000000-0000-0000-0000-000000000001";

test("a receive dialog opening after hover blocks the drop at release", () => {
  const originalWindow = globalThis.window;
  const calls = [];
  globalThis.window = new EventTarget();
  globalThis.window.__TAURI_INTERNALS__ = {
    invoke(command, args) {
      calls.push([command, args]);
      return Promise.resolve(id);
    },
  };
  let blocked = false;
  let hovered;
  const fire = (phase) =>
    window.dispatchEvent(
      new CustomEvent("file-drag", {
        detail: {
          phase,
          x: 50,
          y: 40,
          fileCount: 1,
          hasFolder: false,
          dropId: phase === "drop" ? 41 : null,
        },
      }),
    );
  try {
    const stop = subscribeFileDrag(
      () => blocked,
      (detail) => {
        if (detail?.phase === "over") hovered = "A".repeat(52);
        if (detail?.phase === "drop") void sendDrop(detail.dropId, hovered);
      },
    );
    fire("over");
    assert.ok(hovered);
    blocked = true;
    fire("drop");
    assert.equal(calls.length, 0);
    blocked = false;
    fire("drop");
    assert.equal(calls.length, 1);
    stop();
    fire("drop");
    assert.equal(calls.length, 1);
  } finally {
    globalThis.window = originalWindow;
  }
});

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
