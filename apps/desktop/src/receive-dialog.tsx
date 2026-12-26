import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { errorMessage, uiError, type UiError } from "@/i18n/errors";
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

function FileName({ name }: { name: string }) {
  // 给扩展名和末尾的版本号留出空间，只省略前半段中放不下的部分。
  const chars = Array.from(name);
  const dot = chars.lastIndexOf(".");
  const split = Math.max(0, dot > 0 ? dot - 3 : chars.length - 6, chars.length - 12);
  return (
    <span className="name" title={name}>
      <span className="file-stem">{chars.slice(0, split).join("")}</span>
      <span className="file-tail">{chars.slice(split).join("")}</span>
    </span>
  );
}

function ReceivePrompt({
  head,
  queued,
}: {
  head: Extract<PendingReceive, { kind: "files" }>;
  queued: number;
}) {
  const { t } = useTranslation();
  const { files, expiresAt } = head.pending;
  const multiple = files.length > 1;
  const FileRow = multiple ? "label" : "div";
  const dialogRef = useRef<HTMLDialogElement>(null);
  const allRef = useRef<HTMLInputElement>(null);
  const busyId = useRef<string | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<UiError>();
  const [selected, setSelected] = useState(() => new Set(files.map((file) => file.index)));
  const choice = useMemo(() => receiveChoice(files, selected), [files, selected]);
  const [left, setLeft] = useState(() => secondsLeft(expiresAt, Date.now()));
  const locked = busy || left === 0;

  useEffect(() => {
    const timer = window.setInterval(() => setLeft(secondsLeft(expiresAt, Date.now())), 250);
    return () => window.clearInterval(timer);
  }, [expiresAt]);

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
      const error = uiError(cause);
      if (error.code !== "requestExpired") setError(error);
      setBusy(false);
      busyId.current = undefined;
    }
  }

  function toggleAll() {
    if (locked) return;
    setSelected(choice.all ? new Set() : new Set(files.map((file) => file.index)));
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
      aria-describedby={multiple ? "receive-total" : "receive-files"}
      onCancel={(event) => event.preventDefault()}
    >
      <div className="dialog-head">
        <PinMarker platform={head.peer.platform} />
        <div className="receive-source">
          <strong id="dialog-title">{t("receive.from", { name: head.peer.displayName })}</strong>
          {(multiple || queued > 0) && (
            <div className="receive-meta">
              {multiple && (
                <span id="receive-total">
                  {t("receive.files", { count: files.length })} · {formatSize(head.totalBytes)}
                </span>
              )}
              {queued > 0 && (
                <span className="receive-queue">{t("receive.queued", { count: queued })}</span>
              )}
            </div>
          )}
        </div>
      </div>
      <div className="receive-files" id="receive-files">
        {multiple && (
          <label className="receive-all">
            <input
              ref={allRef}
              type="checkbox"
              checked={choice.all}
              disabled={locked}
              onChange={toggleAll}
            />
            <span className="name">{t("receive.all")}</span>
            <span className="size">
              {t("receive.selected", { selected: choice.indices.length, total: files.length })} ·{" "}
              {formatSize(choice.selectedBytes)}
            </span>
          </label>
        )}
        <div className="file-list">
          {files.map((file) => (
            <FileRow className="receive-file" key={file.index}>
              {multiple && (
                <input
                  type="checkbox"
                  checked={selected.has(file.index)}
                  disabled={locked}
                  onChange={() => toggleFile(file.index)}
                />
              )}
              <FileName name={file.name} />
              <span className="size">{formatSize(file.size)}</span>
            </FileRow>
          ))}
        </div>
      </div>
      <div className="dialog-foot">
        <span className="info">
          <span className="receive-location">{t("receive.location")}</span>
          <br />
          <span className="receive-countdown">{t("receive.countdown", { count: left })}</span>
        </span>
        <span className="buttons">
          <button
            className="ghost-button"
            type="button"
            disabled={locked}
            onClick={() => decide([])}
          >
            {t("receive.reject")}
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
            {choice.mixed
              ? t("receive.partial", { count: choice.indices.length })
              : t("receive.accept")}
          </button>
        </span>
      </div>
      {error && (
        <p className="receive-error" role="alert">
          {errorMessage(t, error)}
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
  const { t } = useTranslation();
  const queue = useMemo(() => pendingReceives(records), [records]);
  const head = queue[0];
  const previousWaiting = useRef(new Set<string>());
  const [timedOutTransfer, setTimedOutTransfer] = useState<string>();

  useEffect(() => {
    const timedOut = records.find(
      (record) =>
        record.state.kind === "rejected" &&
        record.state.reason === "timeout" &&
        previousWaiting.current.has(record.transferId),
    );
    previousWaiting.current = new Set(queue.map((record) => record.transferId));
    if (timedOut) setTimedOutTransfer(timedOut.transferId);
  }, [records, queue]);

  useEffect(() => {
    if (!timedOutTransfer) return;
    const timer = window.setTimeout(() => setTimedOutTransfer(undefined), 3000);
    return () => window.clearTimeout(timer);
  }, [timedOutTransfer]);

  if (!head && !timedOutTransfer) return null;

  return (
    <>
      {timedOutTransfer && (
        <p className="receive-toast" role="status">
          {t("receive.expired")}
        </p>
      )}
      {head?.kind === "files" && (
        <ReceivePrompt key={head.transferId} head={head} queued={queue.length - 1} />
      )}
    </>
  );
}
