import assert from "node:assert/strict";
import { readFile, readdir } from "node:fs/promises";
import { join } from "node:path";

const deviceA = {
  deviceId: "A".repeat(52),
  displayName: "同名设备",
  platform: "windows",
};
const deviceB = {
  deviceId: `${"A".repeat(51)}Q`,
  displayName: "同名设备",
  platform: "windows",
};

const ids = {
  out: "00000000-0000-4000-8000-000000000001",
  inc: "00000000-0000-4000-8000-000000000002",
  wait: "00000000-0000-4000-8000-000000000003",
  error: "00000000-0000-4000-8000-000000000004",
  done: "00000000-0000-4000-8000-000000000005",
  c: "00000000-0000-4000-8000-000000000006",
  rate: "00000000-0000-4000-8000-000000000007",
};

function record({
  id,
  peer,
  direction = "send",
  state,
  transferredBytes = "0",
  totalBytes = "100",
  startedAt = 1,
  endedAt,
  fileCount = 1,
  acceptedCount = null,
  firstFileName = "样本.bin",
  pending,
}) {
  return {
    transferId: id,
    direction,
    peer,
    fileCount,
    firstFileName,
    acceptedCount,
    transferredBytes,
    totalBytes,
    state,
    startedAt,
    ...(endedAt === undefined ? {} : { endedAt }),
    ...(pending === undefined ? {} : { pending }),
  };
}

function panelList() {
  return [
    record({
      id: ids.out,
      peer: deviceA,
      state: { kind: "sending" },
      transferredBytes: "80",
      totalBytes: "100",
      startedAt: 1,
    }),
    record({
      id: ids.inc,
      peer: deviceA,
      direction: "receive",
      state: { kind: "receiving" },
      transferredBytes: "30",
      totalBytes: "300",
      startedAt: 2,
      fileCount: 3,
      acceptedCount: 2,
    }),
    record({
      id: ids.wait,
      peer: deviceA,
      direction: "receive",
      state: { kind: "waiting" },
      transferredBytes: "0",
      startedAt: 2,
    }),
    record({
      id: ids.error,
      peer: deviceA,
      state: { kind: "rejected", reason: "declined" },
      startedAt: 1,
      endedAt: 10000,
    }),
    record({
      id: ids.done,
      peer: deviceA,
      state: { kind: "completed" },
      transferredBytes: "100",
      startedAt: 1,
      endedAt: 10000,
      fileCount: 3,
      acceptedCount: 2,
    }),
    record({
      id: ids.c,
      peer: deviceB,
      state: { kind: "connecting" },
      transferredBytes: "0",
      startedAt: 3,
    }),
  ];
}

async function publishDiscovery(cdp, discovery, sequence, peers) {
  const next = { ...discovery, sequence, peers };
  await cdp.evaluate(
    `window.dispatchEvent(new CustomEvent("discovery-changed", {detail: ${JSON.stringify(next)}}))`,
  );
}

async function publishTransfers(cdp, sequence, records) {
  await cdp.evaluate(
    `window.dispatchEvent(new CustomEvent("transfers-changed", {detail: ${JSON.stringify({
      sequence,
      records,
    })}}))`,
  );
}

async function publishProgress(cdp, id, transferredBytes) {
  await cdp.evaluate(
    `window.dispatchEvent(new CustomEvent("transfer-progress", {detail: ${JSON.stringify({
      transferId: id,
      transferredBytes,
    })}}))`,
  );
}

async function readPanel(cdp) {
  return cdp.evaluate(`(() => {
    const button = document.querySelector(".transfers-button");
    const panel = document.querySelector(".transfer-panel");
    const groups = [...(panel?.querySelectorAll("[data-group]") ?? [])].map((group) => ({
      name: group.getAttribute("data-group"),
      ids: [...group.querySelectorAll("[data-transfer-id]")].map((row) =>
        row.getAttribute("data-transfer-id"),
      ),
    }));
    const rows = [...(panel?.querySelectorAll("[data-transfer-id]") ?? [])].map((row) => ({
      id: row.getAttribute("data-transfer-id"),
      title: row.querySelector(".t-title")?.textContent.trim() ?? "",
      direction: row.querySelector(".dir")?.getAttribute("aria-label"),
      peer: row.querySelector(".t-peer")?.textContent.trim() ?? "",
      status: row.querySelector(".t-status")?.textContent.trim() ?? "",
      amount: row.querySelector(".t-amount")?.textContent.trim() ?? "",
      rate: row.querySelector(".t-rate")?.textContent.trim() ?? "",
      width: row.querySelector(".t-bar > span")?.style.width || "",
    }));
    return {
      open: button?.getAttribute("aria-expanded") === "true",
      count: button?.querySelector(".badge-count")
        ? Number(button.querySelector(".badge-count").textContent)
        : null,
      dash: button?.querySelector(".mini-ring .value")?.getAttribute("stroke-dasharray") ?? null,
      text: panel?.querySelector(".empty") ? panel.textContent.trim() : "",
      headings: [...(panel?.querySelectorAll("h3") ?? [])].map((node) => node.textContent),
      clearDisabled: panel?.querySelector("[data-act=clear-ended]")?.disabled ?? null,
      active: groups.find((group) => group.name === "进行中")?.ids ?? [],
      ended: groups.find((group) => group.name === "已结束")?.ids ?? [],
      rows,
      alert: panel?.querySelector("[role=alert]")?.textContent.trim() ?? "",
    };
  })()`);
}

