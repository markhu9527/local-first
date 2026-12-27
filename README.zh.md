<h1 align="center">
  <img src="./apps/desktop/src/assets/logo.svg" width="72" alt=""><br>
  Local First
</h1>

<p align="center">
  <strong>在局域网内直传文件和文本。</strong><br>
  无需互联网，无需账号，无需配对。
</p>

<p align="center">
  简体中文 · <a href="./README.md">English</a><br>
  <a href="#快速上手">快速上手</a> · <a href="./docs/README.md">技术文档</a> · <a href="#windows-开发">Windows 开发</a> · <a href="./docs/init_design.md#后续版本规划">路线图</a>
</p>

Local First 是一款开源桌面应用，可以在同一局域网的电脑之间发送文件和纯文本。对方逐笔确认后，内容才会在两台电脑之间直接加密传输，无需云端中转。

![Local First 桌面端的扫描图和设备列表，显示一笔发送和一笔接收的进度](./docs/data-transfer/images/desktop-zh.png)

*图中的设备和传输进度为示例数据。平台测试情况见[验证范围](./docs/data-transfer/README.md#验证范围)。*

## 核心特性

- **自动发现**　打开应用就能看到同一网段内的在线设备，无需输入 IP 地址。
- **加密直传**　两台设备通过 TLS 1.3 建立加密连接，断开外网也能传输。
- **按需接收**　一次可发送多个文件。接收方逐笔确认，只有勾选的文件才会传输。
- **纯文本收发**　可以编辑后发送，也可以直接发送剪贴板文本。对方可查看或复制。应用不监听或自动同步剪贴板。
- **传输管理**　扫描图按设备显示收发进度。在「传输」面板中可以取消传输、重发文件或打开接收文件所在的文件夹。

## 快速上手

1. 在同一局域网的两台电脑上打开 Local First。首次使用可参考 [Windows 安装与启动](#安装与启动)或 [macOS 打包与安装](#macos-打包与安装)。
2. 发文件时，将一个或多个文件拖到扫描图或侧栏的目标设备上。对方选择要接收的文件，确认后保存到「下载」文件夹。
3. 发文本时，先选中目标设备。点扫描图右上角的 **T** 可核对和编辑剪贴板文本，点剪贴板图标会直接发送。对方可选「接收并查看」「接收并复制」或「拒绝」。

每笔限一段不超过 1 MiB 的 UTF-8 纯文本。剪贴板可能含有路径文本，发送前可先核对。关闭查看框后，传输记录无法找回或重发正文。系统剪贴板及其历史不随之清空。

如果看不到对方，请确认两台电脑在同一 IPv4 网段，且网络允许 UDP 组播。详见[设备发现](./docs/device-discovery/README.md)。

## 技术架构

桌面端使用 React 和 Tauri。独立的 Rust 核心库负责设备发现、双向 TLS 认证、文件和文本传输，文件内容无需经过前端。

[设备发现](./docs/device-discovery/README.md) · [文件和文本收发](./docs/data-transfer/README.md) · [传输协议](./docs/data-transfer/protocol.md) · [桌面窗口与标题栏](./docs/desktop-window/README.md)

## Windows 开发

本机验证环境为 Windows 11 x64、Node.js 22.22.2、pnpm 10.33.0、Rust 和 Cargo 1.100.1（`stable-x86_64-pc-windows-msvc`）、Visual Studio Community 2022 17.8.7（含 C++ 桌面开发工具）、Windows SDK 10.0.22621.0 和 WebView2 159.0.4402.78。

首次配置请参考 [Tauri 的 Windows 前置条件](https://v2.tauri.app/start/prerequisites/#windows)。通过 [rustup](https://rust-lang.org/tools/install/) 安装 Rust 后，重新打开终端。以下命令均在仓库根目录执行。

### 安装与启动

```powershell
pnpm install --frozen-lockfile
cargo fetch --locked --target x86_64-pc-windows-msvc
pnpm tauri dev
```

`pnpm tauri dev` 会自动启动 Vite 并打开桌面窗口。单独调试前端时可以运行 `pnpm dev`，访问 `http://127.0.0.1:1420`。两种方式共用同一端口。

Windows 默认使用系统原生窗口按钮。在 Windows 11 上，悬停最大化或还原按钮可打开贴靠布局。原生标题栏适配失败时，应用自动切回自绘按钮。需要手动切换时，在 PowerShell 中执行 `$env:LOCAL_FIRST_WINDOWS_TITLEBAR = "custom"` 后启动桌面端。执行 `Remove-Item Env:LOCAL_FIRST_WINDOWS_TITLEBAR` 后重启应用可恢复默认模式。

体验[局域网设备发现](./docs/device-discovery/README.md)时，请在同一局域网的两台设备上打开桌面应用。单独运行前端无法启动发现服务。

### 构建与检查

```powershell
pnpm build
pnpm format:check
pnpm lint
node --test "apps/desktop/tests/*.test.mjs"
cargo test --workspace --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
```

`pnpm build` 先执行 TypeScript 类型检查，再将前端产物写入 `apps/desktop/dist/`。使用 `pnpm format` 和 `cargo fmt --all` 分别格式化前端与 Rust 代码。

### 持续集成

创建或更新目标为 `main` 的 PR，或向 `main` 推送代码时，[CI](.github/workflows/ci.yml) 会并行检查前端、Linux 上的 Core，以及 Windows x64 和搭载 Apple 芯片的 Mac 上的桌面端。Linux 任务还检查 Core 在所有目标上的依赖树，防止引入 Tauri。可在 PR 的 **Checks** 页查看各项日志。

推送到 `main` 后，[集成测试](.github/workflows/integration.yml) 单独运行两个 Windows Release 实例，验证文件和文本互传，并检查连续传输 100 次 1 MiB 文本后的正文残留。测试使用隔离的剪贴板模拟。两个工作流都可在 **Actions** 页选择 **Run workflow** 手动触发。

### Release 构建

关闭开发进程后，构建并直接运行 Windows 可执行文件。

```powershell
pnpm tauri build --no-bundle
.\target\release\local-first.exe
```

## macOS 打包与安装

当前仅为 Apple 芯片的 Mac 构建 DMG。安装 Xcode 命令行工具、Node.js、pnpm 和 Rust 后，在仓库根目录运行以下命令。

```sh
rustup target add aarch64-apple-darwin
pnpm install --frozen-lockfile
pnpm build:dmg
```

打开 `target/aarch64-apple-darwin/release/bundle/dmg/` 下的 DMG，将 **Local First** 拖入「应用程序」。首次启动时请允许访问本地网络，以便发现附近的设备。

此命令跳过证书签名和 Apple 公证。通过网络下载的应用可能会被 macOS 拦截。仅在确认来源可信后，才在「系统设置 → 隐私与安全性」中选择「仍要打开」。

## 许可证

[MIT](./LICENSE)
