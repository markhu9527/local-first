import { invoke, isTauri } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import type { DeviceInfo } from "@/discovery";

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
};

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

export function readTransfers(): Promise<TransferSnapshot> {
  return invoke<TransferSnapshot>("transfer_snapshot");
}

export function pickAndSend(deviceId: string): Promise<string | null> {
  return invoke<string | null>("transfer_pick_and_send", { deviceId });
}

export function mergeTransfer(
  current: TransferSnapshot | undefined,
  next: TransferSnapshot | TransferProgress,
): TransferSnapshot | undefined {
  if (!isSnapshot(next)) {
    if (!current) return current;
    const record = current.records.find((entry) => entry.transferId === next.transferId);
    if (
      !record ||
      !activeKinds.has(record.state.kind) ||
      !bytesGreater(next.transferredBytes, record.transferredBytes)
    ) {
      return current;
    }
    return {
      sequence: current.sequence,
      records: current.records.map((entry) =>
        entry.transferId === next.transferId
          ? { ...entry, transferredBytes: next.transferredBytes }
          : entry,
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

export function subscribeTransfers(
  onSnapshot: (next: TransferSnapshot) => void,
  onError: (error: unknown) => void,
): () => void {
  let active = true;
  let current: TransferSnapshot | undefined;

  function accept(next: TransferSnapshot | TransferProgress) {
    const merged = mergeTransfer(current, next);
    if (merged === current || !merged) return;
    current = merged;
    onSnapshot(merged);
  }

  function handleChanged(event: Event) {
    accept((event as CustomEvent<TransferSnapshot>).detail);
  }

  function handleProgress(event: Event) {
    accept((event as CustomEvent<TransferProgress>).detail);
  }

  window.addEventListener("transfers-changed", handleChanged);
  window.addEventListener("transfer-progress", handleProgress);
  queueMicrotask(async () => {
    if (!active) return;
    try {
      const snapshot = await readTransfers();
      if (active) accept(snapshot);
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

export function useTransfers(): TransferSnapshot | undefined {
  const [snapshot, setSnapshot] = useState<TransferSnapshot>();
  useEffect(() => {
    if (!isTauri()) return;
    return subscribeTransfers(setSnapshot, console.error);
  }, []);
  return snapshot;
}
