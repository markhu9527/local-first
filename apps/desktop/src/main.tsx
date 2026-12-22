import { GearSixIcon } from "@phosphor-icons/react/GearSix";
import { IconContext } from "@phosphor-icons/react/dist/lib/context";
import { isTauri } from "@tauri-apps/api/core";
import { StrictMode, useCallback, useRef, useState } from "react";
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
const nativeControls = isDesktop && import.meta.env.IS_MACOS;

function App() {
  const { t } = useTranslation();
  const [theme, setTheme] = useState<Theme>("light");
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
    <main className="app" data-theme={theme}>
      <header
        className="titlebar"
        data-tauri-drag-region="deep"
        data-native-controls={nativeControls}
      >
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
        {isDesktop && !nativeControls && <WindowControls />}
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
