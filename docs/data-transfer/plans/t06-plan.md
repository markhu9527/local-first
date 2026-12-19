# T06 确认并收发单个条目 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 接收方确认单个文字或文件条目，将声明的字节全部写入指定的异步落地端后回执，发送方收到匹配的回执才报告成功。

**Architecture:** 沿用 T05 的一次性决定和事件回调，每笔传输独占一条 TLS 连接。会话跨阶段保留分帧进度，按下游写入速度逐块读取。条目收发和回执处理分开，便于 T07 连续发送多个条目。

**Tech Stack:** Rust 2024、`local-first-core`、Tokio、tokio-rustls、serde / serde_json、uuid、tempfile。

**Spec:** [任务表 T06](tasks.md#t06-确认并收发单个条目) · [通信设计的分帧、会话、状态与核心库接口](../specs/communication-design.md#分帧) · [仓库范围与 Windows 验收](../../init_design.md)。

## Global Constraints

- 基于 `feature/data-transfer-v03` 预规划。**T05 验收后才执行**。用户统一审阅并安排独立 Codex 线程实施 T06，再由 Grok 评测。下文提交点仅标明变更边界，不自动提交或改任务表。
- 仅改 Rust Core，沿用调用方的 Tokio `Handle`、IPv4、TCP + TLS 1.3、ALPN `local-first/1`。身份取自握手。不新增依赖、运行时、Tauri 或 IPC。
- 4 字节大端长度只计类型和内容，最多 1 MiB。类型 `0` 为 UTF-8 JSON，camelCase，忽略未知字段。类型 `1` 为 4 字节大端 `index` 加数据，默认每块 64 KiB。文字上限仍为 1 MiB，`offset` 必须为 `0`。
- 只接通单条目路径，保留 T05 的清单校验和拒绝能力。文件名是元数据，收发均用异步字节流。本轮不做文件系统、续传、哈希、历史或桌面接入。
- 状态变化立即按原 `transfer_id` 报告，每端只有一个终态。协议违规尽力发 `cancel(protocol)` 后关闭，放弃未完成落地端。收到对端 `cancel` 不回发。

## Review Focus

1. 确认与拆开的帧头或帧体同时到达，已提前读到的条目数据不能跨过确认边界。见 Task 1、4。
2. 落地端短写、挂起或在最后一次刷新、关闭时失败，不能提前回执或保留半成品。见 Task 2、4。
3. 最后一块尚未发完就收到半个回执，或发完后回执迟到、序号错误，发送方不能误报成功。见 Task 3。
4. 来源短读、提前 EOF、对端停止读取或反向发来存储错误，不能无限预读、重发前缀或卡在来源上。见 Task 1～3。
5. 单帧越界 1 字节、序号错误或已满后多发一帧，违规帧零交付，未完成的前缀须丢弃。见 Task 2、4。

---

## 执行入口与文件边界

从仓库根目录运行 PowerShell。先查 `git branch --show-current`、`git status --short` 和 [T05 状态](tasks.md#t05-发起和拒绝传输请求)，再运行 `cargo test --locked -p local-first-core --lib transfer::`。Expected 为目标分支、T05 已验收、传输测试实际运行且 `0 failed`。以下依赖取自 [T04](t04-plan.md) 和 [T05](t05-plan.md) 的产出接口。执行前用验收后的源码复核路径、签名、控制消息标签和读写游标，复用已有等价实现，保留并行改动。

下文文件路径相对 `crates/core/src/transfer/`。`mod.rs` 注册模块和重导出公开类型。`frame.rs`、`protocol.rs` 负责分帧和控制消息，`item.rs` 负责条目字节流，`session.rs` 协调连接读写，`service.rs` 处理决定与事件。`single_tests.rs` 及子模块共用异步流和回环夹具。内部接口限 `transfer` 可见。

### Task 1　扩展控制消息和数据帧，验证中断后能续读续写

**Files** 修改并就地测试 `frame.rs`、`protocol.rs`，在 `service.rs` 补齐 T05 的穷举分支。

**Interfaces**

- Consumes　`FrameReader::default()`、`async fn read(&mut self, r: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>, WireError>` 返回含类型的帧体。`PendingFrame::control(value: &impl Serialize) -> io::Result<Self>`、`async fn write_to(&mut self, w: &mut (impl AsyncWrite + Unpin)) -> io::Result<()>`、`Control::decode(body: &[u8]) -> Result<Self, WireError>`。
- Produces　`protocol.rs` 增加 `Accepted { index: u32, offset: u64 }`、`Control::Accept { items: Vec<Accepted> }`、`Control::ItemReceived { index: u32 }`、`CancelReason::Storage`，`service.rs` 增加 `Failure::PeerStorage`。
- Produces　`frame.rs` 增加 `PendingFrame::data(index: u32, payload: &[u8]) -> io::Result<Self>`、`data_parts(body: &[u8]) -> Result<(u32, &[u8]), WireError>`、`FrameReader::has_partial(&self) -> bool`、`PendingFrame::started(&self) -> bool`。

- [x] **Step 1　两文件各加 `#[cfg(test)] mod data_tests`。** 独立构造原始字节，避免同一编解码器自证。以下各行给出测试名和核心断言。

| 测试 | 断言 |
| --- | --- |
| `control_shapes` | 分别核对 `assert_eq!(accept, json!({"type":"accept","items":[{"index":7,"offset":0}]}))`、`assert_eq!(ack, json!({"type":"itemReceived","index":7}))`、`assert_eq!(cancel, json!({"type":"cancel","reason":"storage"}))`。加未知字段仍可解，缺 `offset` 或回执缺 `index` 时 `assert!(matches!(decoded, Err(WireError::Protocol)))`。 |
| `data_layout_and_limit` | `assert_eq!(wire, [0,0,0,7,1,1,2,3,4,0xab,0xcd])`，`assert_eq!(data_parts(&wire[4..]).unwrap(), (0x01020304, &[0xab,0xcd][..]))`。载荷 `1_048_571` 字节可收发，多 1 字节拒绝。类型错误、序号不足 4 字节、无进展的空载荷均 `assert!(data_parts(body).is_err())`。 |
| `resume_frame_after_select` | `tokio::io::duplex` 分别在长度第 2 字节和载荷第 1 字节后挂起。用 `tokio::select!` 的 `biased` 顺序先轮询 I/O，再让 `std::future::ready(())` 胜出，丢弃本次 future。读侧 `assert!(reader.has_partial())`，补齐后 `assert_eq!(body, &wire[4..])`、`assert!(!reader.has_partial())`。写侧以小容量迫使短写，`assert!(pending.started())`，继续同一帧再写下一帧，`assert_eq!(observed, [wire, next].concat())`。 |

- [x] **Step 2　验证红灯。** Run `cargo test --locked -p local-first-core --lib data_tests::`。Expected 为缺少 `data_parts`、`Accept` 或游标查询导致编译失败。
- [x] **Step 3　实现上述控制消息。** 沿用 T05 的 serde 标签，解码保留 `offset` 原值，交给会话判断。收到 `cancel(storage)` 报 `Failure::PeerStorage`。未开放的阶段收到 `accept` 或 `itemReceived` 走原协议错误路径。
- [x] **Step 4　实现上述分帧接口。** 先检查 `1..=1_048_571` 的载荷长度再分配，解码借用原帧。读游标覆盖长度和帧体，首字节起标记，交出完整帧才重置。写游标覆盖整帧，每次成功读写立即记下进度，短写后从剩余切片继续，刷新挂起也不重发。禁止在会被重建的分支中用局部 `read_exact` / `write_all` 承担分帧进度。
- [x] **Step 5　验证绿灯。** Run `cargo test --locked -p local-first-core --lib data_tests::`。Expected 为上表各例 `ok`，`0 failed`。
- [x] **Step 6　提交点 `扩展接受、回执和可恢复的数据分帧`。** Run `git diff --check -- crates/core/src/transfer`。Expected 为无输出，退出码 0。

### Task 2　按声明大小读写单个条目

**Files** 新建 `item.rs`、`single_tests.rs`、`single_tests/item.rs`，修改 `mod.rs`、`service.rs`。

**Interfaces**

- Consumes　T05 的 `OutgoingItem { kind: ItemKind, size: u64, source: Box<dyn AsyncRead + Unpin + Send> }` 和 Task 1 的 `PendingFrame::data`、`data_parts`。
- Produces　`item.rs` 定义并经 `mod.rs` 重导出 `pub struct IncomingItem { pub index: u32, pub sink: Box<dyn AsyncWrite + Unpin + Send> }`。`service.rs` 增加 `Failure::Storage(io::Error)` 保留本地流错误。
- Produces　`item.rs` 内的 `ItemSource::new(index: u32, item: OutgoingItem) -> Self`、`async fn next_frame(&mut self) -> io::Result<Option<(PendingFrame, usize)>>`，元组第二项为净载荷字节数。
- Produces　`ItemSink::new(item: IncomingItem, size: u64) -> Self`、`fn remaining(&self) -> u64`、`async fn write_frame(&mut self, body: &[u8]) -> Result<usize, Failure>`、`async fn finish(self) -> Result<(), Failure>`。

- [x] **Step 1　在 `single_tests/item.rs` 写测试。** `mod.rs` 注册 `mod item;`、`#[cfg(test)] mod single_tests;`。在 `single_tests.rs` 中用带计数的 `AsyncRead` 和短写 `AsyncWrite`，通过 oneshot 控制挂起和放行。落地端只在 `poll_shutdown` 成功时发布暂存内容，未完成即丢弃。

| 测试 | 断言 |
| --- | --- |
| `short_reads_stop_at_size` | 每次最多读 7 字节，声明 `65_539`，源尾另有哨兵。`assert_eq!(lengths, [65_536, 3])`、`assert_eq!(consumed, 65_539)`、`assert!(source.next_frame().await.unwrap().is_none())`。声明 `u64::MAX` 时用生成器只取第一块，`assert_eq!(consumed, 65_536)`。 |
| `early_eof_is_local_storage` | 源比声明少 1 字节，`assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof)`，`assert_eq!(frames_emitted, 0)`（不足首块）。 |
| `validate_before_write` | 声明 5，已写 3，再分别给同序号 3 字节、错序号 2 字节。`assert!(matches!(result, Err(Failure::Protocol)))`、`assert_eq!(written, 3)`、`assert_eq!(sink.remaining(), 2)`，放弃后 `assert!(published.is_empty())`。 |
| `finish_requires_all_bytes` | 未满时 `assert!(matches!(sink.finish().await, Err(Failure::Protocol)))`。短写每次 2 字节，合法帧可大于 64 KiB。成功时 `assert_eq!(published, input)`、`assert_eq!(ends, ["flush","shutdown"])`。逐一注入写、刷新、关闭错误，`assert!(matches!(result, Err(Failure::Storage(_))))`、`assert_eq!(discarded, 1)`。 |

- [x] **Step 2　验证红灯。** Run `cargo test --locked -p local-first-core --lib transfer::single_tests::item::`。Expected 为缺少 `ItemSource`、`ItemSink` 等编译错误。
- [x] **Step 3　实现 `ItemSource`。** 每次按 `remaining.min(65_536) as usize` 填满一块，短读继续，读足即停，下一次返回 `None`。用 `u64` 计剩余量。发送侧复用一个 64 KiB 堆缓冲，每块复制一次到当前帧，合计约 128 KiB。接收侧借用当前帧，最多 1 MiB。估算均不含 TLS 和元数据，不建数据队列或按条目大小分配。
- [x] **Step 4　实现 `ItemSink` 和公开类型。** 先验证整帧序号和 `payload.len() as u64 <= remaining`，通过后才 `write_all` 并扣减。仅余量为 0 时依次 `flush`、`shutdown`。在 `IncomingItem` 的 rustdoc 约定未完成即 drop，落地端负责丢弃暂存内容。Core 无法撤销裸流已写出的字节。
- [x] **Step 5　验证绿灯。** Run `cargo test --locked -p local-first-core --lib transfer::single_tests::item::`。Expected 为四例 `ok`，`0 failed`。
- [x] **Step 6　提交点 `按声明长度分块读取和完成落地端`。** Run `git diff --check -- crates/core/src/transfer`。Expected 为无输出，退出码 0。

### Task 3　发送方等待合法确认，收齐回执才结束

**Files** 修改 `service.rs`、`mod.rs`、`single_tests.rs`，新建 `session.rs`、`single_tests/send.rs`。仅当 T05 尚未为 Tokio 普通依赖开启 `macros`、`sync` 时，在 `crates/core/Cargo.toml` 补齐所缺 feature。

**Interfaces**

- Consumes　保持 `TransferService::send(&self, target_id: &str, addr: SocketAddrV4, items: Vec<OutgoingItem>) -> io::Result<Uuid>` 异步，沿用 `TransferEvent::State { transfer_id: Uuid, state: TransferState }`。使用 Task 1 的控制消息和 Task 2 的 `ItemSource`。
- Produces　`service.rs` 扩展 `TransferState::{Sending, Completed}`。`session.rs` 定义 `DataSession<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>`，提供 `fn new(frames: FrameReader, rx: R, tx: W) -> Self`、`async fn send_body(&mut self, source: ItemSource) -> Result<(), Failure>`、`async fn expect_receipt(&mut self, index: u32) -> Result<(), Failure>`、`async fn close(self)`。`send_body` 不等回执。

**回环夹具**　Task 3、4 共用 `single_tests.rs`，每例 `#[tokio::test]`，外层 `tokio::time::timeout` 限 5 秒，仅防挂死。两端各用独立 `TempDir`、`DeviceIdentity::load_or_create`、`ListenConfig { interface: Ipv4Addr::LOCALHOST, port: 0 }`。用 `TransferService::start(&Handle, &DeviceIdentity, ListenConfig, impl Fn(TransferEvent) + Send + Sync + 'static) -> io::Result<Self>` 启动，按 `send` 返回的 ID 记录事件。需要精确控制线上字节时用 T04 `Endpoint::accept` 或 `connect` 替换一端，`Connection::into_parts()` 后独立读写大端帧，不调用被测编解码器。时序断言用有界 `duplex` 和读写探针。以探针通知为界观察已消费的字节，在挂起点以 Task 1 的优先轮询检查首字节是否可读（`data_ready`、`ack_ready`），读到 EOF 也算就绪。

- [x] **Step 1　在 `single_tests/send.rs` 注册下列测试。** `i` 取自该笔 `offer.items[0].index`，状态切片使用 `matches!`，不要求错误类型实现 `PartialEq`。

| 测试 | 断言 |
| --- | --- |
| `waits_for_accept_and_receipt` | 读完 `offer` 暂不确认，`assert_eq!(source_polls, 0)`、`assert!(!data_ready)`。发 `accept(i, 0)`，`assert_eq!(chunks, [(i,65_536),(i,3)])`、`assert_eq!(bytes, input)`。扣住回执时 `assert!(!data_ready)`、`assert!(matches!(states.as_slice(), [Connecting, Waiting, Sending]))`。拆成两段发合法回执，收全后 `assert!(matches!(states.as_slice(), [Connecting, Waiting, Sending, Completed]))`，读至 EOF，`assert!(tail.is_empty())`。 |
| `bad_accept_never_reads_source` | 分别发 `offset = 1`、错序号的 `accept`。`assert_eq!(source_polls, 0)`、`assert_eq!(reply, json!({"type":"cancel","reason":"protocol"}))`、`assert!(matches!(states.as_slice(), [Connecting, Waiting, Failed(Failure::Protocol)]))`。 |
| `receipt_must_match_and_follow_data` | 以 `duplex` 驱动 `send_body`，来源挂起时发回执前 2 字节。探针确认读入后放行来源，读完数据再补齐回执，`assert!(matches!(result, Err(Failure::Protocol)))`。回环另测发完后回错序号，`assert_eq!(reason, "protocol")`、`assert!(matches!(states.as_slice(), [Connecting, Waiting, Sending, Failed(Failure::Protocol)]))`。无回执即断开时 `assert!(matches!(last, Failed(Failure::Io(_))))`。 |
| `backpressure_and_reverse_cancel` | 以 `duplex(256)` 驱动 `DataSession`。首帧写阻塞，`assert_eq!(source_bytes, 65_536)`。另在来源挂起、网络短写挂起两处分别反向发 `cancel(storage)`，无需放行即 `assert!(matches!(result, Err(Failure::PeerStorage)))`，无回送取消帧。 |
| `source_eof_cancels_transfer` | 确认后读源，声明 5 字节仅给 4 字节，`assert_eq!(reply, json!({"type":"cancel","reason":"storage"}))`、`assert!(matches!(last, Failed(Failure::Storage(e)) if e.kind() == io::ErrorKind::UnexpectedEof))`。 |
| `wrong_target_with_real_offer` | 真实 `send` 把第三个有效 ID 指向监听方。`assert!(matches!(states.as_slice(), [Connecting, Failed(Failure::Connect(ConnectError::IdentityMismatch))]))`、`assert_eq!(source_polls, 0)`、`assert_eq!(incoming_count, 0)`。另用 `Endpoint` 监听，`assert!(accepted.is_err())`，应用层无可读连接。 |

- [x] **Step 2　验证红灯。** Run `cargo test --locked -p local-first-core --lib transfer::single_tests::send::`。Expected 为缺少 `DataSession`、`Sending` 或合法 `accept` 仍按协议错误处理。
- [x] **Step 3　在 `service.rs` 接入发送路径。** 继续由 T05 生成 ID、连接、发送 `offer`、处理拒绝。保留数据源所有权至合法 `accept`，仅匹配单条清单的原序号和 `offset == 0`。验证失败尽力取消，验证成功立即报 `Sending`，按序调用 `send_body`、`expect_receipt`。匹配回执后立即报 `Completed` 并调用 `close`，错误只报一次 `Failed`。
- [x] **Step 4　在 `session.rs` 实现 `DataSession`。** 对认证后的流只拆分一次，沿用 T05 同一 `FrameReader`。先取一帧，完整写出才拉下一帧。取块、写帧各自与反向 `frames.read` 做 `tokio::select!`，用 `biased` 优先读入站。对跨轮次的操作用 `tokio::pin!` 后轮询同一 future，保留当前 `PendingFrame`，避免丢失局部进度。最后一帧写完若 `has_partial()` 为真，先按发送期间的规则读完该帧，提前的回执仍非法。正常等回执时只认 `itemReceived` 的原序号。
- [x] **Step 5　统一会话错误出口。** 本地协议错、流读写错分别尽力发 `cancel(protocol)`、`cancel(storage)`，返回 `Failure::Protocol`、`Failure::Storage(err)`。对端取消映射为 `Failure::Protocol` 或 `Failure::PeerStorage`。网络错误沿用 `Failure::Io`。只在帧边界写取消。若正在写的帧 `started()` 为真且无法发完，直接关闭，禁止拼接取消帧。正常结束和取消帧完整发出后，`close` 尽力 `shutdown` 写半端并释放连接。保留原始失败原因，不重复发取消。
- [x] **Step 6　验证绿灯。** Run `cargo test --locked -p local-first-core --lib transfer::single_tests::send::`。Expected 为六例 `ok`，`0 failed`。
- [x] **Step 7　提交点 `以接收回执判定单条目发送成功`。** Run `git diff --check -- crates/core/src/transfer`。Expected 为无输出，退出码 0。

### Task 4　接收方交付落地端，完成后回执

**Files** 修改 `service.rs`、`session.rs`、`single_tests.rs`，新建 `single_tests/receive.rs`。

**Interfaces**

- Consumes　`TransferEvent::Incoming(Incoming)`、`Incoming { peer_id: String, offer: Arc<Offer>, reply: oneshot::Sender<Decision> }`、`Incoming::reject(self) -> bool`。复用 Task 2 的 `IncomingItem`、`ItemSink` 和 Task 3 的 `DataSession`。
- Produces　`service.rs` 增加 `Incoming` 的 `pub fn accept(self, items: Vec<IncomingItem>) -> bool`、`Decision::Accept(Vec<IncomingItem>)`、`TransferState::Receiving`。与 `reject` 一样，布尔值只表示决定是否递交，最终结果看事件。
- Produces　`session.rs` 扩展 `DataSession` 的 `async fn send_accept(&mut self, items: Vec<Accepted>) -> Result<(), Failure>`、`async fn receive_body(&mut self, sink: ItemSink) -> Result<(), Failure>`、`async fn send_receipt(&mut self, index: u32) -> Result<(), Failure>`。

- [ ] **Step 1　在 `single_tests/receive.rs` 注册下列测试。** 协议错误和存储错误均检查终结帧后 EOF、无回执、无成功事件。

| 测试 | 断言 |
| --- | --- |
| `text_and_named_file` | 两个真实服务分别传 `"你好，Local First".as_bytes()` 和名为 `"样本.bin"` 的 `65_539` 字节非重复模式二进制。`assert!(incoming.accept(vec![item]))`、`assert_eq!(published, input)`、`assert!(matches!(tx.as_slice(), [Connecting, Waiting, Sending, Completed]))`、`assert!(matches!(rx.as_slice(), [Waiting, Receiving, Completed]))`。核对双方同一 ID、原文件名、字节长度。 |
| `early_frame_stays_early` | 回环合写 `offer` 与数据，决定未交或立即接受两种情况均 `assert_eq!(reason, "protocol")`、`assert!(matches!(last, Failed(Failure::Protocol)))`。另在 `duplex` 读入帧头 2 字节或部分帧体，带原游标进入 `send_accept` 后补齐，`assert!(matches!(result, Err(Failure::Protocol)))`。各例 `assert_eq!(written, 0)`。 |
| `wrong_index_or_overrun` | 确认 5 字节，先给 3 字节，再给错序号帧或同序号 3 字节。`assert_eq!(written, 3)`、`assert_eq!(discarded, 1)`、`assert!(published.is_empty())`、`assert_eq!(reason, "protocol")`。 |
| `extra_frame_before_receipt` | `duplex` 一次排入恰好 5 字节的合法帧和额外 1 字节的数据帧。`assert_eq!(written, 5)`、`assert_eq!(discarded, 1)`、`assert_eq!(reason, "protocol")`、`assert!(published.is_empty())`。 |
| `receipt_follows_finish` | 手写发送方断言 `assert_eq!(accept, json!({"type":"accept","items":[{"index":i,"offset":0}]}))`。依次卡住最后一次写、刷新、关闭。每处 `assert!(!ack_ready)`、`assert!(matches!(last, Receiving))`。放行后 `assert_eq!(published, input)`、`assert_eq!(acks, [json!({"type":"itemReceived","index":i})])`。对端保持连接至收到回执。 |
| `storage_failure_discards_prefix` | 分别在已短写一部分、刷新、关闭时注入错误。手写对端 `assert_eq!(reply, json!({"type":"cancel","reason":"storage"}))`。双服务复测 `assert!(matches!(rx_last, Failed(Failure::Storage(_))))`、`assert!(matches!(tx_last, Failed(Failure::PeerStorage)))`、`assert_eq!(discarded, 1)`、`assert!(published.is_empty())`。 |

- [ ] **Step 2　验证红灯。** Run `cargo test --locked -p local-first-core --lib transfer::single_tests::receive::`。Expected 为缺少 `Incoming::accept`、`Receiving`，或未写完就观察到回执。
- [ ] **Step 3　在 `service.rs` 实现决定入口。** T06 仅递交与单条 `offer` 唯一序号匹配的一个落地端，`offset` 由 Core 固定填 `0`。本地参数不符返回 `false` 并释放落地端，未递交沿用 T05 的决定丢弃路径。保留 `Decline` 和原有拒绝测试，不缩窄 `Offer::validate`。
- [ ] **Step 4　守住确认边界。** `service.rs` 等决定时优先轮询入站，将同一 `FrameReader` 交给 `DataSession`。`send_accept` 写前和刷新结束时如有半帧，按等待确认阶段读完并分类。写确认期间同样优先检查入站。提前数据走协议错误，对端取消按原因结束。成功后立即报 `Receiving`。
- [ ] **Step 5　实现 `receive_body` 和 `send_receipt`。** 每次只读一帧，数据交 `ItemSink::write_frame`，写完才读下一帧。余量归零后，用 `select!` 优先读入站，另一分支推进同一个 `finish`，无需等待 EOF。额外数据按协议错误终止，控制帧只允许取消。`finish` 成功后如有半帧，先读完并分类。仅正常完成时发送一次回执。刷新成功立即报 `Completed` 并 `close`。异常时放弃未完成的落地端，复用 Task 3 的错误出口。
- [ ] **Step 6　验证绿灯。** Run `cargo test --locked -p local-first-core --lib transfer::single_tests::receive::`。Expected 为六例 `ok`，`0 failed`。
- [ ] **Step 7　提交点 `确认并完成单条目接收后回执`。** 执行下列回归。Expected 为各命令退出码 0，T04 握手、T05 拒绝和 T06 收发测试均实际运行、`0 failed`，格式与空白检查无输出，Clippy 无新增警告。对比起始状态，核对本次新增与修改文件。

```powershell
cargo test --locked -p local-first-core --lib transfer::
cargo test --locked -p local-first-core
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo fmt --all --check
cargo clippy --locked -p local-first-core --all-targets
git diff --check -- crates/core/src/transfer
git status --short
```

## 后续任务交接

下表只标明后续修改位置，不在 T06 增加占位代码或提前验收。

| 任务 | 接入位置 |
| --- | --- |
| T07 | `service.rs` 的接受列表、`session.rs` 的 `send_body` 与独立回执接口。T07 处理全选、部分、空选、零字节及排序，发送下一项时允许收取前项回执，按已发送的序号检查回执是否齐全。 |
| T08 | `service.rs` 在写 `offer` 前接入候选地址。复用 `port()` 和握手认证后的单连接会话。 |
| T09 | `service.rs` 管按 ID 取消和退出，`session.rs` 的读写等待点与错误出口负责终止，`ItemSink` 负责未完成时释放。 |
| T10 | `session.rs` 复用读写游标加入保活与时限，`service.rs` 管决定期限。 |
| T11 | `service.rs` 的入站连接和决定入口管理各自名额，每笔独占 `DataSession`。 |
| T12 | `session.rs` 在帧写完后取 `next_frame` 的净字节数，接收侧取 `write_frame` 的实际写入量。节流、1 GiB 和内存对照由 T12 验收。 |
