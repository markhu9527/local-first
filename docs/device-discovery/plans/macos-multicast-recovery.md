# macOS 多网卡组播与网络恢复实施计划

## 背景与目标

本机 Wi-Fi `en0` 已取得 IPv4 地址，`239.255.42.99` 的默认路由却指向 VPN 的 `utun4`。两者都支持组播，但 `utun4` 是点对点接口。原 macOS 桌面端使用系统默认出口，可能使同一局域网中的设备无法相互发现。

复用 Windows 的网络监视与 Rust Core 的多接口收发能力，让 macOS 桌面端在可用局域网接口上发现设备，换网、断网重连和唤醒后自动恢复。保留 [发现协议 v2](../README.md#报文与实例标识)、IPv4 组播地址与端口、TTL、3 秒公告周期和 12 秒过期时间。保持传输服务、前端和 IPC 接口不变。暂不覆盖点对点 VPN 发现、IPv6 和 Linux 网络监视。

## 设计

### 监视与平台边界

- 在 [network_monitor.rs](../../../apps/desktop/src-tauri/src/discovery/network_monitor.rs) 共享监视线程、2 秒采样周期、变化判断、重建与回环模拟。将 Windows 网卡枚举和唤醒时间读取移入 `network_monitor/windows.rs`，保留 Winsock 的接口索引编码和现有行为。
- 在 `network_monitor/macos.rs` 用 [getifaddrs](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man3/getifaddrs.3.html) 枚举已启用、正在运行、支持组播并持有有效 IPv4 单播地址的接口。排除回环和点对点接口，按能力筛选，兼容 Wi-Fi、有线和 USB 网卡。对接口索引、地址、掩码、网关等信息排序去重，选择每张网卡的实际 IPv4 供 Core 使用。
- 用 [SCDynamicStore](https://developer.apple.com/documentation/systemconfiguration/scdynamicstoresetnotificationkeys%28_%3A_%3A_%3A%29) 监听相关链路和 IPv4 配置变化，覆盖两次采样间切换到相同 IP 和网段的情况。用 [NSWorkspace.didWakeNotification](https://developer.apple.com/documentation/appkit/nsworkspace/didwakenotification) 感知系统唤醒，即使地址未变也触发重建。合并短时间内的连续事件，重建放在监视线程。平台依赖按目标系统编译。

### 收发与恢复

- [Core 组播收发](../../../crates/core/src/discovery/transport.rs) 用一个 UDP 套接字绑定 `0.0.0.0:45678`，逐网卡加入组播组。每份公告或正常退出时的下线通知通过 `IP_MULTICAST_IF` 逐个指定出口。部分接口失败时保留正常接口。
- macOS 绑定前额外设置 [SO_REUSEPORT](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/setsockopt.2.html)。本机回环验证中，仅设置 `SO_REUSEADDR` 时第二次绑定返回错误 48，两项同时设置时两个套接字都收到了报文。
- 在 [Tauri 发现生命周期](../../../apps/desktop/src-tauri/src/discovery.rs) 接入监视、手动重试和退出清理，保留显式回环模式。补充 macOS 本地网络权限用途说明。
- 通过 `recover_network_on_interfaces` 回收旧发现线程，清空设备和候选地址。换网不发送 `goodbye`，保留设备 ID、实例 ID 和实际 TCP 监听端口。无网时等待网络恢复。采样出错保留上次有效状态，首次采样失败时继续尝试，避免误用默认出口。唤醒或换网后网络尚未就绪时有限退避重试。网络稳定时不重复重建，不增加 IPC。

```mermaid
flowchart TD
    Event["定时采样、网络通知或唤醒"] --> Sample["读取有效网卡"]
    Sample --> Decide{"网络变化、唤醒或需要重试？"}
    Decide -->|否| Keep["保持现有状态"]
    Decide -->|是| Reset["停止旧发现线程，清空设备与候选地址"]
    Reset --> Online{"有可用网卡？"}
    Online -->|否| Wait["等待网络恢复"]
    Online -->|是| Open["重新入组并立即公告"]
    Open -->|成功| Run["按新公告重建设备表"]
    Open -->|暂时失败| Retry["退避重试"]
    Retry --> Sample
```

## 实施顺序

1. 抽取公共监视逻辑，隔离 Windows 实现，保留原有测试。
2. 实现 macOS 接口枚举、筛选、逐接口组播与端口复用。
3. 接入链路变化、系统唤醒和恢复重试。
4. 接入桌面启动、手动重试和退出流程，补充权限说明。
5. 补充单元测试、回环集成测试及实机验证，检查 Windows 回归。
6. 更新[设备发现说明](../README.md)的架构、行为、实现入口与验证范围。

## 验收

以正常局域网恢复可用后 **6 秒内双向发现** 为目标，预留 2 秒采样和 3 秒等待下一份公告的时间。以实际收包和双方设备表为准。

| 场景 | 预期结果 |
| --- | --- |
| VPN 开启且组播默认路由指向 `utun4` | 公告经 `en0` 收发，`utun4` 不参与发现 |
| 同时接入 Wi-Fi 和有线网络 | 两张网卡都能收发，同一设备只显示一次 |
| VPN 开关、部分网卡失败 | 其他可用局域网接口继续工作 |
| 切换 Wi-Fi，含相同 IP 和网段 | 清除旧设备和旧候选地址，自动发现新网络设备 |
| 断网后重连 | 自动恢复，无需手动点击重试 |
| 唤醒后 IP 不变、Wi-Fi 延迟就绪 | 重建监听，网络就绪后自动恢复 |
| 网络稳定 | 无额外重建或快照推送 |
| macOS 多实例、拒绝权限后重新授权 | 验证同端口收发，记录重新授权后的恢复情况 |
| Windows 回归 | 原有多网卡、重试、换网和唤醒行为保持正常 |

执行 Rust 格式、静态检查、Core 和桌面端发现测试。分别记录模拟测试、本机验证和仍需真实设备、换网或休眠的验收项。

## 执行记录

已完成公共监视逻辑拆分、macOS 网卡采样与恢复、端口复用、桌面生命周期接入和[设备发现说明](../README.md#网络恢复与重试)更新。平台依赖按目标系统启用，锁文件仅新增 `objc2-system-configuration` 一个包。

- 本机为 Apple Silicon，macOS 26.5.1。原生采样只选中 `en0`。实测 Darwin 会省略掩码末尾的零，已按实际记录长度补零并添加回归测试。
- `cargo test --workspace --locked` 通过 232 项。默认跳过的局域网测试已在 Debug 与 Release 下单独运行，均通过。默认路由仍指向 `utun4`，同机双向发现约 3.02 秒，模拟唤醒后恢复约 2 秒。测试使用临时身份和随机端口，未中断占用默认端口的旧实例。
- Rust 格式检查、Clippy 严格模式、Core 独立检查、前端格式与静态检查均通过。Release 应用已构建，本机临时签名校验通过，包中已包含本地网络用途说明。Vite 构建保留了现有 BigInt 目标兼容性警告。
- Intel macOS 和 Windows GNU 目标的全工作区 `cargo check --all-targets --locked` 通过。当前 Mac 缺少 MSVC 和 Windows SDK 头文件，未完成 MSVC 构建与 Windows 运行验证。
- 仍需实机验收双机互通、物理双网卡、VPN 开关、切换 Wi-Fi、断网重连、真实休眠唤醒和拒绝本地网络权限后重新授权。
