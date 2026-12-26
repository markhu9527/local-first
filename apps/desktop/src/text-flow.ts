import type { PendingReceive, TextRecord, TextResult } from "@/transfer";

export type Receipt = { token: number; record: TextRecord } & (
  | { phase: "receiving" }
  | { phase: "view"; text: string; copyFailed: boolean }
);

export function settleReceipt(
  current: Receipt | undefined,
  token: number,
  result: TextResult,
): Receipt | undefined {
  if (current?.phase !== "receiving" || current.token !== token) return current;
  if (result.kind === "copied") return undefined;
  return { ...current, phase: "view", text: result.text, copyFailed: result.copyFailed };
}

export function receiveQueue(
  pending: readonly PendingReceive[],
  answered: ReadonlySet<string>,
  now: number,
  activeId?: string,
) {
  let head: PendingReceive | undefined;
  let count = 0;
  let expiresAt = Infinity;
  for (const record of pending) {
    if (
      record.transferId === activeId ||
      answered.has(record.transferId) ||
      record.pending.expiresAt <= now
    )
      continue;
    head ??= record;
    count++;
    expiresAt = Math.min(expiresAt, record.pending.expiresAt);
  }
  return { head, count, expiresAt };
}
