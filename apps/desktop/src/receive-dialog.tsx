import { useEffect, useRef, useState } from "react";
import { PinMarker } from "@/device-list";
import { pendingReceives, respondToTransfer, secondsLeft, type TransferRecord } from "@/transfer";

const units = ["B", "KiB", "MiB", "GiB", "TiB"];

export function formatSize(bytes: string): string {
  let value = BigInt(bytes);
  if (value < BigInt(1024)) return `${value} B`;
  let unit = 0;
  let whole = value;
  let frac = BigInt(0);
  while (whole >= BigInt(1024) && unit < units.length - 1) {
    frac = ((whole % BigInt(1024)) * BigInt(10)) / BigInt(1024);
    whole /= BigInt(1024);
    unit += 1;
    value = whole;
  }
  return `${value}.${frac} ${units[unit]}`;
}

export function ReceiveDialog({
  records,
}: {
  records: readonly TransferRecord[];
}): React.JSX.Element | null {
  const queue = pendingReceives(records);
  const head = queue[0];
  const dialogRef = useRef<HTMLDialogElement>(null);
  const busyId = useRef<string | undefined>(undefined);
  const seenWaiting = useRef(new Set<string>());
  const previous = useRef(new Map<string, TransferRecord["state"]>());
  const [now, setNow] = useState(() => Date.now());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | undefined>(undefined);
  const [toast, setToast] = useState<string | undefined>(undefined);

  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 250);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => {
    for (const record of records) {
      if (record.direction === "receive" && record.state.kind === "waiting") {
        seenWaiting.current.add(record.transferId);
      }
      const before = previous.current.get(record.transferId);
      if (
        seenWaiting.current.has(record.transferId) &&
        before?.kind === "waiting" &&
        record.state.kind === "rejected" &&
        record.state.reason === "timeout"
      ) {
        setToast("已超时，自动拒绝");
      }
      previous.current.set(record.transferId, record.state);
    }
  }, [records]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (head) {
      if (!dialog.open) dialog.showModal();
    } else if (dialog.open) {
      dialog.close();
    }
    return () => {
      if (dialog.open) dialog.close();
    };
  }, [head]);

  useEffect(() => {
    setBusy(false);
    setError(undefined);
    busyId.current = undefined;
  }, [head?.transferId]);

  if (!head && !toast) return null;

  const left = head ? secondsLeft(head.pending.expiresAt, now) : 0;
  const total = head
    ? head.pending.files.reduce((sum, file) => sum + BigInt(file.size), BigInt(0)).toString()
    : "0";

  async function decide(indices: number[]) {
    if (!head || busyId.current === head.transferId) return;
    const id = head.transferId;
    busyId.current = id;
    setBusy(true);
    setError(undefined);
    try {
      await respondToTransfer(id, indices);
    } catch (cause) {
      if (busyId.current !== id) return;
      const message = String(cause);
      if (message.includes("保存失败")) setError("保存失败");
      setBusy(false);
      busyId.current = undefined;
    }
  }

  return (
    <>
      {toast && (
        <p className="receive-toast" role="status">
          {toast}
        </p>
      )}
      {head && (
        <dialog
          ref={dialogRef}
          className="receive-dialog"
          aria-labelledby="dialog-title"
          onCancel={(event) => event.preventDefault()}
        >
          <div className="dialog-head">
            <PinMarker platform={head.peer.platform} />
            <strong id="dialog-title">
              {head.peer.displayName} 想发送 {head.pending.files.length} 个文件
            </strong>
            {queue.length > 1 && (
              <span className="receive-queue">另有 {queue.length - 1} 个请求等待</span>
            )}
            <span>共 {formatSize(total)}</span>
          </div>
          <div className="file-list">
            {head.pending.files.map((file) => (
              <div className="receive-file" key={file.index}>
                <span className="name">{file.name}</span>
                <span className="size">{formatSize(file.size)}</span>
              </div>
            ))}
          </div>
          <div className="dialog-foot">
            <span className="info">
              <span className="receive-location">保存到「下载」</span>
              <br />
              <span className="receive-countdown">{left} 秒后自动拒绝</span>
            </span>
            <span className="buttons">
              <button
                className="ghost-button"
                type="button"
                disabled={busy || left === 0}
                onClick={() => decide([])}
              >
                拒绝
              </button>
              <button
                className="send-button"
                type="button"
                disabled={busy || left === 0}
                onClick={() => decide(head.pending.files.map((file) => file.index))}
              >
                接收
              </button>
            </span>
          </div>
          {error && (
            <p className="receive-error" role="alert">
              {error}
            </p>
          )}
        </dialog>
      )}
    </>
  );
}
