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

const folderHint = "暂不支持发送文件夹，请只拖入文件";
const missHint = "请把文件拖到设备上";

export function sendDrop(dropId: number, deviceId: string): Promise<string> {
  return invoke<string>("transfer_send_drop", { dropId, deviceId });
}

function hitDevice(x: number, y: number, peers: readonly DeviceInfo[]): DeviceInfo | undefined {
  const id = document.elementFromPoint(x, y)?.closest<HTMLElement>("[data-device-id]")
    ?.dataset.deviceId;
  if (!id) return undefined;
  return peers.find((peer) => peer.deviceId === id);
}

function blocked() {
  return !!document.querySelector("dialog[open], .workbench[hidden]");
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
  select: (id: string) => void,
  report: (message: string | undefined) => void,
): DragView | undefined {
  const [view, setView] = useState<DragView>();
  const last = useRef<{ x: number; y: number } | undefined>(undefined);
  const hoverTarget = useRef<string | undefined>(undefined);
  const viewRef = useRef(view);
  viewRef.current = view;

  const applyHover = useEffectEvent((detail: FileDrag) => {
    last.current = { x: detail.x, y: detail.y };
    if (blocked() || detail.fileCount <= 0) {
      hoverTarget.current = undefined;
      setView(undefined);
      return;
    }
    const hit = detail.hasFolder ? undefined : hitDevice(detail.x, detail.y, peers);
    hoverTarget.current = hit?.deviceId;
    const next = {
      fileCount: detail.fileCount,
      hasFolder: detail.hasFolder,
      targetId: hit?.deviceId,
    };
    setView((current) => (sameView(current, next) ? current : next));
  });

  const onDrag = useEffectEvent((event: Event) => {
    const detail = (event as CustomEvent<FileDrag>).detail;
    if (!detail) return;
    if (detail.phase === "leave" || blocked() || detail.fileCount <= 0) {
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
      report(folderHint);
      return;
    }
    if (unmoved && previousGone) {
      report(missHint);
      return;
    }
    if (!hit) {
      report(missHint);
      return;
    }
    const dropId = detail.dropId;
    if (!Number.isSafeInteger(dropId) || dropId === null || dropId <= 0) return;
    report(undefined);
    select(hit.deviceId);
    void sendDrop(dropId, hit.deviceId).catch((error: unknown) => {
      report(String(error));
    });
  });

  useEffect(() => {
    const listener = (event: Event) => onDrag(event);
    window.addEventListener("file-drag", listener);
    return () => window.removeEventListener("file-drag", listener);
  }, []);

  useLayoutEffect(() => {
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
  }, [peers, view]);

  return view;
}
