import type { TransferRecord } from "@/transfer";

export type PeerSummary =
  | { kind: "moving"; arrow: "↑" | "↓" | "⇅"; percent: number }
  | { kind: "waiting" | "error"; record: TransferRecord }
  | { kind: "done" | "local"; record: TransferRecord; expiresAt: number };

export type PeerProgress = {
  replace(records: readonly TransferRecord[]): void;
  update(record: TransferRecord): void;
  get(deviceId: string): PeerSummary | undefined;
  subscribe(deviceId: string, notify: () => void): () => void;
  dispose(): void;
};

const movingKinds = new Set(["sending", "receiving"]);
const waitingKinds = new Set(["connecting", "waiting"]);

function endedAt(record: TransferRecord) {
  return record.endedAt ?? 0;
}

function isMoving(record: TransferRecord) {
  return movingKinds.has(record.state.kind);
}

function isWaiting(record: TransferRecord) {
  return waitingKinds.has(record.state.kind);
}

function isLocalReject(record: TransferRecord) {
  return (
    record.direction === "receive" &&
    record.state.kind === "rejected" &&
    record.state.reason === "declined"
  );
}

function isError(record: TransferRecord) {
  if (record.state.kind === "failed") return true;
  if (record.state.kind === "rejected") return !isLocalReject(record);
  return record.state.kind === "cancelled" && record.state.by === "peer";
}

function isDone(record: TransferRecord) {
  return record.state.kind === "completed";
}

function isLocal(record: TransferRecord) {
  return (
    (record.state.kind === "cancelled" && record.state.by === "local") || isLocalReject(record)
  );
}

function laterSendClears(
  records: readonly TransferRecord[],
  error: TransferRecord,
  errorIndex: number,
) {
  const ended = endedAt(error);
  return records.some((record, index) => {
    if (record.direction !== "send" || record.transferId === error.transferId) return false;
    if (record.startedAt > ended) return true;
    return record.startedAt === ended && index > errorIndex;
  });
}

function newerTerminal(
  current: { record: TransferRecord; index: number } | undefined,
  record: TransferRecord,
  index: number,
) {
  if (!current) return { record, index };
  const currentEnded = endedAt(current.record);
  const nextEnded = endedAt(record);
  if (nextEnded > currentEnded || (nextEnded === currentEnded && index > current.index)) {
    return { record, index };
  }
  return current;
}

function movingSummary(records: readonly TransferRecord[]): PeerSummary | undefined {
  let transferred = 0n;
  let total = 0n;
  let send = false;
  let receive = false;
  let any = false;
  for (const record of records) {
    if (!isMoving(record)) continue;
    any = true;
    transferred += BigInt(record.transferredBytes);
    total += BigInt(record.totalBytes);
    if (record.state.kind === "sending" || record.direction === "send") send = true;
    if (record.state.kind === "receiving" || record.direction === "receive") receive = true;
  }
  if (!any) return undefined;
  const arrow = send && receive ? "⇅" : receive ? "↓" : "↑";
  let percent = 0;
  if (total !== 0n) {
    const raw = (transferred * 100n) / total;
    percent = raw > 100n ? 100 : raw < 0n ? 0 : Number(raw);
  }
  return { kind: "moving", arrow, percent };
}

export function summarizePeer(
  records: readonly TransferRecord[],
  now: number,
): PeerSummary | undefined {
  const moving = movingSummary(records);
  if (moving) return moving;

  let waiting: TransferRecord | undefined;
  for (const record of records) {
    if (isWaiting(record)) waiting = record;
  }
  if (waiting) return { kind: "waiting", record: waiting };

  let error: { record: TransferRecord; index: number } | undefined;
  let brief: { record: TransferRecord; index: number } | undefined;
  records.forEach((record, index) => {
    if (isError(record) && !record.hadLaterSend && !laterSendClears(records, record, index)) {
      error = newerTerminal(error, record, index);
      return;
    }
    if (isDone(record) || isLocal(record)) brief = newerTerminal(brief, record, index);
  });
  if (error) return { kind: "error", record: error.record };
  if (!brief) return undefined;
  const hold = isDone(brief.record) ? 5000 : 3000;
  const expiresAt = endedAt(brief.record) + hold;
  if (now >= expiresAt) return undefined;
  return {
    kind: isDone(brief.record) ? "done" : "local",
    record: brief.record,
    expiresAt,
  };
}

