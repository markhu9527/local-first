import { invoke, isTauri } from "@tauri-apps/api/core";
import type { TFunction } from "i18next";
import { useEffect, useState } from "react";
import type { DeviceInfo } from "@/discovery";
import type { PanelProgress } from "@/panel-progress";
import type { PeerProgress } from "@/peer-progress";

export type TransferDirection = "send" | "receive";

export type RecordState =
  | { kind: "connecting" }
  | { kind: "waiting" }
  | { kind: "sending" }
  | { kind: "receiving" }
  | { kind: "completed" }
  | { kind: "rejected"; reason: "busy" | "declined" | "invalid" | "timeout" }
  | {
      kind: "cancelled";
      by: "local" | "peer";
      reason: "user" | "shutdown" | "protocol" | "storage";
    }
  | {
      kind: "failed";
      reason:
        | "connect"
        | "storage"
        | "peerStorage"
        | "io"
        | "protocol"
        | "decisionTimeout"
        | "decisionDropped"
        | "unknown";
    };

export type OfferedFile = {
  index: number;
  name: string;
  size: string;
};

type PendingInfo = {
  expiresAt: number;
};

export type PendingOffer = PendingInfo & { files: OfferedFile[] };

type RecordBase = {
  transferId: string;
  direction: TransferDirection;
  peer: DeviceInfo;
  transferredBytes: string;
  totalBytes: string;
  state: RecordState;
  startedAt: number;
  endedAt?: number;
  hadLaterSend?: boolean;
};

export type FileRecord = RecordBase & {
  kind: "files";
  fileCount: number;
  firstFileName: string;
  acceptedCount: number | null;
  pending?: PendingOffer;
};

export type TextRecord = RecordBase & {
  kind: "text";
  pending?: PendingInfo;
};

export type TransferRecord = FileRecord | TextRecord;

export type PendingReceive = TransferRecord & { pending: PendingInfo };

export type TransferSnapshot = {
  sequence: number;
  records: TransferRecord[];
};

export type TransferProgress = {
  transferId: string;
  transferredBytes: string;
};

const activeKinds = new Set(["connecting", "waiting", "sending", "receiving"]);

function isSnapshot(next: TransferSnapshot | TransferProgress): next is TransferSnapshot {
  return "sequence" in next;
}

function bytesGreater(left: string, right: string) {
  return BigInt(left) > BigInt(right);
}

export function advanceProgress(
  record: TransferRecord | undefined,
  next: TransferProgress,
): TransferRecord | undefined {
  if (
    !record ||
    record.transferId !== next.transferId ||
    !activeKinds.has(record.state.kind) ||
    !bytesGreater(next.transferredBytes, record.transferredBytes)
  ) {
    return undefined;
  }
  return { ...record, transferredBytes: next.transferredBytes };
}

export function readTransfers(): Promise<TransferSnapshot> {
  return invoke<TransferSnapshot>("transfer_snapshot");
}

export function pickAndSend(deviceId: string): Promise<string | null> {
  return invoke<string | null>("transfer_pick_and_send", { deviceId });
}

export function sendText(deviceId: string, text: string): Promise<string> {
  return invoke<string>("transfer_send_text", { deviceId, text });
}

export function readClipboard(): Promise<string> {
  return invoke<string>("transfer_read_clipboard");
}

export function sendClipboard(deviceId: string): Promise<string> {
  return invoke<string>("transfer_send_clipboard", { deviceId });
}

export function copyText(text: string): Promise<void> {
  return invoke("transfer_copy_text", { text });
}

export function canRetry(record: TransferRecord): boolean {
  if (record.kind !== "files" || record.direction !== "send") return false;
  switch (record.state.kind) {
    case "rejected":
      return record.state.reason !== "invalid";
    case "failed":
    case "cancelled":
      return true;
    default:
      return false;
  }
}

export function retryIdsByPeer(records: readonly TransferRecord[]): Map<string, string[]> {
  const grouped = new Map<string, string[]>();
  for (const record of records) {
    if (!canRetry(record)) continue;
    const ids = grouped.get(record.peer.deviceId);
    if (ids) ids.push(record.transferId);
    else grouped.set(record.peer.deviceId, [record.transferId]);
  }
  return grouped;
}

