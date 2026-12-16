import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import logo from "@/assets/logo.svg";
import { DeviceList } from "@/device-list";
import "./index.css";

const root = document.getElementById("root");
if (!root) {
  throw new Error("未找到应用挂载节点");
}

createRoot(root).render(
  <StrictMode>
    <main className="min-h-screen bg-neutral-50 px-5 py-8 sm:px-10">
      <div className="mx-auto max-w-2xl space-y-6">
        <header className="flex items-center gap-3">
          <img src={logo} alt="" width="40" height="40" />
          <h1 className="text-2xl font-semibold tracking-tight text-neutral-900">Local First</h1>
        </header>
        <DeviceList />
      </div>
    </main>
  </StrictMode>,
);
