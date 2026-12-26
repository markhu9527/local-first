import { invoke } from "@tauri-apps/api/core";
import { useEffect, useEffectEvent, useLayoutEffect, useRef, useState } from "react";
import type { DeviceInfo } from "@/discovery";

export type FileDrag = {
  phase: "enter" | "over" | "drop" | "leave";
  x: number;
  y: number;
  fileCount: number;
  hasFolder: boolean;
  dropId: number | null;
};

export type DragView = { fileCount: number; hasFolder: boolean; targetId?: string };

export function sendDrop(dropId: number, deviceId: string): Promise<string> {
  return invoke<string>("transfer_send_drop", { dropId, deviceId });
}

function hitDevice(x: number, y: number, peers: readonly DeviceInfo[]): DeviceInfo | undefined {
  const id = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-device-id]")
    ?.dataset.deviceId;
  if (!id) return undefined;
  return peers.find((peer) => peer.deviceId === id);
}

export function subscribeFileDrag(blocked: () => boolean, handle: (detail?: FileDrag) => void) {
  function listener(event: Event) {
    const detail = (event as CustomEvent<FileDrag>).detail;
    // 悬停与松开之间可能已开始收件，不能沿用上次命中的设备。
    if (detail) handle(blocked() ? undefined : detail);
  }
  window.addEventListener("file-drag", listener);
  return () => window.removeEventListener("file-drag", listener);
}

function sameView(current: DragView | undefined, next: DragView | undefined) {
  return (
    current?.fileCount === next?.fileCount &&
    current?.hasFolder === next?.hasFolder &&
    current?.targetId === next?.targetId
  );
}

export function useFileDrag(
  peers: readonly DeviceInfo[],
  blocked: boolean,
  select: (id: string) => void,
  report: (error: unknown) => void,
): DragView | undefined {
  const [view, setView] = useState<DragView>();
  const last = useRef<{ x: number; y: number } | undefined>(undefined);
  const hoverTarget = useRef<string | undefined>(undefined);
  const viewRef = useRef(view);
  viewRef.current = view;

  const applyHover = useEffectEvent((detail: FileDrag) => {
    last.current = { x: detail.x, y: detail.y };
    const hit = detail.hasFolder ? undefined : hitDevice(detail.x, detail.y, peers);
    hoverTarget.current = hit?.deviceId;
    const next = {
      fileCount: detail.fileCount,
      hasFolder: detail.hasFolder,
      targetId: hit?.deviceId,
    };
    setView((current) => (sameView(current, next) ? current : next));
  });

  const onDrag = useEffectEvent((detail?: FileDrag) => {
    if (!detail || detail.phase === "leave" || detail.fileCount <= 0) {
      last.current = undefined;
      hoverTarget.current = undefined;
      setView(undefined);
      return;
    }
    if (detail.phase === "enter" || detail.phase === "over") {
      applyHover(detail);
      return;
    }
    if (detail.phase !== "drop") return;
    const point = { x: detail.x, y: detail.y };
    const hit = detail.hasFolder ? undefined : hitDevice(point.x, point.y, peers);
    const previousTarget = hoverTarget.current;
    const previousPoint = last.current;
    const unmoved = !!previousPoint && previousPoint.x === point.x && previousPoint.y === point.y;
    const previousGone =
      !!previousTarget && !peers.some((peer) => peer.deviceId === previousTarget);
    last.current = undefined;
    hoverTarget.current = undefined;
    setView(undefined);
    if (detail.hasFolder) {
      report({ code: "dropFolder" });
      return;
    }
    if (unmoved && previousGone) {
      report({ code: "dropMiss" });
      return;
    }
    if (!hit) {
      report({ code: "dropMiss" });
      return;
    }
    const dropId = detail.dropId;
    if (!Number.isSafeInteger(dropId) || dropId === null || dropId <= 0) return;
    report(undefined);
    select(hit.deviceId);
    void sendDrop(dropId, hit.deviceId).catch((error: unknown) => {
      report(error);
    });
  });

  const isBlocked = useEffectEvent(() => blocked || !!document.querySelector("dialog[open]"));
  useEffect(() => subscribeFileDrag(isBlocked, onDrag), []);

  useLayoutEffect(() => {
    if (blocked) {
      last.current = undefined;
      hoverTarget.current = undefined;
      setView(undefined);
      return;
    }
    const current = viewRef.current;
    const point = last.current;
    if (!current || !point || current.hasFolder) return;
    if (hoverTarget.current && !peers.some((peer) => peer.deviceId === hoverTarget.current)) {
      const next = { ...current, targetId: undefined };
      if (!sameView(current, next)) setView(next);
      return;
    }
    const hit = hitDevice(point.x, point.y, peers);
    const next = { ...current, targetId: hit?.deviceId };
    if (!sameView(current, next)) setView(next);
  }, [blocked, peers, view]);

  return blocked ? undefined : view;
}
