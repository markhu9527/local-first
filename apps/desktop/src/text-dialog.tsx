import { CheckIcon } from "@phosphor-icons/react/Check";
import { ClockIcon } from "@phosphor-icons/react/Clock";
import { CopyIcon } from "@phosphor-icons/react/Copy";
import { EyeIcon } from "@phosphor-icons/react/Eye";
import { TextTIcon } from "@phosphor-icons/react/TextT";
import { WarningCircleIcon } from "@phosphor-icons/react/WarningCircle";
import { type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { ActionIcon } from "@/action-icon";
import { PinMarker } from "@/device-list";
import { errorMessage, uiError, type UiError } from "@/i18n/errors";
import type { Receipt } from "@/text-flow";
import { canCancel, cancelTransfer, copyText, type TextAction, type TextRecord } from "@/transfer";
import "./text-dialog.css";

const mac = import.meta.env.IS_MACOS;

function TextDialog({
  className,
  children,
  onClose,
}: {
  className: string;
  children: ReactNode;
  onClose?: () => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = ref.current;
    if (!dialog) return;
    dialog.showModal();
    const initial = dialog.querySelector<HTMLElement>("[data-autofocus]") ?? dialog;
    initial.focus({ preventScroll: true });
    return () => dialog.close();
  }, []);

  return (
    <dialog
      ref={ref}
      className={`receive-dialog text-dialog ${className}`}
      data-os={mac ? "mac" : "win"}
      aria-labelledby="dialog-title"
      onCancel={(event) => {
        event.preventDefault();
        onClose?.();
      }}
      onKeyDown={(event) => {
        if (event.nativeEvent.isComposing) return;
        if (event.key === "Escape" || (mac && event.metaKey && event.key === ".")) {
          event.preventDefault();
          event.stopPropagation();
          onClose?.();
        }
      }}
    >
      {children}
    </dialog>
  );
}

function CancelReceive({ record }: { record: TextRecord }) {
  const { t } = useTranslation();
  const cancelling = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<UiError>();
  const allowed = canCancel(record);

  async function cancel() {
    if (!allowed || cancelling.current) return;
    cancelling.current = true;
    setBusy(true);
    setError(undefined);
    try {
      // 即使取消成功也等 acceptText 给出本笔的最终结果。
      await cancelTransfer(record.transferId);
    } catch (cause) {
      cancelling.current = false;
      setError(uiError(cause));
      setBusy(false);
    }
  }

  return (
    <>
      {allowed && error && (
        <p className="text-error" role="alert">
          {errorMessage(t, error)}
        </p>
      )}
      <button type="button" className="ghost-button" disabled={busy || !allowed} onClick={cancel}>
        {t("actions.cancelReceive")}
      </button>
    </>
  );
}

type TextOfferProps = {
  record: TextRecord;
  size: string;
  queued: number;
} & (
  | {
      phase: "offer";
      left: number;
      decide: (action: TextAction | "reject") => void;
      notice?: ReactNode;
    }
  | { phase: "receiving" }
);

