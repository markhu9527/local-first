# 局域网传输协议

每笔传输独占一条 IPv4 TCP 连接，使用 TLS 1.3 和 ALPN `local-first/1`。确认、数据、回执和取消共用这条连接，各笔传输可独立收发和结束。[收发时序](README.md#收发流程)

## 连接与认证

每笔传输由发送方发起连接（TLS 客户端），接收方在监听端口上接受连接（TLS 服务端）。传输方向对调时，两台设备的角色也会对调。

默认监听 `0.0.0.0:45679`。首选端口被占用或设为 `0` 时，由系统分配端口。发现候选由公告的来源 IPv4 地址和实际 TCP 端口组成。[候选地址与顺序](../device-discovery/README.md#发现与离线判定)

```mermaid
flowchart TB
    Start["取得目标设备的候选地址"] --> Try["尝试下一个地址"]
    Try --> Verified{"TLS 握手成功且目标 ID 匹配？"}
    Verified -->|是| Offer["发送一次 offer"]
    Verified -->|否| Remaining{"还有候选地址？"}
    Remaining -->|有| Try
    Remaining -->|无| Error["报告连接失败"]
```

双方出示用持久 Ed25519 密钥生成的自签证书，并校验对方的 TLS 握手签名。发送方用接收方证书中的公钥算出设备 ID，与所选设备的完整 ID 比对。接收方用发送方证书中的公钥算出发送方的设备 ID，用来标识这笔请求的来源。首次发现时，设备的实际归属仍需由用户判断。[设备 ID 定义](../device-discovery/README.md#报文与实例标识)

按传入顺序尝试候选。全部失败时优先报告曾出现的 `IdentityMismatch`，否则报告最后一次错误。

## 帧格式

每帧以 4 字节大端长度开头，后接 1 字节类型和内容。长度计入类型与内容，范围为 1 字节至 1 MiB。

| 类型 | 内容 |
| --- | --- |
| `0` 控制帧 | UTF-8 JSON 对象，字段使用 camelCase，忽略未知字段。 |
| `1` 数据帧 | 4 字节大端条目序号和非空数据，Core 发送时每块最多 64 KiB。 |

### 控制消息

| `type` | 方向 | 必填字段与含义 |
| --- | --- | --- |
| `offer` | 发送方 → 接收方 | 首帧。`transferId` 为 UUID v4，`senderName` 和 `senderPlatform` 仅供展示。`items` 各项含 `index`（`u32`）、`size`（`u64`，字节数）和 `kind`（`text` 或 `file`）。文件条目另含 `name`。 |
| `accept` | 接收方 → 发送方 | `items` 各项含获准条目的原 `index` 和 `offset`（`u64`，为续传预留，当前固定为 `0`）。 |
| `reject` | 接收方 → 发送方 | 结束会话，`reason` 为 `declined`、`timeout`、`busy` 或 `invalid`。 |
| `itemReceived` | 接收方 → 发送方 | `index` 为已完成条目的原序号。 |
| `cancel` | 双向 | `reason` 为 `user`、`shutdown`、`protocol` 或 `storage`。 |
| `ping` | 双向 | 仅含 `type`，用于保活。 |

`senderPlatform` 沿用设备发现的平台枚举，未识别的字符串映射为 `unknown`。[平台枚举](../device-discovery/README.md#报文与实例标识)

## 校验与会话结束

- `offer` 中的条目序号必须唯一，清单须装入单帧。单个文字条目最多 1 MiB。文件名须为 1 至 255 字节的单个路径分量。整名为 `.` 或 `..`，或含 `/`、`\`、`:` 或控制字符的名称均无效。超长文字、无效文件名或已占用的传输 ID 会收到 `reject(invalid)`。
- `accept` 只能引用清单中的原序号，每项一次。空选择等同于拒绝。发送方按获准序号从小到大连续发完各项。坏帧、确认前或超出获准范围的数据、以及重复、未知或过早的回执，均按协议错误处理。
- 双方均可取消。完整收到 `cancel(user)` 或 `cancel(shutdown)` 后，对端报告发起方的角色和原因。发生协议错误或本地读写失败时，尽力发送 `cancel(protocol)` 或 `cancel(storage)`。收尾最多 1 秒，并受剩余 I/O 时限约束。若通知未送达，对端按实际收到的帧或断线报告结果。

## 时限

| 阶段 | 时限 | 到期处理 |
| --- | ---: | --- |
| 建连与握手 | 10 秒 | 出站在每个地址上共用 10 秒，超时换候选。入站从 TCP 接入起计时，超时关闭。 |
| 入站握手后等待完整 `offer` | 10 秒 | 关闭连接。 |
| 接收方等待本地决定 | 60 秒 | 报告超时拒绝，尽力发送 `reject(timeout)`。 |
| 发送方从 `offer` 刷新后等待决定 | 65 秒 | 报告 `Failed(DecisionTimeout)`。 |
| 连续未收到完整帧或单帧写入受阻 | 15 秒 | 报告 I/O 超时并关闭连接。 |

等待决定及传输期间，连续 5 秒未刷出完整帧的一方会在帧边界发 `ping`。收到心跳会刷新接收活动时间。决定期限独立计时，I/O 期限先到或同时到期时按 I/O 超时处理。

## 资源上限

- **16 条入站连接**。从 TCP 接入到连接释放计数，超额直接关闭。
- **8 份待决定请求**。等待结束即释放名额，超额以 `reject(busy)` 拒绝。

## 实现入口

[认证](../../crates/core/src/transfer/tls.rs) · [分帧](../../crates/core/src/transfer/frame.rs) · [控制消息](../../crates/core/src/transfer/protocol.rs) · [收发会话](../../crates/core/src/transfer/session.rs)
