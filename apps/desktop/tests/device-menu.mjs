import assert from "node:assert/strict";
import { toggleSettings } from "./ui.mjs";

const sameName = "Windows · K7QD";
const sendActions = ["send", "text", "clipboard"];

function peerId(index) {
  return `${"A".repeat(50)}${"ABCDEFGHI"[index]}A`;
}

function makePeers() {
  return Array.from({ length: 9 }, (_, i) => ({
    deviceId: peerId(i),
    displayName: i === 0 || i === 8 ? sameName : `测试设备 ${i + 1}`,
    platform: "windows",
  }));
}

function transferId(n) {
  return `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
}

function record(id, peer, extra) {
  return {
    transferId: id,
    direction: extra.direction ?? "send",
    peer,
    ...(extra.kind === "text"
      ? { kind: "text" }
      : {
          kind: "files",
          fileCount: extra.fileCount ?? 1,
          firstFileName: extra.firstFileName ?? "样本.bin",
          acceptedCount: extra.acceptedCount ?? null,
        }),
    transferredBytes: extra.transferredBytes ?? "0",
    totalBytes: extra.totalBytes ?? "100",
    state: extra.state,
    startedAt: extra.startedAt ?? 1,
    ...(extra.endedAt ? { endedAt: extra.endedAt } : {}),
    ...(extra.pending ? { pending: extra.pending } : {}),
  };
}

async function readMenu(cdp) {
  return cdp.evaluate(`(() => {
    const menus = [...document.querySelectorAll(".device-menu[role=menu]")];
    const menu = menus[0];
    const items = menu ? [...menu.querySelectorAll("[role=menuitem]")] : [];
    const focus = document.activeElement;
    return {
      count: menus.length,
      name: menu?.querySelector(".device-menu-title")?.textContent.trim() ?? null,
      labels: Object.fromEntries(items.map((item) => [item.dataset.action, item.textContent.trim()])),
      enabled: items.filter((item) => !item.disabled).map((item) => item.dataset.action),
      fits: menu && items.length === 5 && menu.scrollWidth <= menu.clientWidth &&
        menu.scrollHeight <= menu.clientHeight &&
        items.every(item => item.querySelector("svg")?.getClientRects().length),
      focus: focus?.getAttribute?.("data-action") ?? null,
      box: menu?.getBoundingClientRect().toJSON() ?? null,
      row: document.querySelector('.device-row[aria-pressed="true"]')?.getAttribute("data-device-id") ?? null,
      pin: document.querySelector('.peers .pin[aria-pressed="true"]')?.getAttribute("data-device-id") ?? null,
      target: document.querySelector(".send-wrap")?.ariaLabel ?? null,
    };
  })()`);
}

// Keep the host clipboard untouched. Hold direct sends to exercise the shared busy state.
function installMenuProbe() {
  const fetch = window.fetch.bind(window);
  const probe = { calls: [] };
  window.menuProbe = probe;
  window.fetch = async (input, init) => {
    const command = typeof input === "string" && input.split("/").at(-1);
    if (!/^transfer_(read_clipboard|send_clipboard|send_text)$/u.test(command))
      return fetch(input, init);
    const args = JSON.parse(init.body);
    probe.calls.push([command, Object.keys(args).sort(), args.deviceId ?? null]);
    if (command === "transfer_send_clipboard")
      await new Promise((resolve) => {
        probe.release = resolve;
      });
    const result =
      command === "transfer_read_clipboard" ? "预填" : "00000000-0000-4000-8000-000000000001";
    return new Response(JSON.stringify(result), {
      headers: { "Content-Type": "application/json", "Tauri-Response": "ok" },
    });
  };
}

export async function assertDeviceMenu(fixture, tools, scenario) {
  const { cdp } = fixture;
  const { installProbe, reload, readProbe, readSnapshot, until } = tools;

  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false); (${installMenuProbe.toString()})()`,
  });
  let timeOrigin = await cdp.evaluate("performance.timeOrigin");
  timeOrigin = await reload(cdp, timeOrigin);
  const snapshot = await until(async () => {
    const current = await readSnapshot(cdp);
    return current?.status?.kind === "running" ? current : undefined;
  }, "startup discovery snapshot");
  await until(async () => {
    const status = await cdp.evaluate(`document.querySelector('[role="status"]')?.textContent`);
    return status === "发现中" ? status : undefined;
  }, "discovery running UI");
  await until(async () => {
    const probe = await readProbe(cdp);
    return probe?.transfer?.reads?.length >= 1 ? probe : undefined;
  }, "initial transfer read");

  if (scenario === "ui") {
    await assertUi(fixture, tools, snapshot);
    return;
  }
  if (scenario === "delivery") {
    await assertDelivery(fixture, tools);
    return;
  }
  if (scenario === "duplex") {
    await assertDuplex(fixture, tools);
    return;
  }
  throw new Error(`unknown menu scenario ${scenario}`);
}

