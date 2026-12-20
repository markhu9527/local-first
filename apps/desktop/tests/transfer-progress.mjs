import assert from "node:assert/strict";

const expectedRingPath =
  "M32,3 H41 A20,20 0 0 1 61,23 V41 A20,20 0 0 1 41,61 H23 A20,20 0 0 1 3,41 V23 A20,20 0 0 1 23,3 Z";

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

let nextTransfer = 1;
const transferId = () => `00000000-0000-4000-8000-${String(nextTransfer++).padStart(12, "0")}`;

function record({
  id = transferId(),
  peer,
  direction = "send",
  state,
  transferredBytes = "0",
  totalBytes = "100",
  startedAt = 1,
  endedAt,
  fileCount = 1,
  acceptedCount = null,
}) {
  return {
    transferId: id,
    direction,
    peer,
    fileCount,
    firstFileName: "样本.bin",
    acceptedCount,
    transferredBytes,
    totalBytes,
    state,
    startedAt,
    ...(endedAt === undefined ? {} : { endedAt }),
  };
}

export async function readDeviceProgress(cdp, deviceId) {
  return cdp.evaluate(`(() => {
    const id = ${JSON.stringify(deviceId)};
    const pin = [...document.querySelectorAll(".peers .pin")].find(
      (node) => node.getAttribute("data-device-id") === id,
    );
    const row = [...document.querySelectorAll(".device-row")].find(
      (node) => node.getAttribute("data-device-id") === id,
    );
    const pinStatus = pin?.querySelector(".pin-status")?.textContent.trim() ?? null;
    const rowStatus = row?.querySelector(".row-status")?.textContent.trim() ?? null;
    const dash = pin?.querySelector(".pin-ring .value")?.getAttribute("stroke-dasharray") ?? null;
    const width = row?.querySelector(".row-bar > span")?.style.width || null;
    const waiting = Boolean(
      pin?.querySelector(".pin-ring .waiting") && row?.querySelector(".row-bar[data-indeterminate]"),
    );
    const badge = pin?.querySelector(".pin-badge.done")
      ? "done"
      : pin?.querySelector(".pin-badge.failed")
        ? "failed"
        : null;
    return {
      pin: pinStatus,
      row: rowStatus,
      dash,
      width,
      waiting,
      badge,
      selected: [pin?.getAttribute("aria-pressed") ?? null, row?.getAttribute("aria-pressed") ?? null],
    };
  })()`);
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

async function readLayout(cdp, deviceId) {
  return cdp.evaluate(`(() => {
    const id = ${JSON.stringify(deviceId)};
    const pin = [...document.querySelectorAll(".peers .pin")].find(
      (node) => node.getAttribute("data-device-id") === id,
    );
    const row = [...document.querySelectorAll(".device-row")].find(
      (node) => node.getAttribute("data-device-id") === id,
    );
    const marker = pin?.querySelector(".pin-marker");
    const ring = pin?.querySelector("svg.pin-ring");
    const path = ring?.querySelector("path");
    const bar = row?.querySelector(".row-bar");
    const badge = pin?.querySelector(".pin-badge.failed");
    const plot = document.querySelector(".radar-plot");
    const markerBox = marker?.getBoundingClientRect();
    const ringBox = ring?.getBoundingClientRect();
    const plotBox = plot?.getBoundingClientRect();
    const rowBox = row?.getBoundingClientRect();
    const barBox = bar?.getBoundingClientRect();
    const compact = matchMedia("(max-width: 500px), (max-height: 470px)").matches;
    return {
      d: path?.getAttribute("d") ?? null,
      ringWidth: ringBox ? Math.round(ringBox.width) : null,
      ringHeight: ringBox ? Math.round(ringBox.height) : null,
      barHeight: barBox ? Math.round(barBox.height) : null,
      centerDeltaX:
        markerBox && ringBox
          ? Math.abs(markerBox.left + markerBox.width / 2 - (ringBox.left + ringBox.width / 2))
          : 99,
      centerDeltaY:
        markerBox && ringBox
          ? Math.abs(markerBox.top + markerBox.height / 2 - (ringBox.top + ringBox.height / 2))
          : 99,
      insidePlot: Boolean(
        ringBox &&
          plotBox &&
          ringBox.left >= plotBox.left - 1 &&
          ringBox.right <= plotBox.right + 1 &&
          ringBox.top >= plotBox.top - 1 &&
          ringBox.bottom <= plotBox.bottom + 1,
      ),
      insideRow: Boolean(
        barBox &&
          rowBox &&
          barBox.left >= rowBox.left - 1 &&
          barBox.right <= rowBox.right + 1 &&
          barBox.bottom <= rowBox.bottom + 1,
      ),
      compact,
      errorBackground: badge ? getComputedStyle(badge).backgroundColor : null,
      dark: document.querySelector("main")?.dataset.theme === "dark",
    };
  })()`);
}

export async function progressFrames({ cdp, discovery, transfers, twoFrames, until }) {
  let discoverySequence = discovery.sequence;
  let transferSequence = transfers.sequence;
  const showPeers = async (peers) => {
    await publishDiscovery(cdp, discovery, ++discoverySequence, peers);
    await twoFrames(cdp);
  };
  const showRecords = async (records) => {
    await publishTransfers(cdp, ++transferSequence, records);
    await twoFrames(cdp);
  };
  const showProgress = async (id, bytes) => {
    await publishProgress(cdp, id, bytes);
    await twoFrames(cdp);
  };
  const readA = () => readDeviceProgress(cdp, deviceA.deviceId);

  await showPeers([deviceA, deviceB]);
  const initiallySelected = await readDeviceProgress(cdp, deviceA.deviceId);
  if (initiallySelected.selected[0] !== "true") {
    await cdp.evaluate(
      `document.querySelector('.peers .pin[data-device-id="${deviceA.deviceId}"]')?.click()`,
    );
    await twoFrames(cdp);
  }

  const sendId = transferId();
  const otherId = transferId();
  const other = record({
    id: otherId,
    peer: deviceB,
    state: { kind: "sending" },
    transferredBytes: "10",
    totalBytes: "100",
  });
  const sending = (bytes) =>
    record({
      id: sendId,
      peer: deviceA,
      state: { kind: "sending" },
      transferredBytes: bytes,
      totalBytes: "100",
    });

  await showRecords([sending("0"), other]);
  const single = [await readA()];
  for (const bytes of ["42", "41", "100"]) {
    await showProgress(sendId, bytes);
    single.push(await readA());
  }
  assert.deepEqual(
    single.map((view) => [view.pin, view.row, view.badge]),
    [0, 42, 42, 100].map((percent) => [`↑ ${percent}%`, `↑ ${percent}%`, null]),
  );

  const receiveId = transferId();
  await showRecords([
    record({
      id: receiveId,
      peer: deviceA,
      direction: "receive",
      state: { kind: "receiving" },
      transferredBytes: "42",
      totalBytes: "100",
    }),
    other,
  ]);
  const receive = await readA();
  assert.deepEqual([receive.pin, receive.row], ["↓ 42%", "↓ 42%"]);

  const outId = transferId();
  const incId = transferId();
  const waitId = transferId();
  const errorId = transferId();
  const out = record({
    id: outId,
    peer: deviceA,
    state: { kind: "sending" },
    transferredBytes: "80",
    totalBytes: "100",
  });
  const inc = record({
    id: incId,
    peer: deviceA,
    direction: "receive",
    state: { kind: "receiving" },
    transferredBytes: "30",
    totalBytes: "300",
    fileCount: 3,
    acceptedCount: 2,
  });
  await showRecords([
    out,
    inc,
    record({
      id: waitId,
      peer: deviceA,
      direction: "receive",
      state: { kind: "waiting" },
    }),
    record({
      id: errorId,
      peer: deviceA,
      state: { kind: "rejected", reason: "declined" },
      endedAt: Date.now(),
    }),
    other,
  ]);

  await cdp.evaluate(`(() => {
    const id = ${JSON.stringify(deviceB.deviceId)};
    const nodes = [
      [...document.querySelectorAll(".peers .pin")].find((node) => node.getAttribute("data-device-id") === id),
      [...document.querySelectorAll(".device-row")].find((node) => node.getAttribute("data-device-id") === id),
    ].filter(Boolean);
    window.__progressMutationsB = 0;
    window.__progressObserverB = new MutationObserver(() => {
      window.__progressMutationsB += 1;
    });
    for (const node of nodes) window.__progressObserverB.observe(node, { subtree: true, childList: true, characterData: true, attributes: true });
  })()`);

  const both = [await readA()];
  await showProgress(outId, "90");
  both.push(await readA());
  await showProgress(incId, "210");
  both.push(await readA());
  await showProgress(incId, "30");
  both.push(await readA());
  const mutationsB = await cdp.evaluate(`(() => {
    window.__progressObserverB?.disconnect();
    const count = window.__progressMutationsB ?? 0;
    delete window.__progressObserverB;
    delete window.__progressMutationsB;
    return count;
  })()`);
  assert.deepEqual(
    both.map((view) => [view.pin, view.row, view.dash, view.width]),
    [27, 30, 75, 75].map((percent) => [
      `⇅ ${percent}%`,
      `⇅ ${percent}%`,
      `${percent} 100`,
      `${percent}%`,
    ]),
  );
  assert.equal(mutationsB, 0);
  assert.deepEqual(both.at(-1).selected, ["true", "true"]);

  const waits = [];
  await showRecords([
    record({ id: transferId(), peer: deviceA, state: { kind: "connecting" } }),
    other,
  ]);
  waits.push(await readA());
  await showRecords([
    record({ id: transferId(), peer: deviceA, state: { kind: "waiting" } }),
    other,
  ]);
  waits.push(await readA());
  await showRecords([
    record({
      id: transferId(),
      peer: deviceA,
      direction: "receive",
      state: { kind: "waiting" },
    }),
    other,
  ]);
  waits.push(await readA());
  assert.deepEqual(
    waits.map((view) => [view.row, view.waiting]),
    [
      ["连接中", true],
      ["等待对方确认", true],
      ["请求发送", true],
    ],
  );

  const rejectedAt = Date.now();
  await showRecords([
    record({
      id: transferId(),
      peer: deviceA,
      state: { kind: "rejected", reason: "declined" },
      endedAt: rejectedAt,
    }),
    other,
  ]);
  const rejected = await readA();
  await new Promise((resolve) => setTimeout(resolve, 5100));
  const after5s = await readA();
  await showRecords([
    record({
      id: transferId(),
      peer: deviceA,
      state: { kind: "rejected", reason: "declined" },
      endedAt: rejectedAt,
    }),
    record({
      id: transferId(),
      peer: deviceA,
      state: { kind: "sending" },
      transferredBytes: "1",
      startedAt: rejectedAt + 1,
    }),
    other,
  ]);
  const newSend = await readA();
  assert.deepEqual([rejected.row, after5s.badge, newSend.badge], ["对方已拒绝", "failed", null]);

  const doneAt = Date.now();
  await showRecords([
    record({
      id: transferId(),
      peer: deviceA,
      direction: "receive",
      state: { kind: "completed" },
      transferredBytes: "100",
      endedAt: doneAt,
    }),
    other,
  ]);
  const done = await readA();
  const expired = await until(
    async () => {
      const view = await readA();
      return view.pin === null && view.row === null ? view : undefined;
    },
    "completed mark expired",
    8000,
  );
  assert.deepEqual(
    [done.row, done.badge, expired.pin, expired.row],
    ["已接收", "done", null, null],
  );

  const localAt = Date.now();
  await showRecords([
    record({
      id: transferId(),
      peer: deviceA,
      state: { kind: "cancelled", by: "local", reason: "user" },
      endedAt: localAt,
    }),
    other,
  ]);
  const local = await readA();
  const after3s = await until(
    async () => {
      const view = await readA();
      return view.row === null ? view : undefined;
    },
    "local cancel expired",
    8000,
  );
  const lateId = transferId();
  await showRecords([other]);
  await showProgress(lateId, "90");
  const removed = await readA();
  assert.deepEqual(
    [local.row, local.badge, after3s.row, removed.pin],
    ["已取消", null, null, null],
  );

  const offlineId = transferId();
  await showRecords([
    record({
      id: offlineId,
      peer: deviceA,
      state: { kind: "sending" },
      transferredBytes: "42",
    }),
    other,
  ]);
  await showPeers([deviceB]);
  const offlinePinCount = await cdp.evaluate(
    `[...document.querySelectorAll(".peers .pin")].filter((node) => node.getAttribute("data-device-id") === ${JSON.stringify(deviceA.deviceId)}).length`,
  );
  const offlineRowCount = await cdp.evaluate(
    `[...document.querySelectorAll(".device-row")].filter((node) => node.getAttribute("data-device-id") === ${JSON.stringify(deviceA.deviceId)}).length`,
  );
  await showProgress(offlineId, "90");
  await showPeers([deviceA, deviceB]);
  const back = await readA();
  assert.deepEqual(
    [offlinePinCount, offlineRowCount, back.pin, back.row],
    [0, 0, "↑ 90%", "↑ 90%"],
  );

  await showRecords([
    record({
      id: transferId(),
      peer: deviceA,
      state: { kind: "sending" },
      transferredBytes: "42",
    }),
    other,
  ]);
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
        const current = await cdp.evaluate(`document.querySelector("main")?.dataset.theme`);
        if (current !== theme) {
          await cdp.evaluate(`document.querySelector(".theme-button")?.click()`);
          await twoFrames(cdp);
        }
        const layout = await readLayout(cdp, deviceA.deviceId);
        assert.equal(layout.d, expectedRingPath);
        assert.deepEqual(
          [layout.ringWidth, layout.ringHeight, layout.barHeight],
          [layout.compact ? 48 : 64, layout.compact ? 48 : 64, 3],
        );
        assert.ok(
          layout.centerDeltaX <= 1 &&
            layout.centerDeltaY <= 1 &&
            layout.insidePlot &&
            layout.insideRow,
        );
      }
    }
    await showRecords([
      record({
        id: transferId(),
        peer: deviceA,
        state: { kind: "failed", reason: "io" },
        endedAt: Date.now(),
      }),
      other,
    ]);
    for (const theme of ["light", "dark"]) {
      const current = await cdp.evaluate(`document.querySelector("main")?.dataset.theme`);
      if (current !== theme) {
        await cdp.evaluate(`document.querySelector(".theme-button")?.click()`);
        await twoFrames(cdp);
      }
      const layout = await readLayout(cdp, deviceA.deviceId);
      assert.equal(layout.errorBackground, layout.dark ? "rgb(255, 175, 162)" : "rgb(159, 50, 40)");
    }
  } finally {
    await cdp.command("Emulation.clearDeviceMetricsOverride");
    const theme = await cdp.evaluate(`document.querySelector("main")?.dataset.theme`);
    if (theme === "dark") {
      await cdp.evaluate(`document.querySelector(".theme-button")?.click()`);
      await twoFrames(cdp);
    }
  }
}
