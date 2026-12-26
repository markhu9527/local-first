import assert from "node:assert/strict";
import { readFile, readdir, rename, unlink, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { offer } from "./transfer-acceptance.mjs";
import { twoFrames } from "./ui.mjs";

// Only the clipboard boundary is synthetic. Never pass a clipboard operation to Windows,
// including Tauri's alternate transport if a fetch fails. Rust still sends and accepts the text.
function installFixture() {
  const native = window.fetch.bind(window);
  const test = { calls: [], completed: 0, changes: 0, progress: 0, leaks: 0 };
  window.textTest = test;
  let clipboard = "";
  const reply = (data) =>
    new Response(JSON.stringify(data), {
      headers: {
        "Content-Type": "application/json",
        "Tauri-Response": data?.code ? "error" : "ok",
      },
    });
  const guard = () => {
    throw new Error("unexpected fallback IPC in isolated test");
  };
  Object.defineProperty(window.chrome.webview, "postMessage", { value: guard });
  if (window.chrome.webview.postMessage !== guard) throw new Error("cannot isolate IPC");

  window.fetch = async (input, init) => {
    const command = typeof input === "string" && input.split("/").at(-1);
    if (typeof command !== "string" || !command.startsWith("transfer_")) return native(input, init);
    const args = JSON.parse(init.body);
    if (!test.setup && command !== "transfer_snapshot")
      test.calls.push([command, Object.keys(args).sort()]);
    switch (command) {
      case "transfer_read_clipboard":
        return reply(clipboard || { code: "noClipboardText" });
      case "transfer_copy_text":
        clipboard = args.text;
        return reply(null);
      case "transfer_send_clipboard":
        return native(input.replace("transfer_send_clipboard", "transfer_send_text"), {
          ...init,
          body: JSON.stringify({ ...args, text: clipboard }),
        });
      case "transfer_accept_text": {
        const response = await native(input, {
          ...init,
          body: JSON.stringify({ ...args, action: "view" }),
        });
        if (response.headers.get("Tauri-Response") !== "ok") return response;
        const result = await response.json();
        if (test.hold) {
          test.hold = false;
          await new Promise((resolve) => {
            test.release = resolve;
          });
          delete test.release;
        }
        if (args.action === "copy") {
          if (test.writeBlocked) result.copyFailed = true;
          else {
            clipboard = result.text;
            test.resultKind = "copied";
            return reply({ kind: "copied" });
          }
        }
        test.resultKind = result.kind;
        return reply(result);
      }
      default:
        return native(input, init);
    }
  };
  test.fixture = async (cmd, args) => {
    test.setup = true;
    try {
      return await window.__TAURI_INTERNALS__.invoke(cmd, args);
    } finally {
      test.setup = false;
    }
  };
  const fields = new Set([
    "transferId",
    "peer",
    "direction",
    "kind",
    "totalBytes",
    "transferredBytes",
    "state",
    "pending",
    "startedAt",
    "endedAt",
    "hadLaterSend",
  ]);
  window.addEventListener("transfers-changed", ({ detail }) => {
    test.changes++;
    if (JSON.stringify(detail).includes(["lf", "sample", "t9"].join("-"))) test.leaks++;
    for (const item of detail.records) {
      if (item.kind !== "text") continue;
      if (item.state.kind === "completed") test.completed++;
      if (
        Object.keys(item).some((key) => !fields.has(key)) ||
        (item.pending && Object.keys(item.pending).join() !== "expiresAt")
      )
        test.leaks++;
    }
  });
  window.addEventListener("transfer-progress", ({ detail }) => {
    test.progress++;
    if (Object.keys(detail).sort().join() !== "transferId,transferredBytes") test.leaks++;
  });
  test.edit = (value) => {
    const area = document.querySelector(".text-editor textarea");
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set.call(area, value);
    area.dispatchEvent(new InputEvent("input", { bubbles: true }));
  };
  test.sample = (n) => {
    const prefix = ["lf", "sample", "t9", n, ""].join("-");
    const line = `${"x".repeat(127)}\n`;
    const fill = (size) => line.repeat(Math.ceil(size / 128)).slice(0, size);
    // The first 64 KiB frame ends in the middle of the emoji.
    return `${prefix}${fill(65535 - prefix.length)}🙂${fill(1048576 - 65539)}`;
  };
  test.ready = true;
}

async function install(side, until) {
  const { cdp } = side;
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", { source: `(${installFixture})()` });
  await cdp.evaluate(`(${installFixture})()`);
  await cdp.evaluate('document.querySelector(".device-row[aria-pressed=false]")?.click()');
  await until(
    () => cdp.evaluate('textTest.ready && !!document.querySelector(".send-wrap button:enabled")'),
    "isolated clipboard and selected peer",
  );
}

function setClipboard(side, text) {
  return side.cdp.evaluate(
    `textTest.fixture("transfer_copy_text", { text: ${JSON.stringify(text)} })`,
  );
}

function readClipboard(side) {
  return side.cdp.evaluate('textTest.fixture("transfer_read_clipboard")');
}

const snapshot = (side) =>
  side.cdp.evaluate('window.__TAURI_INTERNALS__.invoke("transfer_snapshot")');
const recordOf = async (side, id) =>
  (await snapshot(side)).records.find((item) => item.transferId === id);

function waitOffer(side, until, id) {
  return until(async () => {
    const item = (await snapshot(side)).records.find(
      (r) => r.kind === "text" && r.pending && (!id || r.transferId === id),
    );
    if (!item || !(await side.cdp.evaluate('!!document.querySelector(".text-offer .decline")')))
      return;
    assert.equal(item.direction, "receive");
    assert.equal(item.state.kind, "waiting");
    return item;
  }, "text offer");
}

async function terminal(from, to, id, until, kind = "completed") {
  return Promise.all(
    [from, to].map(async (side) => {
      const record = await until(async () => {
        const current = await recordOf(side, id);
        return current?.endedAt && current;
      }, `${side.label} ${id} terminal`);
      assert.equal(record.state.kind, kind);
      assert.equal(record.direction, side === from ? "send" : "receive");
      assert.equal(record.peer.deviceId, (side === from ? to : from).device.deviceId);
      assert.ok(!record.pending);
      if (kind === "completed") assert.equal(record.transferredBytes, record.totalBytes);
      return record;
    }),
  );
}

async function clipboardSnapshot(a, b, until) {
  await setClipboard(a, "甲");
  await setClipboard(b, "甲");
  await a.cdp.evaluate('document.querySelectorAll(".send-wrap button")[1].click()');
  const record = await waitOffer(b, until);
  await setClipboard(a, "乙");
  await setClipboard(b, "乙");
  const before = {
    clipboard: await readClipboard(b),
    dialog: await b.cdp.evaluate('document.querySelector("dialog[open]").textContent'),
    record,
  };
  assert.equal(before.clipboard, "乙");
  assert.equal(before.dialog.includes("甲"), false);
  assert.deepEqual(before.record.pending, { expiresAt: before.record.startedAt + 60_000 });
  assert.equal(record.peer.deviceId, a.device.deviceId);
  assert.equal(record.totalBytes, "3");
  for (const side of [a, b]) {
    assert.ok(!JSON.stringify(await snapshot(side)).includes("甲"), "no plaintext in snapshots");
  }
  const directCalls = await a.cdp.evaluate("textTest.calls");
  assert.deepEqual(directCalls, [["transfer_send_clipboard", ["deviceId"]]]);
  return record.transferId;
}

async function receiptOnce(a, b, id, until) {
  await b.cdp.evaluate(`(() => {
    const copy = document.querySelector(".text-offer .send-button");
    textTest.hold = true;
    copy.click();
    copy.click();
  })()`);
  await terminal(a, b, id, until);
  await until(
    () => b.cdp.evaluate("!!textTest.release && textTest.completed > 0"),
    "completed snapshot before reply",
  );
  await b.cdp.evaluate("textTest.release()");
  await until(
    () => b.cdp.evaluate('!!document.querySelector(".receive-toast[data-kind=copied]")'),
    "copied notification",
  );
  const after = await b.cdp.evaluate(`({
    acceptCalls: textTest.calls.filter(([name]) => name === "transfer_accept_text").length,
    resultKind: textTest.resultKind,
    viewerOpen: !!document.querySelector(".text-viewer")
  })`);
  assert.equal(await readClipboard(b), "甲");
  assert.equal(after.acceptCalls, 1);
  assert.deepEqual(await b.cdp.evaluate("textTest.calls"), [
    ["transfer_accept_text", ["action", "transferId"]],
  ]);
  assert.equal(after.resultKind, "copied");
  assert.equal(after.viewerOpen, false);
  assert.deepEqual(await readdir(b.downloads), []);
}

function send(from, to, text) {
  const args = JSON.stringify({ deviceId: to.device.deviceId, text });
  return from.cdp.evaluate(`window.__TAURI_INTERNALS__.invoke("transfer_send_text", ${args})`);
}

const click = (side, selector) =>
  side.cdp.evaluate(`document.querySelector(${JSON.stringify(selector)}).click()`);
const waitFor = (side, until, selector) =>
  until(() => side.cdp.evaluate(`!!document.querySelector(${JSON.stringify(selector)})`), selector);

async function view(from, to, id, until) {
  await waitOffer(to, until, id);
  await click(to, ".text-offer .ghost-button[aria-label]");
  await terminal(from, to, id, until);
  await waitFor(to, until, ".read-content");
}

async function openEditor(side, until) {
  await setClipboard(side, "草稿");
  await click(side, ".send-wrap button");
  await until(
    () =>
      side.cdp.evaluate(
        'document.activeElement.matches("textarea") && document.activeElement.value === "草稿"',
      ),
    "prefill and focus",
  );
}

async function editAndView(from, to, until) {
  const text = "  中文🙂\n\tC:\\example.txt\n";
  await openEditor(from, until);
  const { cdp } = from;
  const calls = await cdp.evaluate("textTest.calls.length");
  assert.deepEqual(
    await cdp.evaluate(`(() => {
    const check = value => {
      textTest.edit(value);
      return document.querySelector(".text-editor .send-button").disabled;
    };
    return [check(""), check(" ".repeat(1048577)), check(" \t"), check(${JSON.stringify(text)})];
  })()`),
    [true, true, false, false],
  );
  assert.equal(await cdp.evaluate("textTest.calls.length"), calls, "input is local");
  await cdp.evaluate(`document.activeElement.dispatchEvent(
    new KeyboardEvent("keydown", {key: "Enter", ctrlKey: true, bubbles: true}))`);
  const { transferId: id } = await waitOffer(to, until);
  assert.equal(await cdp.evaluate('!!document.querySelector(".text-editor")'), false);
  await view(from, to, id, until);
  assert.equal(await to.cdp.evaluate('document.querySelector(".read-content").textContent'), text);
  assert.equal(await readClipboard(to), "乙", "view must not copy");
  // Use only the DOM selection and our isolated clipboard, never the OS copy shortcut.
  await to.cdp.evaluate(`(() => {
    const node = document.querySelector(".read-content").firstChild;
    getSelection().setBaseAndExtent(node, 2, node, 4);
    return textTest.fixture("transfer_copy_text", { text: getSelection().toString() });
  })()`);
  assert.equal(await readClipboard(to), "中文");
  const next = await send(from, to, " \t\n");
  await waitFor(to, until, ".text-viewer .receive-queue");
  assert.equal(await to.cdp.evaluate("getSelection().toString()"), "中文");
  assert.equal(await to.cdp.evaluate('document.querySelector(".read-content").textContent'), text);
  await click(to, ".copy-tool");
  await waitFor(to, until, ".copy-tool[data-copied=true]");
  assert.equal(await readClipboard(to), text);
  await click(to, ".text-viewer .text-foot button");
  await view(from, to, next, until);
  assert.equal(
    await to.cdp.evaluate('document.querySelector(".read-content").textContent'),
    " \t\n",
  );
  await to.cdp.evaluate(`document.activeElement.dispatchEvent(
    new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))`);
  await twoFrames(to.cdp);
  assert.equal(await to.cdp.evaluate('!!document.querySelector("dialog[open]")'), false);
}

async function interruptedDraft(a, b, until) {
  await openEditor(b, until);
  const { cdp } = b;
  const reads = () =>
    cdp.evaluate('textTest.calls.filter(([cmd]) => cmd === "transfer_read_clipboard").length');
  const before = await reads();
  await cdp.evaluate('textTest.edit("draft 123"); document.activeElement.setSelectionRange(2, 6)');
  const fileId = await offer(a, b, until);
  await waitFor(b, until, ".receive-file");
  const id = await send(a, b, "queued");
  await waitFor(b, until, ".receive-queue");
  const pending = (await recordOf(b, id)).pending;
  const calls = await cdp.evaluate("textTest.calls.length");
  await sleep(2100);
  assert.equal(await cdp.evaluate("textTest.calls.length"), calls, "countdown is local");
  await click(b, ".dialog-foot .ghost-button");
  await terminal(a, b, fileId, until, "rejected");
  assert.deepEqual((await waitOffer(b, until, id)).pending, pending);
  assert.ok(
    await cdp.evaluate(
      `parseInt(document.querySelector(".receive-countdown").textContent, 10) < 60`,
    ),
  );
  await click(b, ".text-offer .decline");
  const rejected = await terminal(a, b, id, until, "rejected");
  for (const record of rejected) assert.equal(record.state.reason, "declined");
  await waitFor(b, until, ".text-editor textarea:focus");
  assert.deepEqual(
    await cdp.evaluate(
      "[document.activeElement.value, document.activeElement.selectionStart, document.activeElement.selectionEnd]",
    ),
    ["draft 123", 2, 6],
  );
  assert.equal(await reads(), before);
  await click(b, ".text-editor .ghost-button");
  const withdrawn = await send(a, b, "cancel");
  await waitOffer(b, until, withdrawn);
  await a.cdp.evaluate(
    `window.__TAURI_INTERNALS__.invoke("transfer_cancel", { transferId: "${withdrawn}" })`,
  );
  const cancelled = await terminal(a, b, withdrawn, until, "cancelled");
  assert.deepEqual(
    cancelled.map((r) => r.state.by),
    ["local", "peer"],
  );
  assert.equal(await readClipboard(b), "草稿");
}

async function blockedCopy(a, b, until) {
  const { downloads, cdp } = b;
  await rename(downloads, `${downloads}-saved`);
  await writeFile(downloads, "blocked", { flag: "wx" });
  try {
    await cdp.evaluate("textTest.writeBlocked = true");
    const id = await send(a, b, "retry");
    await waitOffer(b, until, id);
    await click(b, ".text-offer .send-button");
    await terminal(a, b, id, until);
    await waitFor(b, until, ".text-viewer [role=alert]");
    assert.equal(await readClipboard(b), "草稿");
    assert.equal(
      await cdp.evaluate('document.querySelector(".read-content").textContent'),
      "retry",
    );
    await cdp.evaluate("textTest.writeBlocked = false");
    await click(b, ".copy-tool");
    await waitFor(b, until, ".copy-tool[data-copied=true]");
    assert.equal(await readClipboard(b), "retry");
    await click(b, ".text-viewer .text-foot button");
    assert.equal(await readFile(downloads, "utf8"), "blocked");
  } finally {
    await unlink(downloads);
    await rename(`${downloads}-saved`, downloads);
  }
}

async function checkButtons(cdp, selector, labels) {
  const buttons =
    await cdp.evaluate(`Array.from(document.querySelectorAll("${selector} button"), b => {
    const r = b.getBoundingClientRect();
    return {
      label: b.ariaLabel || b.textContent.trim(),
      icon: !!b.ariaLabel && !b.textContent.trim(),
      fits: r.width > 0 && r.height > 0 && r.left >= 0 && r.top >= 0 &&
        r.right <= innerWidth && r.bottom <= innerHeight, x: r.x
    };
  })`);
  assert.deepEqual(
    buttons.map((b) => b.label),
    labels,
  );
  assert.ok(buttons.every((b, i) => b.fits && (!i || b.x > buttons[i - 1].x)));
  if (selector === ".text-offer")
    assert.deepEqual(
      buttons.map((b) => b.icon),
      [true, true, false],
    );
}

async function layouts(a, b, until) {
  const { cdp } = b;
  for (const language of ["en", "zh-CN"]) {
    const en = language === "en";
    await click(b, ".settings-button");
    await waitFor(b, until, "#language");
    await cdp.evaluate(`(() => {
      const select = document.querySelector("#language");
      select.value = "${language}";
      select.dispatchEvent(new Event("change", { bubbles: true }));
    })()`);
    await click(b, ".settings-button");
    for (const [width, height] of [
      [800, 540],
      [320, 400],
    ]) {
      await cdp.command("Emulation.setDeviceMetricsOverride", {
        width,
        height,
        deviceScaleFactor: 1,
        mobile: false,
      });
      for (const theme of ["dark", "light"]) {
        await cdp.evaluate(`document.querySelector(".app").dataset.theme = "${theme}"`);
        await twoFrames(cdp);
        await checkButtons(
          cdp,
          ".send-wrap",
          en
            ? ["Send text", "Send clipboard text", "Send files"]
            : ["发送文本", "发送剪贴板文本", "发送文件"],
        );
        const calls = await cdp.evaluate("textTest.calls.length");
        await cdp.evaluate(`document.querySelector(".send-wrap button").dispatchEvent(
          new PointerEvent("pointerover", {bubbles: true}))`);
        await waitFor(b, until, ".send-wrap [role=tooltip]");
        assert.equal(await cdp.evaluate("textTest.calls.length"), calls, "hover is local");
        await openEditor(b, until);
        await checkButtons(cdp, ".text-editor", en ? ["Send", "Cancel"] : ["发送", "取消"]);
        await click(b, ".text-editor .ghost-button");
        const id = await send(a, b, "layout");
        await waitOffer(b, until, id);
        await checkButtons(
          cdp,
          ".text-offer",
          en
            ? ["Accept and copy", "Accept and view", "Decline"]
            : ["接收并复制", "接收并查看", "拒绝"],
        );
        assert.equal(await cdp.evaluate("document.activeElement.id"), "dialog-title");
        await cdp.command("Input.dispatchKeyEvent", {
          type: "keyDown",
          key: "Tab",
          windowsVirtualKeyCode: 9,
        });
        await cdp.command("Input.dispatchKeyEvent", {
          type: "keyUp",
          key: "Tab",
          windowsVirtualKeyCode: 9,
        });
        await waitFor(b, until, ".text-offer [role=tooltip]");
        assert.ok(
          await cdp.evaluate(`(() => {
          const tip = document.querySelector(".text-offer [role=tooltip]");
          const r = tip.getBoundingClientRect();
          return tip.textContent === document.activeElement.ariaLabel && r.left >= 0 &&
            r.top >= 0 && r.bottom <= innerHeight && r.right <= innerWidth && tip.scrollWidth <= tip.clientWidth;
        })()`),
          "keyboard tooltip",
        );
        await view(a, b, id, until);
        await checkButtons(cdp, ".text-viewer .text-foot", en ? ["Close"] : ["关闭"]);
        assert.equal(
          await cdp.evaluate('document.querySelectorAll(".text-viewer button").length'),
          2,
        );
        assert.ok(await cdp.evaluate('document.activeElement.matches(".read-content")'));
        await click(b, ".text-viewer .text-foot button");
      }
    }
  }
  await cdp.command("Emulation.clearDeviceMetricsOverride");
  console.log("Windows layouts passed (en, zh-CN × light, dark × 800×540, 320×400)");
}

const marker = "lf-sample-t9-";

async function hasBody(cdp) {
  let found = false;
  let tail = "";
  const stop = cdp.listen("HeapProfiler.addHeapSnapshotChunk", ({ chunk }) => {
    found ||= (tail + chunk).includes(marker);
    tail = chunk.slice(-marker.length);
  });
  try {
    await cdp.command("HeapProfiler.collectGarbage");
    await cdp.command("HeapProfiler.takeHeapSnapshot");
    return found;
  } finally {
    stop();
  }
}

async function stress(a, b, until) {
  const initial = (await snapshot(a)).records.length;
  for (const [size, expected] of [
    [0, "emptyText"],
    [1048577, "textTooLarge"],
  ]) {
    const code = await a.cdp.evaluate(`window.__TAURI_INTERNALS__.invoke("transfer_send_text",
      { deviceId: "${b.device.deviceId}", text: " ".repeat(${size}) }).catch(e => e.code)`);
    assert.equal(code, expected);
  }
  assert.equal((await snapshot(a)).records.length, initial);
  let logged = false;
  for (const { app } of [a, b]) {
    for (const stream of [app.child.stdout, app.child.stderr]) {
      let tail = "";
      stream.on("data", (data) => {
        logged ||= (tail + data).includes(marker);
        tail = data.slice(-marker.length);
      });
    }
  }
  for (let n = 1; n <= 100; n++) {
    const [from, to] = n % 2 ? [a, b] : [b, a];
    const id = await from.cdp.evaluate(`window.__TAURI_INTERNALS__.invoke("transfer_send_text",
      { deviceId: "${to.device.deviceId}", text: textTest.sample(${n}) })`);
    await view(from, to, id, until);
    assert.ok(
      await to.cdp.evaluate(
        `document.querySelector(".read-content").textContent === textTest.sample(${n})`,
      ),
      "complete UTF-8 payload",
    );
    if (n === 1) assert.equal(await hasBody(to.cdp), true, "heap positive control");
    await click(to, ".text-viewer .text-foot button");
    await until(() => to.cdp.evaluate('!document.querySelector(".read-content")'), "viewer closed");
    if (n % 25 === 0) console.log(`verified ${n} × 1 MiB`);
  }
  for (const side of [a, b]) {
    const { cdp, downloads, profile } = side;
    const { records } = await snapshot(side);
    assert.equal(records.length, initial + 100);
    assert.equal(
      records.filter((r) => r.kind === "text" && r.totalBytes === "1048576").length,
      100,
    );
    assert.ok(!JSON.stringify(records).includes(marker));
    const stats = await cdp.evaluate(`({
      changes: textTest.changes, progress: textTest.progress, leaks: textTest.leaks
    })`);
    assert.ok(stats.changes >= 100 && stats.progress > 0);
    assert.equal(stats.leaks, 0, "metadata-only events");
    assert.deepEqual(await readdir(downloads), []);
    const temp = join(profile, "temp");
    assert.deepEqual((await readdir(temp)).sort(), side.startupFiles, "no new temporary files");
    for (const file of side.startupFiles)
      assert.equal((await readFile(join(temp, file))).length, 0);
    assert.equal(await hasBody(cdp), false, "closed text retained on WebView heap");
    const storage = await cdp.evaluate("JSON.stringify([localStorage,sessionStorage])");
    assert.ok(!storage.includes(marker));
    console.log(side.label, stats, "no retained text in WebView heap, storage or downloads");
  }
  assert.ok(!logged, "plaintext in desktop output");
}

async function reloadAfterReceipt(side, id, until) {
  const { cdp } = side;
  const origin = await cdp.evaluate("performance.timeOrigin");
  await cdp.command("Page.reload");
  await until(
    () =>
      cdp
        .evaluate(`performance.timeOrigin !== ${origin} &&
    window.textTest?.ready && !!document.querySelector(".device-row")`)
        .catch(() => false),
    "reload with isolation",
  );
  assert.equal((await recordOf(side, id)).state.kind, "completed");
  await click(side, ".transfers-button");
  await waitFor(side, until, `[data-transfer-id="${id}"]`);
  assert.equal(
    await cdp.evaluate(
      '!!document.querySelector(".transfer [data-act=reveal], .transfer [data-act=retry]")',
    ),
    false,
  );
  await twoFrames(cdp);
  assert.deepEqual(await cdp.evaluate("textTest.calls"), [], "no replay after reload");
  assert.equal(await cdp.evaluate('!!document.querySelector("dialog[open]")'), false);
  await click(side, ".transfers-button");
}

async function timeoutAndDisconnect(a, b, until) {
  const viewed = await send(a, b, "view");
  await view(a, b, viewed, until);
  const id = await send(a, b, "expire");
  await waitFor(b, until, ".text-viewer .receive-queue");
  const item = await recordOf(b, id);
  assert.equal(item.pending.expiresAt, item.startedAt + 60000);
  await sleep(Math.max(0, item.pending.expiresAt - Date.now() - 2000));
  assert.deepEqual((await recordOf(b, id)).pending, item.pending);
  for (const expired of await terminal(a, b, id, until, "rejected")) {
    assert.equal(expired.state.reason, "timeout");
  }
  assert.equal(await b.cdp.evaluate('document.querySelector(".read-content").textContent'), "view");
  await reloadAfterReceipt(b, viewed, until);
  console.log("queued request expired during view, no replay on reload");

  const lost = await send(a, b, "disconnect");
  await waitOffer(b, until, lost);
  // Abruptly disconnect only the sender spawned by this pair.
  assert.equal(a.app.child.pid, a.pid);
  assert.ok(a.app.child.kill());
  const failed = await until(
    async () => {
      const current = await recordOf(b, lost);
      return current.endedAt && current;
    },
    "sender disconnected",
    20000,
  );
  assert.equal(failed.state.kind, "failed");
  assert.ok(!failed.pending);
  await twoFrames(b.cdp);
  assert.equal(await b.cdp.evaluate('!!document.querySelector("dialog[open]")'), false);
  assert.deepEqual(await b.cdp.evaluate("textTest.calls"), []);
  console.log("sender disconnect cleared unanswered request");
}

export async function verifyTextPair({ a, b, until }) {
  assert.notEqual(a.device.deviceId, b.device.deviceId);
  assert.notEqual(a.downloads, b.downloads);
  for (const side of [a, b]) {
    // WebView2 may create an empty .tmp file before any transfer.
    side.startupFiles = (await readdir(join(side.profile, "temp"))).sort();
    await install(side, until);
  }
  const id = await clipboardSnapshot(a, b, until);
  await receiptOnce(a, b, id, until);
  await reloadAfterReceipt(b, id, until);
  console.log("clipboardSnapshot and receiptOnce passed (isolated IPC clipboard)");
  await editAndView(b, a, until);
  await interruptedDraft(a, b, until);
  await blockedCopy(a, b, until);
  console.log("edit, view, queue, reject, cancel and copy fallback passed");
  await layouts(a, b, until);
  await stress(a, b, until);
  await timeoutAndDisconnect(a, b, until);
}
