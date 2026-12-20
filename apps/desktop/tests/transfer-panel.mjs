import assert from "node:assert/strict";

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
      text: panel?.querySelector(".empty")?.textContent.trim() ?? "",
      clearDisabled: panel?.querySelector("[data-act=clear-ended]")?.disabled ?? null,
      active: groups.find((group) => group.name === "进行中")?.ids ?? [],
      ended: groups.find((group) => group.name === "已结束")?.ids ?? [],
      rows,
      alert: panel?.querySelector("[role=alert]")?.textContent.trim() ?? "",
    };
  })()`);
}

async function openPanel(cdp, twoFrames) {
  const open = await cdp.evaluate(
    `document.querySelector(".transfers-button")?.getAttribute("aria-expanded") === "true"`,
  );
  if (!open) {
    await cdp.evaluate(`document.querySelector(".transfers-button")?.click()`);
    await twoFrames(cdp);
  }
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
  const empty = await readPanel(cdp);
  assert.deepEqual(
    [empty.text, empty.clearDisabled, empty.count, empty.dash],
    ["暂无传输", true, null, null],
  );

  let sequence = 1_000_000;
  await publishDiscovery(cdp, discovery, ++sequence, [deviceA, deviceB]);
  const list = panelList();
  await publishTransfers(cdp, ++sequence, list);
  await twoFrames(cdp);
  const first = await readPanel(cdp);
  const doneStatus = first.rows.find((row) => row.id === ids.done)?.status;
  assert.deepEqual([first.count, first.dash], [4, "27 100"]);
  assert.deepEqual(
    [first.active, first.ended],
    [
      [ids.c, ids.wait, ids.inc, ids.out],
      [ids.done, ids.error],
    ],
  );
  assert.equal(doneStatus, "已送达 2/3 个文件");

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
    [aRows, aPins, offlineRow.peer, offlineRow.amount, offlineRow.width],
    [0, 0, "来自 同名设备", "210 B / 300 B", "70%"],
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
    return rate && rate !== "—" ? rate : undefined;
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
  const many = Array.from({ length: 30 }, (_, index) =>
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
  await publishTransfers(cdp, ++sequence, many);
  const original = await cdp.evaluate(`({
    width: window.innerWidth,
    height: window.innerHeight,
    theme: document.querySelector(".app")?.getAttribute("data-theme"),
  })`);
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
      await twoFrames(cdp);
      for (const theme of ["light", "dark"]) {
        const current = await cdp.evaluate(`document.querySelector(".app")?.dataset.theme`);
        if (current !== theme) {
          await cdp.evaluate(`document.querySelector(".theme-button")?.click()`);
          await twoFrames(cdp);
        }
        await openPanel(cdp, twoFrames);
        const layout = await cdp.evaluate(`(() => {
          const panel = document.querySelector(".transfer-panel");
          const header = document.querySelector(".titlebar");
          const body = panel?.querySelector(".transfer-panel-body");
          const footer = panel?.querySelector("footer");
          const box = panel?.getBoundingClientRect();
          const headerBox = header?.getBoundingClientRect();
          const footerBox = footer?.getBoundingClientRect();
          return {
            left: box?.left ?? -1,
            right: box?.right ?? 0,
            bottom: box?.bottom ?? 0,
            headerFits: !!headerBox && headerBox.right <= ${width} + 1 && headerBox.height === 40,
            scroll: !!body && body.scrollHeight > body.clientHeight,
            footerVisible: !!footerBox && footerBox.bottom <= ${height} + 1 && footerBox.height > 0,
          };
        })()`);
        assert.ok(
          layout.left >= 7 && layout.right <= width - 7 && layout.bottom <= height - 7,
          JSON.stringify({ width, height, theme, layout }),
        );
        assert.ok(
          layout.headerFits && layout.scroll && layout.footerVisible,
          JSON.stringify({ width, height, theme, layout }),
        );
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
    focus: document.activeElement?.textContent?.includes("传输") ? "传输" : document.activeElement?.className,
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
    [false, deviceB.deviceId, "传输", null],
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

export async function assertPanel(fixture, tools, scenario) {
  if (scenario === "ui") {
    await panelFrames(fixture, tools);
    await panelFocusAndBounds(fixture, tools);
    return;
  }
  throw new Error(`unknown panel scenario: ${scenario}`);
}
