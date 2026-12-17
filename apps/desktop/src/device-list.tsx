import { isTauri } from "@tauri-apps/api/core";
import { useCallback, useEffect, useRef, useState } from "react";
import {
  type DeviceInfo,
  type DiscoverySnapshot,
  readDiscovery,
  retryDiscovery,
  subscribeDiscovery,
} from "@/discovery";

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
  // 列表从空变为有设备时选中第一台。后续更新按实例保留选择或取消选择。
  const selectedId = onlinePeers(current.snapshot).length
    ? current.selectedId
    : peers[0]?.instanceId;
  const index = peers.findIndex((peer) => peer.instanceId === selectedId);
  const lastPage = Math.max(0, Math.ceil(peers.length / pinsPerPage) - 1);
  return {
    snapshot,
    selectedId: index >= 0 ? selectedId : undefined,
    page: index >= 0 ? Math.floor(index / pinsPerPage) : Math.min(current.page, lastPage),
  };
}

function DeviceIcon() {
  return <span className="device-icon" aria-hidden="true" />;
}

function PinMarker() {
  return (
    <span className="pin-marker">
      <DeviceIcon />
    </span>
  );
}

type PeerButtonProps = {
  peer: DeviceInfo;
  selected: boolean;
  pin?: boolean;
  onClick: () => void;
};

function PeerButton({ peer, selected, pin, onClick }: PeerButtonProps) {
  return (
    <button
      type="button"
      className={pin ? "pin" : "device-row"}
      aria-pressed={selected}
      aria-description={`${peer.platform}，在线`}
      title={peer.displayName}
      onClick={onClick}
    >
      {pin ? <PinMarker /> : <DeviceIcon />}
      <span className="device-name">{peer.displayName}</span>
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
      if (event.key === "Escape") setView((current) => ({ ...current, selectedId: undefined }));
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

  function showPage(page: number) {
    setView((current) => ({ ...current, page, selectedId: undefined }));
  }

  return { view, togglePeer, showPage, handleRetry, retrying, retryError };
}

function revealRow(row: HTMLLIElement | null) {
  row?.scrollIntoView({ block: "nearest" });
}

export function DeviceList() {
  const { view, togglePeer, showPage, handleRetry, retrying, retryError } = useDeviceView();
  const { snapshot, selectedId, page, readError } = view;
  const [collapsed, setCollapsed] = useState(false);
  const toggleLabel = collapsed ? "展开设备列表" : "收起设备列表";
  const status = snapshot?.status;
  const failed = !!readError || status?.kind === "failed";
  const running = status?.kind === "running";
  const peers = onlinePeers(snapshot);
  const pageCount = Math.ceil(peers.length / pinsPerPage);
  const start = page * pinsPerPage;
  const pins = peers.slice(start, start + pinsPerPage);
  const empty = running && peers.length === 0;
  const errorMessage = status?.kind === "failed" ? status.message : readError;

  return (
    <div className="workbench" data-collapsed={collapsed}>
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
        <div className="sidebar-devices" id="sidebar-devices" hidden={collapsed}>
          {empty && <p className="sidebar-empty">暂无在线设备</p>}
          {peers.length > 0 && (
            <ul className="device-list" aria-label="在线设备">
              {peers.map((peer, index) => (
                <li
                  key={peer.instanceId}
                  ref={!collapsed && peer.instanceId === selectedId ? revealRow : undefined}
                >
                  <PeerButton
                    peer={peer}
                    selected={peer.instanceId === selectedId}
                    onClick={() => togglePeer(peer.instanceId, Math.floor(index / pinsPerPage))}
                  />
                </li>
              ))}
            </ul>
          )}
        </div>
      </aside>

      <section className="radar" aria-labelledby="radar-heading" data-failed={failed}>
        <header className="radar-header">
          <h1 id="radar-heading">局域网设备</h1>
          <p className="status" role="status">
            {readError ? "读取失败" : statusLabels[status?.kind ?? "starting"]}
          </p>
        </header>
        <section className="radar-plot" aria-label="设备扫描图">
          <div className="radar-field" data-paged={pageCount > 1}>
            <div className="rings" aria-hidden="true">
              <span className="radar-ring" />
              <span className="radar-ring" />
              <span className="radar-ring" />
              <span className="radar-ring" />
              {!failed && <span className="pulse" />}
            </div>
            <div className="local pin">
              <PinMarker />
              <strong className="device-name" title={snapshot?.localName}>
                {snapshot?.localName ?? (readError ? "未知设备" : "读取中…")}
              </strong>
              <span className="local-label">本机</span>
            </div>
            <fieldset className="peers" data-dense={pins.length > 4} aria-label="扫描图上的设备">
              {pins.map((peer) => (
                <PeerButton
                  key={peer.instanceId}
                  pin
                  peer={peer}
                  selected={peer.instanceId === selectedId}
                  onClick={() => togglePeer(peer.instanceId, page)}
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
              {page + 1} / {pageCount}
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
    </div>
  );
}
