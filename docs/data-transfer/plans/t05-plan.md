# T05 发起和拒绝传输请求 Implementation Plan

> **For agentic workers** T04 验收后，协调者另开 Codex 线程用 `superpowers:executing-plans` 按 `- [ ]` 实施，统一审阅、安排 Grok 评测和维护任务表。提交步骤仅供实现线程按调度执行。

**Goal** 提交文字或文件后获得传输 ID，接收方看到来源和清单，拒绝后两端结束，不交付条目数据。

**Architecture** 每笔请求独占一个 T04 连接，会话保存分帧进度。入站会话同时等待对端消息和本地决定。一次性答复句柄绑定当前连接，T06 可为它增加接受操作。

**Tech Stack** Rust 2024、Tokio 1、Serde、serde_json、uuid、T04 的 TLS 1.3 端点。

**Spec** [T05 验收](tasks.md#t05-发起和拒绝传输请求) · [T04 接口](t04-plan.md) · [分帧](../specs/communication-design.md#分帧) · [传输会话](../specs/communication-design.md#传输会话) · [核心库接口](../specs/communication-design.md#核心库接口) · [安全边界](../specs/communication-design.md#安全边界)

## Global Constraints

- 基线 `feature/data-transfer-v03`。唯一前置为 T04，执行前核对已验收的端点接口和 Core 清单。命令在仓库根目录用 PowerShell 逐条执行。
- Windows、macOS、麒麟 V10 离线可用。Core 不依赖 Tauri，不新增 crate。用完整目标 ID 和单个 IPv4 地址逐笔握手，ALPN `local-first/1`。名称和平台仅供展示。
- T06–T07 负责接受、数据和回执，T08 接发现与多地址，T09–T12 负责取消与退出、保活与时限、限额和进度。不改桌面、发现、TLS 或任务表。

## Review Focus

1. 同名请求夹带其他设备 ID，仍以本次握手识别来源。见 `handshake_sender`。
2. 半个帧头、半个正文或短写后取消等待，恢复时不丢字节、不重发。见 `resume_frame`。
3. 合法条目后混入超长中文文件名，整单拒绝，无待确认事件。见 `invalid_offer`。
4. 先连入的设备不发首帧，后续请求仍可处理。见 `decline_roundtrip`。
5. 待决定时重复发请求，旧答复失效，协议错误不算用户拒绝。见 `protocol_end`、`sender_terminal`。

---

## 文件结构

Rust 路径相对 `crates/core/src/transfer/`。每组修改 `mod.rs` 挂载模块，内部接口用 `pub(super)`。

| 任务 | 文件与职责 |
| --- | --- |
| 1 | 新建 `frame.rs` 实现有界分帧，单测放在 `frame/tests.rs` |
| 2 | 新建 `protocol.rs` 实现控制消息和清单校验，单测放在 `protocol/tests.rs` |
| 3 | 修改 `crates/core/Cargo.toml`，新建 `service.rs` 管理服务、`session.rs` 驱动会话，`session/tests.rs` 验证 I/O 时限，`request_tests.rs` 和 `request_tests/` 做回环测试。更新 `README.md` 和 `docs/init_design.md` |

### Task 1　可恢复的分帧读写

**Files** 文件表第 1 组。

**Interfaces** 在 `frame.rs` 定义 `enum WireError { Protocol, Invalid, Io(io::Error) }`，`Invalid` 表示清单内容超出允许范围。

- `FrameReader::default()` 后用 `async fn read(&mut self, r: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>, WireError>` 取含类型的帧体。
- `PendingFrame::control(value: &impl Serialize) -> io::Result<Self>` 编码，用 `async fn write_to(&mut self, w: &mut (impl AsyncWrite + Unpin)) -> io::Result<()>` 发送。

- [x] **Step 1** 写 `frame_bounds`。用 JSON 字符串补足 1 MiB 帧体，收集写出的 `bytes`。长度为 `0`、`1_048_577`、`u32::MAX` 时只送头且保持写端打开，须立即失败。另测类型 2、头仅 3 字节或正文少 1 字节后 EOF。异步测试限时 5 秒。

  ```rust
  assert_eq!(bytes.len(), 1_048_580);
  assert_eq!(&bytes[..5], &[0, 16, 0, 0, 0]);
  assert_eq!(reader.read(&mut bytes.as_slice()).await.unwrap(), &bytes[4..]);
  assert!(matches!(result, Err(WireError::Protocol))); // 每个坏帧
  ```

- [x] **Step 2** 写 `resume_frame`。向 `duplex(64)` 写 `b"\0\0\0\x03\0{}"` 前 2 或 6 字节。用 `tokio::select! { biased; _ = reader.read(&mut rx) => panic!(), _ = std::future::ready(()) => {} }` 中断读取。补齐并再送一帧，原 reader 连读两次均 `assert_eq!(body, b"\0{}")`。用 `duplex(2)` 同法中断 `json!({})` 的 `write_to`，并发续写至关闭和读至 EOF，`assert_eq!(actual, b"\0\0\0\x03\0{}")`。
- [x] **Step 3** 运行 `cargo test -p local-first-core --locked --lib transfer::frame::`。**Expected** 缺少 `FrameReader`、`PendingFrame`，测试编译失败。
- [x] **Step 4** 在 `frame.rs` 保存 4 字节头、帧体和位置，每次 `read` 后立即推进。大端 u32 在 `1..=1_048_576` 内才分配，类型只认 `0/1`，交付整帧后复位。半帧 EOF（含 `UnexpectedEof`）为 `Protocol`，帧间 EOF 和其他 I/O 错误走 `Io`。
- [x] **Step 5** 预留头和类型 0，用 `serde_json::to_writer` 写入限长缓冲，超限返回 `InvalidInput`，成功回填大端长度。每次 `write` 后更新对象内偏移，零进度报 `WriteZero`，末尾 `flush`。每流单写者，半帧只能续写或弃连接。
- [x] **Step 6** 重跑 Step 3。**Expected** 两项通过，无阻塞。
- [x] **Step 7** 按调度交付 `feat: 支持有界且可恢复的传输分帧`。

### Task 2　控制消息与整单校验

**Files** 文件表第 2 组。

**Interfaces** 使用 Task 1 分帧与 `crate::identity::Platform`。`protocol.rs` 提供 `Control::decode(body: &[u8]) -> Result<Self, WireError>`、`Offer::validate(&self) -> Result<(), WireError>`。

```rust
pub struct Offer { pub transfer_id: Uuid, pub sender_name: String, pub sender_platform: Platform, pub items: Vec<Item> }
pub struct Item { pub index: u32, pub size: u64, pub kind: ItemKind }
pub enum ItemKind { Text, File { name: String } }
pub enum RejectReason { Declined, Invalid }
pub(super) enum CancelReason { Protocol }
pub(super) enum Control { Offer(Offer), Reject { reason: RejectReason }, Cancel { reason: CancelReason } }
```

- [x] **Step 1** 写 `offer_wire`。用 `id = Uuid::new_v4()` 和[平台表](../specs/communication-design.md#平台枚举)六组 `Windows/windows`、`MacOs/macos`、`Linux/linux`、`Android/android`、`Ios/ios`、`Unknown/unknown` 编解码。比较实际 JSON，`assert_eq!(decoded, msg)`。顶层、条目加未知字段且平台改为 `"future-os"` 后，`assert_eq!(offer.sender_platform, Platform::Unknown)`，清单不变。

  ```rust
  assert_eq!(json, json!({"type":"offer","transferId":id,"senderName":"甲","senderPlatform":wire,
      "items":[{"index":0,"kind":"text","size":1048576},{"index":1,"kind":"file","size":4294967296u64,"name":"中.txt"}]}));
  ```

- [x] **Step 2** 写 `bad_control`。逐一注入坏 UTF-8、残缺 JSON、未知消息或条目类型、数字平台、非法 UUID、缺上例任一必填字段或 `reject/cancel` 缺 `reason`。均 `assert!(matches!(Control::decode(&body), Err(WireError::Protocol)))`。另用 `Uuid::nil()` 验 `assert!(matches!(offer.validate(), Err(WireError::Protocol)))`。
- [x] **Step 3** 写 `offer_limits`。上例改用 `"中".repeat(85)` 或 255 个 ASCII 字节作文件名，均 `assert!(offer.validate().is_ok())`。追加 `a`，或换为 `""`、`"."`、`".."`、`"a/b"`、`"a\\b"`、`"C:x"`、含 NUL、换行、U+007F 的名称，或仅将文字改为 `1_048_577` 字节，均 `assert!(matches!(offer.validate(), Err(WireError::Invalid)))`。以 `senderName` 补 ASCII 至 JSON 恰为 `1_048_575` 字节，`assert!(PendingFrame::control(&msg).is_ok())`。再加 1 字节，`assert_eq!(PendingFrame::control(&msg).err().unwrap().kind(), ErrorKind::InvalidInput)`。
- [x] **Step 4** 运行 `cargo test -p local-first-core --locked --lib transfer::protocol::`。**Expected** 因缺少 `Control` 和 `Offer` 编译失败。
- [x] **Step 5** 用 Serde 的 `type` 标签和 camelCase，展平 `kind` 标记的条目类型。只解析类型 0 的 UTF-8 JSON，忽略未知字段。T02 已合入则复用 `Platform` 的 Serde 实现，否则仅给 `sender_platform` 加 `#[serde(with = "platform")]` 按 Step 1 适配，避免重复全局实现。
- [x] **Step 6** `Offer::validate` 要求 UUID 为 RFC 4122 变体、版本 4。文字最多 1 MiB。文件 `name` 缺失属协议错误，值须为单个非空分量，最多 255 字节，禁止 `.`、`..`、`/`、`\`、`:` 和 `char::is_control`。任一非法名称整单 `invalid`，本计划将超限文字同样归入 `invalid`。条目数只受帧长约束。
- [x] **Step 7** 重跑 Step 4。**Expected** 三项通过。
- [x] **Step 8** 按调度交付 `feat: 编解码传输控制消息并校验请求清单`。

### Task 3　发起请求、上报入站并拒绝

**Files** 文件表第 3 组。`request_tests.rs` 仅测试时挂载。

**Interfaces**

- 使用 [T04 Task 2](t04-plan.md) 的 `Endpoint::start(&Handle, &DeviceIdentity, ListenConfig) -> io::Result<Self>`、`port(&self) -> NonZeroU16`。`connect(&self, target_id: &str, addr: SocketAddrV4)`、`accept(&self)` 均异步返回 `Result<Connection, ConnectError>`。`Connection::into_parts(self) -> (String, impl AsyncRead + AsyncWrite + Unpin + Send + 'static)`。
- `transfer` 重导出 Task 2 和 `service.rs` 的公开类型。事件、状态、失败和拒绝原因标 `#[non_exhaustive]`。`Incoming::reject(self) -> bool` 表示决定是否递交，终态看事件。`TransferService` 提供以下方法。

```rust
pub fn start(runtime: &Handle, identity: &DeviceIdentity, config: ListenConfig, on_event: impl Fn(TransferEvent) + Send + Sync + 'static) -> io::Result<Self>
pub fn port(&self) -> NonZeroU16
pub async fn send(&self, target_id: &str, addr: SocketAddrV4, items: Vec<OutgoingItem>) -> io::Result<Uuid>

pub struct OutgoingItem { pub kind: ItemKind, pub size: u64, pub source: Box<dyn AsyncRead + Unpin + Send> }
pub struct Incoming { pub peer_id: String, pub offer: Arc<Offer>, pub(super) reply: oneshot::Sender<Decision> }
pub(super) enum Decision { Decline }
pub enum TransferEvent { Incoming(Incoming), State { transfer_id: Uuid, state: TransferState } }
pub enum TransferState { Connecting, Waiting, Rejected(RejectReason), Failed(Failure) }
pub enum Failure { Connect(ConnectError), Protocol, Io(io::Error), DecisionDropped }
```

**夹具** 每例用 `#[tokio::test]` 自建运行时，限时 5 秒。两端各用独立 `TempDir` 和 `127.0.0.1:0`，回调将事件送入通道，按 ID 核对顺序。手写报文用 T04 `Endpoint` 替换一端，握手后独立按长度和类型读写 JSON。终结帧后读至 EOF，`assert!(tail.is_empty())`。

- [x] **Step 1** 写 `decline_roundtrip`。先用 T04 连入乙，保持静默。甲服务再向乙依次发文字和文件，内存源统计 `poll_read` 和释放次数。逐笔核对 `assert_eq!(req.offer.transfer_id, id)`、甲的 `display_name()`、`platform()` 和序号 0 的条目。两端均进入 `Waiting` 后 `assert!(req.reject())`。

  ```rust
  assert_ne!(first, second);
  assert_eq!(id.get_version_num(), 4);
  assert!(matches!(tx_states.as_slice(), [Connecting, Waiting, Rejected(Declined)]));
  assert!(matches!(rx_states.as_slice(), [Waiting, Rejected(Declined)]));
  assert_eq!((polls, drops), (0, 1)); // 每笔终态后
  ```

- [x] **Step 2** 写 `handshake_sender`。甲直接写入合法清单，冒用乙的名称、`deviceId` 和 `senderId`，平台 `"future-os"`。`assert_eq!(req.peer_id, a.device_id())`、`assert_eq!(req.offer.sender_name, b.display_name())`、`assert_eq!(req.offer.sender_platform, Platform::Unknown)`。拒绝后 `assert_eq!(reply, json!({"type":"reject","reason":"declined"}))`。
- [x] **Step 3** 写 `invalid_offer`。本地提交超限文字、非法文件名或超帧清单（4096 个 255 字节文件名），均 `assert_eq!(err.kind(), ErrorKind::InvalidInput)`，无事件。手写首项合法、次项为 Task 2 各非法文件名或超限文字的请求，均 `assert_eq!(reply, json!({"type":"reject","reason":"invalid"}))`、`assert!(events.try_recv().is_err())`。
- [x] **Step 4** 写 `protocol_end`。逐次新连，首帧送 `reject`、类型 1、超限头、坏 JSON、缺文件名，均 `assert_eq!(reply, json!({"type":"cancel","reason":"protocol"}))`，无入站事件。再于合法请求待决定时重发 `offer`，验同一回包、`assert!(matches!(end, Failed(Failure::Protocol)))`、`assert!(!req.reject())`。
- [x] **Step 5** 写 `sender_terminal`。甲发三笔，乙逐笔 `accept().await`，按 Task 2 校验每条连接首帧为 `offer`，`assert_eq!(msg["transferId"], id.to_string())`。依次回 `reject(invalid)`、`cancel(protocol)`、错误方向的 `offer`。首笔 `assert!(matches!(end, Rejected(Invalid)))`，余下均 `assert!(matches!(end, Failed(Failure::Protocol)))`。仅第三笔收到 `cancel(protocol)`，三笔均无条目帧。
- [x] **Step 6** 运行 `cargo test -p local-first-core --locked --lib transfer::request_tests::`。**Expected** 缺少 `TransferService` 等类型，编译失败。
- [x] **Step 7** 普通 Tokio 依赖启用 `sync`、`macros`。在 `service.rs` 定义上述接口和 `type Emit = Arc<dyn Fn(TransferEvent) + Send + Sync>`。`start` 用同一身份调用 `Endpoint::start`、`display_name() -> String` 和 `platform() -> Platform`，保存实际端口。用传入的 `Handle` 启动 `async fn run(ep: Arc<Endpoint>, jobs: mpsc::Receiver<Job>, emit: Emit)`。
- [x] **Step 8** `send` 用 `Uuid::new_v4()`，从 0 顺序编号，分离清单和源。校验编码后将 `Job { target_id: String, addr: SocketAddrV4, offer: Offer, frame: PendingFrame, sources: Vec<Box<dyn AsyncRead + Unpin + Send>> }` 送入 `mpsc::channel(1)` 即返回 ID。输入错误拨号前返回 `InvalidInput`，队列关闭返回 `BrokenPipe`。
- [x] **Step 9** `run` 用 `JoinSet` 管理会话。跨轮保留已 pin 的 `ep.accept()`，只在它完成后重建，避免 `select!` 处理新任务或回收已结束会话时打断握手。单次失败继续接入，成功立即转给独立会话。服务丢弃时终止驱动，释放任务集。
- [x] **Step 10** 在 `session.rs` 实现 `async fn outbound(ep: Arc<Endpoint>, job: Job, emit: Emit)`。先报 `Connecting`，逐笔 `connect`，失败保留 `ConnectError`。仅成功后取流，写完并刷新 `offer` 才报 `Waiting`。保留源且不读取，收到 `reject` 按原原因报 `Rejected`。
- [x] **Step 11** 在 `session.rs` 实现 `async fn inbound(conn: Connection, emit: Emit)`。身份只取 `into_parts()` 的 `peer_id`。首帧限 `offer`，整单校验 `Invalid` 直接回 `reject(invalid)`。通过后报 `Waiting` 和一次 `Incoming`。`select!` 在同一 `FrameReader` 上读帧并等待该连接的 `oneshot::Receiver<Decision>`，帧就绪时优先处理。`reject` 消耗句柄发送 `Decline`，会话回 `reject(declined)`。丢弃句柄报 `DecisionDropped`。
- [x] **Step 12** 任一端发现格式或阶段违规时尽力发一次 `cancel(protocol)`，收到该帧不回送，均报 `Failed(Failure::Protocol)`。帧间断开报 `Failed(Failure::Io(_))`。终结帧写完刷新，双方均尝试 `shutdown`，失败也释放连接、答复通道和源。无效首帧不派发事件，已上报的会话清理后只报一次终态。
- [x] **Step 13** 重跑 Step 6 和 `cargo test -p local-first-core --locked --lib transfer::`。**Expected** 五项回环及全部传输测试通过。
- [x] **Step 14** 更新 `README.md` 简介、`docs/init_design.md` 版本目标和 v0.3.0 行。说明无需配对、不维护受信列表，接收方逐笔确认。握手核对所选 ID 和公钥，无法确认首次同名设备的真实归属，伪造公告可导致连接失败。桌面尚未启动传输。
- [x] **Step 15** 运行 `rg -n '配对记录|首次配对|逐笔确认' README.md docs/init_design.md`。**Expected** 两文件仅命中逐笔确认。
- [x] **Step 16** 运行以下回归。**Expected** 逐条退出 0，Core 独立编译，无新增警告。

  ```powershell
  cargo check --locked --manifest-path crates/core/Cargo.toml
  cargo fmt --all --check
  cargo test --workspace --locked
  cargo clippy --workspace --all-targets --locked
  git diff --check
  ```

- [x] **Step 17** 按调度交付 `feat: 支持发起传输请求并逐笔拒绝`，回传实测结果、未验证项及 T06 可复用接口。
