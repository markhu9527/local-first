# T09 双方取消与服务退出 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 按 ID 取消一笔传输，双方识别取消方及原因，显式退出后释放监听、连接和未完成的落地端。

**Architecture:** 每个服务按活动 UUID 定位会话，由会话裁决唯一终态并在安全的帧边界发送通知。退出时停止接入，唤醒并回收全部会话。

**Tech Stack:** Rust 2024、`local-first-core`、Tokio 1（oneshot、watch、JoinSet）、tokio-rustls、serde_json、uuid、tempfile。

**Spec:** [T09](tasks.md#t09-双方取消与服务退出) · [传输会话与状态](../specs/communication-design.md#传输会话) · [核心库接口](../specs/communication-design.md#核心库接口) · [验证方案](../specs/communication-design.md#验证方案) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- 基于 `feature/data-transfer-v03` 预规划。[T06](t06-plan.md) 是唯一前置。验收后由用户统一审阅调度，另开 Codex 线程实施 T09，再由 Grok 评测。提交点只划分变更，不自动提交或改任务表。
- 仅改 Rust Core。Windows、macOS、麒麟 V10 离线可用。使用调用方的 Tokio `Handle`，每笔独占 IPv4 TCP + TLS 1.3 连接，ALPN `local-first/1`，不新增依赖、Tauri、IPC 或文件操作。
- 首帧 `offer`，传输 ID 为 UUID v4。4 字节大端长度，类型和内容合计最多 1 MiB。类型 `0` 为 UTF-8 JSON，camelCase，忽略未知字段。类型 `1` 默认每块 64 KiB，逐笔确认，`offset = 0`，收到全部有效回执才成功。
- 每端按 ID 立即报告状态变化，终态唯一。只凭完整 `cancel` 判断对端取消，不回发。已完成条目保留，未完成即 drop。Core 无法撤销已写出的裸流字节。

## Review Focus

1. 两笔入站或双向传输的 ID 重复，新连接不能夺走原会话的取消权。见 `duplicate_id`、`isolated_ids`。
2. 源、短写、刷新或落地端关闭挂起时仍可取消。见 `peer_during_io`、`cancel_in_flight`。
3. 读写半帧或刷新卡住时不能拼帧、重发或无限等。见 `frame_boundary`、`blocked_close`。
4. 入队即取消、重复取消、末条回执竞争时，调用结果与终态一致。见 `early_cancel`、`terminal_race`。
5. 排队、握手、半个首帧和双向传输都要在退出时回收。见 `shutdown_active`、`shutdown_pending`、`rebind_after_shutdown`。

---

## 执行入口与文件边界

仓库根目录用 PowerShell 运行 `git branch --show-current`、`git status --short`、`cargo test --locked -p local-first-core --lib transfer::`。Expected 为目标分支、已记录并行改动、T05 请求和 T06 单条目测试均运行且 `0 failed`。已核对 [T05](t05-plan.md) `179b4b6` 和 T06 发送实现 `d2281fc`。执行前据 T06 验收源码复核 `session.rs`。[T07](t07-plan.md)、[T08](t08-plan.md) 仅在已合入时适配。

路径相对 `crates/core/src/transfer/`。内部接口限 `transfer` 可见。测试父文件注册对应模块。

| 任务 | 新建 | 局部修改 |
| --- | --- | --- |
| 1 | `session/ending.rs` 归类终态，`single_tests/cancel_peer.rs` | `protocol.rs`、`service.rs`、`mod.rs` 定义并导出状态，`session.rs` 分派消息，`single_tests.rs`，`request_tests.rs` 开放 `offer` |
| 2 | `cancel.rs` 登记会话，`single_tests/cancel_local.rs`、`session/cancel_local.rs`（仅测试） | `mod.rs`、`service.rs`、`session.rs`、`session/ending.rs`、`single_tests.rs`，`request_tests.rs` 开放 `tracked`、`Counts` 和 `snapshot` |
| 3 | `single_tests/shutdown.rs` | `single_tests.rs`、`cancel.rs`、`service.rs`、`session.rs` |

**夹具**　沿用 T05 独立临时身份、`127.0.0.1:0`、`#[tokio::test]` 外限 5 秒。手写端用 `Endpoint` 独立编解码。用 T06 `gate`、`sink` 和 `duplex` 确认实际挂起，不靠睡眠。并发事件按 ID 分组，每端验 `assert_eq!(terminal_count, 1)`，取消后验 `assert_eq!((later_writes, later_receipts, completed), (0,0,0))`。

### Task 1　识别对端取消，打断受阻的条目操作

**Files**　文件表第 1 组。`single_tests/{send,receive}.rs` 和已合入的 `multi_tests/{send,receive,pressure}.rs` 仅适配直接匹配的内部错误层。

**Interfaces**

- Consumes　`Control::decode(body: &[u8]) -> Result<Self, WireError>`、`FrameReader::has_partial(&self) -> bool`、`ItemSink` 的 `async fn write_frame(&mut self, body: &[u8]) -> Result<usize, Failure>` 和 `async fn finish(self) -> Result<(), Failure>`。
- Produces　`protocol.rs` 公开 `CancelReason::{User, Shutdown, Protocol, Storage}`，`service.rs` 增加 `TransferSide::{Sender, Receiver}`、`TransferState::Cancelled { by: TransferSide, reason: CancelReason }`。`CancelReason`、`TransferSide` 支持 `Copy + Eq`。仅 `User`、`Shutdown` 进入 `Cancelled`，按发起取消的传输角色标注。
- Produces　`session/ending.rs` 定义 `SessionError::{Local(Failure), Peer(CancelReason)}`、`From<Failure>`、`fn into_state(self, peer: TransferSide) -> TransferState`。`session.rs` 向同级重导出 `SessionError`。`DataSession` 的 `send_accept`、`send_body`、`expect_receipt`、`receive_body`、`send_receipt` 及 T07 的 `send_items`、`receive_items` 保留参数，异步返回 `Result<(), SessionError>`。

- [ ] **Step 1　写 `single_tests/cancel_peer.rs` 的 `peer_wire`。** 等待确认时分别模拟两种角色，分两次送 `json!({"type":"cancel","reason":wire})`。`"user"`、`"shutdown"` 验 `assert!(matches!(last, Cancelled { by, reason } if by == peer && reason == expected))`，`"storage"`、`"protocol"` 分别验 `assert!(matches!(last, Failed(Failure::PeerStorage)))`、`assert!(matches!(last, Failed(Failure::Protocol)))`。均验 `assert_closed(&mut stream).await`，旧句柄 `assert!(!req.reject())`。
- [ ] **Step 2　在 `single_tests/cancel_peer.rs` 写阻塞测试。**

| 测试 | 操作和断言 |
| --- | --- |
| `peer_during_io` | 逐轮卡住读源、网络写、等待回执、写入 2 字节后、`flush`、`shutdown`。下一帧送 `cancel(user)`，不放行。`assert!(matches!(result, Err(SessionError::Peer(CancelReason::User))))`，未完成端 `assert_eq!(discarded, 1)`、`assert!(published.is_empty())`。 |
| `one_frame_ahead` | 声明 5，连送 `abc`、`d`、`e`，首帧写 2 字节后挂起。`ReadProbe` 读完第二帧再轮询一次，`assert_eq!(count.load(Ordering::SeqCst), 22)`。放行并走回执路径，`assert_eq!(published, b"abcde")`、`assert_eq!(acks, [0])`。 |

- [ ] **Step 3　红灯。** Run `cargo test --locked -p local-first-core --lib cancel_peer::`。Expected 为缺少 `Cancelled` 或误判协议错误。
- [ ] **Step 4　统一分类。** 沿用 `reason_string`。`async fn unexpected(&mut self, message: Result<Control, WireError>) -> SessionError` 遇完整 `Control::Cancel` 返回 `SessionError::Peer`，仅本地协议或存储错误走 `fail`。确认、收发和回执的调用方按 Step 1 和连接方向映射终态。首帧取消关闭且无事件，帧间 EOF 为 `Failure::Io`，截断沿用 T05。
- [ ] **Step 5　并行读对端。** 保留发送侧反向读。接收侧固定同一个 `write_frame` 或 `finish` future，与原 reader 同时轮询。挂起时最多前读一帧，控制帧立即分类，数据帧暂存待顺序校验，缓存满即停读。与 T07 共用后项缓存，额外至多一个帧体（常规约 64 KiB，最大 1 MiB）。TCP 中排在更多数据后的取消须等背压解除，不能跳读。
- [ ] **Step 6　绿灯。** 重跑 Step 3 和 `cargo test --locked -p local-first-core --lib transfer::`。Expected 为三项新测试和既有收发测试均 `ok`，`0 failed`。
- [ ] **Step 7　提交点「按传输角色识别对端取消」。** Run `git diff --check -- crates/core/src/transfer`。Expected 为无输出，退出码 0。

### Task 2　按 ID 取消一笔传输，保证终态和帧完整性

**Files**　文件表第 2 组。

**Interfaces**

- Consumes　`TransferService::send(&self, target_id: &str, addr: SocketAddrV4, items: Vec<OutgoingItem>) -> io::Result<Uuid>`（异步）、`Incoming::accept(self, items: Vec<IncomingItem>) -> bool`、`PendingFrame::started(&self) -> bool` 和 `async fn write_to(&mut self, w: &mut (impl AsyncWrite + Unpin)) -> io::Result<()>`。
- Produces　`TransferService` 新增 `pub async fn cancel(&self, transfer_id: Uuid) -> bool`。`true` 表示本次取消已在本端生效并清理。未知、重复或终态已确定返回 `false`。远端以实际收帧为准。
- Produces　`cancel.rs` 定义可克隆的 `Active`，提供 `new() -> Self`、`register(&self, id: Uuid) -> Option<Lease>`、`async fn cancel(&self, id: Uuid) -> bool`。`Lease` 提供 `async fn race<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Stop>`，`Stop::User(Ack)` 携带 `type Ack = oneshot::Sender<()>`。
- Produces　`Job` 加 `lease: Lease`。异步 `service::run(ep: Arc<Endpoint>, jobs: mpsc::Receiver<Job>, emit: Emit, active: Active)`、`session::inbound(conn: Connection, emit: Emit, active: Active)` 仍返回 `()`。`outbound` 参数不变。
- Produces　`session/ending.rs` 的 `FrameWriter<W: AsyncWrite + Unpin>` 提供 `new(tx: W) -> Self`、`begin(&mut self, frame: PendingFrame)`、`is_idle(&self) -> bool`、`async fn flush_frame(&mut self) -> io::Result<()>`、`async fn end(self, notice: Option<CancelReason>)`。

- [ ] **Step 1　写 `single_tests/cancel_local.rs`。** 每笔主动取消验 `assert!(svc.cancel(id).await)`、`assert!(!svc.cancel(id).await)`。

| 测试 | 操作和断言 |
| --- | --- |
| `isolated_ids` | 两笔 A、B 均待确认，`assert!(!tx.cancel(Uuid::new_v4()).await)`。发送方取消 A，两端 `assert!(matches!(last, Cancelled { by: Sender, reason: User }))`、`assert!(!a.reject())`、`assert_eq!(counts.snapshot(), (0,1))`。B 正常接收，`assert_eq!(published, b"abc")`，两端 `assert!(matches!(last, Completed))`。 |
| `duplicate_id` | 入站、出站各保留一笔分轮测。读完原事件，另一连接重放活动 ID，`assert_eq!(reply, json!({"type":"reject","reason":"invalid"}))`、`assert_no_events(&mut events)`。取消原笔，原连接 `assert_cancel(&mut stream, "user").await`。终态后同 ID 重发，`assert!(incoming(&mut events, id).await.reject())`，原入站句柄 `assert!(!old.reject())`。 |
| `early_cancel` | 当前线程运行时 `send` 返回即取消，另在裸 TCP 读到 ClientHello 后取消。均验 `assert!(matches!(states.as_slice(), [Connecting, Cancelled { by: Sender, reason: User }]))`、`assert_eq!(counts.snapshot(), (0,1))`。首轮监听和 T08 后备地址 `assert_eq!(spare.accept().unwrap_err().kind(), ErrorKind::WouldBlock)`（非阻塞），次轮 TCP 释放。 |
| `cancel_in_flight` | `duplex(65_536)` 源声明 `65_539`，只喂 `65_536` 字节，`Stage::Write` 卡在短写后。双方各主动取消一轮，不放行。两端经 `Sending`、`Receiving` 后 `assert!(matches!(last, Cancelled { by, reason: User } if by == initiator))`，`assert_eq!((written,discarded), (2,1))`、`assert!(published.is_empty())`、`assert!(feed.write_u8(1).await.is_err())`。再用 `abc` 在 `Flush`、`Shutdown` 挂起时由接收方取消，`assert_eq!((written,discarded), (3,1))`。若已合入 T07，再于第 2 项写入时取消，`assert_eq!(published_indices, [0])`、`assert_eq!(discarded_indices, [1,2])`（全选三项）。 |

- [ ] **Step 2　写 `session/cancel_local.rs`。** 用固定 future、`biased` 的 `tokio::select!` 和 `std::future::ready(())` 单步轮询。

| 测试 | 操作和断言 |
| --- | --- |
| `terminal_race` | 同 ID 两次 `cancel` 各轮询一次，再让末条回执和取消同时就绪，`assert_eq!(answers, [true,false])`、`assert!(matches!(last, Cancelled { by: Sender, reason: User }))`。回执先完成再取消，`assert!(!answer)`、`assert!(matches!(last, Completed))`。 |
| `frame_boundary` | 读入回执前 2 或 6 字节后取消，不补齐，`assert_eq!(wire, packet(&json!({"type":"cancel","reason":"user"})))`。写侧用 `duplex(cut)` 卡住首帧、数据或回执（`cut` 取 2、10），另加 `BufWriter` 卡住刷新。取消后才排空，`assert_eq!(wire, &original[..cut])`。另让 T06 的 `fail` 写 2 字节后恢复，`assert_eq!(wire, packet(&json!({"type":"cancel","reason":"protocol"})))`。 |
| `blocked_close` | 用 `#[tokio::test(start_paused = true)]` 分别阻塞通知写入、刷新和关闭。`timeout(Duration::from_secs(2), writer.end(Some(User))).await.unwrap()`、`assert!(start.elapsed() >= Duration::from_secs(1))`、`assert_eq!(drops, 1)`。 |

- [ ] **Step 3　红灯。** Run `cargo test --locked -p local-first-core --lib cancel_local::`。Expected 为缺少 `cancel`、`FrameWriter` 或重复 ID 被上报两次。
- [ ] **Step 4　实现登记表。** `start` 创建服务独享的 `Active`，克隆给 `run`。`Arc<Mutex<HashMap<Uuid, Option<oneshot::Sender<Ack>>>>>` 只在 `entry` 独占登记、取走发送端和 `Lease::drop` 删除时加锁。`Lease` 持有请求接收端。取走后留空占位至终态。锁外发请求、等答复和回调，通道关闭返回 `false`。
- [ ] **Step 5　接入服务。** 校验编码后 `jobs.reserve().await`，失败仍报 `BrokenPipe`。随后登记、入队并返回 ID，中间不挂起，碰撞报 `AlreadyExists`。入站校验后、`Waiting` 和 `Incoming` 前登记到同一表。碰撞约定只向新连接回 `reject(invalid)` 后关闭。
- [ ] **Step 6　保存写游标。** 将 T06 的 `tx`、`Closing` 收入 `FrameWriter`，增加 `Closing::Writing(PendingFrame)`。`begin` 仅空闲时装帧，`flush_frame` 续写原帧，刷新成功才清空。`write_guarded` 和控制写共用，丢弃等待也能检查进度。T07 的 `ReceiptQueue` 仅存序号，`async fn write_one<W: AsyncWrite + Unpin>(&mut self, tx: &mut FrameWriter<W>) -> io::Result<()>` 刷新后才出队。
- [ ] **Step 7　裁决终态。** 出站解构 `Job`，保留 `lease` 和 `DataSession`，不再将整份 `Job` 移入 `send_offer`。只报一次 `Connecting`。用同一 `lease.race` 依次包住拨号（含整个 `connect_first`）、首帧写入、等待及收发。入站登记后同样包住决定与收发。工作借用 `&mut DataSession`，拥有源、决定通道和落地端。`select!` 同轮优先本地取消，胜出即丢弃工作 future 和未发回执。正常终态先确定则关闭请求接收端，不能在 `close` 期间改判。
- [ ] **Step 8　收尾。** 每条出口先释放源、决定通道和未完成的流，报告唯一终态。首帧未刷新、`Abort` 或 `Writing` 已 `started()`（含刷新挂起）直接释放连接两半。尚未写出字节的普通帧可撤掉，`ResumeCancel` 只续原通知。帧边界上本地 `end(Some(User))` 发一次取消，对端 `end(None)` 不回发。终止帧、刷新和关闭共用 1 秒清理预算，避免叠加 T05 的 15 秒写等待。收尾失败不改终态。释放登记后才答复本地调用。
- [ ] **Step 9　绿灯。** 重跑 Step 3 和 `cargo test --locked -p local-first-core --lib transfer::`。Expected 为七项新测试及原传输测试通过，`0 failed`。
- [ ] **Step 10　提交点「按活动传输 ID 取消并安全关闭连接」。** Run `git diff --check -- crates/core/src/transfer`。Expected 为退出码 0。

### Task 3　显式退出并等到资源回收

**Files**　文件表第 3 组。

**Interfaces**

- Consumes　Task 2 的 `Active`、`Lease::race`、`FrameWriter::end`，T05 的 `TransferService::port(&self) -> NonZeroU16`、`async fn Endpoint::accept(&self) -> Result<Connection, ConnectError>` 和 `JoinSet<()>`。
- Produces　`TransferService` 增加 `pub async fn shutdown(mut self) -> io::Result<()>`。`Active` 增加 `fn stop(&self)`、`async fn stopped(&self)`，`Stop` 增加 `Shutdown`。

- [ ] **Step 1　写 `single_tests/shutdown.rs`。** `shutdown().await.unwrap()` 返回后，在下一次 `await` 前验 `assert!(events.is_closed())` 和资源计数。用 `try_recv` 读空本端队列，按 ID 核对全部状态。

| 测试 | 操作和断言 |
| --- | --- |
| `shutdown_active` | A 向 B 发一笔待确认，同时接收 B 的 `abc`（短写后挂起），另有手写端等待决定。A 退出，`assert_eq!((discarded,source_drops), (1,1))`、`assert!(!local_req.reject())`。手写端 `assert_cancel(&mut stream, "shutdown").await`。双服务每笔两端 `assert!(matches!(last, Cancelled { by, reason: Shutdown } if by == role_of_a))`，B 收到终态后 `assert!(!remote_req.reject())`。 |
| `shutdown_pending` | 分测已入队未调度、出站静默 TLS、入站握手停滞、已握手不发 `offer` 或只发头 2 字节。出站 `assert!(matches!(last, Cancelled { by: Sender, reason: Shutdown }))`、`assert_eq!(counts.snapshot(), (0,1))`。未登记入站 `assert_eq!(event_count, 0)`。各连接读至 EOF 或中止，`assert!(application_bytes.is_empty())`。 |
| `rebind_after_shutdown` | 空闲、仅出站等待确认各测一次。`old = addr(svc.port())`，用 `std::net::TcpListener` 禁止端口回退。退出前 `assert_eq!(TcpListener::bind(old).unwrap_err().kind(), ErrorKind::AddrInUse)`，返回后立即 `assert!(TcpListener::bind(old).is_ok())`。 |

- [ ] **Step 2　红灯。** Run `cargo test --locked -p local-first-core --lib transfer::single_tests::shutdown::`。Expected 为缺少 `shutdown` 或对端收不到退出帧。
- [ ] **Step 3　通知全部阶段。** `Active` 共享初值 `false` 的 `watch::Sender<bool>`。`stop` 调 `send_replace(true)`，`stopped` 订阅后 `wait_for(|v| *v)`，覆盖先停后轮询。`race` 依次优先用户取消、退出、普通工作。未登记入站的首帧读取、校验后登记和错误响应都检查退出，停止后不派发新请求。已登记的按 Task 2 以 `Shutdown` 收尾。
- [ ] **Step 4　排空驱动。** `run` 退出分支优先，离开固定 `accept` 的作用域，关闭队列。取完队内 `Job` 交原出站入口，观察停止信号后报终态，禁止拨号。出站建连结束即释放 `Arc<Endpoint>`，驱动也在等待会话前释放端点。所有会话并行收尾，`join_next().await` 至空，保留首个任务错误。
- [ ] **Step 5　等待驱动。** `run` 改返 `io::Result<()>`，`driver` 改为 `JoinHandle<io::Result<()>>`。`shutdown` 先 `stop` 再返回 `(&mut self.driver).await.map_err(io::Error::other)?`。正常路径不用 `abort` 或 `JoinSet::shutdown`。直接丢弃服务或中断退出 future 保留 T05 `Drop` 兜底，不保证发帧。
- [ ] **Step 6　绿灯。** 重跑 Step 2 和 `cargo test --locked -p local-first-core --lib transfer::request_tests::lifecycle::`。Expected 为退出三例和 T05 生命周期测试均 `ok`，直接 `drop` 的对端仍报告连接失败。
- [ ] **Step 7　提交点「退出服务并回收会话」。** 执行以下回归。Expected 为各命令退出 0，测试实际执行且 `0 failed`，格式和空白检查无输出，Clippy 无新增警告。核对新增文件，回传实测及未验证项供统一审阅和 Grok 评测。

```powershell
cargo test --locked -p local-first-core --lib transfer::
cargo test --locked -p local-first-core
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo fmt --all --check
cargo clippy --locked -p local-first-core --all-targets
git diff --check -- crates/core/src/transfer
git status --short
```

**组合边界**　T10 在原读写循环处理 `ping` 和阶段时限，沿用单写者，终态后只保留清理预算。T11 的连接和待决定名额分别随连接、决定作用域释放，握手若移入独立任务也须监听退出并加入同一 `JoinSet`。活动 ID 表只管定位。
