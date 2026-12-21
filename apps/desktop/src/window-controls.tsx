import { CopySimpleIcon } from "@phosphor-icons/react/CopySimple";
import { MinusIcon } from "@phosphor-icons/react/Minus";
import { SquareIcon } from "@phosphor-icons/react/Square";
import { XIcon } from "@phosphor-icons/react/X";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

const controls = {
  minimize: { Icon: MinusIcon },
  maximize: { Icon: SquareIcon },
  restore: { Icon: CopySimpleIcon },
  close: { Icon: XIcon },
};

type WindowButtonProps = {
  action: keyof typeof controls;
  onClick: () => Promise<void>;
};

function WindowButton({ action, onClick }: WindowButtonProps) {
  const { t } = useTranslation();
  const { Icon } = controls[action];
  const label = t(`window.${action}`);
  return (
    <button
      type="button"
      className={`window-button window-${action}`}
      aria-label={label}
      title={label}
      onClick={() =>
        onClick().catch((error) => console.error(`Window action failed: ${action}`, error))
      }
    >
      <Icon />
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
