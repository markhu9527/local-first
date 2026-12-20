import { isTauri } from "@tauri-apps/api/core";
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import {
  type DeviceInfo,
  type DiscoverySnapshot,
  type Platform,
  readDiscovery,
  retryDiscovery,
  subscribeDiscovery,
} from "@/discovery";
import { DeviceMenu, type DeviceMenuTarget } from "@/device-menu";
import { deviceMenuItems } from "@/device-menu-model";
import { useFileDrag } from "@/file-drag";
import type { PeerProgress, PeerSummary } from "@/peer-progress";
import {
  cancelActionsByPeer,
  cancelTransfers,
  canReveal,
  pendingReceives,
  pickAndSend,
  retryIdsByPeer,
  retryTransfers,
  revealTransfer,
  transferStatus,
  type TransferRecord,
} from "@/transfer";
import "./file-drag.css";

const statusLabels = {
  starting: "正在启动发现服务",
  running: "发现中",
  failed: "发现失败",
};

const pinsPerPage = 8;

type DeviceView = {
  snapshot?: DiscoverySnapshot;
  readError?: string;
  selectedId?: string;
  page: number;
};

function onlinePeers(snapshot?: DiscoverySnapshot) {
  return snapshot?.status.kind === "running" ? snapshot.peers : [];
}

function updateView(current: DeviceView, snapshot: DiscoverySnapshot): DeviceView {
  if (current.snapshot && current.snapshot.sequence >= snapshot.sequence) return current;

  const peers = onlinePeers(snapshot);
  // 列表从空变为有设备时选中第一台。后续更新按设备 ID 保留选择或取消选择。
  const selectedId = onlinePeers(current.snapshot).length ? current.selectedId : peers[0]?.deviceId;
  const index = peers.findIndex((peer) => peer.deviceId === selectedId);
  const lastPage = Math.max(0, Math.ceil(peers.length / pinsPerPage) - 1);
  return {
    snapshot,
    selectedId: index >= 0 ? selectedId : undefined,
    page: index >= 0 ? Math.floor(index / pinsPerPage) : Math.min(current.page, lastPage),
  };
}

const platforms: Record<Platform, { label: string; path: string }> = {
  windows: {
    label: "Windows",
    path: "M2 5 22 2v20L2 19ZM2 12h20M10.5 4v16",
  },
  macos: {
    label: "macOS",
    path: "M6 2h12q4 0 4 4v12q0 4-4 4H6q-4 0-4-4V6q0-4 4-4ZM14 2c-2 3-3 6-3 10h3c-1 4-1 7 0 10M7 8v2M18 8v2M7 15q5 4 10 0",
  },
  linux: {
    label: "Linux",
    path: "M6 18c-4 0-3-4 0-8 1-1 0-8 6-8s5 7 6 8c3 4 4 8 0 8M6 18q0-5 3-7m6 0q3 2 3 7M10 7h.1M14 7h.1M10 10l2 1 2-1M3 21l3-3 3 3h6l3-3 3 3",
  },
  android: {
    label: "Android",
    path: "M2 18a10 10 0 0 1 20 0ZM7 9 4 4m13 5 3-5M7.5 13.5v.5m9-.5v.5",
  },
  ios: {
    label: "iOS",
    path: "M8 2h8a3 3 0 0 1 3 3v14a3 3 0 0 1-3 3H8a3 3 0 0 1-3-3V5a3 3 0 0 1 3-3ZM10 5h4m-4 14h4",
  },
  unknown: {
    label: "未知设备",
    path: "M22 12a10 10 0 1 1-20 0 10 10 0 1 1 20 0ZM9 9a3 3 0 1 1 4 3c-1 .4-1 1-1 2m0 3v.1",
  },
};

function DeviceIcon({ platform }: { platform: Platform }): React.JSX.Element {
  return (
    <svg
      className="device-icon"
      data-platform={platform}
      aria-hidden="true"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d={platforms[platform].path} />
    </svg>
  );
}

const ringPath =
  "M32,3 H41 A20,20 0 0 1 61,23 V41 A20,20 0 0 1 41,61 H23 A20,20 0 0 1 3,41 V23 A20,20 0 0 1 23,3 Z";

