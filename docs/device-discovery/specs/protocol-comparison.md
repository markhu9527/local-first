# 局域网设备发现与在线检测协议调研

调研日期为 2026 年 12 月 16 日。依据公开协议、厂商文档和指定版本源码，未做抓包或跨设备实测。

**v0.2.0 采用启动后自动相互发现的交互。** 建议两端都定期发送并接收组播公告。若 A 比 B 早启动几分钟，A 可以通过 B 的启动公告发现 B，B 也能从 A 的下一份周期公告发现 A。同一套公告还可用于检测异常断网。

**发现、可达和连接存活是三个不同的判断。** 收到公告说明对方最近向本机所在的网络发过消息。请求得到响应，才能确认当时能访问对方的服务。建立连接后，还要通过连接状态或心跳判断会话是否仍然有效。

## LocalSend 如何发现设备

对照 [LocalSend 协议 v2.2](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/README.md#L32-L126) 与 [v1.19.1 客户端](https://github.com/localsend/localsend/releases/tag/v1.19.1) 的局域网发现路径。

1. **发出公告。** 发现服务[启动时发送公告](https://github.com/localsend/localsend/blob/v1.19.1/packages/localsend_isolates/lib/src/task/discovery/discovery.dart#L99-L107)，IPv4 默认使用 UDP 组播 `224.0.0.167:53317`。一次公告会[依次等待 100、500、2000 毫秒](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/multicast/mod.rs#L24-L49)，每次等待结束后[发送一轮](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/multicast/mod.rs#L218-L234)。这三次发送用于缓解启动时丢包。
2. **确认对方。** 收到公告的设备通常通过 HTTP(S) 向公告方发送 `POST /api/localsend/v2/register`，双方交换设备信息。协议允许用 UDP 组播回复作为备选，v1.19.1 的 [Rust 组播模块](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/multicast/mod.rs#L1-L8)明确采用 HTTP 注册回应。[收到入站注册](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/discovery/mod.rs#L422-L441)只能确认一个方向的通信，反向能否连接还需单独判断。
3. **显示结果。** 仅凭公告发现但回连失败的新设备只进入[发现日志](https://github.com/localsend/localsend/blob/v1.19.1/app/lib/provider/network/nearby_devices_provider.dart#L48-L110)。客户端按指纹合并同一设备的多个地址，并[分别记录入站和出站状态](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/discovery/store.rs#L43-L92)。已确认设备后续一次请求失败时，核心库[更新其通道状态](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/discovery/store.rs#L225-L271)，不会据此直接移除该设备。
4. **重新查找。** 发送页[手动刷新](https://github.com/localsend/localsend/blob/v1.19.1/app/lib/pages/tabs/send_tab.dart#L335-L358)会清空发现列表再重建。[智能查找](https://github.com/localsend/localsend/blob/v1.19.1/app/lib/provider/network/scan_facade.dart#L9-L34)先发组播并尝试已收藏的地址，若仍无确认结果，再使用 HTTP 在本地网段查找。

在上述协议和客户端路径中，未见根据连续漏收周期公告来移除设备的固定时限。LocalSend 的注册确认适合筛选传输目标。若双机实测发现等待下一轮公告过慢，可以评估首次收到新实例公告时提前发送一次本机公告，并验证重复公告不会触发循环回应。

## 其他实现

| 产品或协议 | 如何发现设备 | 如何判断在线或离线 |
| --- | --- | --- |
| Syncthing | [本地发现协议 v4](https://docs.syncthing.net/specs/localdisco-v4.html) 使用 IPv4 UDP 广播和 IPv6 UDP 组播，端口 21027。协议只有公告消息 | 所查实现[每 30 秒公告，地址缓存有效 90 秒](https://github.com/syncthing/syncthing/blob/f685b987280a4f07578ace610671947b80dd022d/lib/discover/local.go#L50-L103)。已建立的连接另外通过 [BEP Ping](https://docs.syncthing.net/specs/bep-v1.html#ping) 和[接收超时](https://github.com/syncthing/syncthing/blob/f685b987280a4f07578ace610671947b80dd022d/lib/protocol/protocol.go#L1028-L1073)判断，缓存过期本身不会终止会话 |
| KDE Connect 桌面端 | [UDP 广播和 mDNS](https://github.com/KDE/kdeconnect-kde/blob/2465366943416a6144a7590284d299897ccabb7d/core/backends/lan/lanlinkprovider.cpp#L142-L155) 发现对方后[尝试 TCP 连接](https://github.com/KDE/kdeconnect-kde/blob/2465366943416a6144a7590284d299897ccabb7d/core/backends/lan/lanlinkprovider.cpp#L298-L345) | 监听[套接字断开事件](https://github.com/KDE/kdeconnect-kde/blob/2465366943416a6144a7590284d299897ccabb7d/core/backends/lan/landevicelink.cpp#L41-L51)。为检测无预警的断网，启用 [TCP Keepalive](https://github.com/KDE/kdeconnect-kde/blob/2465366943416a6144a7590284d299897ccabb7d/core/backends/lan/lanlinkprovider.cpp#L653-L692)，在支持相应选项的平台上，目标是在约 60 秒内发现失效连接 |
| Linux Mint Warpinator | 通过 [Zeroconf 发布和浏览](https://github.com/linuxmint/warpinator/blob/ec4983883021bc989f9ddd416810a0c8f4f14947/src/server.py#L41-L157) `_warpinator._tcp.local.` 服务，使用 mDNS/DNS-SD | [API v2](https://github.com/linuxmint/warpinator/blob/ec4983883021bc989f9ddd416810a0c8f4f14947/src/remote.py#L197-L275) 等待双向通信就绪后标记在线，监听 gRPC 通道状态。保活间隔配置为 10 秒、超时为 5 秒，这两个参数无法直接推算出界面的离线时间 |
| Microsoft CDP v3 | [UDP 广播和组播请求，主机单播回应](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-cdp/3ba49239-5a71-4cee-8532-37291bc40539)，也可监听低功耗蓝牙（BLE）信标 | 依据响应生成可用设备列表，随后[单独发起连接](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-cdp/4581e753-bfb1-45c8-a05e-641ed9042e06)。所引规范未给出统一的列表移除时间 |
| Apple AirDrop | [Apple 公布的流程](https://support.apple.com/guide/security/airdrop-security-sec2261183f4/web)由发送端发出 BLE 信号，符合可见性条件的接收端用点对点 Wi-Fi 回应 | 根据响应展示候选设备，选定后建立 TLS 连接。所引文档未披露离线超时。该流程无需双方接入同一无线接入点 |

## 对 Local First 的取舍

- **参考 SSDP 的公告方式。** UPnP 设备通过 [`ssdp:alive` 周期续期](https://openconnectivity.org/upnp-specs/UPnP-arch-DeviceArchitecture-v2.0-20200417.pdf#page=28)，正常离开时发 [`ssdp:byebye`，异常消失时等待有效期届满](https://openconnectivity.org/upnp-specs/UPnP-arch-DeviceArchitecture-v2.0-20200417.pdf#page=32)。本版可借鉴这三个动作，保留轻量的应用报文。组播 IP TTL 控制传播范围，公告有效期控制设备在列表中保留多久。
- **评估 mDNS/DNS-SD 时单独验证失联速度。** [DNS-SD](https://www.rfc-editor.org/rfc/rfc6763.html#section-4) 适合浏览服务。[mDNS](https://www.rfc-editor.org/rfc/rfc6762.html#section-10) 支持主动撤销记录，但主机地址与 SRV 记录的建议缓存时间为 120 秒。只依赖默认缓存过期，很难满足当前十几秒内移除失联设备的目标。
- **把双向可达性检查放到连接阶段。** v0.2.0 的“在线”只依据本机近期收到的公告。即使双方都能看到对方，传输服务的可达性和设备身份仍需在后续配对时确认。

## 建议补测的边界

按[当前在线判定参数](design.md#在线判定)，公告间隔为 3 秒。若 B 在 A 发出公告后刚刚启动，又丢失 A 的下一份公告，B 可能接近 6 秒才看到 A。此时 A 可能早已看到 B。建议分别测量无丢包和首包丢失时两个方向的发现耗时，取较慢的一侧统计 5 秒内完成相互发现的比例。

另外，建议按 [UDP 使用指南](https://www.rfc-editor.org/rfc/rfc8085.html#section-3.3)补测两种情况。丢失下线通知时，列表应按超时移除设备。若旧公告晚于下线通知到达，检查设备是否错误地重新出现，再决定是否需要在报文中增加序号。
