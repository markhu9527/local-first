import { StrictMode, useState } from "react";
import { createRoot } from "react-dom/client";
import logo from "@/assets/logo.svg";
import { DeviceList } from "@/device-list";
import "./index.css";

function App() {
  const [dark, setDark] = useState(false);
  const nextTheme = dark ? "浅色" : "深色";

  return (
    <main className="app" data-theme={dark ? "dark" : "light"}>
      <header className="titlebar">
        <div className="brand">
          <img src={logo} alt="" width="27" height="27" />
          Local First
        </div>
        <button
          className="theme-button"
          type="button"
          aria-label={`切换到${nextTheme}主题`}
          onClick={() => setDark(!dark)}
        >
          <span className="theme-icon" aria-hidden="true" />
          {nextTheme}
        </button>
      </header>
      <DeviceList />
    </main>
  );
}

const root = document.getElementById("root");
if (!root) {
  throw new Error("未找到应用挂载节点");
}

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
