import assert from "node:assert/strict";
import { setTheme, toggleSettings } from "./ui.mjs";

const sameName = "Windows · K7QD";

function peerId(index) {
  return `${"A".repeat(50)}${"ABCDEFGHI"[index]}A`;
}

function makePeers() {
  return Array.from({ length: 9 }, (_, i) => ({
    deviceId: peerId(i),
    displayName: i < 2 ? sameName : `测试设备 ${i + 1}`,
    platform: "windows",
  }));
}

function detail(phase, point, extra = {}) {
  return {
    phase,
    x: point.x,
    y: point.y,
    fileCount: extra.fileCount ?? 3,
    hasFolder: extra.hasFolder ?? false,
    dropId: extra.dropId ?? null,
  };
}

export async function assertFileDrag(
  { cdp },
  { installProbe, reload, readProbe, readSnapshot, twoFrames, until },
) {
  await cdp.command("Page.enable");
  await cdp.command("Page.addScriptToEvaluateOnNewDocument", {
    source: `(${installProbe.toString()})(false)`,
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

  const peers = makePeers();
  const [a, b, , , , , , , c] = peers;
  let sequence = Math.max(snapshot.sequence, 1_000_000);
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
  const dispatch = async (payload) => {
    await cdp.evaluate(
      `window.dispatchEvent(new CustomEvent("file-drag", { detail: ${JSON.stringify(payload)} }))`,
    );
    await twoFrames(cdp);
  };
  const pointOf = (selector) =>
    cdp.evaluate(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
      const box = el.getBoundingClientRect();
      return { x: box.left + box.width / 2, y: box.top + box.height / 2 };
    })()`);
  const dragState = () =>
    cdp.evaluate(`(() => {
      const workbench = document.querySelector(".workbench");
      const hint = document.querySelector(".drop-hint");
      const tip = document.querySelector(".drop-tip");
      const plot = document.querySelector(".radar-plot");
      const local = document.querySelector(".local .pin-marker");
      const markers = [...document.querySelectorAll(".peers .pin-marker")];
      const rows = [...document.querySelectorAll(".device-row")];
      const targetPin = document.querySelector(".peers .pin[data-drop-target]");
      const targetRow = document.querySelector(".device-row[data-drop-target]");
      const selected = document.querySelector(".device-row[aria-pressed=true], .peers .pin[aria-pressed=true]");
      const rowHint = targetRow?.querySelector(".row-status, .drop-row-hint")?.textContent.trim();
      const marker = targetPin?.querySelector(".pin-marker");
      const transform = marker ? getComputedStyle(marker).transform : "none";
      const scale = transform === "none" ? 1 : new DOMMatrix(transform).a;
      return {
        drag: workbench?.getAttribute("data-drag") ?? null,
        hint: hint?.textContent.trim() ?? null,
        hintCount: document.querySelectorAll(".drop-hint").length,
        tip: tip?.textContent.trim() ?? null,
        rowHint: rowHint ?? null,
        targetCount: document.querySelectorAll("[data-drop-target]").length,
        pinTarget: targetPin?.getAttribute("data-device-id") ?? null,
        rowTarget: targetRow?.getAttribute("data-device-id") ?? null,
        selected: selected?.getAttribute("data-device-id") ?? null,
        plotBg: plot ? getComputedStyle(plot).backgroundColor : null,
        localBorder: local ? getComputedStyle(local).borderStyle : null,
        markerBorders: markers.map((node) => getComputedStyle(node).borderStyle),
        rowBorders: rows.map((node) => getComputedStyle(node).borderStyle),
        pinOpacity: markers[0] ? getComputedStyle(markers[0].closest(".pin")).opacity : null,
        rowOpacity: rows[0] ? getComputedStyle(rows[0]).opacity : null,
        markerScale: scale,
        hintIgnoresPointer: hint ? getComputedStyle(hint).pointerEvents === "none" : false,
        tipIgnoresPointer: tip ? getComputedStyle(tip).pointerEvents === "none" : false,
        collapsed: workbench?.getAttribute("data-collapsed") === "true",
        alert: document.querySelector(".send-error[role=alert]")?.textContent.trim() ?? null,
      };
    })()`);
  const restoreChrome = async () => {
    const collapsed = await cdp.evaluate(
      `document.querySelector(".workbench")?.getAttribute("data-collapsed") === "true"`,
    );
    if (collapsed) {
      await cdp.evaluate(`document.querySelector('[aria-label="展开设备列表"]')?.click()`);
      await twoFrames(cdp);
    }
    const page = await cdp.evaluate(
      `document.querySelector(".radar-pages")?.textContent ?? "1 / 1"`,
    );
    if (!String(page).trim().startsWith("1")) {
      await cdp.evaluate(`document.querySelector('[aria-label="上一页"]')?.click()`);
      await twoFrames(cdp);
    }
  };
  const waitDrops = (count) =>
    until(async () => {
      const probe = await readProbe(cdp);
      return probe.drops.length >= count &&
        probe.drops
          .slice(0, count)
          .every((item) => item.result !== undefined || item.error !== undefined)
        ? probe
        : undefined;
    }, `${count} drop commands`);

  await publish(peers);
  const already = await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${a.deviceId}"]')?.getAttribute("aria-pressed")`,
  );
  if (already !== "true") {
    await cdp.evaluate(
      `document.querySelector('.device-row[data-device-id="${a.deviceId}"]')?.click()`,
    );
    await twoFrames(cdp);
  }

  const plot = await cdp.evaluate(`(() => {
    const box = document.querySelector(".radar-plot").getBoundingClientRect();
    return { x: box.left + 12, y: box.top + 12, before: getComputedStyle(document.querySelector(".radar-plot")).backgroundColor };
  })()`);
  const beforeHover = await dragState();
  await toggleSettings(cdp, true);
  await dispatch(detail("enter", plot));
  assert.equal((await dragState()).drag, null);
  await dispatch(detail("drop", plot, { dropId: 50 }));
  await toggleSettings(cdp, false);
  assert.equal((await dragState()).alert, null);
  assert.equal((await readProbe(cdp)).drops.length, 0);

  await dispatch(detail("enter", plot));
  await dispatch(detail("over", { x: plot.x + 1, y: plot.y + 1 }));
  const entered = await dragState();
  assert.equal(entered.hint, "拖到设备上发送 3 个文件");
  const plotChanged = entered.plotBg !== plot.before && entered.plotBg !== beforeHover.plotBg;
  const allPeerMarkersAndRowsDashed =
    entered.markerBorders.length > 0 &&
    entered.markerBorders.every((style) => style === "dashed") &&
    entered.rowBorders.every((style) => style === "dashed");
  const localUnchanged = entered.localBorder === beforeHover.localBorder;
  assert.equal(plotChanged && allPeerMarkersAndRowsDashed && localUnchanged, true);

  const bPin = await pointOf(`.peers .pin[data-device-id="${b.deviceId}"] .pin-marker svg`);
  assert.ok(bPin, "b pin svg");
  await dispatch(detail("over", bPin));
  const hovered = await dragState();
  const pinTarget = hovered.pinTarget;
  const rowTarget = hovered.rowTarget;
  const selected = hovered.selected;
  assert.deepEqual([pinTarget, rowTarget, selected], [b.deviceId, b.deviceId, a.deviceId]);
  assert.equal(hovered.tip, "松开发送给 Windows · K7QD");
  assert.equal(hovered.rowHint, "松开发送 3 个文件");
  assert.ok(hovered.markerScale > 1 && hovered.hintIgnoresPointer && hovered.tipIgnoresPointer);
  assert.equal((await readProbe(cdp)).drops.length, 0);

  const aPin = await pointOf(`.peers .pin[data-device-id="${a.deviceId}"] .pin-marker svg`);
  assert.ok(aPin, "a pin svg");
  await dispatch(detail("enter", bPin));
  await dispatch(detail("over", bPin));
  await dispatch(detail("drop", aPin, { dropId: 41 }));
  await waitDrops(1);

  await dispatch(detail("enter", bPin));
  const bRow = await pointOf(`.device-row[data-device-id="${b.deviceId}"] .device-name`);
  assert.ok(bRow, "b row name");
  await dispatch(detail("over", bRow));
  await dispatch(detail("drop", bRow, { dropId: 42 }));
  await waitDrops(2);

  await cdp.evaluate(`document.querySelector('[aria-label="收起设备列表"]')?.click()`);
  await twoFrames(cdp);
  const blank = { x: plot.x + 2, y: plot.y + 2 };
  await dispatch(detail("enter", blank));
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${c.deviceId}"]')?.scrollIntoView({ block: "nearest" })`,
  );
  await twoFrames(cdp);
  const cIcon = await pointOf(
    `.device-row[data-device-id="${c.deviceId}"] svg.device-icon, .device-row[data-device-id="${c.deviceId}"]`,
  );
  assert.ok(cIcon, "c compact icon");
  await dispatch(detail("over", cIcon));
  const compact = await dragState();
  const compactIconVisible = await cdp.evaluate(`(() => {
    const icon = document.querySelector('.device-row[data-device-id="${c.deviceId}"] svg.device-icon');
    return !!icon?.getClientRects().length;
  })()`);
  const radarTarget = compact.pinTarget;
  const stillCollapsed = compact.collapsed;
  assert.deepEqual([compactIconVisible, radarTarget, stillCollapsed], [true, c.deviceId, true]);
  await dispatch(detail("drop", cIcon, { dropId: 43 }));
  const probe = await waitDrops(3);
  assert.deepEqual(
    probe.drops.map((d) => d.args),
    [
      { dropId: 41, deviceId: a.deviceId },
      { dropId: 42, deviceId: b.deviceId },
      { dropId: 43, deviceId: c.deviceId },
    ],
  );
  assert.ok(probe.drops.every((d) => d.error?.code === "staleDrop"));
  const alert = (await dragState()).alert;
  assert.equal(alert, "拖放已失效，请重新拖入文件");
  assert.deepEqual(
    [probe.dragActive, probe.dragNative, probe.transfer.reads.length, probe.sends.length],
    [1, 0, 1, 0],
  );

  const before = (await readProbe(cdp)).drops.length;
  const cleared = async () => {
    const state = await dragState();
    assert.deepEqual([state.drag, state.targetCount, state.hintCount], [null, 0, 0]);
  };
  const noSend = async () => {
    assert.equal((await readProbe(cdp)).drops.length, before);
    assert.deepEqual(await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')"), {
      sequence: 0,
      records: [],
    });
  };

  await restoreChrome();
  await publish(peers);
  const folderPoint =
    (await pointOf(`.peers .pin[data-device-id="${b.deviceId}"] .pin-marker svg`)) ?? bPin;
  await dispatch(detail("enter", folderPoint, { hasFolder: true }));
  await dispatch(detail("over", folderPoint, { hasFolder: true }));
  const folder = await dragState();
  assert.equal(folder.hint, "暂不支持发送文件夹，请只拖入文件");
  assert.deepEqual([folder.pinOpacity, folder.rowOpacity, folder.targetCount], ["0.45", "0.45", 0]);
  await dispatch(detail("drop", folderPoint, { hasFolder: true, dropId: 51 }));
  await cleared();
  await noSend();

  await restoreChrome();
  await dispatch(detail("enter", folderPoint));
  await dispatch(detail("over", folderPoint));
  await dispatch(detail("leave", folderPoint));
  await cleared();
  await noSend();

  await restoreChrome();
  const localPoint = await pointOf(".local .pin-marker");
  await dispatch(detail("enter", localPoint));
  await dispatch(detail("drop", localPoint, { dropId: 52 }));
  assert.equal((await dragState()).alert, "请把文件拖到设备上");
  await cleared();
  await noSend();

  await restoreChrome();
  const headerPoint = await pointOf(".radar-header");
  await dispatch(detail("enter", headerPoint));
  await dispatch(detail("drop", headerPoint, { dropId: 53 }));
  assert.equal((await dragState()).alert, "请把文件拖到设备上");
  await cleared();
  await noSend();

  const hitAt = (point) =>
    cdp.evaluate(`(() => {
      const hit = document.elementFromPoint(${point.x}, ${point.y});
      return hit?.closest("[data-device-id]")?.getAttribute("data-device-id") ?? null;
    })()`);
  const listMetrics = () =>
    cdp.evaluate(`(() => {
      const list = document.querySelector("#sidebar-devices");
      return {
        scrollTop: list?.scrollTop ?? null,
        scrollHeight: list?.scrollHeight ?? null,
        clientHeight: list?.clientHeight ?? null,
      };
    })()`);

  await restoreChrome();
  await cdp.command("Emulation.setDeviceMetricsOverride", {
    width: 800,
    height: 900,
    deviceScaleFactor: 1,
    mobile: false,
  });
  await twoFrames(cdp);
  await publish(peers);
  const lastPoint = await pointOf(`.device-row[data-device-id="${c.deviceId}"]`);
  assert.ok(lastPoint, "last device row");
  const beforeMetrics = await listMetrics();
  assert.equal(beforeMetrics.scrollHeight <= beforeMetrics.clientHeight, true);
  assert.equal(await hitAt(lastPoint), c.deviceId);
  await publish(peers.slice(0, 8));
  const afterMetrics = await listMetrics();
  assert.equal(afterMetrics.scrollTop, 0);
  assert.equal(await hitAt(lastPoint), null);
  await dispatch(detail("enter", lastPoint));
  await dispatch(detail("drop", lastPoint, { dropId: 54 }));
  assert.equal((await dragState()).alert, "请把文件拖到设备上");
  await cleared();
  await noSend();
  await cdp.command("Emulation.clearDeviceMetricsOverride");
  await twoFrames(cdp);

  await restoreChrome();
  await publish(peers);
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${c.deviceId}"]')?.scrollIntoView({ block: "nearest" })`,
  );
  await twoFrames(cdp);
  const vanishedPoint = await pointOf(`.device-row[data-device-id="${c.deviceId}"]`);
  assert.equal(await hitAt(vanishedPoint), c.deviceId);
  await dispatch(detail("enter", vanishedPoint));
  await dispatch(detail("over", vanishedPoint));
  await publish(peers.slice(0, 8));
  const slidId = await hitAt(vanishedPoint);
  assert.ok(slidId && slidId !== c.deviceId, "removed row slot is occupied after scroll rebound");
  const beforeVanish = (await readProbe(cdp)).drops.length;
  await dispatch(detail("drop", vanishedPoint, { dropId: 56 }));
  assert.equal((await dragState()).alert, "请把文件拖到设备上");
  assert.equal((await readProbe(cdp)).drops.length, beforeVanish);
  await noSend();

  await restoreChrome();
  await publish(peers);
  await cdp.evaluate(`(() => {
    document.querySelector("#t06-drop-dialog")?.remove();
    const dialog = document.createElement("dialog");
    dialog.id = "t06-drop-dialog";
    dialog.setAttribute("open", "");
    document.body.append(dialog);
  })()`);
  await dispatch(detail("enter", folderPoint));
  await dispatch(detail("drop", folderPoint, { dropId: 55 }));
  await cleared();
  await noSend();
  await cdp.evaluate(`document.querySelector("#t06-drop-dialog")?.remove()`);

  await restoreChrome();
  await publish(peers);
  await cdp.evaluate(
    `document.querySelector('.device-row[data-device-id="${c.deviceId}"]')?.scrollIntoView({ block: "nearest" })`,
  );
  await twoFrames(cdp);
  const vanishAgain = await pointOf(`.device-row[data-device-id="${c.deviceId}"]`);
  await dispatch(detail("enter", vanishAgain));
  await dispatch(detail("over", vanishAgain));
  await publish(peers.slice(0, 8));
  const movedId = await hitAt(vanishAgain);
  assert.ok(movedId && movedId !== c.deviceId);
  const movedPoint = await pointOf(`.device-row[data-device-id="${movedId}"]`);
  const beforeMove = (await readProbe(cdp)).drops.length;
  await dispatch(detail("enter", movedPoint));
  await dispatch(detail("over", movedPoint));
  await dispatch(detail("drop", movedPoint, { dropId: 57 }));
  const moved = await until(async () => {
    const probe = await readProbe(cdp);
    return probe.drops.length === beforeMove + 1 &&
      (probe.drops.at(-1).result !== undefined || probe.drops.at(-1).error !== undefined)
      ? probe
      : undefined;
  }, "intentional move drop");
  assert.deepEqual(moved.drops.at(-1).args, { dropId: 57, deviceId: movedId });

  const viewports = [
    [800, 540],
    [320, 400],
  ];
  try {
    for (const [width, height] of viewports) {
      await cdp.command("Emulation.setDeviceMetricsOverride", {
        width,
        height,
        deviceScaleFactor: 1,
        mobile: false,
      });
      await twoFrames(cdp);
      for (const theme of ["light", "dark"]) {
        await setTheme(cdp, theme);
        await restoreChrome();
        await publish(peers);
        const hover = await pointOf(`.peers .pin[data-device-id="${b.deviceId}"] .pin-marker svg`);
        await dispatch(detail("enter", hover));
        await dispatch(detail("over", hover));
        const layout = await cdp.evaluate(`(() => {
          const hint = document.querySelector(".drop-hint");
          const tip = [...document.querySelectorAll(".drop-tip, .drop-recipient")].find(el => el.getClientRects().length);
          const plot = document.querySelector(".radar-plot");
          const pin = document.querySelector(".peers .pin[data-drop-target]");
          const hintBox = hint.getBoundingClientRect();
          const tipBox = tip.getBoundingClientRect();
          const plotBox = plot.getBoundingClientRect();
          const inside = (box, outer) =>
            box.left >= outer.left - 1 &&
            box.right <= outer.right + 1 &&
            box.top >= outer.top - 1 &&
            box.bottom <= outer.bottom + 1;
          const hit = document.elementFromPoint(hintBox.left + hintBox.width / 2, hintBox.top + hintBox.height / 2);
          return {
            hintInside: inside(hintBox, plotBox) || inside(hintBox, document.documentElement.getBoundingClientRect()),
            tipInside: inside(tipBox, plotBox) && tipBox.width > 0,
            noHorizontalOverflow:
              document.documentElement.scrollWidth <= document.documentElement.clientWidth + 1 &&
              document.body.scrollWidth <= document.body.clientWidth + 1,
            hitThroughHint: !!hit?.closest("[data-device-id]") || getComputedStyle(hint).pointerEvents === "none",
            target: pin?.getAttribute("data-device-id"),
          };
        })()`);
        assert.ok(
          layout.hintInside &&
            layout.tipInside &&
            layout.noHorizontalOverflow &&
            layout.hitThroughHint,
          `${width}x${height} ${theme} drop layout`,
        );
        await dispatch(detail("leave", hover));
      }
    }
  } finally {
    await cdp.command("Emulation.clearDeviceMetricsOverride");
    await setTheme(cdp, "light");
  }
}
