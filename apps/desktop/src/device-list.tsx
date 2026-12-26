import type { Icon } from "@phosphor-icons/react";
import { AndroidLogoIcon } from "@phosphor-icons/react/AndroidLogo";
import { AppleLogoIcon } from "@phosphor-icons/react/AppleLogo";
import { ArrowClockwiseIcon } from "@phosphor-icons/react/ArrowClockwise";
import { BroadcastIcon } from "@phosphor-icons/react/Broadcast";
import { CaretLeftIcon } from "@phosphor-icons/react/CaretLeft";
import { CaretRightIcon } from "@phosphor-icons/react/CaretRight";
import { CheckIcon } from "@phosphor-icons/react/Check";
import { ClipboardTextIcon } from "@phosphor-icons/react/ClipboardText";
import { DeviceMobileIcon } from "@phosphor-icons/react/DeviceMobile";
import { ExclamationMarkIcon } from "@phosphor-icons/react/ExclamationMark";
import { FolderOpenIcon } from "@phosphor-icons/react/FolderOpen";
import { HourglassMediumIcon } from "@phosphor-icons/react/HourglassMedium";
import { LinuxLogoIcon } from "@phosphor-icons/react/LinuxLogo";
import { PaperPlaneTiltIcon } from "@phosphor-icons/react/PaperPlaneTilt";
import { QuestionIcon } from "@phosphor-icons/react/Question";
import { SidebarSimpleIcon } from "@phosphor-icons/react/SidebarSimple";
import { TextTIcon } from "@phosphor-icons/react/TextT";
import { WarningCircleIcon } from "@phosphor-icons/react/WarningCircle";
import { WindowsLogoIcon } from "@phosphor-icons/react/WindowsLogo";
import { XIcon } from "@phosphor-icons/react/X";
import { isTauri } from "@tauri-apps/api/core";
import type { TFunction } from "i18next";
import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { useTranslation } from "react-i18next";
import { ActionIcon } from "@/action-icon";
import { errorMessage, uiError, type UiError } from "@/i18n/errors";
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
  pickAndSend,
  retryIdsByPeer,
  retryTransfers,
  revealTransfer,
  sendClipboard,
  transferStatus,
  type TransferRecord,
} from "@/transfer";
import "./file-drag.css";

const pinsPerPage = 8;