function summaryText(summary: PeerSummary) {
  if (summary.kind === "moving") return `${summary.arrow} ${summary.percent}%`;
  return transferStatus(summary.record);
}

function summaryTone(summary: PeerSummary) {
  if (summary.kind === "error") return "danger";
  if (summary.kind === "local" || summary.kind === "waiting") return "muted";
  return undefined;
}

export function PinMarker({
  platform,
  summary,
}: {
  platform: Platform;
  summary?: PeerSummary;
}): React.JSX.Element {
  const moving = summary?.kind === "moving" ? summary : undefined;
  const waiting = summary?.kind === "waiting";
  const done = summary?.kind === "done";
  return (
    <span className="pin-marker">
      {summary && summary.kind !== "local" && summary.kind !== "error" && (
        <svg className="pin-ring" viewBox="0 0 64 64" aria-hidden="true">
          {waiting ? (
            <path className="waiting" d={ringPath} pathLength="100" />
          ) : (
            <>
              <path className="track" d={ringPath} pathLength="100" />
              {(done || (moving && moving.percent > 0)) && (
                <path
                  className="value"
                  d={ringPath}
                  pathLength="100"
                  strokeDasharray={`${done ? 100 : moving?.percent} 100`}
                />
              )}
            </>
          )}
        </svg>
      )}
      <DeviceIcon platform={platform} />
      {done && (
        <span className="pin-badge done" aria-hidden="true">
          ✓
        </span>
      )}
      {summary?.kind === "error" && (
        <span className="pin-badge failed" aria-hidden="true">
          !
        </span>
      )}
    </span>
  );
}

type PeerButtonProps = {
  peer: DeviceInfo;
  selected: boolean;
  pin?: boolean;
  progress: PeerProgress;
  dropCount?: number;
  onClick: () => void;
  onOpenMenu: (target: DeviceMenuTarget) => void;
  keyboardMenu: { current: HTMLButtonElement | null };
};

function RevealAction({
  progress,
  deviceId,
  onError,
}: {
  progress: PeerProgress;
  deviceId: string;
  onError: (message?: string) => void;
}): React.JSX.Element | null {
  const summary = usePeerSummary(progress, deviceId);
  const pending = useRef(false);
  if (summary?.kind !== "done" || !canReveal(summary.record)) return null;
  const transferId = summary.record.transferId;
  return (
    <button
      className="row-action"
      type="button"
      title="在文件夹中显示"
      aria-label="在文件夹中显示"
      onClick={() => {
        if (pending.current) return;
        pending.current = true;
        onError(undefined);
        revealTransfer(transferId)
          .catch((error) => onError(String(error)))
          .finally(() => {
            pending.current = false;
          });
      }}
    >
      ▤
    </button>
  );
}

function usePeerSummary(progress: PeerProgress, deviceId: string) {
  const subscribe = useCallback(
    (notify: () => void) => progress.subscribe(deviceId, notify),
    [progress, deviceId],
  );
  return useSyncExternalStore(
    subscribe,
    () => progress.get(deviceId),
    () => progress.get(deviceId),
  );
}