async function openPanel(cdp, twoFrames) {
  const point = await cdp.evaluate(`(() => {
    const button = document.querySelector(".transfers-button");
    if (button.getAttribute("aria-expanded") === "true") return null;
    const { x, y, width, height } = button.getBoundingClientRect();
    return { x: x + width / 2, y: y + height / 2 };
  })()`);
  if (!point) return;
  for (const type of ["mousePressed", "mouseReleased"]) {
    await cdp.command("Input.dispatchMouseEvent", {
      type,
      ...point,
      button: "left",
      clickCount: 1,
    });
  }
  await twoFrames(cdp);
}

async function assertPanelLayout(cdp, { scrollable, canClear }) {
  const layout = await cdp.evaluate(`(() => {
    const panel = document.querySelector(".transfer-panel");
    const body = panel.querySelector(".transfer-panel-body");
    const clear = panel.querySelector("[data-act=clear-ended]");
    const header = document.querySelector(".titlebar").getBoundingClientRect();
    const close = document.querySelector(".window-close").getBoundingClientRect();
    const hit = (element) => {
      const { x, y, width, height } = element.getBoundingClientRect();
      return element.contains(document.elementFromPoint(x + width / 2, y + height / 2));
    };
    return {
      width: innerWidth,
      height: innerHeight,
      theme: document.querySelector(".app").dataset.theme,
      box: panel.getBoundingClientRect().toJSON(),
      headerFits: header.height === 40 && close.right <= innerWidth + 1,
      bodyHeight: body.clientHeight,
      bodyVisible: hit(body),
      rowsFit: body.scrollWidth <= body.clientWidth &&
        [...body.querySelectorAll(".t-peer")].every((peer) => peer.scrollWidth <= peer.clientWidth),
      clearVisible: !!clear && hit(clear) && clear.title === clear.getAttribute("aria-label") &&
        !!clear.querySelector("svg"),
      scroll: body.scrollHeight > body.clientHeight,
    };
  })()`);
  const { box, width, height } = layout;
  const detail = JSON.stringify(layout);
  assert.ok(box.left >= 7 && box.right <= width - 7 && box.bottom <= height - 7, detail);
  assert.ok(Math.abs(box.width - Math.min(340, width - 16)) < 1, detail);
  assert.ok(layout.headerFits && layout.bodyHeight > 0 && layout.bodyVisible, detail);
  assert.ok(layout.rowsFit, detail);
  assert.equal(layout.clearVisible, canClear, detail);
  assert.equal(layout.scroll, scrollable, detail);
}

