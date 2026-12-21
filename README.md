# Local First

[English](./README.en.md)

Local First 是一款面向局域网的点对点文件与文字传输工具。目标是让设备在没有外网的情况下也能直接传输，无需账号或中心服务器。设备之间无需配对，不维护受信设备列表，由接收方逐笔确认传输请求。

点击右上角的齿轮，在「设置」的「语言」中切换简体中文或 English。首次启动默认使用简体中文，之后自动记住选择。

桌面应用目前提供局域网设备发现，并在启动后监听传输端口、在发现公告中附带该端口。选中设备后，点击扫描图右上角的纸飞机按钮即可多选文件并立即发送，也可以把文件拖到扫描图或侧栏中的设备上松开即发送。在扫描图或侧栏的设备上右键，或聚焦后按 Shift+F10、菜单键，可打开菜单向该设备发送文件、取消进行中的收发或重新发送。发送未成功时，可在侧栏对该设备重新发送。收到的文件请求按到达顺序逐笔确认，可全部接收或部分接收，所选文件保存到「下载」。扫描图和侧栏按设备显示收发方向、汇总进度和结束标记。侧栏可一次取消同一设备上进行中的收发，接收完成后的 5 秒内可在文件夹中显示收到的首个文件。点击标题栏的双向箭头或进度环可打开「传输」面板。面板列出本次运行的全部收发，支持逐笔取消、重发、定位文件或移除已结束记录。Rust Core 提供双向 TLS 认证、文字与文件混合收发、部分接收、进度上报和取消。[局域网设备发现](./docs/device-discovery/README.md) · [局域网数据传输](./docs/data-transfer/README.md)

[文档导航](./docs/README.md) · [初版范围与版本路线图](./docs/init_design.md)

## Windows 开发

本机验证环境为 Windows 11 x64、Node.js 22.22.2、pnpm 10.33.0、Rust 和 Cargo 1.100.1（`stable-x86_64-pc-windows-msvc`）、Visual Studio Community 2022 17.8.7（含 C++ 桌面开发工具）、Windows SDK 10.0.22621.0 和 WebView2 159.0.4402.55。

首次配置请参考 [Tauri 的 Windows 前置条件](https://v2.tauri.app/start/prerequisites/#windows)。通过 [rustup](https://rust-lang.org/tools/install/) 安装 Rust 后，重新打开终端。以下命令均在仓库根目录执行。

### 安装与启动

```powershell
pnpm install --frozen-lockfile
cargo fetch --locked --target x86_64-pc-windows-msvc
pnpm tauri dev
```

`pnpm tauri dev` 会自动启动 Vite 并打开桌面窗口。单独调试前端时可以运行 `pnpm dev`，访问 `http://127.0.0.1:1420`。两种方式共用同一端口。

体验[局域网设备发现](./docs/device-discovery/README.md)时，请在同一局域网的两台设备上打开桌面应用。单独运行前端无法启动发现服务。

### 构建与检查

```powershell
pnpm build
pnpm format:check
pnpm lint
cargo test --workspace --locked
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