function PeerButton({
  peer,
  selected,
  pin,
  progress,
  dropCount,
  onClick,
  onOpenMenu,
  keyboardMenu,
}: PeerButtonProps) {
  const summary = usePeerSummary(progress, peer.deviceId);
  const status = summary ? summaryText(summary) : undefined;
  const tone = summary ? summaryTone(summary) : undefined;
  const dropHint = dropCount ? `松开发送 ${dropCount} 个文件` : undefined;
  return (
    <button
      type="button"
      className={pin ? "pin" : "device-row"}
      data-device-id={peer.deviceId}
      data-drop-target={dropCount ? "" : undefined}
      aria-pressed={selected}
      aria-haspopup="menu"
      aria-description={`${platforms[peer.platform].label}，在线`}
      title={peer.displayName}
      onClick={onClick}
      onContextMenu={(event) => {
        event.preventDefault();
        if (keyboardMenu.current === event.currentTarget && event.button !== 2) return;
        onOpenMenu({
          deviceId: peer.deviceId,
          trigger: event.currentTarget,
          point: { x: event.clientX, y: event.clientY },
        });
      }}
      onKeyDown={(event) => {
        if (event.repeat) return;
        if ((event.shiftKey && event.key === "F10") || event.key === "ContextMenu") {
          event.preventDefault();
          onOpenMenu({ deviceId: peer.deviceId, trigger: event.currentTarget });
        }
      }}
    >
      {pin && dropCount ? <span className="drop-tip">松开发送给 {peer.displayName}</span> : null}
      {pin ? (
        <PinMarker platform={peer.platform} summary={summary} />
      ) : (
        <DeviceIcon platform={peer.platform} />
      )}
      {pin ? (
        <>
          <span className="device-name">{peer.displayName}</span>
          {status && (
            <span className="pin-status" data-tone={tone} title={status}>
              {status}
            </span>
          )}
        </>
      ) : (
        <span className="row-text">
          <span className="device-name">{peer.displayName}</span>
          {(dropHint || status) && (
            <span
              className="row-status"
              data-kind={
                dropHint
                  ? undefined
                  : summary && summary.kind !== "moving"
                    ? summary.record.state.kind
                    : "sending"
              }
              data-tone={dropHint ? undefined : tone}
            >
              {dropHint ?? status}
            </span>
          )}
        </span>
      )}
      {!pin && summary && (summary.kind === "moving" || summary.kind === "waiting") && (
        <span className="row-bar" data-indeterminate={summary.kind === "waiting" ? "" : undefined}>
          <span style={summary.kind === "moving" ? { width: `${summary.percent}%` } : undefined} />
        </span>
      )}
    </button>
  );
}

function useDeviceView() {
  const [view, setView] = useState<DeviceView>({ page: 0 });
  const [retryError, setRetryError] = useState<string>();
  const [retrying, setRetrying] = useState(false);
  const retryPending = useRef(false);

  const acceptSnapshot = useCallback((next: DiscoverySnapshot) => {
    setView((current) => updateView(current, next));
    setRetryError(undefined);
  }, []);

  const handleReadError = useCallback((error: unknown) => {
    const readError = isTauri() ? String(error) : "请在 Local First 桌面应用中查看局域网设备。";
    // 首次读取失败前可能已经收到更晚的变更事件。
    setView((current) => (current.snapshot ? current : { ...current, readError }));
  }, []);

  useEffect(
    () => subscribeDiscovery(acceptSnapshot, handleReadError),
    [acceptSnapshot, handleReadError],
  );

  useEffect(() => {
    function clearSelection(event: KeyboardEvent) {
      if (event.key === "Escape" && !document.querySelector("dialog[open]"))
        setView((current) => ({ ...current, selectedId: undefined }));
    }
    document.addEventListener("keydown", clearSelection);
    return () => document.removeEventListener("keydown", clearSelection);
  }, []);

  async function handleRetry() {
    if (retryPending.current) return;
    retryPending.current = true;
    setRetrying(true);
    setRetryError(undefined);
    try {
      acceptSnapshot(await (view.readError ? readDiscovery() : retryDiscovery()));
    } catch (error) {
      if (view.readError) handleReadError(error);
      else setRetryError(`无法重试设备发现：${error}`);
    } finally {
      retryPending.current = false;
      setRetrying(false);
    }
  }

  function togglePeer(id: string, page: number) {
    setView((current) => ({
      ...current,
      selectedId: current.selectedId === id ? undefined : id,
      page,
    }));
  }

  function selectPeer(id: string) {
    setView((current) => {
      const peers = onlinePeers(current.snapshot);
      const index = peers.findIndex((peer) => peer.deviceId === id);
      if (index < 0) return current;
      return { ...current, selectedId: id, page: Math.floor(index / pinsPerPage) };
    });
  }

  function showPage(page: number) {
    setView((current) => ({ ...current, page, selectedId: undefined }));
  }

  return { view, togglePeer, selectPeer, showPage, handleRetry, retrying, retryError };
}

function revealRow(row: HTMLLIElement | null) {
  row?.scrollIntoView({ block: "nearest" });
}

const sendHint = "先在扫描图或列表中选择设备，也可以把文件直接拖到设备上";

