import { invoke, isTauri } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import type { DeviceInfo } from "@/discovery";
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

export type PendingOffer = {
  files: OfferedFile[];
  expiresAt: number;
};

export type TransferRecord = {
  transferId: string;
  direction: TransferDirection;
  peer: DeviceInfo;
  fileCount: number;
  firstFileName: string;
  acceptedCount: number | null;
  transferredBytes: string;
  totalBytes: string;
  state: RecordState;
  startedAt: number;
  endedAt?: number;
  pending?: PendingOffer;
};

export type PendingReceive = TransferRecord & { pending: PendingOffer };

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

export function respondToTransfer(transferId: string, indices: number[]): Promise<void> {
  return invoke("transfer_respond", { transferId, indices });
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

function sendPercent(record: TransferRecord) {
  const total = BigInt(record.totalBytes);
  if (total === BigInt(0)) return 0;
  const percent = (BigInt(record.transferredBytes) * BigInt(100)) / total;
  return percent > BigInt(100) ? 100 : Number(percent);
}

function cancelledLabel(record: TransferRecord) {
  if (record.state.kind !== "cancelled") return undefined;
  if (record.state.by === "local") return "已取消";
  return record.state.reason === "shutdown" ? "对方已退出" : "对方已取消";
}

export function transferStatus(record: TransferRecord): string | undefined {
  if (record.direction === "receive") {
    switch (record.state.kind) {
      case "waiting":
        return "请求发送";
      case "receiving":
        return `↓ ${sendPercent(record)}%`;
      case "completed":
        return "已接收";
      case "rejected":
        return record.state.reason === "timeout" ? "已超时" : "已拒绝";
      case "failed":
        return {
          decisionTimeout: "已超时",
          storage: "保存失败",
          peerStorage: "对方读取文件失败",
          io: "连接中断",
          protocol: "连接中断",
          connect: "连接中断",
          decisionDropped: "连接中断",
          unknown: "连接中断",
        }[record.state.reason];
      case "cancelled":
        return cancelledLabel(record);
      default:
        return undefined;
    }
  }
  if (record.direction !== "send") return undefined;
  switch (record.state.kind) {
    case "connecting":
      return "连接中";
    case "waiting":
      return "等待对方确认";
    case "sending":
      return `↑ ${sendPercent(record)}%`;
    case "completed":
      return "已送达";
    case "rejected":
      return {
        declined: "对方已拒绝",
        timeout: "对方未响应",
        busy: "对方正忙",
        invalid: "对方无法接收这些文件",
      }[record.state.reason];
    case "failed":
      return {
        connect: "无法连接对方",
        storage: "读取文件失败",
        peerStorage: "对方保存失败",
        io: "连接中断",
        protocol: "连接中断",
        decisionTimeout: "对方未响应",
        decisionDropped: "连接中断",
        unknown: "连接中断",
      }[record.state.reason];
    case "cancelled":
      return cancelledLabel(record);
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

export function useTransfers(progress: PeerProgress): TransferSnapshot | undefined {
  const [snapshot, setSnapshot] = useState<TransferSnapshot>();
  useEffect(() => {
    if (!isTauri()) return;
    const stop = subscribeTransfers(
      (next) => {
        progress.replace(next.records);
        setSnapshot(next);
      },
      console.error,
      (record) => progress.update(record),
    );
    return () => {
      stop();
      progress.dispose();
    };
  }, [progress]);
  return snapshot;
}