function sameSummary(left: PeerSummary | undefined, right: PeerSummary | undefined) {
  if (left === right) return true;
  if (!left || !right || left.kind !== right.kind) return false;
  if (left.kind === "moving" && right.kind === "moving") {
    return left.arrow === right.arrow && left.percent === right.percent;
  }
  if ((left.kind === "waiting" || left.kind === "error") && "record" in right) {
    return (
      left.record.transferId === right.record.transferId &&
      left.record.direction === right.record.direction &&
      JSON.stringify(left.record.state) === JSON.stringify(right.record.state)
    );
  }
  if ((left.kind === "done" || left.kind === "local") && "expiresAt" in right) {
    return (
      left.record.transferId === right.record.transferId &&
      left.expiresAt === right.expiresAt &&
      JSON.stringify(left.record.state) === JSON.stringify(right.record.state)
    );
  }
  return false;
}

export function createPeerProgress(): PeerProgress {
  const groups = new Map<string, TransferRecord[]>();
  const summaries = new Map<string, PeerSummary | undefined>();
  const listeners = new Map<string, Set<() => void>>();
  const timers = new Map<string, ReturnType<typeof setTimeout>>();

  function notify(deviceId: string) {
    for (const listener of listeners.get(deviceId) ?? []) listener();
  }

  function clearTimer(deviceId: string) {
    const timer = timers.get(deviceId);
    if (timer !== undefined) clearTimeout(timer);
    timers.delete(deviceId);
  }

  function armTimer(deviceId: string, summary: PeerSummary | undefined) {
    clearTimer(deviceId);
    if (!summary || (summary.kind !== "done" && summary.kind !== "local")) return;
    const transferId = summary.record.transferId;
    const expiresAt = summary.expiresAt;
    const delay = Math.max(0, expiresAt - Date.now());
    timers.set(
      deviceId,
      setTimeout(() => {
        timers.delete(deviceId);
        const current = summaries.get(deviceId);
        if (
          current &&
          (current.kind === "done" || current.kind === "local") &&
          current.record.transferId === transferId &&
          current.expiresAt === expiresAt
        ) {
          summaries.set(deviceId, undefined);
          notify(deviceId);
        }
      }, delay),
    );
  }

  function setSummary(deviceId: string, next: PeerSummary | undefined) {
    const previous = summaries.get(deviceId);
    if (sameSummary(previous, next)) {
      if (next && (next.kind === "done" || next.kind === "local") && !timers.has(deviceId)) {
        armTimer(deviceId, next);
      }
      return false;
    }
    summaries.set(deviceId, next);
    armTimer(deviceId, next);
    return true;
  }

  function recompute(deviceId: string, movingOnly: boolean) {
    const records = groups.get(deviceId) ?? [];
    const next = movingOnly
      ? (movingSummary(records) ?? summarizePeer(records, Date.now()))
      : summarizePeer(records, Date.now());
    if (setSummary(deviceId, next)) notify(deviceId);
  }

  return {
    replace(records) {
      const nextGroups = new Map<string, TransferRecord[]>();
      for (const record of records) {
        const id = record.peer.deviceId;
        const group = nextGroups.get(id);
        if (group) group.push(record);
        else nextGroups.set(id, [record]);
      }
      const ids = new Set([...groups.keys(), ...nextGroups.keys()]);
      groups.clear();
      for (const [id, group] of nextGroups) groups.set(id, group);
      for (const id of ids) {
        if (!nextGroups.has(id)) {
          groups.delete(id);
          if (setSummary(id, undefined)) notify(id);
          clearTimer(id);
          continue;
        }
        recompute(id, false);
      }
    },
    update(record) {
      const id = record.peer.deviceId;
      const group = groups.get(id);
      if (!group) return;
      const index = group.findIndex((entry) => entry.transferId === record.transferId);
      if (index < 0) return;
      group[index] = record;
      recompute(id, true);
    },
    get(deviceId) {
      return summaries.get(deviceId);
    },
    subscribe(deviceId, notifyOne) {
      const set = listeners.get(deviceId) ?? new Set();
      set.add(notifyOne);
      listeners.set(deviceId, set);
      return () => {
        set.delete(notifyOne);
        if (!set.size) listeners.delete(deviceId);
      };
    },
    dispose() {
      for (const id of timers.keys()) clearTimer(id);
      groups.clear();
      summaries.clear();
      listeners.clear();
    },
  };
}
