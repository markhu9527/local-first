# T10 保活、超时与断线 Implementation Plan

> **For agentic workers**　REQUIRED SUB-SKILL `superpowers:executing-plans`。按 `- [ ]` 执行。用户统一审阅调度，另开 Codex 线程实施 T10，再由 Grok 评测。

**Goal**　等待确认和异步收发时保持连接，区分无人决定、失联和取消，释放未完成的流。

**Architecture**　每条连接用 Tokio 单调时钟记录收发和阶段起点。`DataSession` 复用读游标和单写者，同时轮询网络、条目操作与定时器，报告唯一终态后限时收尾。

**Tech Stack**　Rust 2024、`local-first-core`、Tokio 1（含现有 `test-util`）、tokio-rustls、serde_json、uuid、tempfile。

**Spec**　[T10](tasks.md#t10-保活超时与断线) · [传输会话](../specs/communication-design.md#传输会话) · [时限](../specs/communication-design.md#时限) · [验证方案](../specs/communication-design.md#验证方案) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- `feature/data-transfer-v03` 预规划，唯一前置 [T06](t06-plan.md) 验收后执行。提交点仅划分审阅范围，不自动提交或改任务表。
- 仅 Rust Core，沿用调用方 Tokio `Handle`，Windows、macOS、麒麟 V10 离线可用。不新增依赖、Tauri、桌面接入、文件操作、限额或进度事件。
- 每笔独占 IPv4 TCP + TLS 1.3，ALPN `local-first/1`。每地址建连和握手合计 10 秒。[T08](t08-plan.md) 首次握手成功后超时不重拨、不重发。
- UUID v4，首帧 `offer`，逐笔确认，`offset = 0`。4 字节大端长度，类型与内容合计最多 1 MiB。类型 0 用 UTF-8 JSON、camelCase，忽略未知字段。类型 1 默认每块 64 KiB。确认前不读源、不交付，收齐有效回执才成功。

## Review Focus

1. 写帧和关闭接连受阻，仍在 15 秒内上报并释放。见 `stalled_write_and_shutdown_release_the_stream`、`blocked_wire`。
2. 源短读或落地端挂起，仍收发心跳、处理取消，恢复后不丢字节。见 `source_and_receipt`、`sink_pending`。
3. 延迟首帧、分段心跳和提前数据不能绕过确认。见 `first_frame`、`ping_at_boundary`。
4. 心跳、失联与决定同刻到期，不能延长确认或误报拒绝。见 `waiting_limits`、`silence_wins`。
5. 本端持续发帧、对端只发半帧或中途消失，不能误报成功或取消。见 `silent_stages`、`receiver_gone`。

---

## 执行入口与文件结构

仓库根目录执行 `git branch --show-current`、`git status --short`、`cargo test --locked -p local-first-core --lib transfer::`。Expected 为目标分支、已记录并行改动、T05/T06 双向测试运行且 `0 failed`。已核对 `a40ee54`，路径相对 `crates/core/src/transfer/`。

| 任务 | 修改 | 新建或复用 |
| --- | --- | --- |
| 1 | `protocol.rs` 控制消息，`session.rs` 写入与关闭，`session/tests.rs` | `session/timing.rs` 计算期限，`session/ending.rs` 保存写游标 |
| 2 | `service.rs` 传入握手时刻并定义失败原因，`session.rs` 首帧与确认，`session/ending.rs` 区分心跳 | `session/wait_tests.rs` |
| 3 | `session.rs` 收发和回执，`single_tests.rs` 注册测试 | `single_tests/heartbeat.rs` |

仅适配已合入的相邻任务。[T07](t07-plan.md) 复用 `send_items`、`receive_items`、`ReceiptQueue`。[T09](t09-plan.md) 复用 `FrameWriter`、`Lease::race` 和终态出口。会话方法的本地 `Failure` 包为 `SessionError::Local`，完整对端取消走 `SessionError::Peer`。

**测试约定**　`#[tokio::test(start_paused = true)]` 配 `duplex` 和 `advance`，固定 future，按 T06 `assert_pending` 单步轮询，期限前 1 ms 验挂起，再进 1 ms 验结果。用 `packet`、`read_json` 核对字节。回环用独立临时身份、`127.0.0.1:0` 和实时时钟握手，不套用 5 秒的 `within_limit`。每端按活动 ID 验 `assert_eq!(terminal_count, 1)`，心跳无事件。

### Task 1　统一活动计时与写入、关闭预算

**Files**　文件表第 1 组。`session.rs` 注册子模块，子模块接口限 `pub(super)`。

**Interfaces**

- Consumes　`Control::decode(body: &[u8]) -> Result<Self, WireError>`、`PendingFrame::started(&self) -> bool`、`async fn write_to(&mut self, w: &mut (impl AsyncWrite + Unpin)) -> io::Result<()>`。
- Produces　`Control::Ping`、`RejectReason::Timeout`。`timing.rs` 定义 `Timing { rx: Instant, tx: Instant }`、`Phase::{First(Instant), Offering, Local(Instant), Remote(Instant), Active}`、`Expiry::{NoOffer, Reject, GiveUp, Io}`。时间参数均为起点。提供 `Timing::new(at: Instant) -> Self`、`ping_at(&self) -> Instant`、`deadline(&self, phase: Phase, writing_since: Option<Instant>) -> (Instant, Expiry)`。
- Produces　`FrameWriter<W: AsyncWrite + Unpin>` 按 T09 提供 `new(tx: W) -> Self`、`begin(&mut self, frame: PendingFrame)`、`is_idle(&self) -> bool`、`async fn flush_frame(&mut self) -> io::Result<()>`、`async fn end(self, notice: Option<CancelReason>)`，增加 `writing_since(&self) -> Option<Instant>`。保留 `DataSession::new(frames: FrameReader, rx: R, tx: W) -> Self` 和 `async fn close(self)`。

- [x] **Step 1　写协议和时钟测试。** `s(n)` 表示 `Duration::from_secs(n)`，`t` 为 Tokio `Instant`。

| 测试 | 输入与断言 |
| --- | --- |
| `timing_wire` | 验 `assert_eq!(ping, json!({"type":"ping"}))`、`assert_eq!(reject, json!({"type":"reject","reason":"timeout"}))`。加 `"future":1` 后带类型 0 解码，验 `assert_eq!(decoded, original)`。对象形式 reason 仍报 `WireError::Protocol`。 |
| `independent_deadlines` | `let mut c = Timing::new(t)`。验 `assert_eq!(c.ping_at(), t+s(5))`、`assert_eq!(c.deadline(First(t), None), (t+s(10), NoOffer))`。置 `c.tx=t+s(4)` 后验 `assert_eq!(c.ping_at(), t+s(9))`、`assert_eq!(c.deadline(Active, None), (t+s(15), Io))`。置 `c.rx=t+s(12)` 后验 `assert_eq!(c.deadline(Active, Some(t+s(6))), (t+s(21), Io))`。 |

- [x] **Step 2　扩展 `stalled_write_and_shutdown_release_the_stream`。** `duplex(1)` 短写后不排空，`poll_shutdown` 始终挂起。验 `assert_eq!(err.kind(), ErrorKind::TimedOut)`、`assert_eq!((start.elapsed(),drops),(s(15),1))`。另让取消帧在 900 ms 才刷新，验 `assert_eq!(start.elapsed(), s(1))`、`assert_eq!(wire, original_cancel)`。保留 `BufWriter` 只交付 `b"x"` 的断言。
- [x] **Step 3　红灯。** Run `cargo test --locked -p local-first-core --lib transfer::session::tests::`。Expected 为缺少协议变体、计时接口或收尾超出预算。
- [x] **Step 4　实现协议与 `Timing`。** 沿用 serde 标签和 `reason_string`。收发初值为握手完成时刻，`ping_at = tx + 5s`。硬期限取 `rx + 15s`、`writing_since + 15s` 和阶段期限的最早者，并列优先 `Io`。First、Local、Remote 分别加 10、60、65 秒，对应 NoOffer、Reject、GiveUp。Offering 和 Active 无额外期限。
- [x] **Step 5　统一写帧。** `write_frame`、`write_control`、`write_guarded` 及回执共用写者。`begin` 装入一帧并记时，后续短写、刷新、反向来帧均不重置。`write_to` 刷新成功才更新 `tx` 并清空。`fail` 仍立即尝试一次，受阻只续原通知。
- [x] **Step 6　统一收尾。** 移除 T05 两处独立的 15 秒等待。先释放源、决定和未完成落地端并报告终态。`Io` 到期、`NoOffer`、`GiveUp` 或普通帧已开始却未刷新时直接释放两半。其余通知、刷新和 `shutdown` 共用一次 `timeout_at`，取收尾开始后 1 秒和剩余收发期限的较早者，失败不改判。
- [x] **Step 7　绿灯。** 重跑 Step 3 和 `cargo test --locked -p local-first-core --lib full_transport_does_not_delay_storage_error`。Expected 为新旧用例均 `ok`，`0 failed`。
- [x] **Step 8　提交点「统一会话期限与写入收尾」。** Run `git diff --check -- crates/core/src/transfer`。Expected 为退出码 0。

### Task 2　守住首帧，双向保活并按期结束等待

**Files**　文件表第 2 组，`session.rs` 注册 `#[cfg(test)] mod wait_tests;`。

**Interfaces**

- Consumes　Task 1 的 `Timing`、`FrameWriter`，`FrameReader::read(&mut self, r: &mut (impl AsyncRead + Unpin)) -> Result<Vec<u8>, WireError>` 为异步方法，`Incoming::reject(self) -> bool`。
- Produces　`Failure::DecisionTimeout`。异步 `session::inbound(conn: Connection, emit: Emit, established: Instant)` 追加握手时刻（保留已合入的 `active`）。`DataSession` 增加 `async fn wait_local(&mut self, since: Instant, decision: oneshot::Receiver<Decision>) -> Result<Option<Decision>, Failure>`、`async fn wait_remote(&mut self, since: Instant) -> Result<Control, Failure>`。`Ok(None)` 仅表本地 60 秒到期。

- [x] **Step 1　用内存流驱动 `receive`、`send_offer`。** 按 `inbound`、`outbound` 将返回值计入事件后执行 `close`，对端保持写半端打开。

| 测试 | 输入与断言 |
| --- | --- |
| `first_frame` | 握手后第 4 秒才轮询，分测静默、头 2 字节、缺末字节。验 `assert_eq!(elapsed, s(10))`、`assert!(wire.is_empty() && events.is_empty())` 且释放连接。首帧 ping 验 `assert_eq!(reply, json!({"type":"cancel","reason":"protocol"}))`，无事件。第 9 秒才给完整 offer，验 `assert_eq!(incoming_count, 1)`，此时才收到首个 ping。 |
| `waiting_limits` | 双方分测，Waiting 后第 4、9、14…秒喂 ping，验 `assert_eq!(ping_seconds, (5..limit).step_by(5).collect::<Vec<_>>())`、`assert_eq!(elapsed, s(limit))`。接收端 `limit=60`，验 `assert_eq!(reply, json!({"type":"reject","reason":"timeout"}))`、`assert!(!req.reject())`、`assert!(matches!(last, Rejected(RejectReason::Timeout)))`。发送端收到该帧同判，只收 ping 至 `limit=65` 则验 `assert!(matches!(last, Failed(Failure::DecisionTimeout)))`、`assert!(tail.is_empty())`、`assert_eq!((source_polls,drops),(0,1))`。 |
| `silence_wins` | 最后完整 ping 在 0、45（接收方）、50（发送方）秒，之前每 5 秒保活。15、60、65 秒验 `assert!(matches!(last, Failed(Failure::Io(e)) if e.kind() == ErrorKind::TimedOut))`、`assert!(tail.is_empty())`。另于 59.999 秒接受，保持到 65.001 秒，验 `assert_eq!(terminal_count, 0)` 再传完。 |
| `ping_at_boundary` | 在决定就绪前或 accept 刷新中读入 ping 前 2 或 6 字节，补齐后验 `assert_eq!(accept_count, 1)`。另在决定前合写 ping 和提前数据，或拆开数据头再补齐，验 `assert_eq!(reason, "protocol")`、`assert_eq!(written, 0)`。 |
| `blocked_notices` | 出站 offer 卡在 2 字节，15 秒验 `assert_eq!(wire, &offer_bytes[..2])`，不进 Waiting。入站保持活跃，仅卡住超时拒绝，验 `assert_eq!((terminal_at, dropped_at), (s(60),s(61)))`、`assert_eq!(wire, &reject_bytes[..2])`。 |

- [x] **Step 2　写 `timeout_roundtrip`。** 沿用 T05 双服务回环，保留 `Incoming`。双方 Waiting 后 `pause()`，每轮推进 5001 ms（留 1 ms 精度余量）。前 11 轮用测试专属 `thread_local!` 计数，`yield_now` 至双方共多解码两个 ping，墙钟限 5 秒。第 12 轮后 `resume()`，两端验 `assert!(matches!(last, Rejected(RejectReason::Timeout)))`，接收端验 `assert!(!req.reject())`。
- [x] **Step 3　红灯。** Run `cargo test --locked -p local-first-core --lib transfer::session::wait_tests::`。Expected 为缺少 `DecisionTimeout` 或心跳被判协议错误。
- [x] **Step 4　锚定阶段。** `service::run` 在 `accept` 成功、spawn 前取 `Instant::now()`，出站在连接成功时取值。首帧单独校验，10 秒未收齐直接关闭。发送方刷新 `offer`、接收方验证完整 `offer` 后各自启用心跳。接收方自握手已满 5 秒未发且无业务帧待发，立即发一个 ping。
- [x] **Step 5　实现等待循环。** 保留已有 T09 外层取消和退出。`tokio::select!` 优先处理 `sleep_until` 硬期限，完整合法帧只更新 `rx`，ping 不回包。每帧后给决定、写者轮询机会。仅空闲且无业务写时监听 `ping_at`。心跳短写仍读入站、等决定，业务写先续完已有心跳。
- [x] **Step 6　守住确认边界。** `guard_boundary`、`check_partial` 和 `write_response` 在 accept 前及刷新时按原阶段读完半帧，遇 ping 继续原操作。确认前先查已就绪输入，提前数据仍按协议错误处理。
- [x] **Step 7　处理决定。** 接收方派发 Waiting 前起算 60 秒。丢弃句柄仍报 `DecisionDropped`。到期撤销答复，锁定 `Rejected(RejectReason::Timeout)`。在帧边界把超时拒绝交 `end(None)` 续写，将 `ResumeCancel` 扩为 `ResumeNotice(PendingFrame)`。发送方从 `offer` 刷新起等 65 秒，收到拒绝才报 `Rejected`，自行到期报 `Failed(Failure::DecisionTimeout)`，不发取消。决定生效仅撤销阶段期限。
- [x] **Step 8　绿灯。** 重跑 Step 3 和 `cargo test --locked -p local-first-core --lib transfer::request_tests::`。Expected 为六项新测试和原请求测试通过，`0 failed`。
- [x] **Step 9　提交点「首帧与等待决定期间的保活和超时」。** Run `git diff --check -- crates/core/src/transfer`。Expected 为退出码 0。

### Task 3　传输与回执期间保持双向响应，验证断线清理

**Files**　文件表第 3 组。

**Interfaces**

- Consumes　Task 1、2 的会话时钟和写者。`ItemSource::next_frame(&mut self) -> io::Result<Option<(PendingFrame, usize)>>`、`ItemSink::write_frame(&mut self, body: &[u8]) -> Result<usize, Failure>`、`ItemSink::finish(self) -> Result<(), Failure>` 均异步。
- Produces　沿用 `DataSession` 的 `send_body(&mut self, source: ItemSource)`、`expect_receipt(&mut self, index: u32)`、`send_accept(&mut self, items: Vec<Accepted>)`、`receive_body(&mut self, sink: ItemSink)`、`send_receipt(&mut self, index: u32)`，均异步返回 `Result<(), Failure>`。

- [x] **Step 1　用 `duplex` 驱动 `DataSession`。** 用 T06 `ReadProbe`、`gate`、`sink` 确认挂起。前两例在 4、9、14、19 秒送 ping，验 `assert_eq!(ping_seconds, [5,10,15,20])`。每处另测 ping 紧跟 `cancel(storage)`，不放行即验 `assert!(matches!(result, Err(Failure::PeerStorage)))`、`assert_eq!(echoes, 0)`。已有 T09 时验 `Err(SessionError::Peer(CancelReason::Storage))`，同测 User、Shutdown。

| 测试 | 输入与断言 |
| --- | --- |
| `source_and_receipt` | 序号 7、大小 3，异步源只喂 `a`，等探针读走。第 21 秒补 `bc`，验 `assert_eq!(body, data_body(7,b"abc"))`。25.999 秒仍静默，26 秒验 `assert_eq!(msg, json!({"type":"ping"}))`。反向 ping 后 `expect_receipt` 仍挂起，补 `receipt(7)` 才 `assert!(result.is_ok())`。 |
| `sink_pending` | 分别卡在写 2 字节后、flush、shutdown。放行时只有半个 ping，验 `assert!(published.is_empty() && acks.is_empty())`。补齐后验 `assert_eq!(published, b"abc")`、`assert_eq!(ends, ["flush","shutdown"])`、`assert_eq!(acks, [7])`。取消轮验 `assert_eq!(discarded, 1)`。另在短写时排入下一合法数据帧，停读后验 `assert_eq!(ping_seconds, [5,10])`。已有 T09 时用双服务复测此处 `assert!(svc.cancel(id).await)`。 |
| `blocked_wire` | 独立读写流，`duplex(2)` 或挂起 flush，分别卡住 accept、数据、回执、ping。对端每 4 秒送 ping，从装帧满 15 秒验 `assert_eq!(kind, ErrorKind::TimedOut)`。另在短写后送 ping 和取消，验 `assert_eq!(wire, &original[..2])`。第 6 秒恢复的分支验 `assert_eq!(wire, original)`，无补发心跳。 |
| `silent_stages` | 读源、等数据、写入、落地端关闭、等回执时静默或每 4 秒只给头部 1 字节。验 `assert_eq!(ping_seconds, [5,10])`，15 秒验 `assert!(matches!(result, Err(Failure::Io(e)) if e.kind() == ErrorKind::TimedOut))`。另在第 12 秒给完整非末块，验 `assert_eq!(elapsed, s(27))`。未完成端验 `assert_eq!(discarded, 1)`、`assert!(published.is_empty())`。 |

- [x] **Step 2　写 `receiver_gone` 回环。** 双服务，源声明 65_539 字节只喂 65_536，接收端写 2 字节后挂起。直接 `drop(rx)`，验 `assert!(matches!(tx_states.as_slice(), [Connecting, Waiting, Sending, Failed(Failure::Io(_))]))`、`assert!(elapsed <= s(15))`、`assert!(feed.write_u8(1).await.is_err())`、`assert_eq!(discarded, 1)`。另用手写 Endpoint 读首块后静默，暂停时钟推进 15 秒再恢复，验同一序列且错误为 TimedOut。
- [x] **Step 3　红灯。** Run `cargo test --locked -p local-first-core --lib transfer::single_tests::heartbeat::`。Expected 为挂起时缺少 ping、误报协议错误或中断不及时。
- [x] **Step 4　扩展收发循环。** 取块、写帧、等数据或回执、写入及完成落地端时沿用 Task 2 的轮询。分开借用读写字段，固定 `next_frame`、`write_frame`、`finish` future，保留 `read_exact` 和 `write_all` 的进度。心跳仅在帧边界发。T07 只在对应回执刷新后出队，写满仍收后项，收到回执按首字节时的已发序号校验。
- [x] **Step 5　守住发布边界。** `guard_boundary` 读完半帧再允许 `finish` 发布。短写时用 `read_kind` 探测，`FrameKind::Control` 读完分类，`FrameKind::Data { payload_len }` 保留越界检查和 T06 的 5 字节探测上限，已有单帧缓存则复用。TCP 不能越过前置数据读取消，停读时仍驱动心跳、本地取消和硬期限。
- [x] **Step 6　统一断线分类。** 15 秒未收完整帧或写超时报 `Failed(Failure::Io(ErrorKind::TimedOut.into()))`。帧间 EOF、复位和网络写错立即保留原 `Io`，半帧 EOF 沿用 T05 的 `Protocol`。完整取消不回送。中断后不再写入、发布或回执，保留已完成项。
- [x] **Step 7　绿灯。** 重跑 Step 3。Expected 为五项新测试 `ok`，`0 failed`。下轮回归含 T06 提前数据、回执、截断、存储错误及已合入的 T07 背压、T08 不重拨、T09 取消与退出。
- [x] **Step 8　提交点「背压下保持心跳并清理断线会话」。** 执行以下回归。Expected 为各项退出 0，测试实际运行且 `0 failed`，格式与空白检查无输出，Clippy 无新增警告。对照起始状态回传差异、实测与未验证项。

```powershell
cargo test --locked -p local-first-core --lib transfer::
cargo test --locked -p local-first-core
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo fmt --all --check
cargo clippy --locked -p local-first-core --all-targets
git diff --check -- crates/core/src/transfer
git status --short
```