async function panelFrames(fixture, tools) {
  const { cdp } = fixture;
  const { installProbe, reload, readProbe, readSnapshot, twoFrames, until } = tools;
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
  });
  let timeOrigin = await cdp.evaluate("performance.timeOrigin");
  timeOrigin = await reload(cdp, timeOrigin);
  const discovery = await until(async () => {
    const current = await readSnapshot(cdp);
    return current?.status?.kind === "running" ? current : undefined;
  }, "discovery running");
  await until(async () => {
    const probe = await readProbe(cdp);
    return probe?.transfer?.reads?.length === 1 ? probe : undefined;
  }, "first transfer snapshot");

  await openPanel(cdp, twoFrames);
  await assertPanelLayout(cdp, { scrollable: false, canClear: false });
  const empty = await readPanel(cdp);
  assert.deepEqual(
    [empty.text, empty.clearDisabled, empty.count, empty.dash],
    ["暂无传输", null, null, null],
  );

  let sequence = 1_000_000;
  await publishDiscovery(cdp, discovery, ++sequence, [deviceA, deviceB]);
  const list = panelList();
  await publishTransfers(cdp, ++sequence, list);
  await twoFrames(cdp);
  const first = await readPanel(cdp);
  const done = first.rows.find((row) => row.id === ids.done);
  assert.deepEqual(first.headings, ["进行中", "已结束"]);
  assert.deepEqual([first.count, first.dash], [4, "27 100"]);
  assert.deepEqual(
    [first.active, first.ended],
    [
      [ids.c, ids.wait, ids.inc, ids.out],
      [ids.done, ids.error],
    ],
  );
  assert.deepEqual(
    [done.direction, done.status, done.amount],
    ["发送", "已送达 2/3 个文件", "100 B"],
  );

  await cdp.evaluate(`document.querySelector(".transfers-button")?.click()`);
  await twoFrames(cdp);
  await publishProgress(cdp, ids.out, "90");
  await twoFrames(cdp);
  await openPanel(cdp, twoFrames);
  const reopened = await readPanel(cdp);

  await publishDiscovery(cdp, discovery, ++sequence, [deviceB]);
  await publishProgress(cdp, ids.inc, "210");
  await publishProgress(cdp, ids.inc, "30");
  await twoFrames(cdp);
  const offline = await readPanel(cdp);
  const offlineRow = offline.rows.find((row) => row.id === ids.inc);
  const aRows = await cdp.evaluate(
    `[...document.querySelectorAll(".device-row")].filter((node) => node.getAttribute("data-device-id") === ${JSON.stringify(deviceA.deviceId)}).length`,
  );
  const aPins = await cdp.evaluate(
    `[...document.querySelectorAll(".peers .pin")].filter((node) => node.getAttribute("data-device-id") === ${JSON.stringify(deviceA.deviceId)}).length`,
  );
  assert.deepEqual(
    [first.count, first.dash, reopened.dash, offline.dash],
    [4, "27 100", "30 100", "75 100"],
  );
  assert.deepEqual(
    [
      aRows,
      aPins,
      offlineRow.direction,
      offlineRow.peer,
      offlineRow.status,
      offlineRow.amount,
      offlineRow.width,
    ],
    [0, 0, "接收", "同名设备", "70%", "210 B / 300 B", "70%"],
  );

  await publishTransfers(cdp, ++sequence, [
    record({
      id: ids.rate,
      peer: deviceB,
      state: { kind: "sending" },
      transferredBytes: "0",
      totalBytes: "10000",
      startedAt: 4,
    }),
  ]);
  await twoFrames(cdp);
  await new Promise((resolve) => setTimeout(resolve, 300));
  await publishProgress(cdp, ids.rate, "1024");
  const positiveRate = await until(async () => {
    const rate = (await readPanel(cdp)).rows.find((row) => row.id === ids.rate)?.rate;
    return rate || undefined;
  }, "positive rate");
  assert.ok(positiveRate.endsWith("/s") && positiveRate !== "0 B/s");
  const stalledRate = await until(
    async () => {
      const rate = (await readPanel(cdp)).rows.find((row) => row.id === ids.rate)?.rate;
      return rate === "0 B/s" ? rate : undefined;
    },
    "stalled rate",
    4000,
  );
  assert.equal(stalledRate, "0 B/s");

  const probe = await readProbe(cdp);
  assert.deepEqual(
    [probe.transfer.active, probe.transfer.reads.length, probe.transfer.nativeListens],
    [[1, 1], 1, 0],
  );

  await publishTransfers(cdp, ++sequence, [
    record({
      id: ids.wait,
      peer: deviceB,
      direction: "receive",
      state: { kind: "waiting" },
      startedAt: 2,
    }),
  ]);
  await twoFrames(cdp);
  const waitingOnly = await readPanel(cdp);
  assert.deepEqual([waitingOnly.count, waitingOnly.dash], [1, null]);
  assert.deepEqual(
    [waitingOnly.headings, waitingOnly.clearDisabled, waitingOnly.rows[0].amount],
    [[], null, "100 B"],
  );

  await publishTransfers(cdp, ++sequence, [
    record({
      id: ids.error,
      peer: deviceA,
      state: { kind: "rejected", reason: "declined" },
      startedAt: 1,
      endedAt: 10000,
    }),
  ]);
  await twoFrames(cdp);
  const endedOnly = await readPanel(cdp);
  assert.deepEqual([endedOnly.count, endedOnly.dash], [null, null]);
  assert.deepEqual([endedOnly.headings, endedOnly.clearDisabled], [[], false]);

  await cdp.evaluate(
    `document.querySelector('[data-transfer-id="${ids.error}"] button[data-act=dismiss]')?.click()`,
  );
  await until(async () => {
    const panel = await readPanel(cdp);
    return panel.alert === "该记录无法移除" ? panel : undefined;
  }, "dismiss denied");
  await cdp.evaluate(`document.querySelector("[data-act=clear-ended]")?.click()`);
  await until(async () => {
    const current = await readProbe(cdp);
    return current.dismisses?.length === 2 ? current : undefined;
  }, "dismiss commands");
  assert.deepEqual((await readProbe(cdp)).dismisses, [{ transferId: ids.error }, {}]);
}

