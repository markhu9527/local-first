# 局域网传输协议

每笔传输独占一条 IPv4 TCP 连接，使用 TLS 1.3 和 ALPN `local-first/1`。清单、决定、数据、回执和取消共用这条连接。两台设备可以同时互发，取消一笔不影响其他连接。

## 连接与认证

发送方是 TLS 客户端，接收方是 TLS 服务端。默认监听 `0.0.0.0:45679`，端口被占用或设为 `0` 时由系统分配。发送方按[发现服务返回的顺序](../device-discovery/README.md#发现与离线判定)尝试公告来源 IPv4 地址和实际 TCP 端口。

```mermaid
flowchart LR
    Try["尝试下一个地址"] --> Check{"握手及 ID 校验通过？"}
    Check -->|是| Offer["发送一次 offer"]
    Check -->|否| More{"还有候选？"}
    More -->|有| Try
    More -->|无| Fail["报告连接失败"]
```

双方出示用持久 Ed25519 密钥生成的自签证书，验证对方的握手签名，并从证书公钥派生[设备 ID](../device-discovery/README.md#报文与实例标识)。发送方核对所选设备的完整 ID，接收方以握手得到的 ID 标识请求来源。首次发现时，设备的实际归属仍由用户判断。

如果所有候选都失败，只要有一次身份不符就报告 `IdentityMismatch`，否则报告最后一次错误。

## 帧格式

长度和条目序号均用大端编码。长度字段只计算其后的类型和内容，取值为 1 字节至 1 MiB。

```text
控制帧  [长度 4 字节] [类型 0，1 字节] [UTF-8 JSON 对象]
数据帧  [长度 4 字节] [类型 1，1 字节] [原序号 4 字节] [非空数据]
```

Core 发送时每块数据最多 64 KiB。控制消息字段使用 camelCase，解码时忽略未知字段。

### 控制消息

| `type` | 方向 | 必填字段与含义 |
| --- | --- | --- |
| `offer` | 发送方 → 接收方 | 首帧。`transferId` 为 UUID v4，`senderName` 和 `senderPlatform` 仅供展示，`items` 为条目清单。 |
| `accept` | 接收方 → 发送方 | `items` 中每项含原 `index` 和 `offset`（`u64`，固定为 `0`，不支持断点续传）。 |
| `reject` | 接收方 → 发送方 | `reason` 为 `declined`、`timeout`、`busy` 或 `invalid`，结束会话。 |
| `itemReceived` | 接收方 → 发送方 | `index` 为已完成条目的原序号。 |
| `cancel` | 双向 | `reason` 为 `user`、`shutdown`、`protocol` 或 `storage`。 |
| `ping` | 双向 | 仅含 `type`，用于保活。 |

`offer.items` 每项含 `index`（`u32`）、`size`（`u64`，字节数）和 `kind`（`text` 或 `file`）。文件另含 `name`。`senderPlatform` 沿用[设备发现的平台枚举](../device-discovery/README.md#报文与实例标识)，未识别的字符串映射为 `unknown`。

## 校验与会话结束

`offer` 必须装入单帧，条目序号须唯一。单个文字条目最多 1 MiB。文件名须为 1 至 255 个 UTF-8 字节，不能是 `.`、`..`，也不能包含 `/`、`\`、`:` 或控制字符。超长文字、无效文件名或已占用的传输 ID 会触发 `reject(invalid)`。

`accept` 只能引用清单中的原序号，每项至多一次，空选择等同拒绝。发送方按原序号升序发送，等待回执期间可以继续发送下一项。下图沿用[桌面示例](README.md#收发流程)，报告和数据的原序号分别是 0 和 2。

```mermaid
sequenceDiagram
    participant S as 发送方 Core
    participant R as 接收方 Core
    participant A as 接收端调用方
    S->>R: offer（条目 0、1、2）
    R->>A: Incoming（对端 ID 和清单）
    alt 只接收 0 和 2
        A-->>R: 提供 0 和 2 的写入端
        R-->>S: accept（0、2，偏移均为 0）
        S->>R: 条目 0 的数据帧
        par 继续发送
            S->>R: 条目 2 的数据帧
        and 逐项回执
            R-->>S: itemReceived（0）
        end
        R-->>S: itemReceived（2）
        Note over S,R: 发送方收齐回执、接收方发完回执后各自完成
    else 拒绝或超时
        R-->>S: reject（declined 或 timeout）
    end
```

接收方写足声明字节数、刷新并关闭写入端后才发回执。零字节条目跳过数据帧，仍须关闭并回执。坏帧、确认前发送数据、超出获准范围，以及重复、未知或过早的回执均属协议错误。

### 取消与失败

双方都可以发 `cancel`。发起方尽力通知对端，收尾最多 1 秒，且受剩余 I/O 时限约束。对端只有收到完整通知才能按下表报告结果，否则依据已收到的帧或断线情况判断。

| `reason` | 触发条件 | 对端结果 |
| --- | --- | --- |
| `user` 或 `shutdown` | 用户取消或应用退出 | `Cancelled`，含发起方角色和原因 |
| `protocol` | 检测到协议错误 | `Failed(Protocol)` |
| `storage` | 本地数据源读取或接收端写入失败 | `Failed(PeerStorage)` |

## 时限

| 计时范围 | 时限 | 到期处理 |
| --- | ---: | --- |
| 每个地址的 TCP 建连和 TLS 握手合计 | 10 秒 | 出站换下一候选。入站从 TCP 接入起计时，超时关闭。 |
| 入站握手完成至收到完整 `offer` | 10 秒 | 关闭连接。 |
| 接收方等待本地决定 | 60 秒 | 报告超时拒绝，尽力发送 `reject(timeout)`。 |
| 发送方刷出 `offer` 后等待决定 | 65 秒 | 报告 `Failed(DecisionTimeout)`。 |
| 连续未收到完整帧，或单帧写入受阻 | 15 秒 | 报告 I/O 超时并关闭连接。 |

等待决定和传输期间，连续 5 秒未刷出完整帧的一方会在帧边界发送 `ping`。心跳刷新接收活动时间，决定期限保持不变。I/O 期限先到或与决定期限同时到达时，按 I/O 超时处理。

## 资源上限

每个服务分别限制入站连接和待确认请求。连接名额从 TCP 接入时占用，断开时释放。待确认名额只在等待本地决定时占用。

```mermaid
flowchart LR
    Conn{"入站已满 16 条？"} -->|是| Close["关闭新连接"]
    Conn -->|否| Check["握手并校验 offer"]
    Check -->|通过| Waiting{"待确认已满 8 笔？"}
    Waiting -->|是| Busy["回复 reject(busy)"]
    Waiting -->|否| App["交给调用方确认"]
```

## 实现入口

[候选地址](../../crates/core/src/transfer/candidates.rs) · [认证](../../crates/core/src/transfer/tls.rs) · [分帧](../../crates/core/src/transfer/frame.rs) · [控制消息](../../crates/core/src/transfer/protocol.rs) · [收发会话](../../crates/core/src/transfer/session.rs) · [超时](../../crates/core/src/transfer/session/timing.rs) · [并发限制](../../crates/core/src/transfer/admission.rs)