async function assertUi(fixture, tools, snapshot) {
  const { cdp } = fixture;
  const { readProbe, twoFrames, until } = tools;
  const peers = makePeers();
  const [a, , , , , , , , b] = peers;
  let sequence = Math.max(snapshot.sequence, 1_000_000);
  const initialProbe = await readProbe(cdp);
  let transferSequence = initialProbe.transfer.reads[0]?.sequence ?? 0;

  const publish = async (devices) => {
    const next = { ...snapshot, sequence: ++sequence, peers: devices, status: { kind: "running" } };
    await cdp.evaluate(
      `window.dispatchEvent(new CustomEvent("discovery-changed", {detail: ${JSON.stringify(next)}}))`,
    );
    await until(async () => {
      const count = await cdp.evaluate(`document.querySelectorAll(".device-row").length`);
      return count === devices.length ? count : undefined;
    }, `${devices.length} fixture rows`);
    await twoFrames(cdp);
  };
  const publishTransfers = async (records) => {
    const next = { sequence: ++transferSequence, records };
    await cdp.evaluate(
      `window.dispatchEvent(new CustomEvent("transfers-changed", {detail: ${JSON.stringify(next)}}))`,
    );
    await twoFrames(cdp);
  };
  const pointOf = (selector) =>
    cdp.evaluate(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
      const box = el.getBoundingClientRect();
      return { x: box.left + box.width / 2, y: box.top + box.height / 2, left: box.left, right: box.right, top: box.top };
    })()`);
  const contextMenu = async (selector, point) => {
    const result = await cdp.evaluate(`(() => {
      const host = document.querySelector(${JSON.stringify(selector)});
      const target = host?.querySelector("svg") ?? host;
      if (!target) return { prevented: false, missing: true };
      const box = host.getBoundingClientRect();
      const event = new MouseEvent("contextmenu", {
        button: 2,
        clientX: ${point ? point.x : "box.left + box.width / 2"},
        clientY: ${point ? point.y : "box.top + box.height / 2"},
        bubbles: true,
        cancelable: true,
      });
      target.dispatchEvent(event);
      return { prevented: event.defaultPrevented, missing: false };
    })()`);
    await twoFrames(cdp);
    return result;
  };
  const keyOnActive = async (key, shiftKey = false) => {
    const prevented = await cdp.evaluate(`(() => {
      const event = new KeyboardEvent("keydown", {
        key: ${JSON.stringify(key)},
        shiftKey: ${shiftKey},
        bubbles: true,
        cancelable: true,
      });
      document.activeElement?.dispatchEvent(event);
      return event.defaultPrevented;
    })()`);
    await twoFrames(cdp);
    return prevented;
  };
  const followContext = async (selector) => {
    await cdp.evaluate(`(() => {
      const host = document.querySelector(${JSON.stringify(selector)});
      const event = new MouseEvent("contextmenu", {
        button: 0,
        clientX: 12,
        clientY: 12,
        bubbles: true,
        cancelable: true,
      });
      host?.dispatchEvent(event);
    })()`);
    await twoFrames(cdp);
  };
  const sameTickKeyboard = async (selector, key, shiftKey = false) => {
    const result = await cdp.evaluate(`(() => {
      const host = document.querySelector(${JSON.stringify(selector)});
      host?.focus();
      const keyEvent = new KeyboardEvent("keydown", {
        key: ${JSON.stringify(key)},
        shiftKey: ${shiftKey},
        bubbles: true,
        cancelable: true,
      });
      host?.dispatchEvent(keyEvent);
      const followEvent = new MouseEvent("contextmenu", {
        button: 0,
        clientX: 12,
        clientY: 12,
        bubbles: true,
        cancelable: true,
      });
      host?.dispatchEvent(followEvent);
      return {
        keyPrevented: keyEvent.defaultPrevented,
        followPrevented: followEvent.defaultPrevented,
      };
    })()`);
    await twoFrames(cdp);
    return result;
  };
  const selectRow = async (deviceId) => {
    const pressed = await cdp.evaluate(
      `document.querySelector('.device-row[data-device-id="${deviceId}"]')?.getAttribute("aria-pressed")`,
    );
    if (pressed !== "true") {
      await cdp.evaluate(
        `document.querySelector('.device-row[data-device-id="${deviceId}"]')?.click()`,
      );
      await twoFrames(cdp);
    }
  };

  await publish(peers);
  await selectRow(a.deviceId);
  const selectedA = await readMenu(cdp);
  assert.equal(selectedA.row, a.deviceId);

  await openAndDismiss({
    cdp,
    tools,
    a,
    b,
    peers,
    publish,
    contextMenu,
    keyOnActive,
    followContext,
    sameTickKeyboard,
    pointOf,
    selectRow,
  });
  await boundsAndInterlocks({
    cdp,
    tools,
    a,
    b,
    peers,
    publish,
    publishTransfers,
    contextMenu,
    keyOnActive,
    pointOf,
    selectRow,
  });
  await liveActions({
    cdp,
    tools,
    a,
    b,
    publishTransfers,
    contextMenu,
    keyOnActive,
    selectRow,
  });
  await pendingActions({
    cdp,
    tools,
    a,
    b,
    publishTransfers,
    contextMenu,
    keyOnActive,
    selectRow,
  });
  await publishTransfers([]);
  await publish([a, b]);
  await textActions({ cdp, tools, a, b, contextMenu, keyOnActive, pointOf, selectRow });
}

async function openAndDismiss(ctx) {
  const {
    cdp,
    tools,
    b,
    peers,
    publish,
    contextMenu,
    keyOnActive,
    followContext,
    sameTickKeyboard,
    selectRow,
  } = ctx;
  const { twoFrames } = tools;
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${b.deviceId}"]')?.scrollIntoView({ block: "nearest" })`,
  );
  await twoFrames(cdp);

  const first = await contextMenu(`.device-row[data-device-id="${b.deviceId}"] svg.device-icon`);
  let m = await readMenu(cdp);
  assert.deepEqual(
    [first.prevented, m.count, m.row, m.pin, m.target],
    [true, 1, b.deviceId, b.deviceId, "发送给 Windows · K7QD"],
  );
  assert.deepEqual(m.labels, {
    send: "发送文件…",
    text: "发送文本…",
    clipboard: "发送剪贴板文本",
    cancel: "取消发送",
    retry: "重新发送",
  });
  assert.deepEqual([m.name, m.enabled, m.focus], ["发送给 Windows · K7QD", sendActions, "send"]);

  const second = await contextMenu(`.peers .pin[data-device-id="${b.deviceId}"]`);
  m = await readMenu(cdp);
  assert.deepEqual(
    [second.prevented, m.count, m.name, m.row, m.pin, m.target],
    [true, 1, "发送给 Windows · K7QD", b.deviceId, b.deviceId, "发送给 Windows · K7QD"],
  );

  await keyOnActive("Escape");
  const firstEscape = await readMenu(cdp);
  const focusReturned = await cdp.evaluate(
    `document.activeElement?.getAttribute("data-device-id") === ${JSON.stringify(b.deviceId)}`,
  );
  await keyOnActive("Escape");
  const secondEscape = await readMenu(cdp);
  assert.deepEqual(
    [firstEscape.count, firstEscape.row, focusReturned, secondEscape.row],
    [0, b.deviceId, true, null],
  );

  await selectRow(b.deviceId);
  await cdp.evaluate('document.querySelector(".send-wrap .send-button").focus()');
  await twoFrames(cdp);
  assert.equal(
    await cdp.evaluate('document.querySelector(".send-wrap [role=tooltip]")?.textContent'),
    "发送文件… · Windows · K7QD",
  );
  await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`);
  await cdp.evaluate(
    `document.querySelector(".radar-header")?.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }))`,
  );
  await twoFrames(cdp);
  const outside = await readMenu(cdp);

  await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`);
  await toggleSettings(cdp, true);
  const clicked = await readMenu(cdp);
  await toggleSettings(cdp, false);

  await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`);
  await cdp.evaluate(`window.dispatchEvent(new Event("blur"))`);
  await twoFrames(cdp);
  const blur = await readMenu(cdp);

  await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`);
  await publish(peers.filter((peer) => peer.deviceId !== b.deviceId));
  const offline = await readMenu(cdp);
  await publish(peers);
  const rejoined = await readMenu(cdp);
  assert.deepEqual(
    [outside.count, clicked.count, blur.count, offline.count, rejoined.count],
    [0, 0, 0, 0, 0],
  );

  const local = await contextMenu(".local .pin-marker");
  const localMenu = await readMenu(cdp);
  const blank = await contextMenu(".radar-plot");
  const blankMenu = await readMenu(cdp);
  assert.deepEqual([localMenu.count, blankMenu.count], [0, 0]);
  void local;
  void blank;

  await selectRow(b.deviceId);
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${b.deviceId}"]')?.focus()`,
  );
  const shiftPrevented = await keyOnActive("F10", true);
  const shiftFirst = await readMenu(cdp);
  await followContext(`.device-row[data-device-id="${b.deviceId}"]`);
  const shiftFollow = await readMenu(cdp);
  await keyOnActive("Escape");

  await cdp.evaluate(
    `document.querySelector('.peers .pin[data-device-id="${b.deviceId}"]')?.focus()`,
  );
  const menuPrevented = await keyOnActive("ContextMenu");
  const menuFirst = await readMenu(cdp);
  await followContext(`.peers .pin[data-device-id="${b.deviceId}"]`);
  const menuFollow = await readMenu(cdp);
  await keyOnActive("Escape");

  for (const key of [
    { prevented: shiftPrevented, first: shiftFirst, followUp: shiftFollow },
    { prevented: menuPrevented, first: menuFirst, followUp: menuFollow },
  ]) {
    assert.deepEqual([key.prevented, key.first.count, key.followUp.count], [true, 1, 1]);
    assert.deepEqual(key.followUp.box, key.first.box);
  }

  const sameTickCases = [
    [`.device-row[data-device-id="${b.deviceId}"]`, "F10", true],
    [`.device-row[data-device-id="${b.deviceId}"]`, "ContextMenu", false],
    [`.peers .pin[data-device-id="${b.deviceId}"]`, "F10", true],
    [`.peers .pin[data-device-id="${b.deviceId}"]`, "ContextMenu", false],
  ];
  for (const [selector, key, shiftKey] of sameTickCases) {
    await cdp.evaluate(`document.querySelector(${JSON.stringify(selector)})?.focus()`);
    await keyOnActive(key, shiftKey);
    const keyboardOnly = await readMenu(cdp);
    await keyOnActive("Escape");
    const sameTick = await sameTickKeyboard(selector, key, shiftKey);
    const sameTickMenu = await readMenu(cdp);
    assert.deepEqual(
      [sameTick.keyPrevented, sameTick.followPrevented, sameTickMenu.count],
      [true, true, 1],
    );
    assert.deepEqual(sameTickMenu.box, keyboardOnly.box);
    assert.notEqual(sameTickMenu.box?.left, 12);
    assert.notEqual(sameTickMenu.box?.top, 12);
    await keyOnActive("Escape");
  }
}

