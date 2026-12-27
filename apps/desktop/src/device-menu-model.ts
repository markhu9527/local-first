import type { CancelAction } from "@/transfer";

export type DeviceMenuState = {
  cancelActions: ReadonlyMap<string, CancelAction>;
  retryIds: ReadonlyMap<string, readonly string[]>;
  sending: boolean;
  cancelling: ReadonlySet<string>;
  resending: ReadonlySet<string>;
};

export type DeviceMenuItem = {
  labelKey: "pick" | "editText" | "clipboard" | "retry" | CancelAction["labelKey"];
  disabled: boolean;
} & ({ key: "send" | "text" | "clipboard" } | { key: "cancel" | "retry"; ids: readonly string[] });

export type MenuPoint = { x: number; y: number };
export type MenuSize = { width: number; height: number };

export function deviceMenuItems(deviceId: string, state: DeviceMenuState): DeviceMenuItem[] {
  const cancel = state.cancelActions.get(deviceId);
  const retryIds = state.retryIds.get(deviceId) ?? [];
  const cancelIds = cancel?.ids ?? [];
  return [
    { key: "send", labelKey: "pick", disabled: state.sending },
    { key: "text", labelKey: "editText", disabled: state.sending },
    { key: "clipboard", labelKey: "clipboard", disabled: state.sending },
    {
      key: "cancel",
      labelKey: cancel?.labelKey ?? "cancelSend",
      disabled: state.cancelling.has(deviceId) || cancelIds.length === 0,
      ids: cancelIds,
    },
    {
      key: "retry",
      labelKey: "retry",
      disabled: state.resending.has(deviceId) || retryIds.length === 0,
      ids: retryIds,
    },
  ];
}

export function nextMenuIndex(
  items: readonly DeviceMenuItem[],
  from: number,
  step: 1 | -1,
): number {
  const count = items.length;
  if (count === 0) return -1;
  for (let offset = 1; offset <= count; offset += 1) {
    const index = (((from + step * offset) % count) + count) % count;
    if (!items[index]?.disabled) return index;
  }
  return -1;
}

function clamp(value: number, min: number, max: number) {
  return Math.min(Math.max(value, min), Math.max(min, max));
}

export function placeDeviceMenu(
  anchor: MenuPoint | Pick<DOMRectReadOnly, "left" | "right" | "top">,
  size: MenuSize,
  viewport: MenuSize,
): MenuPoint {
  let x: number;
  let y: number;
  if ("x" in anchor) {
    x = anchor.x;
    y = anchor.y;
  } else {
    const right = anchor.right + 12;
    x = right + size.width <= viewport.width - 8 ? right : anchor.left - 12 - size.width;
    y = anchor.top;
  }
  return {
    x: clamp(x, 8, viewport.width - size.width - 8),
    y: clamp(y, 8, viewport.height - size.height - 8),
  };
}