function RetryIcon() {
  return (
    <svg
      className="retry-icon"
      aria-hidden="true"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M20 12a8 8 0 1 1-2.34-5.66L20 8.5M20 3.5v5h-5" />
    </svg>
  );
}

function SendIcon() {
  return (
    <svg
      className="send-icon"
      aria-hidden="true"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M12 15V3m0 0L7.5 7.5M12 3l4.5 4.5M4 14v4a3 3 0 0 0 3 3h10a3 3 0 0 0 3-3v-4" />
    </svg>
  );
}

function CancelIcon() {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M6 6l12 12M18 6 6 18" />
    </svg>
  );
}

export function DeviceList({
  records,
  progress,
}: {
  records: readonly TransferRecord[];
  progress: PeerProgress;
}) {
  const { view, togglePeer, selectPeer, showPage, handleRetry, retrying, retryError } =
    useDeviceView();
  const retryIds = retryIdsByPeer(records);
  const cancelActions = cancelActionsByPeer(records);
  const { snapshot, selectedId, page, readError } = view;
  const [collapsed, setCollapsed] = useState(false);
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<string>();
  const [resending, setResending] = useState<ReadonlySet<string>>(new Set());
  const sendPending = useRef(false);
  const resendPending = useRef(new Set<string>());
  const [cancelling, setCancelling] = useState<ReadonlySet<string>>(new Set());
  const cancelPending = useRef(new Set<string>());
  const [menuTarget, setMenuTarget] = useState<DeviceMenuTarget>();
  const keyboardMenu = useRef<HTMLButtonElement | null>(null);
  const toggleLabel = collapsed ? "展开设备列表" : "收起设备列表";
  const status = snapshot?.status;
  const failed = !!readError || status?.kind === "failed";
  const running = status?.kind === "running";
  const peers = onlinePeers(snapshot);
  const drag = useFileDrag(peers, selectPeer, setSendError);
  const pageCount = Math.ceil(peers.length / pinsPerPage);
  const targetIndex = drag?.targetId
    ? peers.findIndex((peer) => peer.deviceId === drag.targetId)
    : -1;
  const shownPage = targetIndex >= 0 ? Math.floor(targetIndex / pinsPerPage) : page;
  const start = shownPage * pinsPerPage;
  const pins = peers.slice(start, start + pinsPerPage);
  const empty = running && peers.length === 0;
  const errorMessage = status?.kind === "failed" ? status.message : readError;
  const selected = peers.find((peer) => peer.deviceId === selectedId);
  const menuPeer = peers.find((peer) => peer.deviceId === menuTarget?.deviceId);
  const menuBlocked = !!drag || pendingReceives(records).length > 0;
  const menuDomBlocked = () => menuBlocked || !!document.querySelector("dialog[open]");

  async function handleSend(deviceId: string) {
    if (sendPending.current) return;
    if (!peers.some((peer) => peer.deviceId === deviceId)) return;
    sendPending.current = true;
    setSending(true);
    setSendError(undefined);
    try {
      await pickAndSend(deviceId);
    } catch (error) {
      setSendError(String(error));
    } finally {
      sendPending.current = false;
      setSending(false);
    }
  }

  function closeMenu(restoreFocus: boolean) {
    const trigger = menuTarget?.trigger;
    keyboardMenu.current = null;
    setMenuTarget(undefined);
    if (restoreFocus && trigger?.isConnected && trigger.getClientRects().length > 0)
      trigger.focus();
  }

  function openMenu(target: DeviceMenuTarget) {
    if (menuDomBlocked()) return;
    if (!peers.some((peer) => peer.deviceId === target.deviceId)) return;
    if (!target.trigger.isConnected || target.trigger.getClientRects().length === 0) return;
    keyboardMenu.current = target.point === undefined ? target.trigger : null;
    selectPeer(target.deviceId);
    setMenuTarget(target);
  }

  function runMenuAction(item: ReturnType<typeof deviceMenuItems>[number]) {
    if (item.disabled || !menuTarget || menuDomBlocked()) return;
    const deviceId = menuTarget.deviceId;
    closeMenu(false);
    if (item.key === "send") void handleSend(deviceId);
    else if (item.key === "cancel") void handleCancel(deviceId, item.ids);
    else void handleResend(deviceId, item.ids);
  }

  async function handleResend(deviceId: string, ids: readonly string[]): Promise<void> {
    if (resendPending.current.has(deviceId)) return;
    const pending = [...ids];
    resendPending.current.add(deviceId);
    setResending(new Set(resendPending.current));
    setSendError(undefined);
    try {
      const errors = await retryTransfers(pending);
      if (errors.length === 1) setSendError(errors[0]);
      else if (errors.length > 1) setSendError(`${errors[0]}（${errors.length} 笔失败）`);
    } finally {
      resendPending.current.delete(deviceId);
      setResending(new Set(resendPending.current));
    }
  }

  async function handleCancel(deviceId: string, ids: readonly string[]): Promise<void> {
    if (cancelPending.current.has(deviceId)) return;
    cancelPending.current.add(deviceId);
    setCancelling(new Set(cancelPending.current));
    try {
      const errors = await cancelTransfers(ids);
      const other = errors.find((error) => error !== "该记录无法取消");
      if (other) setSendError(other);
    } finally {
      cancelPending.current.delete(deviceId);
      setCancelling(new Set(cancelPending.current));
    }
  }

  useEffect(() => {
    if (!menuTarget) return;
    const hidden =
      !menuTarget.trigger.isConnected || menuTarget.trigger.getClientRects().length === 0;
    if (!menuPeer || menuBlocked || hidden) {
      keyboardMenu.current = null;
      setMenuTarget(undefined);
    }
  }, [menuTarget, menuPeer, menuBlocked, collapsed, shownPage]);

  useEffect(
    () => () => {
      keyboardMenu.current = null;
    },
    [],
  );

  return (
    <div
      className="workbench"
      data-collapsed={collapsed}
      data-drag={drag ? (drag.hasFolder ? "folder" : "files") : undefined}
    >
      <aside className="sidebar" aria-label="设备侧栏">
        <div className="sidebar-header">
          <button
            className="sidebar-toggle"
            type="button"
            aria-expanded={!collapsed}
            aria-controls="sidebar-devices"
            aria-label={toggleLabel}
            title={toggleLabel}
            onClick={() => setCollapsed(!collapsed)}
          >
            <span className="panel-icon" aria-hidden="true" />
          </button>
          <h2 hidden={collapsed}>
            在线设备 {running && <span className="count">{peers.length}</span>}
          </h2>
        </div>
        <div className="sidebar-devices" id="sidebar-devices" hidden={collapsed && !drag}>
          {empty && <p className="sidebar-empty">暂无在线设备</p>}
          {peers.length > 0 && (
            <ul className="device-list" aria-label="在线设备">
              {peers.map((peer, index) => {
                const ids = retryIds.get(peer.deviceId);
                const action = cancelActions.get(peer.deviceId);
                return (
                  <li
                    key={peer.deviceId}
                    ref={!collapsed && peer.deviceId === selectedId ? revealRow : undefined}
                  >
                    <PeerButton
                      peer={peer}
                      selected={peer.deviceId === selectedId}
                      progress={progress}
                      dropCount={
                        drag && !drag.hasFolder && drag.targetId === peer.deviceId
                          ? drag.fileCount
                          : undefined
                      }
                      onClick={() => togglePeer(peer.deviceId, Math.floor(index / pinsPerPage))}
                      onOpenMenu={openMenu}
                      keyboardMenu={keyboardMenu}
                    />
                    {!collapsed && action && (
                      <button
                        className="row-action"
                        type="button"
                        data-act="cancel"
                        title={action.label}
                        aria-label={action.label}
                        disabled={cancelling.has(peer.deviceId)}
                        onClick={() => handleCancel(peer.deviceId, action.ids)}
                      >
                        <CancelIcon />
                      </button>
                    )}
                    {!collapsed && (
                      <RevealAction
                        progress={progress}
                        deviceId={peer.deviceId}
                        onError={setSendError}
                      />
                    )}
                    {!collapsed && ids?.length ? (
                      <button
                        className="row-action"
                        type="button"
                        title="重新发送"
                        aria-label="重新发送"
                        disabled={resending.has(peer.deviceId)}
                        onClick={() => handleResend(peer.deviceId, ids)}
                      >
                        <RetryIcon />
                      </button>
                    ) : null}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      </aside>

      <section className="radar" aria-labelledby="radar-heading" data-failed={failed}>
        <header className="radar-header">
          <h1 id="radar-heading">局域网设备</h1>
          <div className="header-tools">
            <p className="status" role="status">
              {readError ? "读取失败" : statusLabels[status?.kind ?? "starting"]}
            </p>
            <span className="send-wrap" title={selected ? undefined : sendHint}>
              <button
                className="send-button"
                type="button"
                disabled={!selected || sending}
                title={selected ? `发送给 ${selected.displayName}` : undefined}
                onClick={() => selected && handleSend(selected.deviceId)}
              >
                <SendIcon />
                发送文件
              </button>
            </span>
          </div>
          {sendError && (
            <p className="send-error" role="alert">
              {sendError}
            </p>
          )}
        </header>
        <section className="radar-plot" aria-label="设备扫描图">
          {drag && (
            <div className="drop-hint" data-tone={drag.hasFolder ? "danger" : undefined}>
              {drag.hasFolder
                ? "暂不支持发送文件夹，请只拖入文件"
                : `拖到设备上发送 ${drag.fileCount} 个文件`}
            </div>
          )}
          <div className="radar-field" data-paged={pageCount > 1}>
            <div className="rings" aria-hidden="true">
              <span className="radar-ring" />
              <span className="radar-ring" />
              <span className="radar-ring" />
              <span className="radar-ring" />
              {!failed && <span className="pulse" />}
            </div>
            <div className="local pin">
              <PinMarker platform={snapshot?.localPlatform ?? "unknown"} />
              <strong className="device-name" title={snapshot?.localName}>
                {snapshot?.localName ?? (readError ? "未知设备" : "读取中…")}
              </strong>
              <span className="local-label">本机</span>
            </div>
            <fieldset className="peers" data-dense={pins.length > 4} aria-label="扫描图上的设备">
              {pins.map((peer) => (
                <PeerButton
                  key={peer.deviceId}
                  pin
                  peer={peer}
                  selected={peer.deviceId === selectedId}
                  progress={progress}
                  dropCount={
                    drag && !drag.hasFolder && drag.targetId === peer.deviceId
                      ? drag.fileCount
                      : undefined
                  }
                  onClick={() => togglePeer(peer.deviceId, shownPage)}
                  onOpenMenu={openMenu}
                  keyboardMenu={keyboardMenu}
                />
              ))}
            </fieldset>
          </div>
          {pageCount > 1 && (
            <nav className="radar-pages" aria-label="扫描图分页">
              <button
                type="button"
                aria-label="上一页"
                disabled={!page}
                onClick={() => showPage(page - 1)}
              >
                ‹
              </button>
              {shownPage + 1} / {pageCount}
              <button
                type="button"
                aria-label="下一页"
                disabled={page + 1 === pageCount}
                onClick={() => showPage(page + 1)}
              >
                ›
              </button>
            </nav>
          )}
          {empty && (
            <div className="message">
              <strong>暂未发现设备</strong>
              <p>请在同一局域网的另一台设备上打开 Local First。</p>
            </div>
          )}
          {failed && (
            <div className="message">
              <strong>{readError ? "无法读取设备信息" : "无法启动设备发现"}</strong>
              <div className="message-detail">
                <p role="alert">{errorMessage}</p>
                {!readError && <p>请检查网络连接后重试。</p>}
                {retryError && <p role="alert">{retryError}</p>}
              </div>
              <button className="retry" type="button" disabled={retrying} onClick={handleRetry}>
                重试
              </button>
            </div>
          )}
        </section>
      </section>
      {menuTarget && menuPeer && !menuBlocked && (
        <DeviceMenu
          target={menuTarget}
          name={menuPeer.displayName}
          items={deviceMenuItems(menuTarget.deviceId, {
            cancelActions,
            retryIds,
            sending,
            cancelling,
            resending,
          })}
          icons={{ send: <SendIcon />, cancel: <CancelIcon />, retry: <RetryIcon /> }}
          onAction={runMenuAction}
          onClose={closeMenu}
        />
      )}
    </div>
  );
}
