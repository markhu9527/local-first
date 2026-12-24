import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

const platform = process.env.TAURI_ENV_PLATFORM ?? process.platform;
const windows = platform === "windows" || platform === "win32";

export default defineConfig({
  plugins: [react()],
  define: {
    "import.meta.env.IS_MACOS": platform === "darwin",
    "import.meta.env.IS_WINDOWS": windows,
  },
  resolve: { tsconfigPaths: true },
  clearScreen: false,
  server: {
    host: "127.0.0.1",
    port: 1420,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  build: {
    target: windows ? "chrome105" : "safari13",
  },
});
