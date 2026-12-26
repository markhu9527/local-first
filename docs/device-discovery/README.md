# 局域网设备发现

在同一 IPv4 网段内打开 Local First 桌面应用，使用发现协议 v2 的设备会通过 UDP 组播自动发现彼此。v1 与 v2 设备互不可见。局域网需允许组播，无需外网、账号或中心服务器。

**“在线”只表示本机最近收到了对方的有效公告。** 两端各自判断，对方可能还没看到本机。设备发现不验证身份，也不确认传输服务是否可达。

## 功能与操作

扫描图中央是本机，周围每页最多显示 8 台其他设备。可折叠的侧栏列出全部在线设备，计数不含本机。窄窗口下设备名最多显示三行，悬停可查看全名。设备离线后从两处移除，再次收到公告时自动加入。传输中的设备若暂时离线，图标和列表行按发现规则移除，收发记录和连接保持。进度规则见[局域网数据传输](../data-transfer/README.md#状态与进度)。

扫描图、侧栏和收件确认框使用随应用打包的 Phosphor 实心图标表示设备平台，颜色跟随明暗主题。Windows、macOS、Linux 和 Android 分别显示四格窗、Apple 标志、企鹅和机器人。iOS 显示手机，未知平台显示问号。

- 列表从空变为有设备时，默认选中第一台。点选侧栏中的设备会切到对应页，扫描图与侧栏按完整设备 ID 同步高亮。同名或同 IP 的设备可分别选中。
- 同一设备在原行更换实例、改名或更新平台时保留选择。前面的设备离线导致所选设备跨页时，扫描图跟随选中项。所选设备离线后取消选择。
- 再次点选、按 `Esc` 或手动翻页可取消选择。选择、翻页、折叠侧栏和切换明暗主题均在前端完成。
- 点击标题栏右上角的齿轮进入「设置」。选择「浅色」或「深色」后立即生效，重启应用后恢复浅色。
- 在「语言」中选择「简体中文」或「English」，界面即时切换。首次启动默认使用简体中文，之后沿用本机的选择。设备名和文件名保留原文，系统文件选择框使用系统语言。
- 在设置页点击返回箭头、再次点击齿轮或按 `Esc` 可回到设备页。设备发现和传输继续运行，返回时保留侧栏状态、页码和仍在线的设备选择。
- 在扫描图或侧栏的在线设备上右键，或聚焦该设备后按 Shift+F10、菜单键，会按完整设备 ID 选中它并打开菜单。若该设备在其他页，扫描图切到对应页。
- 选中在线设备后，扫描图右上角从左到右依次为「发送文本」「发送剪贴板文本」「发送文件」。设备菜单也提供这三项。选择、悬停、聚焦或展开菜单均不读取剪贴板。发送时锁定完整设备 ID，提交前若目标已离线，会提示失败。操作说明见[收发纯文本](../data-transfer/README.md#收发纯文本)。
- `Esc` 可取消编辑或关闭查看框，不能代替收件确认或拒绝。设备菜单或传输面板展开时，第一次 `Esc` 只关闭菜单或面板并保留选择，再按 `Esc` 才取消选择。
- 设备从列表消失后，传输面板仍显示该记录的原名称，并可查看进度和取消。侧栏在文件接收完成标记仍显示时提供「在文件夹中显示」。
- 把文件拖到扫描图或侧栏设备上会按完整设备 ID 选中该设备；折叠侧栏在拖动期间仍显示可放置的设备图标，离开或松开后恢复原来的折叠状态。
- 侧栏和菜单的「重新发送」只处理该设备符合条件的文件发送。文本记录不能重发或定位。详见[管理传输](../data-transfer/README.md#管理传输)。

扫描图左上角的图标表示发现状态，悬停可查看状态名称。

| 图标与悬停提示 | 含义与处理 |
| --- | --- |
| 沙漏 · 正在启动发现服务 | 等待本机建立监听并发出首份公告。 |
| 信号 · 发现中 | 服务正常。若一直显示“暂未发现设备”，请确认对方已打开应用，再检查网段、客户端隔离和组播限制。 |
| 警告 · 发现失败 | 本机无可用网络，或绑定端口、加入组播组、收发报文失败。页面隐藏设备与计数，显示原因，可在排除故障后重试。 |
| 警告 · 读取失败 | 页面尚未取得快照。重试会重新读取，单独运行前端时需改用桌面应用。 |

### 设备身份与多实例

首次启动时，应用在本地应用数据目录的 `identity` 子目录中创建 Ed25519 密钥。Windows 默认路径为 `%LOCALAPPDATA%\com.voidxing.localfirst\identity\ed25519.pk8`。重启会复用这把密钥，本机和对端看到的名称保持不变。私钥以普通文件保存，仅受操作系统用户权限保护，请勿共享。密钥损坏或无法读取时，应用会停止启动并保留原文件。

开发版和 Release 版都可以用 `LOCAL_FIRST_IDENTITY_DIR` 指定密钥所在的目录。应用直接使用该目录，不再追加 `identity`，显式传入空值会报错。同一台电脑上的多个实例使用同一目录时，共用设备 ID 和展示名，会将彼此的公告当作本机公告过滤掉。

要模拟两台设备，先用默认目录启动第一个实例，再在仓库根目录打开第二个 PowerShell 窗口，指定独立目录并运行[已构建的 Release 应用](../../README.zh.md#release-构建)。

```powershell
$env:LOCAL_FIRST_IDENTITY_DIR = Join-Path $env:LOCALAPPDATA 'LocalFirst-Test\B'
.\target\release\local-first.exe
```

## 技术架构

每个桌面进程只有一个发现服务，由 Tauri 在应用启动时创建、退出时停止。Rust Core 用一个线程收发报文、调度心跳和检查超时，独立维护在线设备表。React 根据快照显示设备，刷新页面只需重新订阅和读取快照。

桌面端使用 i18next 和 react-i18next，两份词典随应用打包，可离线切换。语言偏好保存在 WebView 的 `localStorage`（`local-first.language`）。偏好无效或读取失败时使用简体中文，写入失败时仍可在本次运行中切换。切换只更新页面文案和文档语言，不重新订阅服务。

```mermaid
flowchart TB
    UI["React · 扫描图与侧栏"] <-->|命令与快照| Runtime["Tauri · DiscoveryRuntime"]
    Monitor["Windows / macOS 网络监视器"] -->|网络变化或唤醒| Runtime
    subgraph Core["Rust Core"]
        Service["DiscoveryService"]
        Service <--> IO["UDP 组播与报文编解码"]
        Service <--> Peers["PeerTable · 在线设备表"]
    end
    Runtime -->|启动、重建、停止| Service
    Service -->|状态回调| Runtime
    IO <-->|公告与下线通知| LAN["局域网内的其他实例"]
```

## 发现与离线判定

**同一份公告兼作心跳。** 组播让一份公告可被多台设备收到，省去逐台查询和应答。每个实例加入组播组后立即发送首份公告，成功后进入运行状态，此后每 3 秒发送一次。后启动的设备可以从下一轮公告发现先启动的设备。

```mermaid
sequenceDiagram
    participant A as 设备 A（已运行）
    participant B as 设备 B（后启动）
    B->>A: 首份公告（announce）
    Note over A: 显示 B
    A->>B: 下一轮周期公告（announce）
    Note over B: 显示 A
    alt 下线通知的设备 ID 和当前实例 ID 均匹配
        B->>A: 下线通知（goodbye）
        Note over A: 立即移除 B
    else 失联或通知丢失
        Note over A: 超时后移除 B
    end
```

接收方按完整 `deviceId` 过滤本机公告，其他设备按首次发现顺序排列。同一设备通过不同网卡发送公告只占一行。名称、前缀和来源 IP 都不参与设备去重。公告的 `instanceId` 改变时，设备表保留行的位置，清除旧实例的全部地址，从新公告开始记录。

Core 从 UDP 数据报取得来源 IPv4，为当前实例的每个来源分别记录最后一次有效公告的接收时间和公告中的 TCP 端口 `transferPort`。同一 IP 改报端口时覆盖原值，省略端口时撤回该 IP 的端口。**无端口的来源也能维持设备在线。**

每个来源按本机单调时钟独立计时，距最后一次有效公告满 **12 秒**即过期。超长、版本不支持、格式错误或缺少必填字段的报文不会续期。发现线程每秒清理过期地址，最后一个地址过期时才移除设备行。

调用 `DiscoveryService::transfer_candidates` 并传入完整设备 ID，Core 会按公告接收时间从新到旧返回带 TCP 端口的 IPv4 地址。若接收时刻相同，后处理的来源排在前面。查询会跳过已过期但尚未清理的地址。本机、未知设备或没有可用端口的设备均返回空列表。[传输服务如何使用候选地址](../data-transfer/protocol.md#连接与认证)

正常退出时，服务停止周期公告，尽力发送一次下线通知后释放套接字。接收方仅在设备 ID 和当前实例 ID 都匹配时移除该行及其全部地址。旧实例迟到或重复发送的下线通知不会移除已重启的设备。换网重建时，清空设备表会一并清除所有候选地址。

### 报文与实例标识

默认组播地址为 `239.255.42.99:45678`，TTL 为 `1`。每个 UDP 数据报承载一个 UTF-8 JSON 对象，整包最多 **512 字节**。两类报文都含 `version`（固定为数字 `2`）、`type`、`deviceId` 和 `instanceId`。

| `type` | 附加字段 |
| --- | --- |
| `announce` | 必填 `displayName` 和 `platform`。传输服务运行时附带实际监听的 TCP 端口 `transferPort`，取值为 1 至 65535 的整数。桌面应用启动传输服务后公告该端口；未启动传输服务的对端仍可省略该字段。 |
| `goodbye` | 无 |

**设备 ID** 由 Core 对公钥的完整 SubjectPublicKeyInfo DER 计算 SHA-256，再用 RFC 4648 Base32 大写、无填充编码得到，共 52 个字符。`displayName` 由平台显示名和设备 ID 前 4 位组成，如 `Windows · K7QD`。前缀可能重复。

**实例 ID** 是应用每次启动时生成的随机 UUID v4，重试和换网时沿用。

**平台** 决定图标和在线状态的辅助说明。麒麟 V10 使用 `linux`。协议值区分大小写，未识别的字符串按 `unknown` 处理，非字符串会使整份公告无效。

| 协议值 | `windows` | `macos` | `linux` | `android` | `ios` | `unknown` |
| --- | --- | --- | --- | --- | --- | --- |
| 显示名 | Windows | macOS | Linux | Android | iOS | 未知设备 |

## 页面如何保持同步

`DiscoverySnapshot` 包含递增序号 `sequence`、本机名称 `localName`、本机平台 `localPlatform`、服务状态 `status` 和在线列表 `peers`。每行只包含 `deviceId`、`displayName` 和 `platform`。侧栏和扫描图用设备 ID 作为行键，直接显示公告中的名称。

当 `status.kind` 为 `failed` 时，页面根据 `status.reason.code` 显示当前语言的故障原因。绑定失败还会带上 `status.reason.port`。`status.message` 保留底层诊断信息，仅供排查问题。

设备增减、名称或平台变化、服务状态变化都会使序号递增，Tauri 随即推送完整快照。桌面 Rust 按完整设备 ID 查询候选地址后传给 Core，页面不接触这些地址。仅刷新心跳、更换实例 ID、更新端口、新增来源、调整地址顺序或部分地址过期时，快照序号保持不变，不产生 IPC 事件。

```mermaid
sequenceDiagram
    participant UI as React 页面
    participant App as Tauri 桌面端
    Note over UI: 先监听 discovery-changed
    UI->>App: 调用 discovery_snapshot
    Note over App: 读到快照 7，随后有设备加入
    App-->>UI: 变更事件先送达，携带快照 8
    Note over UI: 显示快照 8
    App-->>UI: 读取命令返回快照 7
    Note over UI: 忽略旧响应，保留快照 8
```

Tauri 仅在主窗口的应用页面派发 `discovery-changed` DOM 事件。页面先监听再读取，无需轮询。无论快照来自事件、读取还是重试，页面只接受序号更大的快照。组件卸载时移除监听。

## 网络恢复与重试

Windows 和 macOS 桌面端启动时立即采样，此后每 2 秒检查支持组播的 IPv4 网卡、地址、子网和网关。Core 用同一个 UDP 套接字在各网卡上加入组播组，逐个指定出口发送公告和下线通知。只要有一个接口入组并发送成功，服务就能继续运行。其他桌面平台使用系统默认组播接口。

- **Windows** 使用接口索引选择网卡，通过网络标识、路由度量和上次唤醒时间等信息检测变化。
- **macOS** 用 `getifaddrs` 枚举已启用、正在运行的接口，排除回环与点对点隧道。每张网卡选择一个本机 IPv4 地址，优先使用非链路本地地址。即使默认组播路由指向 VPN 隧道，Wi-Fi 和有线网卡也能分别公告。支持端口复用的本机实例可同时监听同一组播端口。
- macOS 通过 `SCDynamicStore` 读取各接口对应的网关，并在每次采样时合并入选网卡的链路、IPv4 变化和 `NSWorkspace` 唤醒通知。收到这些通知后，即使 IP 不变也会重建发现会话。采样失败时保留上次有效结果，首次采样失败则等待下一次采样，避免使用默认出口。

```mermaid
flowchart TB
    Change["网络变化或系统唤醒"] --> Reset["停止旧线程，清空设备表"]
    Retry["有网络配置时手动重试"] --> Reset
    Reset --> Ready{"有可用网卡？"}
    Ready -->|否| Offline["无可用网络，等待恢复"]
    Ready -->|是| Start["重新监听并立即发送公告"]
    Start -->|成功| Running["按新收到的公告重建列表"]
    Start -->|失败| Failed["显示故障原因，允许重试"]
```

换网时不发送 `goodbye`，旧网络中的对端按超时规则移除本机。网络恢复后，Windows 和 macOS 会自动重建监听，公告沿用原实例 ID 和启动时取得的传输端口。离线期间传输服务保持运行。

macOS 已选中网卡但出现网络不可用、组播配置失败或公告收发失败时，依次等待约 2、4、8、16 秒自动重试，最多 4 次。若持续失败，可等待下一次网络变化或手动重试。请在系统设置的「隐私与安全性 → 本地网络」中允许 Local First 访问局域网。

点击重试会调用 `discovery_retry`，请求完成前禁用按钮。若服务已恢复或仍无网络配置，命令直接返回当前快照。

## 验证范围

Windows 本机回环组播测试中，桌面进程与独立的 Core 对端通过 v2 双向发现。每种运行方式下，对端在同一身份目录启动 3 次，设备 ID 和名称保持不变，实例 UUID 每次更新。桌面公告带实际传输端口；独立 Core 对端未启动传输服务时仍省略该字段。

| 运行方式 | 双方就绪至彼此可见（3 次中最慢） | 下线通知至页面移除 | 异常退出前末次公告至页面移除 |
| --- | ---: | ---: | ---: |
| Debug 可执行文件 | 1.19 秒 | 50 毫秒 | 12.23 秒 |
| `pnpm tauri dev` | 2.91 秒 | 31 毫秒 | 13.03 秒 |
| Release 可执行文件 | 1.11 秒 | 16 毫秒 | 12.12 秒 |

Core 通过了 512 字节边界、非法报文不续期、同身份过滤、实例替换及迟到下线测试。可控时钟测试验证了各来源独立过期、端口变更及撤回。Windows 回环组播测试用 `127.0.0.1` 和 `127.0.0.2` 验证了双来源候选顺序、公告端口、模拟换网清表和旧网络重放。

macOS 本机 Debug 和 Release 测试中，默认组播路由指向点对点接口 `utun4`，监视器只选中 Wi-Fi 接口 `en0`。使用两个临时身份和随机 UDP 端口，两端均从 `en0` 的 IPv4 地址收到公告，约 3.02 秒后互相可见。随后 4 秒内快照保持不变。向测试进程的工作区通知中心投递唤醒通知后，约 2 秒内重建并重新发现设备。回环测试还覆盖了同一端口多实例收发、模拟断网重连、切换网络清表和下线通知。

在 macOS 运行 `cargo test --locked -p local-first --bin local-first discovery::` 可复验桌面端采样和恢复逻辑。另行运行 `cargo test --locked -p local-first --bin local-first lan_discovery_uses_each_selected_source -- --ignored --nocapture` 会在当前局域网发送测试组播，核对同机双方收到的来源地址并模拟唤醒。

WebView2 验证了中英文即时切换、刷新后恢复语言、无效偏好回退、切换时保留设备选择与页码。它还验证了同身份的两个进程互相过滤且都能发现第三台设备、同名选择、跨页高亮、六种图标和未知平台回退。页面刷新、故障重试和模拟换网恢复均通过，稳定心跳期间没有额外的快照请求或变更事件。Debug、开发和 Release 验收均确认桌面公告带与进程监听一致的传输端口，双桌面实例的端口分别匹配各自 PID。

在仓库根目录执行 `cargo test --locked -p local-first-core --lib discovery::` 可复验 Core。Windows 桌面验收脚本以 `cargo test --locked -p local-first-core --lib --no-run` 输出的测试程序路径为首个参数，用 `--acceptance` 选择 `dev`、`debug-exe` 或 `release`。`--retry` 和 `--recovery` 可分别复验故障重试与模拟网络恢复。`--transfer` 复验传输端口公告、入站待确认后主动拒绝、刷新后仍保留拒绝记录，以及退出后端口释放。`--drop` 复验拖放命中和提示。`--cancel` 的取消与退出验收见[局域网数据传输的验证范围](../data-transfer/README.md#验证范围)。默认开发端口仍是 `1420`。若该端口被系统排除，可设置 `LOCAL_FIRST_TEST_DEV_PORT` 为可用端口；外部 Vite 使用同一端口，Debug 构建通过 `TAURI_CONFIG` 覆盖 `build.devUrl`。

共享网络监视逻辑已通过 Intel macOS 和 Windows GNU 目标的 `cargo check`。仍需在 Windows 上用 MSVC 构建并复验多网卡、重试、换网和唤醒行为。

**尚未实机验证**的场景包括断开外网后的真实局域网双机发现与离线移除、物理多网卡去重与换网、断网重连、休眠唤醒，以及 Windows 与 macOS、麒麟 V10 的互通。

macOS 网络恢复的验收目标是局域网恢复可用后 **6 秒内双向发现**，为网卡采样预留 2 秒，为等待下一份公告预留 3 秒。验收时检查双方是否收到对端公告，并在各自的设备列表中看到对方。以下场景仍需实机验证。

- 开关 VPN 或部分网卡失效时，其他可用的局域网接口继续收发公告。
- 切换 Wi-Fi 后，即使 IP 地址和网段都未变，也会清除旧设备和候选地址，自动发现新网络中的设备。
- 从休眠中唤醒后，即使 IP 地址未变且 Wi-Fi 延迟就绪，也能在网络可用后自动恢复发现。
- 拒绝本地网络权限后重新授权，检查设备发现能否恢复。

## 实现入口

- **Rust Core**　[设备身份](../../crates/core/src/identity.rs) · [服务调度](../../crates/core/src/discovery/mod.rs) · [组播收发](../../crates/core/src/discovery/transport.rs) · [报文编解码](../../crates/core/src/discovery/protocol.rs) · [设备表](../../crates/core/src/discovery/peers.rs)
- **Tauri**　[生命周期与命令](../../apps/desktop/src-tauri/src/discovery.rs) · [网络监视](../../apps/desktop/src-tauri/src/discovery/network_monitor.rs) · [Windows 采样](../../apps/desktop/src-tauri/src/discovery/network_monitor/windows.rs) · [macOS 采样与通知](../../apps/desktop/src-tauri/src/discovery/network_monitor/macos.rs)
- **React**　[快照订阅](../../apps/desktop/src/discovery.ts) · [扫描图与侧栏](../../apps/desktop/src/device-list.tsx) · [设置页](../../apps/desktop/src/settings-page.tsx) · [语言与词典](../../apps/desktop/src/i18n/index.ts) · [主题样式](../../apps/desktop/src/index.css)
- **测试**　[Core 回环测试](../../crates/core/src/discovery/loopback_tests.rs) · [Windows 桌面端验收](../../apps/desktop/tests/discovery-sync.mjs)
