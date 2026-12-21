import { ArrowClockwiseIcon } from "@phosphor-icons/react/ArrowClockwise";
import { UploadSimpleIcon } from "@phosphor-icons/react/UploadSimple";
import { XIcon } from "@phosphor-icons/react/X";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import {
  type DeviceMenuItem,
  type MenuPoint,
  nextMenuIndex,
  placeDeviceMenu,
} from "@/device-menu-model";
import "./device-menu.css";

const icons = {
  send: <UploadSimpleIcon />,
  cancel: <XIcon />,
  retry: <ArrowClockwiseIcon />,
};

export type DeviceMenuTarget = {
  deviceId: string;
  trigger: HTMLButtonElement;
  point?: MenuPoint;
};

type DeviceMenuProps = {
  target: DeviceMenuTarget;
  name: string;
  items: readonly DeviceMenuItem[];
  onAction: (item: DeviceMenuItem) => void;
  onClose: (restoreFocus: boolean) => void;
};

function firstEnabled(items: readonly DeviceMenuItem[]) {
  return items.findIndex((item) => !item.disabled);
}

function anchorOf(target: DeviceMenuTarget) {
  if (target.point) return target.point;
  const marker = target.trigger.classList.contains("pin")
    ? target.trigger.querySelector(".pin-marker")
    : target.trigger;
  const box = (marker ?? target.trigger).getBoundingClientRect();
  return { left: box.left, right: box.right, top: box.top };
}

export function DeviceMenu({
  target,
  name,
  items,
  onAction,
  onClose,
}: DeviceMenuProps): React.JSX.Element {
  const { t } = useTranslation();
  const menuRef = useRef<HTMLDivElement>(null);
  const itemRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const [point, setPoint] = useState<MenuPoint>();
  const focused = useRef(firstEnabled(items));

  const place = () => {
    const menu = menuRef.current;
    if (!menu) return;
    setPoint(
      placeDeviceMenu(
        anchorOf(target),
        { width: menu.offsetWidth, height: menu.offsetHeight },
        { width: window.innerWidth, height: window.innerHeight },
      ),
    );
  };

  useLayoutEffect(() => {
    place();
  }, [target.deviceId, target.point?.x, target.point?.y, target.trigger]);

  useEffect(() => {
    const onResize = () => place();
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, [target]);

  useLayoutEffect(() => {
    const menu = menuRef.current;
    if (!menu) return;
    const current = focused.current;
    const currentItem = current >= 0 ? items[current] : undefined;
    const next = currentItem && !currentItem.disabled ? current : firstEnabled(items);
    focused.current = next;
    const button =
      next >= 0
        ? menu.querySelector<HTMLButtonElement>(`[data-action="${items[next].key}"]`)
        : null;
    if (button && !button.disabled) button.focus();
    else menu.focus();
  }, [items, point]);

  useEffect(() => {
    const menu = menuRef.current;
    if (!menu) return;

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onClose(true);
        return;
      }
      if (event.key !== "ArrowDown" && event.key !== "ArrowUp" && event.key !== "Enter") return;
      if (!menu.contains(document.activeElement) && document.activeElement !== menu) return;
      event.preventDefault();
      if (event.repeat) return;
      if (event.key === "Enter") {
        const index = focused.current;
        const item = items[index];
        if (item && !item.disabled) itemRefs.current[index]?.click();
        return;
      }
      const next = nextMenuIndex(items, focused.current, event.key === "ArrowDown" ? 1 : -1);
      if (next < 0) return;
      focused.current = next;
      itemRefs.current[next]?.focus();
    };

    const onPointerDown = (event: PointerEvent) => {
      if (!menu.contains(event.target as Node)) onClose(false);
    };
    const onClick = (event: MouseEvent) => {
      if (!menu.contains(event.target as Node)) onClose(false);
    };
    const onFocusOut = (event: FocusEvent) => {
      if (!menu.contains(event.relatedTarget as Node | null)) onClose(false);
    };
    const onBlur = () => onClose(false);
    const onContextMenu = (event: MouseEvent) => {
      event.preventDefault();
    };

    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("pointerdown", onPointerDown);
    window.addEventListener("click", onClick);
    menu.addEventListener("focusout", onFocusOut);
    window.addEventListener("blur", onBlur);
    menu.addEventListener("contextmenu", onContextMenu);
    return () => {
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("pointerdown", onPointerDown);
      window.removeEventListener("click", onClick);
      menu.removeEventListener("focusout", onFocusOut);
      window.removeEventListener("blur", onBlur);
      menu.removeEventListener("contextmenu", onContextMenu);
    };
  }, [items, onClose]);

  return (
    <div
      ref={menuRef}
      className="device-menu"
      role="menu"
      aria-label={name}
      tabIndex={-1}
      style={point ? { left: point.x, top: point.y } : { visibility: "hidden" }}
    >
      <div className="device-menu-title">{name}</div>
      {items.map((item, index) => (
        <button
          key={item.key}
          ref={(node) => {
            itemRefs.current[index] = node;
          }}
          type="button"
          role="menuitem"
          data-action={item.key}
          disabled={item.disabled}
          tabIndex={-1}
          onFocus={() => {
            focused.current = index;
          }}
          onClick={() => {
            if (!item.disabled) onAction(item);
          }}
        >
          {icons[item.key]}
          {t(`actions.${item.labelKey}`)}
        </button>
      ))}
    </div>
  );
}
