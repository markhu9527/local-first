import { useEffect, useRef, useState } from "react";
import { PinMarker } from "@/device-list";
import {
  pendingReceives,
  receiveChoice,
  respondToTransfer,
  secondsLeft,
  type PendingReceive,
  type TransferRecord,
} from "@/transfer";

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

function ReceivePrompt({
  head,
  queued,
  left,
}: {
  head: PendingReceive;
  queued: number;
  left: number;
}): React.JSX.Element {
  const dialogRef = useRef<HTMLDialogElement>(null);
  const allRef = useRef<HTMLInputElement>(null);
  const busyId = useRef<string | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | undefined>(undefined);
  const [selected, setSelected] = useState(
    () => new Set(head.pending.files.map((file) => file.index)),
  );
  const choice = receiveChoice(head.pending.files, selected);
  const total = head.pending.files
    .reduce((sum, file) => sum + BigInt(file.size), BigInt(0))
    .toString();
  const locked = busy || left === 0;

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (!dialog.open) dialog.showModal();
    return () => {
      if (dialog.open) dialog.close();
    };
  }, []);

  useEffect(() => {
    if (allRef.current) allRef.current.indeterminate = choice.mixed;
  }, [choice.mixed]);

  async function decide(indices: number[]) {
    if (busyId.current === head.transferId) return;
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

  function toggleAll() {
    if (locked) return;
    setSelected(choice.all ? new Set() : new Set(head.pending.files.map((file) => file.index)));
  }

  function toggleFile(index: number) {
    if (locked) return;
    setSelected((current) => {
      const next = new Set(current);
      if (next.has(index)) next.delete(index);
      else next.add(index);
      return next;
    });
  }

  return (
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
        {queued > 0 && <span className="receive-queue">另有 {queued} 个请求等待</span>}
        <span>共 {formatSize(total)}</span>
      </div>
      <div className="file-list">
        <label className="receive-all">
          <input
            ref={allRef}
            type="checkbox"
            checked={choice.all}
            disabled={locked}
            onChange={toggleAll}
          />
          <span className="name">全选</span>
          <span className="size">
            已选 {choice.indices.length} / {head.pending.files.length}
          </span>
        </label>
        {head.pending.files.map((file) => (
          <label className="receive-file" key={file.index}>
            <input
              type="checkbox"
              checked={selected.has(file.index)}
              disabled={locked}
              onChange={() => toggleFile(file.index)}
            />
            <span className="name">{file.name}</span>
            <span className="size">{formatSize(file.size)}</span>
          </label>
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
            disabled={locked}
            onClick={() => decide([])}
          >
            拒绝
          </button>
          <button
            className="send-button"
            type="button"
            disabled={locked || choice.indices.length === 0}
            onClick={() => {
              if (choice.indices.length === 0) return;
              void decide(choice.indices);
            }}
          >
            {choice.label}
          </button>
        </span>
      </div>
      {error && (
        <p className="receive-error" role="alert">
          {error}
        </p>
      )}
    </dialog>
  );
}

export function ReceiveDialog({
  records,
}: {
  records: readonly TransferRecord[];
}): React.JSX.Element | null {
  const queue = pendingReceives(records);
  const head = queue[0];
  const seenWaiting = useRef(new Set<string>());
  const previous = useRef(new Map<string, TransferRecord["state"]>());
  const [now, setNow] = useState(() => Date.now());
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

  if (!head && !toast) return null;

  const left = head ? secondsLeft(head.pending.expiresAt, now) : 0;

  return (
    <>
      {toast && (
        <p className="receive-toast" role="status">
          {toast}
        </p>
      )}
      {head && (
        <ReceivePrompt key={head.transferId} head={head} queued={queue.length - 1} left={left} />
      )}
    </>
  );
}
