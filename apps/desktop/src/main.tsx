import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import logo from "@/assets/logo.svg";
import { Badge } from "@/components/ui/badge";
import "./index.css";

const root = document.getElementById("root");
if (!root) {
  throw new Error("未找到应用挂载节点");
}

createRoot(root).render(
  <StrictMode>
    <main className="flex min-h-screen flex-col items-center justify-center bg-neutral-50">
      <img src={logo} alt="" width="64" height="64" />
      <h1 className="mt-4 text-3xl font-semibold tracking-tight text-neutral-900">Local First</h1>
      <Badge variant="outline" className="mt-3 bg-white">
        桌面预览版
      </Badge>
    </main>
  </StrictMode>,
);