export function retryTransfer(transferId: string): Promise<string> {
  return invoke<string>("transfer_retry", { transferId });
}

export async function retryTransfers(ids: readonly string[]): Promise<unknown[]> {
  const errors: unknown[] = [];
  for (const transferId of ids) {
    try {
      await retryTransfer(transferId);
    } catch (error) {
      errors.push(error);
    }
  }
  return errors;
}

export function respondToTransfer(transferId: string, indices: number[]): Promise<void> {
  return invoke("transfer_respond", { transferId, indices });
}

export type TextAction = "copy" | "view";
export type TextResult = { kind: "copied" } | { kind: "view"; text: string; copyFailed: boolean };

export function acceptText(transferId: string, action: TextAction): Promise<TextResult> {
  return invoke("transfer_accept_text", { transferId, action });
}

export function receiveChoice(files: readonly OfferedFile[], selected: ReadonlySet<number>) {
  const indices: number[] = [];
  let selectedBytes = BigInt(0);
  for (const file of files) {
    if (!selected.has(file.index)) continue;
    indices.push(file.index);
    selectedBytes += BigInt(file.size);
  }
  const all = files.length > 0 && indices.length === files.length;
  const mixed = indices.length > 0 && indices.length < files.length;
  return {
    indices,
    selectedBytes: selectedBytes.toString(),
    all,
    mixed,
  };
}

export function canCancel(record: TransferRecord): boolean {
  if (record.direction === "send") {
    return (
      record.state.kind === "connecting" ||
      record.state.kind === "waiting" ||
      record.state.kind === "sending"
    );
  }
  return record.direction === "receive" && record.state.kind === "receiving";
}

export type CancelAction = {
  ids: string[];
  labelKey: "cancelSend" | "cancelReceive" | "cancelBoth";
};

export function cancelActionsByPeer(records: readonly TransferRecord[]): Map<string, CancelAction> {
  const grouped = new Map<string, { ids: string[]; send: boolean; receive: boolean }>();
  for (const record of records) {
    if (!canCancel(record)) continue;
    const current = grouped.get(record.peer.deviceId) ?? { ids: [], send: false, receive: false };
    current.ids.push(record.transferId);
    if (record.direction === "send") current.send = true;
    else current.receive = true;
    grouped.set(record.peer.deviceId, current);
  }
  const actions = new Map<string, CancelAction>();
  for (const [deviceId, current] of grouped) {
    actions.set(deviceId, {
      ids: current.ids,
      labelKey:
        current.send && current.receive
          ? "cancelBoth"
          : current.send
            ? "cancelSend"
            : "cancelReceive",
    });
  }
  return actions;
}

export function cancelTransfer(transferId: string): Promise<void> {
  return invoke("transfer_cancel", { transferId });
}

export function revealTransfer(transferId: string): Promise<void> {
  return invoke("transfer_reveal", { transferId });
}

export function dismissTransfer(transferId?: string): Promise<void> {
  return transferId === undefined
    ? invoke("transfer_dismiss", {})
    : invoke("transfer_dismiss", { transferId });
}

export async function cancelTransfers(ids: readonly string[]): Promise<unknown[]> {
  const snapshot = [...ids];
  const results = await Promise.allSettled(snapshot.map(cancelTransfer));
  return results.flatMap((result) => (result.status === "rejected" ? [result.reason] : []));
}

export function pendingReceives(records: readonly TransferRecord[]): PendingReceive[] {
  return records.filter(
    (record): record is PendingReceive =>
      record.direction === "receive" &&
      record.state.kind === "waiting" &&
      record.pending !== undefined,
  );
}

export function secondsLeft(expiresAt: number, now: number): number {
  return Math.max(0, Math.ceil((expiresAt - now) / 1000));
}

export function latestByPeer(records: readonly TransferRecord[]): Map<string, TransferRecord> {
  const latest = new Map<string, TransferRecord>();
  for (const record of records) latest.set(record.peer.deviceId, record);
  return latest;
}

