import { MoonIcon } from "@phosphor-icons/react/Moon";
import { SunIcon } from "@phosphor-icons/react/Sun";
import { IconContext } from "@phosphor-icons/react/dist/lib/context";
import { isTauri } from "@tauri-apps/api/core";
import { StrictMode, useState } from "react";
import { createRoot } from "react-dom/client";
import logo from "@/assets/logo.svg";
import { DeviceList } from "@/device-list";
import { createPanelProgress } from "@/panel-progress";
import { createPeerProgress } from "@/peer-progress";
import { ReceiveDialog } from "@/receive-dialog";
import { useTransfers } from "@/transfer";
import { TransferPanel } from "@/transfer-panel";
import { WindowControls } from "@/window-controls";
import "./index.css";

function App() {
  const [dark, setDark] = useState(false);
  const [progress] = useState(createPeerProgress);
  const [panel] = useState(createPanelProgress);
  const themeLabel = dark ? "切换到浅色主题" : "切换到深色主题";
  const transfers = useTransfers(progress, panel);

  return (
    <main className="app" data-theme={dark ? "dark" : "light"}>
      <header className="titlebar" data-tauri-drag-region="deep">
        <div className="brand">
          <img src={logo} alt="" width="24" height="24" draggable={false} />
          <span>Local First</span>
        </div>
        <TransferPanel records={transfers?.records ?? []} progress={panel} />
        <button
          className="theme-button icon-button"
          type="button"
          aria-label={themeLabel}
          title={themeLabel}
          onClick={() => setDark(!dark)}
        >
          {dark ? <SunIcon /> : <MoonIcon />}
        </button>
        {isTauri() && <WindowControls />}
      </header>
      <DeviceList records={transfers?.records ?? []} progress={progress} />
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
