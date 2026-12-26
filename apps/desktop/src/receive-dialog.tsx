import {
  type ReactNode,
  useEffect,
  useLayoutEffect,
  useMemo,
  useReducer,
  useRef,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import { errorMessage, uiError, type UiError } from "@/i18n/errors";
import { PinMarker } from "@/device-list";
import { TextOffer, TextViewer } from "@/text-dialog";
import { type Receipt, receiveQueue, settleReceipt } from "@/text-flow";
import {
  acceptText,
  pendingReceives,
  receiveChoice,
  respondToTransfer,
  secondsLeft,
  transferStatus,
  type PendingReceive,
  type TextAction,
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
  left,
  notice,
}: {
  head: Extract<PendingReceive, { kind: "files" }>;
  queued: number;
  left: number;
  notice?: ReactNode;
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
  const locked = busy || left === 0;

  useLayoutEffect(() => {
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
    if (busyId.current === head.transferId || Date.now() >= expiresAt) return;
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
      {notice}
    </dialog>
  );
}

type Notice = { transferId: string } & (
  | { kind: "expired" }
  | { kind: "copied" }
  | { kind: "error"; error: UiError }
);

function ReceiveNotice({ notice, record }: { notice: Notice; record?: TransferRecord }) {
  const { t } = useTranslation();
  const state = record?.state;
  let message: string;
  if (notice.kind === "copied") message = t("receive.receivedAndCopied");
  else if (
    notice.kind === "expired" ||
    (state?.kind === "rejected" && state.reason === "timeout") ||
    (state?.kind === "failed" && state.reason === "decisionTimeout")
  )
    message = t("receive.expired");
  else if (record && state?.kind === "cancelled")
    message = transferStatus(t, record) ?? t("status.cancelled");
  else message = errorMessage(t, notice.error);
  return (
    <p className="receive-toast" role="status" data-kind={notice.kind}>
      {message}
    </p>
  );
}

export function useReceives(records: readonly TransferRecord[]) {
  const pending = useMemo(() => pendingReceives(records), [records]);
  const previousWaiting = useRef(new Set<string>());
  const [answered, setAnswered] = useState(() => new Set<string>());
  const operation = useRef<{ transferId?: string; token: number }>({ token: 0 });
  const [receipt, setReceipt] = useState<Receipt>();
  const [notice, setNotice] = useState<Notice>();
  const [, tick] = useReducer((value: number) => value + 1, 0);
  const now = Date.now();
  const { head, count, expiresAt } = receiveQueue(
    pending,
    answered,
    now,
    receipt?.record.transferId,
  );

  useEffect(() => {
    if (!pending.length) return;
    const timer = window.setInterval(tick, 250);
    return () => window.clearInterval(timer);
  }, [pending.length]);

  useEffect(() => {
    const timedOut = records.find(
      (record) =>
        record.state.kind === "rejected" &&
        record.state.reason === "timeout" &&
        previousWaiting.current.has(record.transferId),
    );
    const waiting = new Set(pending.map((record) => record.transferId));
    previousWaiting.current = waiting;
    // 命令可能先于清除 pending 的快照返回，期间不能把已答复的请求再弹出来。
    setAnswered((ids) => {
      const retained = [...ids].filter((id) => waiting.has(id));
      return retained.length === ids.size ? ids : new Set(retained);
    });
    if (timedOut) setNotice({ kind: "expired", transferId: timedOut.transferId });
  }, [records, pending]);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(undefined), 3000);
    return () => window.clearTimeout(timer);
  }, [notice]);

  async function decide(action: TextAction | "reject") {
    if (head?.kind !== "text" || Date.now() >= head.pending.expiresAt) return;
    const { transferId } = head;
    if (receipt || operation.current.transferId === transferId) return;
    const next = { transferId, token: operation.current.token + 1 };
    operation.current = next;
    setAnswered((ids) => new Set(ids).add(transferId));
    setNotice(undefined);
    try {
      if (action === "reject") {
        await respondToTransfer(transferId, []);
        return;
      }
      // 在调用命令前保存本笔的来源和令牌。后续快照只决定是否可以取消。
      setReceipt({ phase: "receiving", record: head, token: next.token });
      const result = await acceptText(transferId, action);
      if (operation.current !== next) return;
      setReceipt((current) => settleReceipt(current, next.token, result));
      if (result.kind === "copied") setNotice({ kind: "copied", transferId });
    } catch (cause) {
      if (operation.current !== next) return;
      setReceipt(undefined);
      setNotice({ kind: "error", transferId, error: uiError(cause) });
    } finally {
      if (operation.current === next) operation.current = { token: next.token };
    }
  }

  function closeReceipt() {
    if (receipt?.phase !== "view") return;
    // React 可保留上一轮状态。关闭时也断开这份一次性结果对正文的引用。
    receipt.text = "";
    setReceipt(undefined);
  }

  const toast = notice ? (
    <ReceiveNotice
      notice={notice}
      record={records.find((item) => item.transferId === notice.transferId)}
    />
  ) : null;
  return { records, receipt, head, count, expiresAt, now, decide, closeReceipt, toast };
}

export function ReceiveDialog({
  records,
  receipt,
  head,
  count,
  expiresAt,
  now,
  decide,
  closeReceipt,
  toast,
}: ReturnType<typeof useReceives>) {
  if (receipt?.phase === "view") {
    return (
      <TextViewer
        key={receipt.token}
        receipt={receipt}
        size={formatSize(receipt.record.totalBytes)}
        queued={count}
        nextExpiry={secondsLeft(expiresAt, now)}
        onClose={closeReceipt}
      />
    );
  }
  if (receipt) {
    const record = records.find((item) => item.transferId === receipt.record.transferId);
    return (
      <TextOffer
        key={receipt.record.transferId}
        phase="receiving"
        record={record?.kind === "text" ? record : receipt.record}
        size={formatSize(receipt.record.totalBytes)}
        queued={count}
      />
    );
  }
  if (!head) return toast;
  const left = secondsLeft(head.pending.expiresAt, now);
  return head.kind === "files" ? (
    <ReceivePrompt
      key={head.transferId}
      head={head}
      queued={count - 1}
      left={left}
      notice={toast}
    />
  ) : (
    <TextOffer
      key={head.transferId}
      phase="offer"
      record={head}
      size={formatSize(head.totalBytes)}
      queued={count - 1}
      left={left}
      decide={decide}
      notice={toast}
    />
  );
}