async function boundsAndInterlocks(ctx) {
  const { cdp, tools, b, publishTransfers, contextMenu, keyOnActive, pointOf, selectRow } = ctx;
  const { twoFrames, until } = tools;
  const original = await cdp.evaluate(`({
    width: window.innerWidth,
    height: window.innerHeight,
    theme: document.querySelector(".app")?.getAttribute("data-theme"),
  })`);
  const assertBox = ({ box, fits }, width, height, expected) => {
    assert.equal(fits, true, "all five menu items and icons fit without scrolling");
    assert.ok(box.width >= 200 && box.height > 0 && box.left >= 7 && box.top >= 43);
    assert.ok(box.right <= width - 7 && box.bottom <= height - 7);
    if (expected) {
      assert.ok(Math.abs(box.left - expected.x) <= 1 && Math.abs(box.top - expected.y) <= 1);
    }
  };
  const setLanguage = async (language) => {
    await toggleSettings(cdp, true);
    await cdp.evaluate(`(() => {
      const select = document.querySelector("#language");
      select.value = ${JSON.stringify(language)};
      select.dispatchEvent(new Event("change", { bubbles: true }));
    })()`);
    await toggleSettings(cdp, false);
  };
  try {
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
      for (const theme of ["light", "dark"]) {
        await cdp.evaluate(
          `document.querySelector(".app")?.setAttribute("data-theme", ${JSON.stringify(theme)})`,
        );
        await twoFrames(cdp);
        await selectRow(b.deviceId);
        const inner = { x: 40, y: 80 };
        await contextMenu(`.peers .pin[data-device-id="${b.deviceId}"]`, inner);
        let menu = await readMenu(cdp);
        assertBox(menu, width, height, inner);
        await keyOnActive("Escape");

        for (const corner of [
          { x: 0, y: 0 },
          { x: width - 1, y: 0 },
          { x: 0, y: height - 1 },
          { x: width - 1, y: height - 1 },
        ]) {
          await contextMenu(`.peers .pin[data-device-id="${b.deviceId}"]`, corner);
          menu = await readMenu(cdp);
          assertBox(menu, width, height);
          await keyOnActive("Escape");
        }

        await cdp.evaluate(
          `document.querySelector('.peers .pin[data-device-id="${b.deviceId}"]')?.focus()`,
        );
        await keyOnActive("ContextMenu");
        menu = await readMenu(cdp);
        const marker = await pointOf(`.peers .pin[data-device-id="${b.deviceId}"] .pin-marker`);
        const roomRight = marker.right + 12 + menu.box.width <= width - 8;
        assertBox(
          menu,
          width,
          height,
          roomRight
            ? { x: marker.right + 12, y: Math.min(marker.top, height - menu.box.height - 8) }
            : undefined,
        );
        await keyOnActive("Escape");

        await contextMenu(`.peers .pin[data-device-id="${b.deviceId}"]`, { x: 48, y: 90 });
        await cdp.command("Emulation.setDeviceMetricsOverride", {
          width: Math.max(320, width - 40),
          height: Math.max(400, height - 40),
          deviceScaleFactor: 1,
          mobile: false,
        });
        await twoFrames(cdp);
        menu = await readMenu(cdp);
        const shrunk = await cdp.evaluate(
          `({ width: window.innerWidth, height: window.innerHeight })`,
        );
        assertBox(menu, shrunk.width, shrunk.height);
        await keyOnActive("Escape");
        await cdp.command("Emulation.setDeviceMetricsOverride", {
          width,
          height,
          deviceScaleFactor: 1,
          mobile: false,
        });
        await twoFrames(cdp);
      }
      if (width === 320) {
        await setLanguage("en");
        await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`, { x: 319, y: 399 });
        const menu = await readMenu(cdp);
        assertBox(menu, width, height);
        assert.equal(menu.name, "Send to Windows · K7QD");
        assert.deepEqual(menu.labels, {
          send: "Send files…",
          text: "Send text…",
          clipboard: "Send clipboard text",
          cancel: "Cancel sending",
          retry: "Resend",
        });
        await keyOnActive("Escape");
        await setLanguage("zh-CN");
      }
    }
  } finally {
    await cdp.command("Emulation.clearDeviceMetricsOverride");
    if (original.theme) {
      await cdp.evaluate(
        `document.querySelector(".app")?.setAttribute("data-theme", ${JSON.stringify(original.theme)})`,
      );
    }
    await twoFrames(cdp);
  }

  await selectRow(b.deviceId);
  await cdp.evaluate(`document.querySelector('[aria-label="收起设备列表"]')?.click()`);
  await twoFrames(cdp);
  await contextMenu(`.peers .pin[data-device-id="${b.deviceId}"]`);
  const plot = await pointOf(".radar-plot");
  const dispatchDrag = async (phase, point, extra = {}) => {
    await cdp.evaluate(
      `window.dispatchEvent(new CustomEvent("file-drag", { detail: ${JSON.stringify({
        phase,
        x: point.x,
        y: point.y,
        fileCount: extra.fileCount ?? 3,
        hasFolder: extra.hasFolder ?? false,
        dropId: extra.dropId ?? null,
      })} }))`,
    );
    await twoFrames(cdp);
  };
  await dispatchDrag("enter", plot);
  await until(async () => {
    const rows = await cdp.evaluate(`document.querySelectorAll(".device-row").length`);
    return rows === 9 ? rows : undefined;
  }, "collapsed drag rows");
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${b.deviceId}"]')?.scrollIntoView({ block: "nearest" })`,
  );
  await twoFrames(cdp);
  const icon = await pointOf(
    `.device-row[data-device-id="${b.deviceId}"] svg.device-icon, .device-row[data-device-id="${b.deviceId}"]`,
  );
  await dispatchDrag("over", icon);
  const dragMenuCount = (await readMenu(cdp)).count;
  const collapsed = await cdp.evaluate(
    `document.querySelector(".workbench")?.getAttribute("data-collapsed") === "true"`,
  );
  const targetId = await cdp.evaluate(
    `document.querySelector("[data-drop-target]")?.getAttribute("data-device-id") ?? null`,
  );
  await dispatchDrag("leave", icon);
  const afterLeaveCount = (await readMenu(cdp)).count;
  assert.deepEqual([dragMenuCount, collapsed, targetId, afterLeaveCount], [0, true, b.deviceId, 0]);

  await contextMenu(`.peers .pin[data-device-id="${b.deviceId}"]`);
  await publishTransfers([
    record(transferId(90), b, {
      direction: "receive",
      state: { kind: "waiting" },
      pending: {
        files: [{ index: 0, name: "样本.bin", size: "1" }],
        expiresAt: Date.now() + 60_000,
      },
    }),
  ]);
  await until(async () => {
    const open = await cdp.evaluate(`!!document.querySelector("dialog[open]")`);
    return open ? true : undefined;
  }, "receive dialog");
  const modalMenuCount = (await readMenu(cdp)).count;
  await contextMenu(`.peers .pin[data-device-id="${b.deviceId}"]`);
  const blockedOpenCount = (await readMenu(cdp)).count;
  const dialogHasFocus = await cdp.evaluate(`!!document.activeElement?.closest("dialog[open]")`);
  await publishTransfers([]);
  await until(async () => {
    const open = await cdp.evaluate(`!!document.querySelector("dialog[open]")`);
    return open ? undefined : true;
  }, "dialog closed");
  const afterDialogCount = (await readMenu(cdp)).count;
  assert.deepEqual(
    [modalMenuCount, blockedOpenCount, dialogHasFocus, afterDialogCount],
    [0, 0, true, 0],
  );

  const pinSelector = `.peers .pin[data-device-id="${b.deviceId}"]`;
  const pinVisible = await cdp.evaluate(
    `document.querySelector(${JSON.stringify(pinSelector)})?.getClientRects().length ?? 0`,
  );
  const reopen = await contextMenu(pinSelector);
  const reopenMenu = await readMenu(cdp);
  assert.equal(pinVisible, 1);
  assert.deepEqual([reopen.prevented, reopen.missing, reopenMenu.count], [true, false, 1]);
  await keyOnActive("Escape");
  await cdp.evaluate(`document.querySelector(${JSON.stringify(pinSelector)})?.focus()`);
  const keyboardPrevented = await keyOnActive("ContextMenu");
  const keyboardMenu = await readMenu(cdp);
  assert.deepEqual([keyboardPrevented, keyboardMenu.count], [true, 1]);
  await keyOnActive("Escape");

  const collapsedNow = await cdp.evaluate(
    `document.querySelector(".workbench")?.getAttribute("data-collapsed") === "true"`,
  );
  if (collapsedNow) {
    await cdp.evaluate(`document.querySelector('[aria-label="展开设备列表"]')?.click()`);
    await twoFrames(cdp);
  }
}

async function liveActions(ctx) {
  const { cdp, tools, a, b, publishTransfers, contextMenu, keyOnActive, selectRow } = ctx;
  const { readProbe, twoFrames } = tools;
  const peerB = {
    deviceId: b.deviceId,
    displayName: b.displayName,
    platform: b.platform,
  };
  const peerA = {
    deviceId: a.deviceId,
    displayName: a.displayName,
    platform: a.platform,
  };
  await selectRow(b.deviceId);
  await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`);
  const before = await readProbe(cdp);

  const connecting = await (async () => {
    await publishTransfers([record(transferId(1), peerB, { state: { kind: "connecting" } })]);
    return readMenu(cdp);
  })();
  const waiting = await (async () => {
    await publishTransfers([record(transferId(2), peerB, { state: { kind: "waiting" } })]);
    return readMenu(cdp);
  })();
  const sending = await (async () => {
    await publishTransfers([
      record(transferId(3), peerB, { state: { kind: "sending" }, transferredBytes: "42" }),
    ]);
    return readMenu(cdp);
  })();
  const receiving = await (async () => {
    await publishTransfers([
      record(transferId(4), peerB, {
        direction: "receive",
        state: { kind: "receiving" },
        transferredBytes: "42",
      }),
    ]);
    return readMenu(cdp);
  })();
  const both = await (async () => {
    await publishTransfers([
      record(transferId(5), peerB, { state: { kind: "sending" }, transferredBytes: "10" }),
      record(transferId(6), peerB, {
        direction: "receive",
        state: { kind: "receiving" },
        transferredBytes: "10",
      }),
    ]);
    return readMenu(cdp);
  })();
  for (const m of [connecting, waiting, sending, receiving, both]) {
    assert.deepEqual(m.enabled, [...sendActions, "cancel"]);
  }
  assert.deepEqual(
    [connecting, waiting, sending, receiving, both].map((m) => m.labels.cancel),
    ["取消发送", "取消发送", "取消发送", "取消接收", "取消收发"],
  );

  await publishTransfers([
    record(transferId(5), peerB, { state: { kind: "sending" }, transferredBytes: "10" }),
    record(transferId(6), peerB, {
      direction: "receive",
      state: { kind: "receiving" },
      transferredBytes: "10",
    }),
    record(transferId(7), peerB, {
      state: { kind: "failed", reason: "io" },
      endedAt: Date.now(),
    }),
    record(transferId(8), peerA, {
      state: { kind: "failed", reason: "connect" },
      endedAt: Date.now(),
    }),
  ]);
  const mixed = await readMenu(cdp);
  await cdp.evaluate(`document.querySelector('.device-menu [data-action="cancel"]')?.focus()`);
  await twoFrames(cdp);
  await publishTransfers([
    record(transferId(9), peerB, {
      state: { kind: "completed" },
      transferredBytes: "100",
      endedAt: Date.now(),
    }),
    record(transferId(10), peerB, {
      state: { kind: "rejected", reason: "invalid" },
      endedAt: Date.now(),
    }),
  ]);
  const done = await readMenu(cdp);
  assert.equal(done.focus, "send");

  await publishTransfers([
    record(transferId(11), peerB, {
      state: { kind: "failed", reason: "io" },
      endedAt: Date.now(),
    }),
  ]);
  const retryOnly = await readMenu(cdp);
  await cdp.evaluate(`document.querySelector('.device-menu [data-action="send"]')?.focus()`);
  await twoFrames(cdp);
  for (const action of ["text", "clipboard", "retry", "send"]) {
    await keyOnActive("ArrowDown");
    assert.equal((await readMenu(cdp)).focus, action);
  }
  await keyOnActive("ArrowUp");
  assert.equal((await readMenu(cdp)).focus, "retry");

  await cdp.evaluate(`document.querySelector('.device-menu [data-action="cancel"]')?.click()`);
  await twoFrames(cdp);
  await keyOnActive("Escape");
  await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`);
  await keyOnActive("ArrowDown");
  await keyOnActive("Escape");
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${b.deviceId}"]')?.parentElement?.querySelector('button.row-action[aria-label="重新发送"]')?.dispatchEvent(new MouseEvent("contextmenu", { button: 2, bubbles: true, cancelable: true }))`,
  );
  await twoFrames(cdp);

  assert.deepEqual(
    [mixed.enabled, retryOnly.enabled, done.enabled],
    [[...sendActions, "cancel", "retry"], [...sendActions, "retry"], sendActions],
  );
  assert.equal((await readMenu(cdp)).count, 0);
  const probe = await readProbe(cdp);
  assert.deepEqual(
    [probe.transfer.reads.length, probe.sends, probe.cancels, probe.resends],
    [1, [], [], []],
  );
  assert.equal(before.transfer.reads.length, 1);
}