export function transferPercent(record: TransferRecord) {
  const total = BigInt(record.totalBytes);
  if (total === BigInt(0)) return 0;
  const percent = (BigInt(record.transferredBytes) * BigInt(100)) / total;
  return percent > BigInt(100) ? 100 : Number(percent);
}

export function canReveal(record: TransferRecord): boolean {
  return (
    record.kind === "files" && record.direction === "receive" && record.state.kind === "completed"
  );
}

export function splitTransfers(records: readonly TransferRecord[]): {
  active: TransferRecord[];
  ended: TransferRecord[];
} {
  const indexed = records.map((record, index) => ({ record, index }));
  const active = indexed
    .filter(({ record }) => activeKinds.has(record.state.kind))
    .sort(
      (left, right) => right.record.startedAt - left.record.startedAt || right.index - left.index,
    )
    .map(({ record }) => record);
  const ended = indexed
    .filter(({ record }) => !activeKinds.has(record.state.kind))
    .sort((left, right) => {
      const leftAt = left.record.endedAt ?? left.record.startedAt;
      const rightAt = right.record.endedAt ?? right.record.startedAt;
      return rightAt - leftAt || right.index - left.index;
    })
    .map(({ record }) => record);
  return { active, ended };
}

export function transferTitle(t: TFunction, record: TransferRecord): string {
  if (record.kind === "text") return t("panel.plainText");
  const count =
    record.direction === "receive" ? (record.acceptedCount ?? record.fileCount) : record.fileCount;
  return count > 1
    ? t("panel.multiple", { name: record.firstFileName, count })
    : record.firstFileName;
}

function cancelledLabel(t: TFunction, record: TransferRecord) {
  if (record.state.kind !== "cancelled") return undefined;
  if (record.state.by === "local") return t("status.cancelled");
  return record.state.reason === "shutdown" ? t("status.peerLeft") : t("status.peerCancelled");
}

const sendRejections = {
  declined: "status.declined",
  timeout: "status.noResponse",
  busy: "status.busy",
  invalid: "status.invalid",
} as const;

const sendFailures = {
  connect: "status.connect",
  storage: "status.storage",
  peerStorage: "status.peerStorage",
  decisionTimeout: "status.noResponse",
  io: "status.disconnected",
  protocol: "status.disconnected",
  decisionDropped: "status.disconnected",
  unknown: "status.disconnected",
} as const;

export function transferStatus(t: TFunction, record: TransferRecord): string | undefined {
  if (record.direction === "receive") {
    switch (record.state.kind) {
      case "waiting":
        return t("status.incoming");
      case "receiving":
        return `↓ ${transferPercent(record)}%`;
      case "completed":
        return t("status.received");
      case "rejected":
        return record.state.reason === "timeout" ? t("status.timeout") : t("status.rejected");
      case "failed":
        if (record.state.reason === "decisionTimeout") return t("status.timeout");
        if (record.state.reason === "storage")
          return t(record.kind === "text" ? "status.textReceive" : "errors.saveFailed");
        if (record.state.reason === "peerStorage")
          return t(record.kind === "text" ? "status.peerTextRead" : "status.peerRead");
        return t("status.disconnected");
      case "cancelled":
        return cancelledLabel(t, record);
      default:
        return undefined;
    }
  }
  if (record.direction !== "send") return undefined;
  switch (record.state.kind) {
    case "connecting":
      return t("status.connecting");
    case "waiting":
      return t("status.waiting");
    case "sending":
      return `↑ ${transferPercent(record)}%`;
    case "completed":
      return record.kind === "files" &&
        record.acceptedCount !== null &&
        record.acceptedCount > 0 &&
        record.acceptedCount < record.fileCount
        ? t("status.partial", { accepted: record.acceptedCount, count: record.fileCount })
        : t("status.delivered");
    case "rejected":
      if (record.kind === "text" && record.state.reason === "invalid")
        return t("status.invalidText");
      return t(sendRejections[record.state.reason]);
    case "failed":
      if (record.kind === "text") {
        if (record.state.reason === "storage") return t("status.textRead");
        if (record.state.reason === "peerStorage") return t("status.peerTextReceive");
      }
      return t(sendFailures[record.state.reason]);
    case "cancelled":
      return cancelledLabel(t, record);
    default:
      return undefined;
  }
}