async function panelFocusAndBounds(fixture, tools) {
  const { cdp } = fixture;
  const { readSnapshot, twoFrames, until } = tools;
  const discovery = await readSnapshot(cdp);
  let sequence = 2_000_000;
  await publishDiscovery(cdp, discovery, ++sequence, [deviceA, deviceB]);
  const longName = "这是一段用来检查省略的超长中文文件名称样本.bin";
  const many = Array.from({ length: 29 }, (_, index) =>
    record({
      id: `00000000-0000-4000-8000-${String(index + 20).padStart(12, "0")}`,
      peer: index % 2 ? deviceA : deviceB,
      state: { kind: index < 4 ? "sending" : "completed" },
      transferredBytes: index < 4 ? "40" : "100",
      startedAt: index + 1,
      endedAt: index < 4 ? undefined : 20000 + index,
      firstFileName: longName,
      fileCount: 2,
    }),
  );
  many.push(
    record({
      id: ids.error,
      peer: deviceA,
      direction: "receive",
      state: { kind: "failed", reason: "peerStorage" },
      transferredBytes: "910000000000",
      totalBytes: "1014000000000",
      endedAt: 21000,
      firstFileName: longName,
    }),
  );
  await publishTransfers(cdp, ++sequence, many);
  const original = await cdp.evaluate(`({
    width: window.innerWidth,
    height: window.innerHeight,
    theme: document.querySelector(".app")?.getAttribute("data-theme"),
  })`);
  try {
    for (const [width, height] of [
      [800, 540],
      [540, 400],
      [320, 400],
    ]) {
      await cdp.command("Emulation.setDeviceMetricsOverride", {
        width,
        height,
        deviceScaleFactor: 1,
        mobile: false,
      });
      await twoFrames(cdp);
      for (const theme of ["light", "dark"]) {
        const current = await cdp.evaluate(`document.querySelector(".app")?.dataset.theme`);
        if (current !== theme) {
          await cdp.evaluate(`document.querySelector(".theme-button")?.click()`);
          await twoFrames(cdp);
        }
        await openPanel(cdp, twoFrames);
        await assertPanelLayout(cdp, { scrollable: true, canClear: true });
      }
    }
  } finally {
    await cdp.command("Emulation.clearDeviceMetricsOverride");
    const theme = await cdp.evaluate(`document.querySelector(".app")?.dataset.theme`);
    if (original.theme && theme !== original.theme) {
      await cdp.evaluate(`document.querySelector(".theme-button")?.click()`);
      await twoFrames(cdp);
    }
  }

  await publishDiscovery(cdp, discovery, ++sequence, [deviceA, deviceB]);
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${deviceB.deviceId}"]')?.click()`,
  );
  await twoFrames(cdp);
  await openPanel(cdp, twoFrames);
  await cdp.evaluate(
    `document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))`,
  );
  await twoFrames(cdp);
  const afterEsc = await cdp.evaluate(`({
    open: document.querySelector(".transfers-button")?.getAttribute("aria-expanded") === "true",
    selected: document.querySelector('.device-row[aria-pressed="true"]')?.getAttribute("data-device-id") ?? null,
    focus: document.activeElement === document.querySelector(".transfers-button"),
  })`);
  await cdp.evaluate(
    `document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))`,
  );
  await twoFrames(cdp);
  const secondEsc = await cdp.evaluate(`({
    selected: document.querySelector('.device-row[aria-pressed="true"]')?.getAttribute("data-device-id") ?? null,
  })`);
  assert.deepEqual(
    [afterEsc.open, afterEsc.selected, afterEsc.focus, secondEsc.selected],
    [false, deviceB.deviceId, true, null],
  );

  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${deviceB.deviceId}"]')?.click()`,
  );
  await openPanel(cdp, twoFrames);
  const themeBefore = await cdp.evaluate(`document.querySelector(".app")?.dataset.theme`);
  await cdp.evaluate(`document.querySelector(".theme-button")?.click()`);
  await twoFrames(cdp);
  const outside = await readPanel(cdp);
  const themeChanged =
    (await cdp.evaluate(`document.querySelector(".app")?.dataset.theme`)) !== themeBefore;
  await openPanel(cdp, twoFrames);
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${deviceB.deviceId}"]')?.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true }))`,
  );
  await twoFrames(cdp);
  const right = await readPanel(cdp);
  await openPanel(cdp, twoFrames);
  await cdp.evaluate(
    `document.dispatchEvent(new KeyboardEvent("keydown", { key: "F10", shiftKey: true, bubbles: true }))`,
  );
  await twoFrames(cdp);
  const key = await readPanel(cdp);
  await openPanel(cdp, twoFrames);
  await cdp.evaluate(
    `window.dispatchEvent(new CustomEvent("file-drag", { detail: { phase: "enter", x: 10, y: 10, fileCount: 1, hasFolder: false, dropId: null } }))`,
  );
  await twoFrames(cdp);
  const drag = await readPanel(cdp);
  assert.deepEqual(
    [outside.open, themeChanged, right.open, key.open, drag.open],
    [false, true, false, false, false],
  );

  await openPanel(cdp, twoFrames);
  await publishTransfers(cdp, ++sequence, [
    record({
      id: ids.wait,
      peer: deviceB,
      direction: "receive",
      state: { kind: "waiting" },
      pending: {
        files: [{ index: 0, name: "样本.bin", size: "42" }],
        expiresAt: Date.now() + 60_000,
      },
    }),
  ]);
  const modal = await until(async () => {
    const panel = await readPanel(cdp);
    const dialog = await cdp.evaluate(`({
      open: !!document.querySelector("dialog[open]"),
      focus: document.querySelector("dialog[open]")?.contains(document.activeElement) ?? false,
    })`);
    return dialog.open ? { panel, dialog } : undefined;
  }, "receive dialog");
  assert.deepEqual(
    [modal.panel.open, modal.dialog.focus, (await readPanel(cdp)).open],
    [false, true, false],
  );
}