export function TextOffer(props: TextOfferProps) {
  const { t } = useTranslation();
  const { record, queued, size } = props;
  const waiting = props.phase === "offer";
  const actions = waiting && [
    <ActionIcon
      key="copy"
      className="send-button"
      label={t("receive.acceptCopy")}
      tip={t("receive.acceptCopy")}
      onClick={() => props.decide("copy")}
    >
      <CopyIcon />
    </ActionIcon>,
    <ActionIcon
      key="view"
      className="ghost-button"
      label={t("receive.acceptView")}
      tip={t("receive.acceptView")}
      onClick={() => props.decide("view")}
    >
      <EyeIcon />
    </ActionIcon>,
    <button
      type="button"
      key="reject"
      className="ghost-button decline"
      onClick={() => props.decide("reject")}
    >
      {t("receive.reject")}
    </button>,
  ];

  return (
    <TextDialog className="text-offer">
      <div className="dialog-head">
        <PinMarker platform={record.peer.platform} />
        <div className="receive-source">
          <h2 id="dialog-title" tabIndex={-1} data-autofocus>
            {t("receive.from", { name: record.peer.displayName })}
          </h2>
          <div className="receive-meta">
            {waiting ? (
              <span className="receive-countdown">
                <ClockIcon />
                {t("receive.countdown", { count: props.left })}
              </span>
            ) : (
              <span role="status">{t("receive.receivingText")}</span>
            )}
            {queued > 0 && (
              <span className="receive-queue">{t("receive.queued", { count: queued })}</span>
            )}
          </div>
        </div>
      </div>
      <div className="text-summary">
        <TextTIcon />
        <span>{t("panel.plainText")}</span>
        <span className="size">{size}</span>
      </div>
      <div
        className="text-foot"
        onClickCapture={(event) => {
          if (event.detail > 1) event.stopPropagation();
        }}
      >
        {actions ? mac ? actions.reverse() : actions : <CancelReceive record={record} />}
      </div>
      {waiting && props.notice}
    </TextDialog>
  );
}

export function TextViewer({
  receipt,
  size,
  queued,
  nextExpiry,
  onClose,
}: {
  receipt: Extract<Receipt, { phase: "view" }>;
  size: string;
  queued: number;
  nextExpiry: number;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const { record } = receipt;
  const copying = useRef(false);
  const [failed, setFailed] = useState(receipt.copyFailed);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1500);
    return () => window.clearTimeout(timer);
  }, [copied]);

  async function copy() {
    if (copying.current) return;
    copying.current = true;
    setCopied(false);
    try {
      await copyText(receipt.text);
      setFailed(false);
      setCopied(true);
    } catch {
      setFailed(true);
    } finally {
      copying.current = false;
    }
  }

  return (
    <TextDialog className="text-viewer" onClose={onClose}>
      <div className="dialog-head">
        <PinMarker platform={record.peer.platform} />
        <div className="receive-source">
          <h2 id="dialog-title">{t("receive.receivedText")}</h2>
          <p>
            {t("receive.from", { name: record.peer.displayName })} · {size}
          </p>
        </div>
        <ActionIcon
          className="copy-tool"
          data-copied={copied}
          label={t("receive.copyAll")}
          tip={t(copied ? "receive.copied" : failed ? "receive.retryCopy" : "receive.copyAll")}
          onClick={(event) => {
            if (event.detail < 2) void copy();
          }}
        >
          {copied ? <CheckIcon /> : <CopyIcon />}
        </ActionIcon>
        <span role="status" className="sr-only">
          {copied && t("receive.copiedAll")}
        </span>
      </div>
      {queued > 0 && (
        <p className="receive-queue">
          {t("receive.queued", { count: queued })} ·{" "}
          {t("receive.nextExpiry", { count: nextExpiry })}
        </p>
      )}
      {failed && (
        <p className="text-error" role="alert">
          <WarningCircleIcon />
          {t("errors.clipboardWriteFailed")}
        </p>
      )}
      <div
        className="read-content"
        role="document"
        // biome-ignore lint/a11y/noNoninteractiveTabindex: 键盘用户需要能返回正文滚动和选择文字。
        tabIndex={0}
        data-autofocus
        aria-label={t("receive.body")}
        dir="auto"
        onKeyDown={(event) => {
          if (event.key.toLowerCase() !== "a" || !(mac ? event.metaKey : event.ctrlKey)) return;
          event.preventDefault();
          window.getSelection()?.selectAllChildren(event.currentTarget);
        }}
      >
        {receipt.text}
      </div>
      <div className="text-foot">
        <span className="text-hint">{t("receive.forgetOnClose")}</span>
        <button type="button" className="ghost-button" onClick={onClose}>
          {t("window.close")}
        </button>
      </div>
    </TextDialog>
  );
}
