# Local First 初版范围（v0.1.0）

## 版本目标

在 Windows 上搭建桌面应用框架，开发模式和 Release 可执行文件都能启动。打开窗口后，React 页面通过 Tauri IPC 调用独立的 Rust Core，显示核心库版本号和调用状态。

后续版本将在此基础上实现离线局域网点对点传输，无需账号或中心服务器。设备之间无需配对，不维护受信设备列表，由接收方逐笔确认传输请求。

桌面端目前接入了设备身份、发现和传输服务监听。启动后公告实际传输端口。选中设备后可点击扫描图右上角的纸飞机按钮发送文件，也可以把文件拖到扫描图或侧栏中的在线设备上立即发送。在设备上右键，或聚焦后按 Shift+F10、菜单键，可打开菜单发送、取消或重新发送。发送未成功时，可在侧栏对该设备重新发送。收到的文件请求按到达顺序逐笔确认，可全部接收或部分接收，所选文件保存到「下载」。扫描图和侧栏按设备显示收发方向、汇总进度和结束标记。侧栏可一次取消同一设备上进行中的收发，接收完成后的 5 秒内可在文件夹中显示收到的首个文件。点击标题栏的双向箭头或进度环可打开「传输」面板。面板列出本次运行的全部收发，支持逐笔取消、重发、定位文件或移除已结束记录。

## 初版交付

| 部分 | 交付内容 |
| --- | --- |
| 前端 | 使用 React、TypeScript 和 Vite，接入 Tailwind CSS 与 shadcn/ui。用一个状态页展示读取中、读取成功和调用失败三种状态。选取 Tailwind CSS 版本时考虑麒麟 V10 目标 WebView 对 CSS 特性的支持。[Tailwind CSS 兼容性说明](https://tailwindcss.com/docs/compatibility) |
| 桌面端 | Tauri 2 负责窗口和应用生命周期。通过一条 Tauri Command 调用核心库，将结果返回给前端。 |
| Rust Core | 独立的 Rust 库，提供读取自身版本号的接口。桌面端依赖核心库，核心库可独立编译，依赖树中不包含 Tauri 及其插件。 |
| 工程配置 | 使用 pnpm Workspace 和 Cargo Workspace 管理工程。配置前端与 Rust 的代码格式化、静态检查，并将两份锁文件纳入版本管理。 |
| 开发说明 | 在 README 中记录实际验证的 Windows 工具链版本、依赖安装、开发启动、质量检查和 Release 构建命令，以及可执行文件的位置。 |

## Monorepo 目录

```text
local-first/
├── apps/
│   └── desktop/
│       ├── src/              # React 页面与 UI 组件
│       ├── src-tauri/        # Tauri 桌面端与 IPC 命令
│       ├── package.json
│       └── vite.config.ts
├── crates/
│   └── core/
│       ├── src/              # 共享 Rust 核心库
│       └── Cargo.toml
├── docs/
├── Cargo.toml                # Cargo Workspace
├── Cargo.lock
├── pnpm-workspace.yaml
├── pnpm-lock.yaml
├── package.json              # 仓库根目录的开发与构建命令
├── README.md                 # 英文版 README
└── README.zh.md              # 中文版 README
```

pnpm Workspace 管理 `apps/desktop`。根目录的 `package.json` 将前端和 Tauri 命令转发到该目录执行。Cargo Workspace 包含 `apps/desktop/src-tauri` 和 `crates/core` 两个成员。[pnpm 工作目录选项](https://pnpm.io/pnpm-cli) · [Cargo 工作区](https://doc.rust-lang.org/cargo/reference/workspaces.html)

## Windows 验收

验收环境使用 Node.js、pnpm、Rust MSVC 工具链、Microsoft C++ Build Tools 和 WebView2。以下命令均在仓库根目录执行。[Tauri Windows 前置条件](https://v2.tauri.app/start/prerequisites/#windows)

- [ ] **安装与构建**　在新克隆的仓库中执行 `pnpm install --frozen-lockfile`，再执行 `pnpm build`，前端通过 TypeScript 类型检查并产出构建结果。
- [ ] **核心库独立性**　执行 `cargo check --locked --manifest-path crates/core/Cargo.toml` 通过。用 `cargo tree --locked --manifest-path crates/core/Cargo.toml --target all` 检查直接和间接依赖，确认其中没有 Tauri 及其插件。[Cargo 依赖树](https://doc.rust-lang.org/cargo/commands/cargo-tree.html)
- [ ] **格式与静态检查**　前端的 `pnpm format:check`、`pnpm lint` 和 Rust 的 `cargo fmt --all --check`、`cargo clippy --workspace --all-targets --locked` 均通过。
- [ ] **开发启动与 IPC 成功**　执行 `pnpm tauri dev` 后窗口正常打开，shadcn/ui 组件样式正常，页面经 IPC 读取的版本号与 Rust Core 的包版本一致。[Tauri 开发启动命令](https://v2.tauri.app/start/create-project/#start-the-development-server)
- [ ] **IPC 失败处理**　在开发环境模拟命令调用失败，页面显示可读的错误提示。恢复正常调用后重新加载，页面能再次显示版本号。
- [ ] **Release 独立启动**　关闭开发进程，执行 `pnpm tauri build --no-bundle`，直接启动生成的 Windows `.exe`。在 Vite 开发服务器已关闭的情况下，窗口和样式正常，版本号读取成功。[Tauri CLI 构建选项](https://v2.tauri.app/reference/cli/#build)

## 后续版本规划

| 版本 | 阶段 | 主要目标 |
| --- | --- | --- |
| v0.2.0 | [设备发现](device-discovery/README.md) | 应用启动后，局域网内的设备自动相互发现，界面显示设备列表和在线状态。 |
| v0.3.0 | [通信基础](data-transfer/README.md) | 建立持久设备身份，由 Rust Core 提供加密通信，接收方逐笔确认传输请求。 |
| v0.4.0 | 文件传输 | 支持文件双向收发、收件确认、进度展示、取消和失败重试。 |
| v0.5.0 | 文字传输 | 支持文字收发和手动发送剪贴板文本。 |
| v0.6.0 | 桌面集成 | 加入系统托盘、后台常驻、通知、传输历史和设置。 |

v0.1.0 完成后，先在现有 macOS 和麒麟 V10 实机上验证启动与界面渲染，再随各版本验证设备互通。Ubuntu 和其他 CPU 架构纳入后续兼容性验证。

出现跨页面共享状态需求时引入 Zustand。Windows 安装包、自启动和剪贴板自动同步的交付版本后续确定。
