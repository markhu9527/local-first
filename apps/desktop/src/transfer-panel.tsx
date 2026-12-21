import { ArrowClockwiseIcon } from "@phosphor-icons/react/ArrowClockwise";
import { ArrowDownIcon } from "@phosphor-icons/react/ArrowDown";
import { ArrowUpIcon } from "@phosphor-icons/react/ArrowUp";
import { ArrowsLeftRightIcon } from "@phosphor-icons/react/ArrowsLeftRight";
import { FolderOpenIcon } from "@phosphor-icons/react/FolderOpen";
import { MinusIcon } from "@phosphor-icons/react/Minus";
import { XIcon } from "@phosphor-icons/react/X";
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { PanelProgress } from "@/panel-progress";
import { formatSize } from "@/receive-dialog";
import {
  canCancel,
  canRetry,
  canReveal,
  cancelTransfer,
  dismissTransfer,
  pendingReceives,
  retryTransfer,
  revealTransfer,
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
  const progress = percent === null ? "" : `，总进度 ${percent}%`;
  return (
    <button
      className="transfers-button icon-button"
      type="button"
      aria-label="传输"
      title={count ? `传输（${count} 笔进行中${progress}）` : "传输"}
      aria-expanded={open}
      aria-controls="transfer-panel"
      data-tauri-drag-region="false"
      disabled={disabled}
      onClick={onToggle}
    >
      {percent === null ? (
        <ArrowsLeftRightIcon />
      ) : (
        <svg className="mini-ring" viewBox="0 0 16 16" aria-hidden="true">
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
  onAction,
}: {
  id: string;
  fallback: TransferRecord;
  panel: PanelProgress;
  open: boolean;
  busy: boolean;
  onDismiss: (id: string) => void;
  onAction: (action: "cancel" | "retry" | "reveal", id: string) => void;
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
        {record.direction === "receive" ? <ArrowDownIcon /> : <ArrowUpIcon />}
      </span>
      <span className="t-title" title={title}>
        {title}
      </span>
      <span className="t-action">
        {canCancel(record) ? (
          <button
            type="button"
            data-act="cancel"
            title={record.direction === "receive" ? "取消接收" : "取消发送"}
            aria-label={record.direction === "receive" ? "取消接收" : "取消发送"}
            disabled={busy}
            onClick={() => onAction("cancel", record.transferId)}
          >
            <XIcon />
          </button>
        ) : null}
        {canRetry(record) ? (
          <button
            type="button"
            data-act="retry"
            title="重新发送"
            aria-label="重新发送"
            disabled={busy}
            onClick={() => onAction("retry", record.transferId)}
          >
            <ArrowClockwiseIcon />
          </button>
        ) : null}
        {canReveal(record) ? (
          <button
            type="button"
            data-act="reveal"
            title="在文件夹中显示"
            aria-label="在文件夹中显示"
            disabled={busy}
            onClick={() => onAction("reveal", record.transferId)}
          >
            <FolderOpenIcon />
          </button>
        ) : null}
        {isTerminal(record) ? (
          <button
            type="button"
            data-act="dismiss"
            title="移除记录"
            aria-label="移除记录"
            disabled={busy}
            onClick={() => onDismiss(record.transferId)}
          >
            <MinusIcon />
          </button>
        ) : null}
      </span>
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
    const workbench = document.querySelector(".workbench");
    if (!workbench) return;
    const sync = () => {
      if (workbench.getAttribute("data-drag")) setOpen(false);
    };
    sync();
    const observer = new MutationObserver(sync);
    observer.observe(workbench, { attributes: true, attributeFilter: ["data-drag"] });
    return () => observer.disconnect();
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

  async function runAction(action: "cancel" | "retry" | "reveal", id: string) {
    if (pendingIds.current.has(id) || pendingIds.current.has("*")) return;
    pendingIds.current.add(id);
    setBusy(true);
    setError(undefined);
    try {
      if (action === "cancel") await cancelTransfer(id);
      else if (action === "retry") await retryTransfer(id);
      else await revealTransfer(id);
    } catch (reason) {
      const message = String(reason);
      if (!(action === "cancel" && message === "该记录无法取消")) setError(message);
    } finally {
      pendingIds.current.delete(id);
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
                    onAction={runAction}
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
                    onAction={runAction}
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

export { canReveal, runAction };
async function runAction(action: "cancel" | "retry" | "reveal", id: string): Promise<void> {
  if (action === "cancel") await cancelTransfer(id);
  else if (action === "retry") await retryTransfer(id);
  else await revealTransfer(id);
}
