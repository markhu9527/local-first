import type { TransferRecord } from "@/transfer";

export type PanelProgress = {
  replace(records: readonly TransferRecord[]): void;
  update(record: TransferRecord): void;
  percent(): number | null;
  get(id: string): TransferRecord | undefined;
  rate(id: string): bigint | null;
  subscribe(id: string | null, notify: () => void): () => void;
  dispose(): void;
};

type Sample = { at: number; bytes: bigint };

const movingKinds = new Set(["sending", "receiving"]);
const RATE_WINDOW_MS = 2000;

function isMoving(record: TransferRecord) {
  return movingKinds.has(record.state.kind);
}

function ringPercent(records: Iterable<TransferRecord>): number | null {
  let transferred = 0n;
  let total = 0n;
  let any = false;
  for (const record of records) {
    if (!isMoving(record)) continue;
    any = true;
    transferred += BigInt(record.transferredBytes);
    total += BigInt(record.totalBytes);
  }
  if (!any) return null;
  if (total === 0n) return 0;
  const raw = (transferred * 100n) / total;
  if (raw > 100n) return 100;
  if (raw < 0n) return 0;
  return Number(raw);
}

export function createPanelProgress(
  now: () => number = () => Math.floor(performance.now()),
): PanelProgress {
  const records = new Map<string, TransferRecord>();
  const samples = new Map<string, Sample[]>();
  const lastIncrease = new Map<string, number>();
  const listeners = new Map<string | null, Set<() => void>>();
  let percent: number | null = null;

  function notify(id: string | null) {
    for (const listener of listeners.get(id) ?? []) listener();
  }

  function refreshPercent() {
    const next = ringPercent(records.values());
    if (next !== percent) {
      percent = next;
      notify(null);
    }
  }

  function prune(id: string, at: number) {
    const list = samples.get(id);
    if (!list) return;
    const kept = list.filter((sample) => at - sample.at <= RATE_WINDOW_MS);
    if (kept.length) samples.set(id, kept);
    else samples.delete(id);
  }

  function track(record: TransferRecord, replaceSame: boolean) {
    const id = record.transferId;
    if (!isMoving(record)) {
      samples.delete(id);
      lastIncrease.delete(id);
      return;
    }
    const bytes = BigInt(record.transferredBytes);
    const at = now();
    const previous = records.get(id);
    if (!previous || !isMoving(previous) || previous.transferId !== id) {
      samples.set(id, [{ at, bytes }]);
      lastIncrease.set(id, at);
      return;
    }
    const lastBytes = BigInt(previous.transferredBytes);
    if (bytes <= lastBytes) {
      if (replaceSame) prune(id, at);
      return;
    }
    const lastAt = lastIncrease.get(id) ?? at;
    if (at - lastAt >= RATE_WINDOW_MS) {
      samples.set(id, [{ at, bytes }]);
      lastIncrease.set(id, at);
      return;
    }
    const list = samples.get(id) ?? [];
    if (list.length && list[list.length - 1].at === at) list[list.length - 1] = { at, bytes };
    else list.push({ at, bytes });
    samples.set(id, list);
    lastIncrease.set(id, at);
    prune(id, at);
  }

  return {
    replace(next) {
      const incoming = new Map(next.map((record) => [record.transferId, record]));
      for (const id of [...records.keys()]) {
        if (!incoming.has(id)) {
          records.delete(id);
          samples.delete(id);
          lastIncrease.delete(id);
          notify(id);
        }
      }
      for (const record of next) {
        const previous = records.get(record.transferId);
        track(record, true);
        records.set(record.transferId, record);
        if (previous !== record) notify(record.transferId);
      }
      refreshPercent();
    },
    update(record) {
      const previous = records.get(record.transferId);
      if (!previous) return;
      track(record, false);
      records.set(record.transferId, record);
      notify(record.transferId);
      refreshPercent();
    },
    percent() {
      return percent;
    },
    get(id) {
      return records.get(id);
    },
    rate(id) {
      const record = records.get(id);
      if (!record || !isMoving(record)) return null;
      const at = now();
      const increased = lastIncrease.get(id);
      if (increased !== undefined && at - increased >= RATE_WINDOW_MS) return 0n;
      prune(id, at);
      const list = samples.get(id) ?? [];
      if (list.length < 2) return null;
      const first = list[0];
      const last = list[list.length - 1];
      const elapsed = last.at - first.at;
      if (elapsed <= 0) return null;
      return ((last.bytes - first.bytes) * 1000n) / BigInt(elapsed);
    },
    subscribe(id, notifyOne) {
      const set = listeners.get(id) ?? new Set();
      set.add(notifyOne);
      listeners.set(id, set);
      return () => {
        set.delete(notifyOne);
        if (!set.size) listeners.delete(id);
      };
    },
    dispose() {
      records.clear();
      samples.clear();
      lastIncrease.clear();
      listeners.clear();
      percent = null;
    },
  };
}
