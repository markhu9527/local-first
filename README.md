# Local First

Local First 是一款面向局域网的点对点文件与文字传输工具。目标是让设备在没有外网的情况下也能直接传输，无需账号或中心服务器。设备之间无需配对，不维护受信设备列表，由接收方逐笔确认传输请求。

Rust Core 可按公告从新到旧逐一尝试[设备发现返回的候选地址](./docs/device-discovery/README.md#发现与离线判定)。发送方在 TLS 握手时核对对端公钥派生的设备 ID 是否与所选 ID 一致，只向首个通过核对的对端发送一次请求。这项核对无法判断首次发现的同名设备属于谁。伪造的发现公告也可能把连接引向错误地址，导致连接失败。

Rust Core 支持在一笔请求中混合传输多条文字和带文件名的文件。接收方可全部接收、只选部分条目或拒绝，空选等同拒绝。调用方为条目提供异步数据源和落地端。发送方按原序号连续发送获准条目，零字节条目不发送数据帧。接收方逐项写足声明的字节数、刷新并关闭落地端后发回执，发送方收齐所有获准条目的回执才报告完成。桌面端已接入设备发现，尚未启动传输服务。

收发两端的状态变化即时上报。进度按获准条目的净字节累计，首个数据块刷新到连接或完整写入落地端后立即上报，之后相邻进度事件至少间隔 250 毫秒。

调用方可用 `TransferService::cancel(id)` 按传输 ID 取消，或用 `TransferService::shutdown()` 退出并等待监听和会话释放。本端报告发起取消的角色及原因，对端在收到完整取消帧后报告相同的角色和原因。接收方保留已完成的条目，释放未完成的落地端。补齐帧、发送取消通知和关闭连接共用 1 秒清理预算。

接收方在 TLS 握手完成后 10 秒内等不到完整请求就关闭连接。等待确认和传输期间，任一端连续 5 秒未发送完整帧时在帧边界发心跳。双方仍保活时，接收方在等待决定满 60 秒后以 `timeout` 拒绝，发送方等满 65 秒仍未收到决定则报告 `DecisionTimeout`。连续 15 秒未收到完整帧、单帧写入受阻满 15 秒或连接意外断开时，Core 报告 I/O 失败并释放未完成的流。收尾也受剩余 I/O 时限约束。

两端可以同时收发多笔传输，每笔独占一条连接。服务在 TCP 接入时限制入站连接数，在等待本地决定时限制待确认请求数。超额入站连接直接关闭，超额待确认请求收到 `reject(busy)`。[协议资源上限](./docs/data-transfer/specs/communication-design.md#资源上限)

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
