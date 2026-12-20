import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { PanelProgress } from "@/panel-progress";
import { formatSize } from "@/receive-dialog";
import {
  canReveal,
  dismissTransfer,
  pendingReceives,
  splitTransfers,
  transferPercent,
  transferStatus,
  type TransferRecord,
} from "@/transfer";
import "./transfer-panel.css";

function formatRate(rate: bigint | null) {
  if (rate === null) return "—";
  if (rate === 0n) return "0 B/s";
  return `${formatSize(rate.toString())}/s`;
}

function fileCount(record: TransferRecord) {
  return record.direction === "receive"
    ? (record.acceptedCount ?? record.fileCount)
    : record.fileCount;
}

function rowTitle(record: TransferRecord) {
  const count = fileCount(record);
  return count > 1 ? `${record.firstFileName} 等 ${count} 个文件` : record.firstFileName;
}

function isMoving(record: TransferRecord) {
  return record.state.kind === "sending" || record.state.kind === "receiving";
}

function isWaiting(record: TransferRecord) {
  return record.state.kind === "connecting" || record.state.kind === "waiting";
}

function isTerminal(record: TransferRecord) {
  return !isMoving(record) && !isWaiting(record);
}

function usePanelValue<T>(panel: PanelProgress, id: string | null, read: () => T) {
  const subscribe = useCallback((notify: () => void) => panel.subscribe(id, notify), [panel, id]);
  return useSyncExternalStore(subscribe, read, read);
}

function TransfersButton({
  panel,
  count,
  open,
  disabled,
  onToggle,
}: {
  panel: PanelProgress;
  count: number;
  open: boolean;
  disabled: boolean;
  onToggle: () => void;
}) {
  const percent = usePanelValue(panel, null, () => panel.percent());
  return (
    <button
      className="transfers-button"
      type="button"
      aria-label="传输"
      aria-expanded={open}
      aria-controls="transfer-panel"
      data-tauri-drag-region="false"
      disabled={disabled}
      onClick={onToggle}
    >
      {percent === null ? (
        <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true">
          <path
            d="M3 5h8l-2-2m2 2-2 2M13 11H5l2-2m-2 2 2 2"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.4"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      ) : (
        <svg className="mini-ring" width="14" height="14" viewBox="0 0 16 16" aria-hidden="true">
          <circle className="track" cx="8" cy="8" r="6" />
          <circle
            className="value"
            cx="8"
            cy="8"
            r="6"
            pathLength="100"
            strokeDasharray={`${percent} 100`}
            transform="rotate(-90 8 8)"
          />
        </svg>
      )}
      传输
      {count > 0 ? <span className="badge-count">{count}</span> : null}
    </button>
  );
}

function TransferRow({
  id,
  fallback,
  panel,
  open,
  busy,
  onDismiss,
}: {
  id: string;
  fallback: TransferRecord;
  panel: PanelProgress;
  open: boolean;
  busy: boolean;
  onDismiss: (id: string) => void;
}) {
  const record = usePanelValue(panel, id, () => panel.get(id) ?? fallback);
  const [, setTick] = useState(0);
  useEffect(() => {
    if (!open || !isMoving(record)) return;
    const timer = window.setInterval(() => setTick((value) => value + 1), 500);
    return () => window.clearInterval(timer);
  }, [open, record]);
  const moving = isMoving(record);
  const waiting = isWaiting(record);
  const title = rowTitle(record);
  const peer = `${record.direction === "receive" ? "来自" : "发送给"} ${record.peer.displayName}`;
  return (
    <div className="transfer" data-transfer-id={record.transferId}>
      <span className="dir" aria-hidden="true">
        {record.direction === "receive" ? "↓" : "↑"}
      </span>
      <span className="t-title" title={title}>
        {title}
      </span>
      {isTerminal(record) ? (
        <button
          className="t-action"
          type="button"
          data-act="dismiss"
          title="移除记录"
          aria-label="移除记录"
          disabled={busy}
          onClick={() => onDismiss(record.transferId)}
        >
          ×
        </button>
      ) : (
        <span className="t-action" />
      )}
      <span className="t-meta">
        <span className="t-peer" title={peer}>
          {peer}
        </span>
        <span className="t-status">{transferStatus(record)}</span>
        <span className="t-amount">
          {formatSize(record.transferredBytes)} / {formatSize(record.totalBytes)}
        </span>
        {moving ? (
          <span className="t-rate">{formatRate(panel.rate(record.transferId))}</span>
        ) : null}
      </span>
      {moving ? (
        <span className="t-bar">
          <span style={{ width: `${transferPercent(record)}%` }} />
        </span>
      ) : waiting ? (
        <span className="t-bar" data-indeterminate="">
          <span />
        </span>
      ) : null}
    </div>
  );
}