export function mergeTransfer(
  current: TransferSnapshot | undefined,
  next: TransferSnapshot | TransferProgress,
): TransferSnapshot | undefined {
  if (!isSnapshot(next)) {
    if (!current) return current;
    const record = current.records.find((entry) => entry.transferId === next.transferId);
    const advanced = advanceProgress(record, next);
    if (!advanced) return current;
    return {
      sequence: current.sequence,
      records: current.records.map((entry) =>
        entry.transferId === next.transferId ? advanced : entry,
      ),
    };
  }
  if (!current) return next;
  if (next.sequence <= current.sequence) return current;
  return {
    sequence: next.sequence,
    records: next.records.map((record) => {
      const previous = current.records.find((entry) => entry.transferId === record.transferId);
      return previous && bytesGreater(previous.transferredBytes, record.transferredBytes)
        ? { ...record, transferredBytes: previous.transferredBytes }
        : record;
    }),
  };
}

function indexRecords(records: readonly TransferRecord[]) {
  return new Map(records.map((record, index) => [record.transferId, index]));
}

function publishSnapshot(snapshot: TransferSnapshot): TransferSnapshot {
  return { sequence: snapshot.sequence, records: snapshot.records.slice() };
}

export function subscribeTransfers(
  onSnapshot: (next: TransferSnapshot) => void,
  onError: (error: unknown) => void,
  onProgress?: (record: TransferRecord) => void,
): () => void {
  let active = true;
  let current: TransferSnapshot | undefined;
  let records: TransferRecord[] = [];
  let indexById = new Map<string, number>();

  function acceptSnapshot(next: TransferSnapshot) {
    const merged = mergeTransfer(current, next);
    if (merged === current || !merged) return;
    current = merged;
    records = merged.records.slice();
    indexById = indexRecords(records);
    onSnapshot(publishSnapshot({ sequence: merged.sequence, records }));
  }

  function handleChanged(event: Event) {
    acceptSnapshot((event as CustomEvent<TransferSnapshot>).detail);
  }

  function handleProgress(event: Event) {
    const progress = (event as CustomEvent<TransferProgress>).detail;
    if (!onProgress) {
      const merged = mergeTransfer(current, progress);
      if (merged === current || !merged) return;
      current = merged;
      records = merged.records.slice();
      indexById = indexRecords(records);
      onSnapshot(publishSnapshot({ sequence: merged.sequence, records }));
      return;
    }
    const index = indexById.get(progress.transferId);
    if (index === undefined) return;
    const advanced = advanceProgress(records[index], progress);
    if (!advanced) return;
    records[index] = advanced;
    if (current) current = { sequence: current.sequence, records };
    onProgress(advanced);
  }

  window.addEventListener("transfers-changed", handleChanged);
  window.addEventListener("transfer-progress", handleProgress);
  queueMicrotask(async () => {
    if (!active) return;
    try {
      const snapshot = await readTransfers();
      if (active) acceptSnapshot(snapshot);
    } catch (error) {
      if (active) onError(error);
    }
  });

  return () => {
    active = false;
    window.removeEventListener("transfers-changed", handleChanged);
    window.removeEventListener("transfer-progress", handleProgress);
  };
}

export function useTransfers(
  progress: PeerProgress,
  panel: PanelProgress,
): TransferSnapshot | undefined {
  const [snapshot, setSnapshot] = useState<TransferSnapshot>();
  useEffect(() => {
    if (!isTauri()) return;
    const stop = subscribeTransfers(
      (next) => {
        progress.replace(next.records);
        panel.replace(next.records);
        setSnapshot(next);
      },
      console.error,
      (record) => {
        progress.update(record);
        panel.update(record);
      },
    );
    return () => {
      stop();
      progress.dispose();
      panel.dispose();
    };
  }, [progress, panel]);
  return snapshot;
}
