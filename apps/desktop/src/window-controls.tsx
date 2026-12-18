import { getCurrentWindow } from "@tauri-apps/api/window";
import { useEffect, useState } from "react";

const controls = {
  minimize: { label: "最小化", path: "M2 7.5h10" },
  maximize: { label: "最大化", path: "M2.5 2.5h9v9h-9z" },
  restore: { label: "还原", path: "M1.5 4.5h8v8h-8zM4.5 4.5v-3h8v8h-3" },
  close: { label: "关闭", path: "M2 2l10 10M12 2 2 12" },
};

type WindowButtonProps = {
  action: keyof typeof controls;
  onClick: () => Promise<void>;
};

function WindowButton({ action, onClick }: WindowButtonProps) {
  const { label, path } = controls[action];
  return (
    <button
      type="button"
      className={`window-button window-${action}`}
      aria-label={label}
      title={label}
      onClick={() => onClick().catch((error) => console.error(`${label}窗口失败`, error))}
    >
      <svg
        aria-hidden="true"
        width="14"
        height="14"
        viewBox="0 0 14 14"
        fill="none"
        stroke="currentColor"
      >
        <path d={path} />
      </svg>
    </button>
  );
}

export function WindowControls() {
  const [appWindow] = useState(getCurrentWindow);
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    function syncMaximized() {
      appWindow
        .isMaximized()
        .then(setMaximized)
        .catch((error) => console.error("读取窗口状态失败", error));
    }

    // 双击标题栏和系统快捷键也会改变窗口状态。连续拖动边缘时只在停下后查询一次。
    let timer = window.setTimeout(syncMaximized, 0);
    function handleResize() {
      window.clearTimeout(timer);
      timer = window.setTimeout(syncMaximized, 80);
    }
    window.addEventListener("resize", handleResize);
    return () => {
      window.removeEventListener("resize", handleResize);
      window.clearTimeout(timer);
    };
  }, [appWindow]);

  return (
    <div className="window-controls">
      <WindowButton action="minimize" onClick={() => appWindow.minimize()} />
      <WindowButton
        action={maximized ? "restore" : "maximize"}
        onClick={() => appWindow.toggleMaximize()}
      />
      <WindowButton action="close" onClick={() => appWindow.close()} />
    </div>
  );
}
