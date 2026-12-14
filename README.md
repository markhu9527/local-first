# Local First

Local First 是一款面向局域网的点对点文件与文字传输工具。设计目标是让设备在没有外网的情况下也能直接传输，无需注册账号或连接中心服务器。配对记录和收发数据保存在本机。

**当前进度**　已搭好 React 和 Tauri 2 桌面框架，独立的 Rust 核心库位于 `crates/core`。桌面端已注册 `core_version` 命令，前端暂时只显示预览页。版本查询状态页和传输功能的规划见[初版范围与版本路线图](./docs/init_design.md)。

## Windows 开发

本机验证环境为 Windows 11 x64、Node.js 22.22.2、pnpm 10.33.0、Rust 和 Cargo 1.100.1（`stable-x86_64-pc-windows-msvc`）、Visual Studio Community 2022 17.8.7（含 C++ 桌面开发工具）、Windows SDK 10.0.22621.0 和 WebView2 158.0.4370.61。

首次配置请参考 [Tauri 的 Windows 前置条件](https://v2.tauri.app/start/prerequisites/#windows)。通过 [rustup](https://rust-lang.org/tools/install/) 安装 Rust 后，重新打开终端。以下命令均在仓库根目录执行。

### 安装与启动

```powershell
pnpm install --frozen-lockfile
cargo fetch --locked --target x86_64-pc-windows-msvc
pnpm tauri dev
```

`pnpm tauri dev` 会自动启动 Vite 并打开桌面窗口。单独调试前端时可以运行 `pnpm dev`，访问 `http://127.0.0.1:1420`。两种方式共用同一端口。

### 构建与检查

```powershell
pnpm build
pnpm format:check
pnpm lint
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
```

`pnpm build` 先执行 TypeScript 类型检查，再将前端产物写入 `apps/desktop/dist/`。使用 `pnpm format` 和 `cargo fmt --all` 分别格式化前端与 Rust 代码。

### Release 构建

关闭开发进程后，构建并直接运行 Windows 可执行文件。

```powershell
pnpm tauri build --no-bundle
.\target\release\local-first.exe
```