async function panelUiActions(fixture, tools) {
  const { cdp } = fixture;
  const { readSnapshot, readProbe, twoFrames, until } = tools;
  const discovery = await readSnapshot(cdp);
  let sequence = 3_000_000;
  await publishDiscovery(cdp, discovery, ++sequence, [deviceA, deviceB]);
  const aReceived = "00000000-0000-4000-8000-000000000031";
  const bReceived = "00000000-0000-4000-8000-000000000032";
  const invalid = "00000000-0000-4000-8000-000000000033";
  const inbound = "00000000-0000-4000-8000-000000000034";
  await publishTransfers(cdp, ++sequence, [
    record({
      id: aReceived,
      peer: deviceA,
      direction: "receive",
      state: { kind: "completed" },
      transferredBytes: "10",
      startedAt: 10,
      endedAt: Date.now(),
    }),
    record({
      id: bReceived,
      peer: deviceB,
      direction: "receive",
      state: { kind: "completed" },
      transferredBytes: "10",
      startedAt: 11,
      endedAt: Date.now(),
    }),
    record({
      id: invalid,
      peer: deviceA,
      state: { kind: "rejected", reason: "invalid" },
      startedAt: 12,
      endedAt: Date.now(),
    }),
  ]);
  await twoFrames(cdp);
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${deviceB.deviceId}"]')?.click()`,
  );
  await twoFrames(cdp);
  await cdp.evaluate(
    `document.querySelector('.device-list > li:has(.device-row[data-device-id="${deviceB.deviceId}"]) button[aria-label="在文件夹中显示"]')?.click()`,
  );
  const uiError = await until(async () => {
    const text = await cdp.evaluate(
      `document.querySelector(".send-error, [role=alert]")?.textContent.trim()`,
    );
    return text || undefined;
  }, "sidebar reveal denied");
  const uiProbe = await readProbe(cdp);
  assert.deepEqual(
    [uiProbe.reveals, uiError],
    [[{ transferId: bReceived }], "该记录无法在文件夹中显示"],
  );

  await openPanel(cdp, twoFrames);
  const invalidActions = await cdp.evaluate(
    `[...document.querySelectorAll('[data-transfer-id="${invalid}"] button[data-act]')].map((button) => button.getAttribute("data-act"))`,
  );
  await publishTransfers(cdp, ++sequence, [
    record({
      id: inbound,
      peer: deviceB,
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
  }, "inbound waiting dialog");
  const inboundActions = await cdp.evaluate(
    `[...document.querySelectorAll('[data-transfer-id="${inbound}"] button[data-act]')].map((button) => button.getAttribute("data-act"))`,
  );
  assert.deepEqual([invalidActions, inboundActions], [["dismiss"], []]);
}

async function preparePanel(fixture, tools, interceptReveal = false) {
  const { cdp } = fixture;
  const { installProbe, reload, readProbe, readSnapshot, until } = tools;
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false, undefined, ${interceptReveal})`,
  });
  let timeOrigin = await cdp.evaluate("performance.timeOrigin");
  timeOrigin = await reload(cdp, timeOrigin);
  await until(async () => {
    const current = await readSnapshot(cdp);
    return current?.status?.kind === "running" ? current : undefined;
  }, "discovery running");
  await until(async () => {
    const probe = await readProbe(cdp);
    return probe?.transfer?.reads?.length === 1 ? probe : undefined;
  }, "first transfer snapshot");
  return timeOrigin;
}

async function panelDuplex(fixture, tools) {
  const { cdp, downloads } = fixture;
  const {
    twoFrames,
    until,
    readSnapshot,
    readProbe,
    startSend,
    startReceive,
    waitCancelEnd,
    waitDownloads,
    readTransferSnapshot,
  } = tools;
  await preparePanel(fixture, tools);
  const discovery = await readSnapshot(cdp);
  const out = await startSend(fixture, true);
  const inc = await startReceive(fixture, true);
  const originalName = (await readTransferSnapshot(cdp)).records.find(
    (record) => record.transferId === out,
  )?.peer.displayName;
  await publishDiscovery(cdp, discovery, 4_000_001, []);
  await twoFrames(cdp);
  await openPanel(cdp, twoFrames);
  const offline = await readPanel(cdp);
  const peerName = offline.rows.find((row) => row.id === out)?.peer;
  await cdp.evaluate("window.__discoverySyncProbe.holdNextCancel()");
  await cdp.evaluate(
    `document.querySelector('[data-transfer-id="${out}"] button[data-act=cancel]')?.click()`,
  );
  await cdp.evaluate(
    `document.querySelector('[data-transfer-id="${out}"] button[data-act=cancel]')?.click()`,
  );
  await until(async () => {
    const disabled = await cdp.evaluate(
      `document.querySelector('[data-transfer-id="${out}"] button[data-act=cancel]')?.disabled === true`,
    );
    return disabled ? true : undefined;
  }, "cancel held");
  await cdp.evaluate("window.__discoverySyncProbe.releaseCancel()");
  await until(async () => {
    const record = (await readTransferSnapshot(cdp)).records.find(
      (entry) => entry.transferId === out,
    );
    return record?.state.kind === "cancelled" ? record : undefined;
  }, "outgoing cancelled");
  const outEnd = await waitCancelEnd(fixture.peer);
  await openPanel(cdp, twoFrames);
  await cdp.evaluate(`document.querySelector("[data-act=clear-ended]")?.click()`);
  const remaining = await until(async () => {
    const record = (await readTransferSnapshot(cdp)).records.find(
      (entry) => entry.transferId === inc,
    );
    return record?.state.kind === "receiving" ? record : undefined;
  }, "incoming still receiving");
  const afterClear = await readPanel(cdp);
  await cdp.evaluate(
    `document.querySelector('[data-transfer-id="${inc}"] button[data-act=cancel]')?.click()`,
  );
  const incEnd = await waitCancelEnd(fixture.peer);
  const incStatus = await until(
    async () => {
      const panel = await readPanel(cdp);
      const status = panel.rows.find((row) => row.id === inc)?.status;
      return status === "已取消" ? status : undefined;
    },
    "incoming cancelled status",
    15_000,
  );
  await waitDownloads(downloads, true);
  const probe = await readProbe(cdp);
  assert.deepEqual([offline.count, peerName, afterClear.active], [2, originalName, [inc]]);
  assert.deepEqual(
    [outEnd, incEnd],
    [
      { id: out, by: "sender", reason: "user" },
      { id: inc, by: "receiver", reason: "user" },
    ],
  );
  assert.deepEqual(probe.cancels, [{ transferId: out }, { transferId: inc }]);
  assert.deepEqual(probe.dismisses, [{}]);
  assert.deepEqual([remaining.state.kind, incStatus], ["receiving", "已取消"]);
}

async function panelResend(fixture, tools) {
  const { peer, cdp, packets, instanceId, listenPorts } = fixture;
  const { twoFrames, until, readProbe, readTransferSnapshot, peerFound, transferPortOf, reload } =
    tools;
  let timeOrigin = await preparePanel(fixture, tools);
  peer.send("LISTEN");
  const listening = Number(await peer.waitFor("LISTENING", 22_000));
  const peerPort = await transferPortOf(peer.child.pid);
  assert.equal(listening, peerPort);
  listenPorts.set(instanceId, peerPort);
  await peerFound(peer);
  const bPacket = packets.find((packet) => JSON.parse(packet.wire).instanceId === instanceId);
  assert.ok(bPacket, "B announcement");
  async function rejectOne() {
    peer.send("NEXT");
    await cdp.evaluate(`document.querySelector(".radar-header .send-button")?.click()`);
    const pending = await peer.waitFor("PENDING", 22_000);
    peer.send("DECLINE");
    const rejected = await peer.waitFor("REJECTED", 22_000);
    assert.equal(pending, rejected);
    await until(async () => {
      const record = (await readTransferSnapshot(cdp)).records.find(
        (entry) => entry.transferId === pending,
      );
      return record?.state.kind === "rejected" ? record : undefined;
    }, "rejected record");
    return pending;
  }
  const dismissed = await rejectOne();
  await openPanel(cdp, twoFrames);
  await cdp.evaluate(
    `document.querySelector('[data-transfer-id="${dismissed}"] button[data-act=dismiss]')?.click()`,
  );
  await until(async () => {
    const records = (await readTransferSnapshot(cdp)).records;
    return records.every((record) => record.transferId !== dismissed) ? true : undefined;
  }, "dismissed rejected");
  const failedAfterDismiss = await cdp.evaluate(
    `document.querySelector(".pin-badge.failed, .row-status[data-tone=danger]") !== null`,
  );
  const keep = await rejectOne();
  const old = await rejectOne();
  peer.send("NEXT");
  await openPanel(cdp, twoFrames);
  await cdp.evaluate(
    `document.querySelector('[data-transfer-id="${old}"] button[data-act=retry]')?.click()`,
  );
  const next = await peer.waitFor("PENDING", 22_000);
  peer.send("ACCEPT");
  await peer.waitFor("RECEIVING", 22_000);
  peer.send("DRAIN");
  const received = await peer.waitFor("RECEIVED", 22_000);
  const sent = await until(async () => {
    const record = (await readTransferSnapshot(cdp)).records.find(
      (entry) => entry.transferId === next,
    );
    return record?.state.kind === "completed" ? record : undefined;
  }, "resent completed");
  const beforeRemove = await readTransferSnapshot(cdp);
  await openPanel(cdp, twoFrames);
  await cdp.evaluate(
    `document.querySelector('[data-transfer-id="${next}"] button[data-act=dismiss]')?.click()`,
  );
  await until(async () => {
    const records = (await readTransferSnapshot(cdp)).records;
    return records.length === 1 && records[0].transferId === keep ? records : undefined;
  }, "removed completed");
  const probe = await readProbe(cdp);
  timeOrigin = await reload(cdp, timeOrigin);
  await until(async () => {
    const probe = await readProbe(cdp);
    return probe?.transfer?.reads?.length === 1 ? probe : undefined;
  }, "reload transfer snapshot");
  await openPanel(cdp, twoFrames);
  const afterReload = {
    ended: (await readPanel(cdp)).ended,
    failed: await cdp.evaluate(
      `document.querySelector(".pin-badge.failed, .row-status[data-tone=danger]") !== null`,
    ),
  };
  await openPanel(cdp, twoFrames);
  await cdp.evaluate(`document.querySelector("[data-act=clear-ended]")?.click()`);
  await until(async () => {
    const records = (await readTransferSnapshot(cdp)).records;
    return records.length === 0 ? true : undefined;
  }, "cleared ended");
  timeOrigin = await reload(cdp, timeOrigin);
  const cleared = await readTransferSnapshot(cdp);
  assert.equal(failedAfterDismiss, false);
  assert.deepEqual(
    probe.resends.map((entry) => entry.args),
    [{ transferId: old }],
  );
  assert.notEqual(next, old);
  assert.deepEqual(
    beforeRemove.records.map((record) => record.transferId),
    [keep, next],
  );
  assert.deepEqual(
    [received, sent.transferredBytes, sent.state.kind],
    [next, "65539", "completed"],
  );
  assert.deepEqual([afterReload.ended, afterReload.failed, cleared.records], [[keep], false, []]);
}

async function panelReceive(fixture, tools) {
  const { peer, cdp, packets, downloads, instanceId } = fixture;
  const { twoFrames, until, readProbe, readTransferSnapshot, peerFound } = tools;
  await preparePanel(fixture, tools, true);
  peer.send("GO");
  await peerFound(peer);
  const bPacket = await until(
    () => packets.find((packet) => JSON.parse(packet.wire).instanceId === instanceId),
    "B announcement",
  );
  const b = JSON.parse(bPacket.wire);
  await until(async () => {
    const snapshot = await tools.readSnapshot(cdp);
    return snapshot.peers?.some((entry) => entry.deviceId === b.deviceId) ? snapshot : undefined;
  }, "A sees B");
  peer.send("OFFER_FILES");
  await until(async () => {
    const open = await cdp.evaluate(`!!document.querySelector("dialog[open]")`);
    return open ? true : undefined;
  }, "receive dialog");
  await cdp.evaluate(`document.querySelectorAll(".receive-file input")[0]?.click()`);
  await cdp.evaluate(
    `[...document.querySelectorAll("button")].find((entry) => entry.textContent.trim().startsWith("接收"))?.click()`,
  );
  await peer.waitFor("FILE_RESULTS", 22_000);
  const got = await until(async () => {
    const record = (await readTransferSnapshot(cdp)).records.find(
      (entry) => entry.state.kind === "completed",
    );
    return record ?? undefined;
  }, "partial receive completed");
  await cdp.evaluate(
    `document.querySelector('.device-list button[aria-label="在文件夹中显示"]')?.click()`,
  );
  const sidebarError = await until(async () => {
    const text = await cdp.evaluate(
      `document.querySelector("[role=alert], .send-error")?.textContent.trim()`,
    );
    return text || undefined;
  }, "sidebar moved error");
  await openPanel(cdp, twoFrames);
  const title = (await readPanel(cdp)).rows.find((row) => row.id === got.transferId)?.title;
  await cdp.evaluate(
    `document.querySelector('[data-transfer-id="${got.transferId}"] button[data-act=reveal]')?.click()`,
  );
  const panelError = await until(async () => {
    const text = (await readPanel(cdp)).alert;
    return text || undefined;
  }, "panel moved error");
  await new Promise((resolve) => setTimeout(resolve, 5600));
  const expiryState = await cdp.evaluate(`({
    present: document.querySelector('.device-list button[aria-label="在文件夹中显示"]') !== null,
    status: document.querySelector(".device-row .row-status")?.textContent.trim() ?? null,
    now: Date.now(),
  })`);
  const expiryRecord = (await readTransferSnapshot(cdp)).records[0];
  const expiredSidebar = expiryState.present;
  if (expiredSidebar) {
    throw new Error(
      `sidebar reveal still present: ${JSON.stringify({
        ...expiryState,
        endedAt: expiryRecord?.endedAt ?? null,
      })}`,
    );
  }
  await openPanel(cdp, twoFrames);
  const panelReveal = await cdp.evaluate(
    `document.querySelector('[data-transfer-id="${got.transferId}"] button[data-act=reveal]') !== null`,
  );
  await cdp.evaluate(
    `document.querySelector('[data-transfer-id="${got.transferId}"] button[data-act=dismiss]')?.click()`,
  );
  await until(async () => {
    const records = (await readTransferSnapshot(cdp)).records;
    return records.length === 0 ? true : undefined;
  }, "removed receive");
  const probe = await readProbe(cdp);
  assert.deepEqual(
    [got.fileCount, got.acceptedCount, got.totalBytes, got.firstFileName],
    [3, 2, "3", "CON.txt"],
  );
  assert.equal(title, "CON.txt 等 2 个文件");
  assert.deepEqual(probe.reveals, [{ transferId: got.transferId }, { transferId: got.transferId }]);
  assert.deepEqual([sidebarError, panelError], ["文件已被移走或删除", "文件已被移走或删除"]);
  assert.deepEqual([expiredSidebar, panelReveal], [false, true]);
  assert.deepEqual(await readFile(join(downloads, "_CON.txt")), Buffer.alloc(0));
  assert.deepEqual(await readFile(join(downloads, "图_片___.txt")), Buffer.from([0, 255, 1]));
  assert.equal((await readdir(downloads)).includes("样本 (2).bin"), false);
}

export async function assertPanel(fixture, tools, scenario) {
  if (scenario === "ui") {
    await panelFrames(fixture, tools);
    await panelFocusAndBounds(fixture, tools);
    await panelUiActions(fixture, tools);
    return;
  }
  if (scenario === "duplex") {
    await panelDuplex(fixture, tools);
    return;
  }
  if (scenario === "resend") {
    await panelResend(fixture, tools);
    return;
  }
  if (scenario === "receive") {
    await panelReceive(fixture, tools);
    return;
  }
  throw new Error(`unknown panel scenario: ${scenario}`);
}
