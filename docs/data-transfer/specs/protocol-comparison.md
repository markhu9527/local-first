# 局域网设备通信与传输协议调研

调研日期为 2026 年 12 月 18 日。依据公开规范、官方文档和指定版本源码，未做抓包或实测。版本基线为 LocalSend [v1.19.1](https://github.com/localsend/localsend/releases/tag/v1.19.1)（协议仓库提交 `62bd340`）、Warpinator [2.0.10](https://github.com/linuxmint/warpinator/tree/2.0.10)、kdeconnect-kde `v26.12.0`、Syncthing `v2.2.0`、google/nearby 提交 `57697f6` 和 Magic Wormhole `0.25.0`。

**通信层要回答四件事：用什么连接、怎么分帧、如何认证对方、首次信任怎么建立。** 同类产品在前两件事上差别不大，都用 TCP 加 TLS 或自定义加密，再加长度前缀或按行分隔的消息。差别集中在首次信任。

**离线局域网里能防中间人的首次信任只有两类。** 一类是双方核对由握手派生的短码，如 KDE Connect、Quick Share 和蓝牙数值比较。另一类是一端显示短码、另一端输入，用 PAKE 协商密钥，如 Magic Wormhole。首次连接即信任（TOFU）和共享群组码都挡不住同网段的主动攻击者。账号证书方案依赖联网账号，不适用。

**加密不等于授权，主流产品也都没做断点续传。** Quick Share 的 QuickShell 漏洞说明，接收端要按状态机只接收已声明且用户已接受的数据。LocalSend、Warpinator 和 KDE Connect 都不支持续传，只有 Syncthing 的按块请求天然支持。

## 连接与分帧

| 产品 | 连接 | 消息格式 | 文件数据 |
| --- | --- | --- | --- |
| LocalSend | HTTPS REST，端口 53317 | JSON 请求与响应 | 每个文件一个流式 POST，同时上传 2 个 |
| Warpinator | gRPC over TLS，传输端口 TCP 42000，认证端口 TCP 42001 | protobuf RPC | 接收方调用发送方的流式 RPC 拉取，默认 1 MiB 一块，可选 zlib |
| KDE Connect | TCP 1716–1764，明文交换身份后升级 TLS | 一行一个 JSON，普通包上限 32 MiB | 每个文件另开一条 TCP + TLS 连接，串行发送 |
| Syncthing BEP | TLS 1.3，ALPN `bep/1.0` | 2 字节头长、protobuf 头、4 字节消息长度、消息体，可选 LZ4 | 按块请求与响应，块大小 128 KiB–16 MiB |
| Quick Share | TCP，UKEY2 握手后逐条加密 | 4 字节大端长度加 protobuf，单帧上限默认 1 MiB | 按 64 KiB 分块，每块带偏移量 |

- **LocalSend 刻意避开 HTTP/2。** 客户端强制 HTTP/1.1，[源码注释](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/http/client/mod.rs#L272-L274)说明 HTTP/2 的流控窗口会压低大文件上传吞吐。[并发数为 2](https://github.com/localsend/localsend/blob/v1.19.1/packages/localsend_isolates/lib/src/isolate/child/upload_isolate.dart#L16-L23)。
- **Warpinator 由接收方拉取数据。** 接收方接受后调用发送方的 [`StartTransfer`](https://github.com/linuxmint/warpinator/blob/2.0.10/src/transfers.py#L95-L150)，发送方逐块返回。[zlib 压缩](https://github.com/linuxmint/warpinator/blob/2.0.10/src/interceptors.py#L10-L30)需双方都开启，默认关闭。
- **KDE Connect 反转了 TLS 角色。** [发起 TCP 的一方做 TLS 服务端](https://invent.kde.org/network/kdeconnect-kde/-/blob/v26.12.0/core/backends/lan/lanlinkprovider.cpp#L358-388)，官方未说明原因。协议版本为 [8](https://invent.kde.org/network/kdeconnect-kde/-/blob/v26.12.0/core/networkpacket.cpp#L33)。文件走[独立端口 1739–1764](https://invent.kde.org/network/kdeconnect-kde/-/blob/v26.12.0/core/backends/lan/compositeuploadjob.cpp#L131-147)，同一次分享的多个文件[串行发送](https://invent.kde.org/network/kdeconnect-kde/-/blob/v26.12.0/core/backends/lan/landevicelink.cpp#L87-109)。
- **Syncthing 用在途字节数限流。** 规范的[分帧](https://github.com/syncthing/docs/blob/v2.2.0/specs/bep-v1.rst?plain=1#L138-L206)本身没有窗口。实现中拉取方每个文件夹最多 [32 MiB 在途](https://github.com/syncthing/syncthing/blob/v2.2.0/lib/model/folder_sendrecv.go#L1572-L1609)，块大小取[让块数少于 2000 的最小 2 的幂](https://github.com/syncthing/docs/blob/v2.2.0/specs/bep-v1.rst?plain=1#L823-L856)。
- **Quick Share 的帧格式**见 [base_endpoint_channel.cc](https://github.com/google/nearby/blob/57697f6746e3e23af96de6dfe7afdad60be2f0a4/connections/implementation/base_endpoint_channel.cc#L158-L193)。完整连接顺序参考逆向资料 [NearDrop PROTOCOL.md](https://github.com/grishka/NearDrop/blob/add655c6c5a40b9ba03c0329b598f2817185f5a9/PROTOCOL.md)。

### 存活检测与重复连接

| 产品 | 存活检测 | 双方同时互连 |
| --- | --- | --- |
| Warpinator | [gRPC keepalive](https://github.com/linuxmint/warpinator/blob/2.0.10/src/server.py#L395-L402) 每 10 秒，超时 5 秒 | 未调研 |
| KDE Connect | [TCP keepalive](https://invent.kde.org/network/kdeconnect-kde/-/blob/v26.12.0/core/backends/lan/lanlinkprovider.cpp#L656-689) 空闲 30 秒、间隔 10 秒、3 次，Windows 是否生效未确认 | [500 毫秒内的重复连接丢弃](https://invent.kde.org/network/kdeconnect-kde/-/blob/v26.12.0/core/backends/lan/lanlinkprovider.cpp#L582-621)，之后[后到者替换旧连接](https://invent.kde.org/network/kdeconnect-kde/-/blob/v26.12.0/core/backends/lan/landevicelink.cpp#L32-52) |
| Syncthing | [每 45–90 秒 Ping，300 秒无消息断开](https://github.com/syncthing/syncthing/blob/v2.2.0/lib/protocol/protocol.go#L1028-L1077) | 按连接优先级[拒绝](https://github.com/syncthing/syncthing/blob/v2.2.0/lib/connections/service.go#L321-L356)或[替换](https://github.com/syncthing/syncthing/blob/v2.2.0/lib/connections/service.go#L1329-L1349)，没有按设备 ID 裁决 |

KDE Connect 的“后到者胜”没有确定性规则，两端可能各自保留不同的连接。这一点是推断，未验证。

## 身份与证书

| 产品 | 长期身份 | 连接时如何认证对方 |
| --- | --- | --- |
| LocalSend | RSA-2048 自签证书，指纹为证书 DER 的 [SHA-256](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/crypto/cert.rs#L99-L106) | 1.18.0 起双向 TLS，在[握手内比对指纹](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/http/client/server_cert_verifier.rs#L45-L115)。期望指纹来自[发现阶段第一次连接](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/discovery/mod.rs#L193-L199)，属于 TOFU |
| Warpinator | [每次启动重新生成](https://github.com/linuxmint/warpinator/blob/2.0.10/src/auth.py#L118-L165) RSA-2048 自签证书，有效期 30 天 | 用群组码派生的密钥解开对方证书后信任，服务端[不校验客户端证书](https://github.com/linuxmint/warpinator/blob/2.0.10/src/server.py#L409-L410) |
| KDE Connect | EC P-256 自签证书，CN 为首次生成的随机 UUID | 未配对时只放行自签错误，已配对时[以保存的证书钉扎](https://invent.kde.org/network/kdeconnect-kde/-/blob/v26.12.0/core/backends/lan/lanlinkprovider.cpp#L449-468) |
| Syncthing | Ed25519 自签证书，[Device ID](https://github.com/syncthing/syncthing/blob/v2.2.0/lib/protocol/deviceid.go#L46-L83) 为证书 DER 的 SHA-256，base32 编码加校验位 | 握手后对照配置中的 Device ID |
| Quick Share | 每次连接用 UKEY2 临时协商 P-256 密钥 | 联系人和本人设备另用账号下发的证书校验，陌生人只能核对 PIN |

LocalSend 在 1.18.0 之后仍出过两次绕过，都是某条路径没有使用已保存的指纹。[GHSA-hxmj](https://github.com/localsend/localsend/security/advisories/GHSA-hxmj-fjxh-v795) 中，开启网页分享会让客户端证书变为可选，攻击者再降级到 HTTP。[GHSA-g5c4](https://github.com/localsend/localsend/security/advisories/GHSA-g5c4-q232-hhq8) 中，收藏设备的路径用了响应体里的自报指纹，1.19.1 修复。更早的 [GHSA-424h](https://github.com/localsend/localsend/security/advisories/GHSA-424h-5f6m-x63f) 允许在 UDP 发现阶段冒充任意设备。协议 v3 目前只有[带公钥配对的时序图](https://github.com/localsend/protocol/blob/62bd3406ec80d62f2ed46269cdc06c4dcc391083/v3/http-diagram.mermaid#L18-L89)，发布计划未确认。

## 首次信任

| 方式 | 代表 | 用户操作 | 防中间人 | 离线局域网 |
| --- | --- | --- | --- | --- |
| 双方核对短码 | KDE Connect、Quick Share、蓝牙数值比较 | 两端看到同一个码后确认 | 能，前提是用户真的核对，且协议有承诺步骤 | 适用 |
| 输入短码 PAKE | Magic Wormhole | 一端显示，另一端输入 | 能，攻击者只有一次猜测机会 | 协议适用，Wormhole 本身依赖服务器 |
| TOFU | LocalSend | 无 | 首次连接不能 | 适用 |
| 共享群组码 | Warpinator | 各设备预先设同一个码 | 推断弱码可被离线爆破 | 适用 |
| 账号证书 | AirDrop 联系人、Quick Share 联系人 | 无 | 能 | 依赖联网账号，不适用 |

- **KDE Connect** 的[验证码](https://invent.kde.org/network/kdeconnect-kde/-/blob/v26.12.0/core/backends/pairinghandler.cpp#L188-209)取 SHA-256（较大公钥 ‖ 较小公钥 ‖ 时间戳）的前 8 位十六进制。协议 v8 加入时间戳，双方时钟相差超过 30 分钟时配对失败，配对请求 30 秒超时。该方案没有承诺步骤，中间人事先拿到双方公钥后，可以离线批量生成自己的密钥去凑出两端相同的验证码。这一点是推断，未验证。
- **Quick Share** 的 [UKEY2](https://github.com/google/ukey2/blob/428e5c534a0fbd45fcfa1914f402b7cfd5c872f5/README.md) 由客户端先发送对自身公钥的 SHA-512 承诺，看到服务端公钥后才揭示，中间人因此无法挑选公钥去凑码。握手派生出 32 字节认证串，再经[多项式哈希模 9973](https://github.com/google/nearby/blob/57697f6746e3e23af96de6dfe7afdad60be2f0a4/sharing/share_session.cc#L57-L72) 得到 4 位 PIN。握手后的消息使用 AES-256-CBC 加 HMAC-SHA256，[每个方向的序号必须严格递增](https://github.com/google/ukey2/blob/428e5c534a0fbd45fcfa1914f402b7cfd5c872f5/src/main/cpp/src/securegcm/d2d_connection_context_v1.cc#L105-L141)。
- **蓝牙数值比较**见 [Core v7.0 Vol 2 Part H](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Core_v7.0/out/en/br-edr-controller/security-sec--specification.html)。响应方先发承诺再交换随机数，6 位数字由双方公钥和随机数经 SHA-256 得到，单次中间人攻击成功率为 10⁻⁶。
- **Magic Wormhole** 用 SPAKE2 和一次性短码协商密钥，默认短码约 16 bit。猜错时双方都会报错，所以攻击者只有一次机会，见 [security.md](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/security.md)。它的消息交换依赖 Mailbox 服务器，离线需要自建或改用局域网直连。[Transit 记录](https://github.com/magic-wormhole/magic-wormhole-protocols/blob/566ee9e9a20f251256cf8b343ec3bbcb599efecd/transit.md)为 4 字节长度、24 字节 nonce 和 SecretBox 密文。规范写的 nonce 字节序与[参考实现](https://github.com/magic-wormhole/magic-wormhole/blob/0.25.0/src/wormhole/transit.py#L240-L251)相反。
- **Warpinator** 用 [SHA-256(群组码) 作为密钥](https://github.com/linuxmint/warpinator/blob/2.0.10/src/auth.py#L76-L116)加密分发证书，不加盐也不做慢哈希，[API v2](https://github.com/linuxmint/warpinator/blob/2.0.10/src/remote_registration.py#L243-L311) 中任何人都能请求加密后的证书。由此推断弱群组码可被离线爆破，官方资料未做分析。
- **AirDrop** 的身份来自 iCloud 账号，见 [Apple 平台安全指南](https://support.apple.com/guide/security/airdrop-security-sec2261183f4/web)。iOS 和 macOS 26.2 起陌生人发送需要[接收方给出的码](https://support.apple.com/en-us/119857)，密码学机制未公开。[PrivateDrop](https://privatedrop.github.io/) 研究指出，联系人认证交换的手机号和邮箱哈希可被快速逆推。

## 授权、续传与取消

| 产品 | 接收方确认 | 续传 | 完整性校验 | 取消 |
| --- | --- | --- | --- | --- |
| LocalSend | [prepare-upload](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/http/server/v2.rs#L338-L397) 发元数据，可只接受部分文件，返回会话 ID 和逐文件令牌 | [不支持](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/http/server/v2.rs#L680-L708)，仅有提案 [protocol#31](https://github.com/localsend/protocol/issues/31) | 接收端默认校验 SHA-256，发送端默认不计算，另校验字节数 | `cancel` 接口 |
| Warpinator | 先发元数据，默认人工确认 | 不支持，失败后整单重发 | [协议无校验字段](https://github.com/linuxmint/warpinator/blob/2.0.10/src/warp.proto#L80-L87) | 显式的取消与停止 RPC |
| KDE Connect | 只与已配对设备交换数据 | 不支持 | 只校验字节数，[源码留有 TODO](https://invent.kde.org/network/kdeconnect-kde/-/blob/v26.12.0/core/filetransferjob.cpp#L129-177) | 断开连接 |
| Syncthing | 文件夹共享需对已知设备确认 | 只拉取缺失的块 | [每块 SHA-256](https://github.com/syncthing/syncthing/blob/v2.2.0/lib/model/folder_sendrecv.go#L1559-L1570) | 不适用 |
| Quick Share | Introduction 后接收方接受、拒绝或报告空间不足 | 未确认 | 未确认 | 显式取消帧 |

- **LocalSend 同一时间只有一个接收会话。** 被占用时返回 [409](https://github.com/localsend/localsend/blob/v1.19.1/packages/core/src/http/server/v2.rs#L291-L305)。文字消息也要经过 prepare-upload，以不超过 16 KiB 的 `preview` 字段[展示](https://github.com/localsend/localsend/blob/v1.19.1/app/lib/util/message_preview.dart#L7-L72)，因此接收大文件期间发不了文字。Warpinator 的文字走独立 RPC，没有这个问题。
- **QuickShell 漏洞**由 [SafeBreach 于 2024 年披露](https://www.safebreach.com/blog/rce-attack-chain-on-quick-share/)。CVE-2024-38272 允许跳过 Introduction 和接收确认，直接发送的文件照样落盘。CVE-2024-38271 借带宽升级强迫 Windows 连入攻击者的 Wi-Fi。[2025 年复测](https://www.safebreach.com/blog/an-update-on-quickshell-sharing-is-caring-about-an-rce-attack-chain-on-quick-share/)发现修复改成先写盘、会话结束再删，又引出 CVE-2024-10668。

## Rust 技术栈现状

| 方案 | 现状 | 与 Local First 相关的限制 |
| --- | --- | --- |
| TCP + rustls | rustls 0.23.49，tokio-rustls 0.26.6，rcgen 0.14.12 可生成 Ed25519 与 P-256 自签证书 | 默认 provider aws-lc-rs 自 1.15.3 起非 FIPS 构建不再需要 CMake，Windows 缺少 NASM 时使用[预编译对象](https://aws.github.io/aws-lc-rs/requirements/windows.html)。固定自签证书需自定义[校验器](https://docs.rs/rustls/latest/rustls/manual/_04_features/index.html)。自 0.23.16 起双端支持 TLS 1.3 [raw public key](https://github.com/rustls/rustls/pull/2062)，需双方事先约定 |
| quinn（QUIC） | 0.11.12，quinn-udp 0.6.3 | Windows 接收合并因 [bug 报告](https://github.com/quinn-rs/quinn/issues/2041)默认关闭。[#2957](https://github.com/quinn-rs/quinn/issues/2957) 报告 Windows 11 build 26300 上偶发发送失败、握手中断，修复 PR 未合并。未找到局域网吞吐与 TCP + TLS 的官方对比 |
| iroh | [1.0 于 2026-06-15 发布](https://www.iroh.computer/blog/v1)，当前 1.7.0，QUIC 层改用自研实现 | 身份为 Ed25519 公钥。离线运行需关闭 relay、改用 [mDNS 查找](https://github.com/n0-computer/iroh-address-lookups)并[关闭端口映射探测](https://github.com/n0-computer/iroh/issues/4784)，完全断网未实测。[iroh-blobs](https://github.com/n0-computer/iroh-blobs) 新版声明尚非生产质量。直接依赖 45 个 |
| snow（Noise） | 0.10.3，2024 年经 Trail of Bits 审计 | 2026-12 修复握手出错后重试导致密钥与 nonce 复用的[中危问题](https://github.com/mcginty/snow/releases)。单条消息上限 65535 字节，大文件需在应用层分帧 |
| PAKE | spake2 0.4.0，pake-cpace 0.1.8，opaque-ke 4.0.1 | [spake2 未经独立审计](https://github.com/RustCrypto/PAKEs)，pake-cpace 审计状态未确认。opaque-ke 面向客户端与服务端注册，不适合对等配对 |
| Tauri 2 与 tokio | tauri 2.13.1 必选依赖 tokio | 可通过 [`async_runtime::set`](https://docs.rs/tauri/2.13.1/tauri/async_runtime/index.html) 共用运行时。核心库引入 tokio 不依赖 Tauri |

**加密开销不会成为千兆局域网的瓶颈。** 千兆线速约 125 MB/s。rustls 官方测得 Xeon E-2386G 单核 AES-256-GCM 约 [7.4 GB/s](https://rustls.dev/perf/2026-03-07-report/)，Ampere Altra 约 [1.8–1.9 GB/s](https://rustls.dev/perf/2024-10-31-arm64/)。Cortex-A72 上 AES-256-GCM 约 [1.67 GB/s](https://github.com/openssl/openssl/pull/9818)，无硬件 AES 时 ChaCha20-Poly1305 约 [430 MiB/s](https://lists.gnutls.org/pipermail/gcrypt-devel/2020-July/004992.html)。飞腾、鲲鹏的数据未找到，需在麒麟目标机确认 CPU 是否支持 `aes` 和 `pmull` 后实测。

## 对 Local First 的启示

以下为推断，具体取舍在设计讨论中确定。

- **身份由长期公钥派生。** 设备 ID 直接取公钥指纹，所有连接在 TLS 握手内按已保存的公钥认证，任何路径都不信任对方自报的身份字段。
- **首次信任需要用户参与，并带承诺或 PAKE。** 核对短码要有承诺步骤，否则位数再多也可能被凑码。输入短码要限制尝试次数，失败即作废。
- **授权与加密分开处理。** 接收端按显式状态机只接收已声明且已接受的数据，接受前不写盘，对端不能驱动本机的网络配置。
- **协议首版就为续传和校验留位置。** 至少约定按偏移量续传，并以字节数加哈希确认完成。取消用显式消息，与网络故障区分。
- **传输层优先评估 TCP + TLS 1.3。** QUIC 在 Windows 上仍有未解决的问题，若考虑采用，应先在目标平台实测。