async function pendingActions(ctx) {
  const { cdp, tools, a, b, publishTransfers, contextMenu, keyOnActive, selectRow } = ctx;
  const { readProbe, readTransferSnapshot, twoFrames, until } = tools;
  await publishTransfers([]);
  await selectRow(a.deviceId);
  await cdp.evaluate("window.__discoverySyncProbe.holdNextSend()");
  await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`);
  await keyOnActive("Enter");
  await until(async () => {
    const probe = await readProbe(cdp);
    return probe.sends[0]?.result !== undefined || probe.sends[0]?.error !== undefined
      ? probe
      : undefined;
  }, "held send result");
  await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`);
  const sendHeld = await readMenu(cdp);
  const headerDisabled = await cdp.evaluate(
    `document.querySelector(".radar-header .send-button")?.disabled === true`,
  );
  await cdp.evaluate(`document.querySelector('.device-menu [data-action="send"]')?.click()`);
  await cdp.evaluate(`document.querySelector(".radar-header .send-button")?.click()`);
  await twoFrames(cdp);
  await cdp.evaluate("window.__discoverySyncProbe.releaseSend()");
  await until(async () => {
    const disabled = await cdp.evaluate(
      `document.querySelector(".radar-header .send-button")?.disabled`,
    );
    return disabled === false ? true : undefined;
  }, "send restored");
  const sendAlert = await cdp.evaluate(
    `document.querySelector(".send-error[role=alert]")?.textContent.trim() ?? null`,
  );
  assert.equal(sendAlert, null);

  const d = transferId(21);
  const f = transferId(22);
  const aFail = transferId(23);
  const g = transferId(24);
  const peerB = { deviceId: b.deviceId, displayName: b.displayName, platform: b.platform };
  const peerA = { deviceId: a.deviceId, displayName: a.displayName, platform: a.platform };
  await publishTransfers([
    record(d, peerB, { state: { kind: "rejected", reason: "declined" }, endedAt: Date.now() }),
    record(f, peerB, { state: { kind: "failed", reason: "io" }, endedAt: Date.now() }),
    record(transferId(25), peerB, {
      kind: "text",
      state: { kind: "failed", reason: "io" },
      endedAt: Date.now(),
    }),
    record(aFail, peerA, { state: { kind: "failed", reason: "connect" }, endedAt: Date.now() }),
  ]);
  await cdp.evaluate("window.__discoverySyncProbe.holdNextResend()");
  await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`);
  await keyOnActive("ArrowUp");
  assert.equal((await readMenu(cdp)).focus, "retry");
  await keyOnActive("Enter");
  await until(async () => {
    const probe = await readProbe(cdp);
    return probe.resends.length >= 1 ? probe : undefined;
  }, "first held resend");
  await publishTransfers([
    record(d, peerB, { state: { kind: "rejected", reason: "declined" }, endedAt: Date.now() }),
    record(f, peerB, { state: { kind: "failed", reason: "io" }, endedAt: Date.now() }),
    record(aFail, peerA, { state: { kind: "failed", reason: "connect" }, endedAt: Date.now() }),
    record(g, peerB, { state: { kind: "failed", reason: "storage" }, endedAt: Date.now() }),
  ]);
  await contextMenu(`.device-row[data-device-id="${b.deviceId}"]`);
  const retryHeld = await readMenu(cdp);
  const rowRetryDisabled = await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${b.deviceId}"]')?.parentElement?.querySelector('button.row-action[aria-label="重新发送"]')?.disabled === true`,
  );
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${b.deviceId}"]')?.parentElement?.querySelector('button.row-action[aria-label="重新发送"]')?.click()`,
  );
  await twoFrames(cdp);
  await cdp.evaluate("window.__discoverySyncProbe.releaseResend()");
  await until(async () => {
    const probe = await readProbe(cdp);
    return (probe.resends.length >= 2 && probe.resends[1].result !== undefined) ||
      probe.resends[1]?.error !== undefined
      ? probe
      : undefined;
  }, "second resend reply");
  const probe = await readProbe(cdp);
  const alert = await cdp.evaluate(
    `document.querySelector(".send-error[role=alert]")?.textContent.trim() ?? null`,
  );
  assert.deepEqual(
    [sendHeld.enabled, headerDisabled, retryHeld.enabled, rowRetryDisabled],
    [[], true, sendActions, true],
  );
  assert.deepEqual(
    probe.sends.map((s) => [s.args, s.result]),
    [[{ deviceId: b.deviceId }, null]],
  );
  assert.deepEqual(
    probe.resends.map((s) => s.args),
    [{ transferId: d }, { transferId: f }],
  );
  assert.equal(alert, "该记录无法重新发送（2 笔失败）");
  assert.deepEqual((await readTransferSnapshot(cdp)).records, []);
}

