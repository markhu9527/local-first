import { GearSixIcon } from "@phosphor-icons/react/GearSix";
import { IconContext } from "@phosphor-icons/react/dist/lib/context";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { type CSSProperties, StrictMode, useCallback, useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { useTranslation } from "react-i18next";
import "@/i18n";
import logo from "@/assets/logo.svg";
import { DeviceList } from "@/device-list";
import { createPanelProgress } from "@/panel-progress";
import { createPeerProgress } from "@/peer-progress";
import { ReceiveDialog } from "@/receive-dialog";
import { SettingsPage, type Theme } from "@/settings-page";
import { useTransfers } from "@/transfer";
import { TransferPanel } from "@/transfer-panel";
import { WindowControls } from "@/window-controls";
import "./index.css";

const isDesktop = isTauri();
const isWindows = isDesktop && import.meta.env.IS_WINDOWS;

type WindowsLayout = { revision: number } & (
  | { mode: "pending" | "custom" }
  | { mode: "dwm"; right: number; top: number }
);

function useTitlebar(theme: Theme) {
  const [layout, setLayout] = useState<WindowsLayout>({ mode: "pending", revision: -1 });
  useEffect(() => {
    if (!isWindows) return;
    let active = true;
    function apply(next: WindowsLayout) {
      if (active) setLayout((prev) => (next.revision > prev.revision ? next : prev));
    }
    function onChange(event: Event) {
      apply((event as CustomEvent<WindowsLayout>).detail);
    }
    window.addEventListener("titlebar-changed", onChange);
    // 先订阅再读取，跳过 StrictMode 首次挂载后立即清理的那次请求。
    queueMicrotask(() => {
      if (active) {
        invoke<WindowsLayout>("titlebar_layout", { theme })
          .then(apply)
          .catch((error) => console.error("读取 Windows 标题栏布局失败", error));
      }
    });
    return () => {
      active = false;
      window.removeEventListener("titlebar-changed", onChange);
    };
  }, [theme]);

  if (isWindows) return layout;
  if (!isDesktop) return { mode: "browser" } as const;
  return { mode: import.meta.env.IS_MACOS ? "macos" : "custom" } as const;
}

function App() {
  const { t } = useTranslation();
  const [theme, setTheme] = useState<Theme>("light");
  const titlebar = useTitlebar(theme);
  const insets =
    titlebar.mode === "dwm"
      ? { "--frame-top": `${titlebar.top}px`, "--caption-width": `${titlebar.right}px` }
      : undefined;
  const [settingsOpen, setSettingsOpen] = useState(false);
  const settingsButton = useRef<HTMLButtonElement>(null);
  const [progress] = useState(createPeerProgress);
  const [panel] = useState(createPanelProgress);
  const transfers = useTransfers(progress, panel);
  const closeSettings = useCallback(() => {
    setSettingsOpen(false);
    settingsButton.current?.focus();
  }, []);

  return (
    <main className="app" data-theme={theme} style={insets as CSSProperties}>
      <header className="titlebar" data-tauri-drag-region="deep" data-controls={titlebar.mode}>
        <div className="brand">
          <img src={logo} alt="" width="24" height="24" draggable={false} />
          <span>Local First</span>
        </div>
        <TransferPanel records={transfers?.records ?? []} progress={panel} />
        <button
          ref={settingsButton}
          className="settings-button icon-button"
          type="button"
          aria-label={t("settings.title")}
          title={t("settings.title")}
          aria-pressed={settingsOpen}
          data-tauri-drag-region="false"
          onClick={() => setSettingsOpen(!settingsOpen)}
        >
          <GearSixIcon />
        </button>
        {titlebar.mode === "custom" && <WindowControls />}
      </header>
      <DeviceList hidden={settingsOpen} records={transfers?.records ?? []} progress={progress} />
      {settingsOpen && (
        <SettingsPage theme={theme} onThemeChange={setTheme} onBack={closeSettings} />
      )}
      <ReceiveDialog records={transfers?.records ?? []} />
    </main>
  );
}

const root = document.getElementById("root");
if (!root) {
  throw new Error("未找到应用挂载节点");
}

createRoot(root).render(
  <StrictMode>
    <IconContext value={{ size: 16, weight: "regular", "aria-hidden": true }}>
      <App />
    </IconContext>
  </StrictMode>,
);