export async function removeEnded(id?: string): Promise<void> {
  await dismissTransfer(id);
}

export function TransferPanel({
  records,
  progress,
}: {
  records: readonly TransferRecord[];
  progress: PanelProgress;
}): React.JSX.Element {
  const groups = useMemo(() => splitTransfers(records), [records]);
  const pending = pendingReceives(records).length > 0;
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const pendingIds = useRef(new Set<string>());
  const buttonRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (pending) setOpen(false);
  }, [pending]);

  useEffect(() => {
    function onDrag(event: Event) {
      const phase = (event as CustomEvent<{ phase?: string }>).detail?.phase;
      if (phase === "enter") setOpen(false);
    }
    window.addEventListener("file-drag", onDrag);
    return () => window.removeEventListener("file-drag", onDrag);
  }, []);

  useEffect(() => {
    if (!open) return;
    function close() {
      setOpen(false);
    }
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        if (document.querySelector("dialog[open], .device-menu")) return;
        event.preventDefault();
        event.stopPropagation();
        setOpen(false);
        buttonRef.current?.focus();
        return;
      }
      if (event.key === "ContextMenu" || (event.key === "F10" && event.shiftKey)) close();
    }
    function onPointer(event: Event) {
      const target = event.target;
      if (!(target instanceof Node)) return;
      if (buttonRef.current?.contains(target)) return;
      if (document.getElementById("transfer-panel")?.contains(target)) return;
      close();
    }
    document.addEventListener("keydown", onKey, true);
    document.addEventListener("pointerdown", onPointer, true);
    document.addEventListener("click", onPointer, true);
    document.addEventListener("focusin", onPointer, true);
    document.addEventListener("contextmenu", onPointer, true);
    return () => {
      document.removeEventListener("keydown", onKey, true);
      document.removeEventListener("pointerdown", onPointer, true);
      document.removeEventListener("click", onPointer, true);
      document.removeEventListener("focusin", onPointer, true);
      document.removeEventListener("contextmenu", onPointer, true);
    };
  }, [open]);

  async function dismissOne(id?: string) {
    const key = id ?? "*";
    if (pendingIds.current.has(key) || (id === undefined && pendingIds.current.size > 0)) return;
    if (id !== undefined && pendingIds.current.has("*")) return;
    pendingIds.current.add(key);
    setBusy(true);
    setError(undefined);
    try {
      await removeEnded(id);
    } catch (reason) {
      setError(String(reason));
    } finally {
      pendingIds.current.delete(key);
      setBusy(pendingIds.current.size > 0);
    }
  }

  return (
    <div className="transfers-anchor">
      <span
        ref={(node) => {
          buttonRef.current = node?.querySelector("button") ?? null;
        }}
      >
        <TransfersButton
          panel={progress}
          count={groups.active.length}
          open={open}
          disabled={pending}
          onToggle={() => {
            if (pending) return;
            setOpen((value) => !value);
          }}
        />
      </span>
      {open ? (
        <section
          className="transfer-panel"
          id="transfer-panel"
          role="region"
          aria-label="传输"
          data-tauri-drag-region="false"
        >
          <header>
            传输<span className="muted">本次运行</span>
          </header>
          <div className="transfer-panel-body">
            {groups.active.length ? (
              <div data-group="进行中">
                <h3>进行中</h3>
                {groups.active.map((record) => (
                  <TransferRow
                    key={record.transferId}
                    id={record.transferId}
                    fallback={record}
                    panel={progress}
                    open={open}
                    busy={busy}
                    onDismiss={dismissOne}
                  />
                ))}
              </div>
            ) : null}
            {groups.ended.length ? (
              <div data-group="已结束">
                <h3>已结束</h3>
                {groups.ended.map((record) => (
                  <TransferRow
                    key={record.transferId}
                    id={record.transferId}
                    fallback={record}
                    panel={progress}
                    open={open}
                    busy={busy}
                    onDismiss={dismissOne}
                  />
                ))}
              </div>
            ) : null}
            {records.length ? null : <p className="empty">暂无传输</p>}
            {error ? (
              <p className="panel-error" role="alert">
                {error}
              </p>
            ) : null}
          </div>
          <footer>
            <span>关闭应用后清空</span>
            <button
              type="button"
              data-act="clear-ended"
              disabled={busy || groups.ended.length === 0}
              onClick={() => dismissOne()}
            >
              清除已结束
            </button>
          </footer>
        </section>
      ) : null}
    </div>
  );
}

export { canReveal };