async function textActions({ cdp, tools, a, b, contextMenu, keyOnActive, pointOf, selectRow }) {
  const { twoFrames, until } = tools;
  const calls = () => cdp.evaluate("window.menuProbe.calls");
  const expected = [];
  const focused = (selector) =>
    cdp.evaluate(`document.activeElement.matches(${JSON.stringify(selector)})`);

  for (const [source, target, other] of [
    [".device-row", b, a],
    [".peers .pin", a, b],
  ]) {
    const selector = `${source}[data-device-id="${target.deviceId}"]`;
    await selectRow(other.deviceId);
    await contextMenu(selector);
    const { x, y } = await pointOf('.device-menu [data-action="clipboard"]');
    await cdp.command("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
    await keyOnActive("ArrowDown");
    assert.equal((await readMenu(cdp)).focus, "text");
    assert.deepEqual(await calls(), expected, "opening, hovering and focusing do not read text");
    await keyOnActive("Enter");
    await until(
      () =>
        cdp.evaluate(
          'document.activeElement.matches(".text-editor textarea") && document.activeElement.value === "预填"',
        ),
      "menu editor prefill",
    );
    expected.push(["transfer_read_clipboard", [], null]);
    assert.deepEqual(await calls(), expected);
    await cdp.evaluate('document.querySelector(".text-editor .send-button").click()');
    await until(() => focused(selector), "editor returned focus to menu trigger");
    expected.push(["transfer_send_text", ["deviceId", "text"], target.deviceId]);
    assert.deepEqual(await calls(), expected);

    await selectRow(other.deviceId);
    await contextMenu(selector);
    await cdp.evaluate(`document.querySelector('.device-menu [data-action="clipboard"]').click()`);
    await twoFrames(cdp);
    expected.push(["transfer_send_clipboard", ["deviceId"], target.deviceId]);
    assert.deepEqual(await calls(), expected);
    assert.equal(await focused(selector), true);
    assert.equal((await readMenu(cdp)).count, 0);
    await keyOnActive("ContextMenu");
    const held = await readMenu(cdp);
    assert.deepEqual([held.count, held.enabled], [1, []]);
    await cdp.evaluate(
      'document.querySelectorAll(".device-menu button, .send-wrap button").forEach(b => b.click())',
    );
    await keyOnActive("Enter");
    assert.deepEqual(await calls(), expected, "busy actions do not repeat or start another send");
    await keyOnActive("Escape");
    assert.equal(await focused(selector), true);
    await cdp.evaluate("window.menuProbe.release()");
    await until(
      () => cdp.evaluate('!!document.querySelector(".send-wrap .send-button:enabled")'),
      "direct send restored",
    );
  }
  console.log("Menu text and clipboard actions passed on both same-name devices");
}

async function assertDelivery(fixture, tools) {
  const { peer, cdp, packets, instanceId, listenPorts } = fixture;
  const { readProbe, readTransferSnapshot, twoFrames, until, peerFound, transferPortOf } = tools;
  peer.send("LISTEN");
  const listening = Number(await peer.waitFor("LISTENING", 22_000));
  const port = await transferPortOf(peer.child.pid);
  assert.equal(listening, port);
  listenPorts.set(instanceId, port);
  await peerFound(peer);
  const bPacket = packets
    .map((packet) => JSON.parse(packet.wire))
    .find((wire) => wire.instanceId === instanceId);
  assert.ok(bPacket, "B announcement");
  const b = bPacket.deviceId;
  await until(async () => {
    const present = await cdp.evaluate(
      `!!document.querySelector('.device-row[data-device-id="${b}"]')`,
    );
    return present ? true : undefined;
  }, "page shows B");

  const contextMenu = async (selector) => {
    await cdp.evaluate(`(() => {
      const host = document.querySelector(${JSON.stringify(selector)});
      const target = host?.querySelector("svg") ?? host;
      const box = host.getBoundingClientRect();
      target.dispatchEvent(new MouseEvent("contextmenu", {
        button: 2,
        clientX: box.left + box.width / 2,
        clientY: box.top + box.height / 2,
        bubbles: true,
        cancelable: true,
      }));
    })()`);
    await twoFrames(cdp);
  };
  const keyOnActive = async (key, shiftKey = false) => {
    await cdp.evaluate(`document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", {
      key: ${JSON.stringify(key)},
      shiftKey: ${shiftKey},
      bubbles: true,
      cancelable: true,
    }))`);
    await twoFrames(cdp);
  };

  peer.send("NEXT");
  await contextMenu(`.peers .pin[data-device-id="${b}"]`);
  await cdp.evaluate(`document.querySelector('.device-menu [data-action="send"]')?.click()`);
  const old = await peer.waitFor("PENDING", 22_000);
  peer.send("DECLINE");
  const rejected = await peer.waitFor("REJECTED", 22_000);
  await until(async () => {
    const present = await cdp.evaluate(
      `!!document.querySelector('.device-row[data-device-id="${b}"]')?.parentElement?.querySelector('button.row-action[aria-label="重新发送"]')`,
    );
    return present ? true : undefined;
  }, "B resend button");

  peer.send("NEXT");
  await cdp.evaluate(`document.querySelector('.device-row[data-device-id="${b}"]')?.focus()`);
  await keyOnActive("F10", true);
  await keyOnActive("ArrowUp");
  assert.equal((await readMenu(cdp)).focus, "retry");
  await keyOnActive("Enter");
  const next = await peer.waitFor("PENDING", 22_000);
  peer.send("ACCEPT");
  await peer.waitFor("RECEIVING", 22_000);
  peer.send("DRAIN");
  const received = await peer.waitFor("RECEIVED", 22_000);
  const after = await until(async () => {
    const snapshot = await readTransferSnapshot(cdp);
    return snapshot.records[0]?.state.kind === "completed" ? snapshot : undefined;
  }, "completed snapshot");
  await contextMenu(`.device-row[data-device-id="${b}"]`);
  const completed = await readMenu(cdp);
  const probe = await readProbe(cdp);
  assert.deepEqual(
    probe.sends.map((s) => [s.args, s.result]),
    [[{ deviceId: b }, old]],
  );
  assert.deepEqual(
    probe.resends.map((s) => [s.args, s.result]),
    [[{ transferId: old }, next]],
  );
  assert.notEqual(old, next);
  assert.deepEqual([rejected, received, completed.enabled], [old, next, sendActions]);
  assert.deepEqual(
    after.records.map((r) => [r.transferId, r.peer.deviceId, r.state.kind, r.transferredBytes]),
    [[next, b, "completed", "65539"]],
  );
}

async function assertDuplex(fixture, tools) {
  const { peer, cdp, downloads } = fixture;
  const {
    readProbe,
    readTransferSnapshot,
    twoFrames,
    until,
    startSend,
    startReceive,
    waitCancelEnd,
    waitDownloads,
  } = tools;
  const out = await startSend(fixture, true);
  const inc = await startReceive(fixture, true);
  await until(async () => {
    const open = await cdp.evaluate(`!!document.querySelector("dialog[open]")`);
    return open ? undefined : true;
  }, "confirm dialog gone");
  const rowId = await cdp.evaluate(
    `document.querySelector(".device-row")?.getAttribute("data-device-id")`,
  );
  await cdp.evaluate(`document.querySelector(".device-row")?.focus()`);
  await cdp.evaluate(`document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", {
    key: "ContextMenu",
    bubbles: true,
    cancelable: true,
  }))`);
  await twoFrames(cdp);
  const before = await readMenu(cdp);
  assert.equal(before.count, 1);
  assert.equal(before.labels.cancel, "取消收发");
  assert.deepEqual(before.enabled, [...sendActions, "cancel"]);
  await cdp.evaluate(`document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", {
    key: "ArrowUp",
    bubbles: true,
    cancelable: true,
  }))`);
  await twoFrames(cdp);
  assert.equal((await readMenu(cdp)).focus, "cancel");
  await cdp.evaluate(`document.activeElement?.dispatchEvent(new KeyboardEvent("keydown", {
    key: "Enter",
    bubbles: true,
    cancelable: true,
  }))`);
  await twoFrames(cdp);
  const closed = await readMenu(cdp);
  const ends = new Map();
  for (let i = 0; i < 2; i += 1) {
    const end = await waitCancelEnd(peer);
    ends.set(end.id, end);
  }
  const after = await until(async () => {
    const snapshot = await readTransferSnapshot(cdp);
    const states = [out, inc].map(
      (id) => snapshot.records.find((record) => record.transferId === id)?.state.kind,
    );
    return states.every((kind) => kind === "cancelled") ? snapshot : undefined;
  }, "both cancelled");
  await waitDownloads(downloads, true);
  const probe = await readProbe(cdp);
  assert.equal(closed.count, 0);
  assert.deepEqual(probe.cancels.map((c) => c.transferId).sort(), [out, inc].sort());
  for (const [id, by] of [
    [out, "sender"],
    [inc, "receiver"],
  ]) {
    assert.deepEqual(ends.get(id), { id, by, reason: "user" });
    assert.deepEqual(after.records.find((r) => r.transferId === id).state, {
      kind: "cancelled",
      by: "local",
      reason: "user",
    });
  }
  void rowId;
}
