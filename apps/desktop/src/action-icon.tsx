import {
  type ComponentPropsWithRef,
  useCallback,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

type ActionIconProps = ComponentPropsWithRef<"button"> & {
  label: string;
  tip: string;
};

// 键盘焦点仍停在另一个按钮时，指针悬停只展示最新的提示。
let dismissTip: (() => void) | undefined;

export function ActionIcon({
  label,
  tip,
  className,
  disabled,
  children,
  onPointerEnter,
  onPointerLeave,
  onFocus,
  onBlur,
  ...props
}: ActionIconProps) {
  const id = useId();
  const [anchor, setAnchor] = useState<HTMLButtonElement>();
  const tooltip = useRef<HTMLSpanElement>(null);
  const timer = useRef<number>(undefined);
  const hide = useCallback(() => {
    window.clearTimeout(timer.current);
    setAnchor(undefined);
  }, []);

  function show(button: HTMLButtonElement, keyboard: boolean) {
    if (button.disabled) return;
    dismissTip?.();
    dismissTip = hide;
    if (keyboard) setAnchor(button);
    else timer.current = window.setTimeout(() => setAnchor(button), 300);
  }

  useLayoutEffect(() => {
    if (disabled) hide();
    return () => {
      window.clearTimeout(timer.current);
      if (dismissTip === hide) dismissTip = undefined;
    };
  }, [disabled, hide]);

  useLayoutEffect(() => {
    const element = tooltip.current;
    if (!element || !anchor) return;
    const box = anchor.getBoundingClientRect();
    const left = box.left + (box.width - element.offsetWidth) / 2;
    const below = box.bottom + 7;
    element.style.left = `${Math.max(8, Math.min(left, innerWidth - element.offsetWidth - 8))}px`;
    element.style.top = `${below + element.offsetHeight + 5 < innerHeight ? below : box.top - element.offsetHeight - 7}px`;
    window.addEventListener("blur", hide);
    window.addEventListener("resize", hide);
    return () => {
      window.removeEventListener("blur", hide);
      window.removeEventListener("resize", hide);
    };
  }, [anchor, hide, tip]);

  return (
    <>
      <button
        type="button"
        {...props}
        className={`icon-button ${className ?? ""}`}
        disabled={disabled}
        aria-label={label}
        aria-describedby={anchor && tip !== label ? id : undefined}
        onPointerEnter={(event) => {
          show(event.currentTarget, false);
          onPointerEnter?.(event);
        }}
        onPointerLeave={(event) => {
          hide();
          onPointerLeave?.(event);
        }}
        onFocus={(event) => {
          if (event.currentTarget.matches(":focus-visible")) show(event.currentTarget, true);
          onFocus?.(event);
        }}
        onBlur={(event) => {
          hide();
          onBlur?.(event);
        }}
      >
        {children}
      </button>
      {anchor && !disabled && (
        <span className="app-tooltip" ref={tooltip} role="tooltip" id={id}>
          {tip}
        </span>
      )}
    </>
  );
}