type DeviceView = {
  snapshot?: DiscoverySnapshot;
  readError?: "readError" | "desktopOnly";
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

const platforms: Record<Platform, { label?: string; Icon: Icon }> = {
  windows: { label: "Windows", Icon: WindowsLogoIcon },
  macos: { label: "macOS", Icon: AppleLogoIcon },
  linux: { label: "Linux", Icon: LinuxLogoIcon },
  android: { label: "Android", Icon: AndroidLogoIcon },
  ios: { label: "iOS", Icon: DeviceMobileIcon },
  unknown: { Icon: QuestionIcon },
};

function DeviceIcon({ platform }: { platform: Platform }): React.JSX.Element {
  const { Icon } = platforms[platform];
  return <Icon className="device-icon" data-platform={platform} weight="fill" size={20} />;
}

const ringPath =
  "M32,3 H41 A20,20 0 0 1 61,23 V41 A20,20 0 0 1 41,61 H23 A20,20 0 0 1 3,41 V23 A20,20 0 0 1 23,3 Z";

function summaryText(t: TFunction, summary: PeerSummary) {
  if (summary.kind === "moving") return `${summary.arrow} ${summary.percent}%`;
  return transferStatus(t, summary.record);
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
          <CheckIcon weight="bold" />
        </span>
      )}
      {summary?.kind === "error" && (
        <span className="pin-badge failed" aria-hidden="true">
          <ExclamationMarkIcon weight="bold" />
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
  onError: (error?: UiError) => void;
}): React.JSX.Element | null {
  const { t } = useTranslation();
  const summary = usePeerSummary(progress, deviceId);
  const pending = useRef(false);
  if (summary?.kind !== "done" || !canReveal(summary.record)) return null;
  const transferId = summary.record.transferId;
  return (
    <button
      className="row-action"
      type="button"
      title={t("actions.reveal")}
      aria-label={t("actions.reveal")}
      onClick={() => {
        if (pending.current) return;
        pending.current = true;
        onError(undefined);
        revealTransfer(transferId)
          .catch((error) => onError(uiError(error)))
          .finally(() => {
            pending.current = false;
          });
      }}
    >
      <FolderOpenIcon />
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
  const { t } = useTranslation();
  const summary = usePeerSummary(progress, peer.deviceId);
  const status = summary ? summaryText(t, summary) : undefined;
  const tone = summary ? summaryTone(summary) : undefined;
  const dropHint = dropCount ? t("drag.release", { count: dropCount }) : undefined;
  return (
    <button
      type="button"
      className={pin ? "pin" : "device-row"}
      data-device-id={peer.deviceId}
      data-drop-target={dropCount ? "" : undefined}
      aria-pressed={selected}
      aria-haspopup="menu"
      aria-description={t("device.description", {
        platform: platforms[peer.platform].label ?? t("device.unknown"),
      })}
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
      {pin && dropCount ? (
        <span className="drop-tip">{t("drag.releaseTo", { name: peer.displayName })}</span>
      ) : null}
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
              title={dropHint ?? status}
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

function useDeviceView(hidden: boolean) {
  const [view, setView] = useState<DeviceView>(() => ({
    page: 0,
    readError: isTauri() ? undefined : "desktopOnly",
  }));
  const [retryError, setRetryError] = useState(false);
  const [retrying, setRetrying] = useState(false);
  const retryPending = useRef(false);

  const acceptSnapshot = useCallback((next: DiscoverySnapshot) => {
    setView((current) => updateView(current, next));
    setRetryError(false);
  }, []);

  const handleReadError = useCallback((error: unknown) => {
    console.error(error);
    // 首次读取失败前可能已经收到更晚的变更事件。
    setView((current) => (current.snapshot ? current : { ...current, readError: "readError" }));
  }, []);

  useEffect(() => {
    if (isTauri()) return subscribeDiscovery(acceptSnapshot, handleReadError);
  }, [acceptSnapshot, handleReadError]);

  useEffect(() => {
    if (hidden) return;
    function clearSelection(event: KeyboardEvent) {
      if (event.key === "Escape" && !document.querySelector("dialog[open]"))
        setView((current) => ({ ...current, selectedId: undefined }));
    }
    document.addEventListener("keydown", clearSelection);
    return () => document.removeEventListener("keydown", clearSelection);
  }, [hidden]);

  async function handleRetry() {
    if (!isTauri() || retryPending.current) return;
    retryPending.current = true;
    setRetrying(true);
    setRetryError(false);
    try {
      acceptSnapshot(await (view.readError ? readDiscovery() : retryDiscovery()));
    } catch (error) {
      if (view.readError) handleReadError(error);
      else {
        console.error(error);
        setRetryError(true);
      }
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

export const DeviceList = memo(function DeviceList({
  hidden,
  blocked,
  onEdit,
  records,
  progress,
}: {
  hidden: boolean;
  blocked: boolean;
  onEdit: (peer: DeviceInfo) => void;
  records: readonly TransferRecord[];
  progress: PeerProgress;
}) {
  const { t } = useTranslation();
  const { view, togglePeer, selectPeer, showPage, handleRetry, retrying, retryError } =
    useDeviceView(hidden || blocked);
  const retryIds = retryIdsByPeer(records);
  const cancelActions = cancelActionsByPeer(records);
  const { snapshot, selectedId, page, readError } = view;
  const [collapsed, setCollapsed] = useState(false);
  const [sending, setSending] = useState(false);
  const [sendError, setSendError] = useState<UiError>();
  const [resending, setResending] = useState<ReadonlySet<string>>(new Set());
  const sendPending = useRef(false);
  const textButton = useRef<HTMLButtonElement>(null);
  const opener = useRef<{ deviceId: string; trigger: HTMLButtonElement | null }>(undefined);
  const resendPending = useRef(new Set<string>());
  const [cancelling, setCancelling] = useState<ReadonlySet<string>>(new Set());
  const cancelPending = useRef(new Set<string>());
  const [menuTarget, setMenuTarget] = useState<DeviceMenuTarget>();
  const keyboardMenu = useRef<HTMLButtonElement | null>(null);
  const toggleLabel = t(collapsed ? "device.expand" : "device.collapse");
  const status = snapshot?.status;
  const failed = !!readError || status?.kind === "failed";
  const running = status?.kind === "running";
  const statusLabel = t(
    readError ? "discovery.readFailed" : `discovery.${status?.kind ?? "starting"}`,
  );
  const StatusIcon = failed ? WarningCircleIcon : running ? BroadcastIcon : HourglassMediumIcon;
  const peers = onlinePeers(snapshot);
  const drag = useFileDrag(peers, hidden || blocked, selectPeer, (cause) =>
    setSendError(cause === undefined ? undefined : uiError(cause)),
  );
  const pageCount = Math.ceil(peers.length / pinsPerPage);
  const targetIndex = drag?.targetId
    ? peers.findIndex((peer) => peer.deviceId === drag.targetId)
    : -1;
  const dropTarget = peers[targetIndex];
  const shownPage = targetIndex >= 0 ? Math.floor(targetIndex / pinsPerPage) : page;
  const start = shownPage * pinsPerPage;
  const pins = peers.slice(start, start + pinsPerPage);
  const empty = running && peers.length === 0;
  const reason = status?.kind === "failed" ? status.reason : undefined;
  const failure = readError
    ? t(`discovery.${readError}`)
    : reason?.code === "bind"
      ? t("discovery.bind", { port: reason.port })
      : reason
        ? t(`discovery.${reason.code}`)
        : statusLabel;
  const selected = peers.find((peer) => peer.deviceId === selectedId);
  const menuPeer = peers.find((peer) => peer.deviceId === menuTarget?.deviceId);
  const menuBlocked = !!drag || blocked || hidden;
  const menuDomBlocked = () => menuBlocked || !!document.querySelector("dialog[open]");

  useLayoutEffect(() => {
    if (blocked || !opener.current) return;
    const { deviceId, trigger } = opener.current;
    opener.current = undefined;
    if (
      trigger &&
      !trigger.disabled &&
      trigger.getClientRects().length &&
      peers.some((peer) => peer.deviceId === deviceId)
    ) {
      trigger.focus();
    } else {
      const fallback = document.querySelector<HTMLButtonElement>(
        ".sidebar-devices:not([hidden]) .device-row, .peers button",
      );
      (fallback ?? document.querySelector<HTMLButtonElement>(".sidebar-toggle"))?.focus();
    }
  }, [blocked, peers]);

  async function handleSend(deviceId: string, action: "send" | "text" | "clipboard") {
    if (sendPending.current || opener.current || menuDomBlocked()) return;
    const peer = peers.find((peer) => peer.deviceId === deviceId);
    if (!peer) return;
    setSendError(undefined);
    if (action === "text") {
      opener.current = { deviceId, trigger: menuTarget?.trigger ?? textButton.current };
      onEdit(peer);
      return;
    }
    sendPending.current = true;
    setSending(true);
    try {
      if (action === "clipboard") await sendClipboard(deviceId);
      else await pickAndSend(deviceId);
    } catch (error) {
      setSendError(uiError(error));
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
    closeMenu(true);
    if (item.key === "cancel") void handleCancel(deviceId, item.ids);
    else if (item.key === "retry") void handleResend(deviceId, item.ids);
    else void handleSend(deviceId, item.key);
  }

  async function handleResend(deviceId: string, ids: readonly string[]): Promise<void> {
    if (resendPending.current.has(deviceId)) return;
    const pending = [...ids];
    resendPending.current.add(deviceId);
    setResending(new Set(resendPending.current));
    setSendError(undefined);
    try {
      const errors = await retryTransfers(pending);
      if (errors.length) setSendError({ ...uiError(errors[0]), failures: errors.length });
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
      const other = errors.map(uiError).find((error) => error.code !== "cancelDenied");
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
      hidden={hidden}
      data-collapsed={collapsed}
      data-drag={drag ? (drag.hasFolder ? "folder" : "files") : undefined}
    >
      <aside className="sidebar" aria-label={t("device.sidebar")}>
        <div className="sidebar-header">
          <button
            className="sidebar-toggle icon-button"
            type="button"
            aria-expanded={!collapsed}
            aria-controls="sidebar-devices"
            aria-label={toggleLabel}
            title={toggleLabel}
            onClick={() => setCollapsed(!collapsed)}
          >
            <SidebarSimpleIcon />
          </button>
          <h2 hidden={collapsed}>
            {t("device.online")} {running && <span className="count">{peers.length}</span>}
          </h2>
        </div>
        <div className="sidebar-devices" id="sidebar-devices" hidden={collapsed && !drag}>
          {empty && <p className="sidebar-empty">{t("device.empty")}</p>}
          {peers.length > 0 && (
            <ul className="device-list" aria-label={t("device.online")}>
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
                        title={t(`actions.${action.labelKey}`)}
                        aria-label={t(`actions.${action.labelKey}`)}
                        disabled={cancelling.has(peer.deviceId)}
                        onClick={() => handleCancel(peer.deviceId, action.ids)}
                      >
                        <XIcon />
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
                        title={t("actions.retry")}
                        aria-label={t("actions.retry")}
                        disabled={resending.has(peer.deviceId)}
                        onClick={() => handleResend(peer.deviceId, ids)}
                      >
                        <ArrowClockwiseIcon />
                      </button>
                    ) : null}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      </aside>

      <section className="radar" aria-label={t("device.network")} data-failed={failed}>
        <header className="radar-header">
          <span className="status" role="status" title={statusLabel}>
            <StatusIcon />
            <span className="sr-only">{statusLabel}</span>
          </span>
          <fieldset
            className="send-wrap"
            title={selected ? undefined : t("device.sendHint")}
            aria-label={
              selected ? t("actions.sendTo", { name: selected.displayName }) : t("device.sendHint")
            }
          >
            {sendActions.map(({ action, tip, Icon }) => (
              <ActionIcon
                key={action}
                ref={action === "text" ? textButton : undefined}
                className={action === "send" ? "send-button" : "ghost-button"}
                label={t(`actions.${action}`)}
                disabled={!selected || sending || blocked}
                tip={
                  selected
                    ? t(`actions.${tip}`, { name: selected.displayName })
                    : t("device.sendHint")
                }
                onClick={(event) => {
                  if (selected && event.detail < 2) void handleSend(selected.deviceId, action);
                }}
              >
                <Icon data-icon={Icon.displayName} />
              </ActionIcon>
            ))}
          </fieldset>
          {sendError && (
            <p className="send-error" role="alert">
              {errorMessage(t, sendError)}
            </p>
          )}
        </header>
        <section className="radar-plot" aria-label={t("device.scan")}>
          {drag && (
            <div className="drop-hint" data-tone={drag.hasFolder ? "danger" : undefined}>
              {dropTarget && (
                <span className="drop-recipient">
                  {t("drag.releaseTo", { name: dropTarget.displayName })}
                </span>
              )}
              <span>
                {drag.hasFolder
                  ? t("errors.dropFolder")
                  : t("drag.hint", { count: drag.fileCount })}
              </span>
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
                {snapshot?.localName ?? t(readError ? "device.unknown" : "device.reading")}
              </strong>
              <span className="local-label">{t("device.local")}</span>
            </div>
            <fieldset className="peers" data-dense={pins.length > 4} aria-label={t("device.peers")}>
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
            <nav className="radar-pages" aria-label={t("device.pagination")}>
              <button
                type="button"
                aria-label={t("device.previous")}
                disabled={!page}
                onClick={() => showPage(page - 1)}
              >
                <CaretLeftIcon />
              </button>
              {shownPage + 1} / {pageCount}
              <button
                type="button"
                aria-label={t("device.next")}
                disabled={page + 1 === pageCount}
                onClick={() => showPage(page + 1)}
              >
                <CaretRightIcon />
              </button>
            </nav>
          )}
          {empty && (
            <div className="message">
              <strong>{t("device.none")}</strong>
              <p>{t("device.instructions")}</p>
            </div>
          )}
          {failed && (
            <div className="message">
              <strong>{t(readError ? "discovery.readTitle" : "discovery.failedTitle")}</strong>
              <div className="message-detail">
                <p role="alert">{failure}</p>
                {!readError && <p>{t("discovery.checkNetwork")}</p>}
                {retryError && <p role="alert">{t("discovery.retryFailed")}</p>}
              </div>
              <button className="retry" type="button" disabled={retrying} onClick={handleRetry}>
                {t("discovery.retry")}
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
          onAction={runMenuAction}
          onClose={closeMenu}
        />
      )}
    </div>
  );
});

const sendActions = [
  { action: "text", tip: "textTip", Icon: TextTIcon },
  { action: "clipboard", tip: "clipboardTip", Icon: ClipboardTextIcon },
  { action: "send", tip: "fileTip", Icon: PaperPlaneTiltIcon },
] as const;
