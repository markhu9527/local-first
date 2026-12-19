# T11 并发传输与入站限额 Implementation Plan

> **For agentic workers**　REQUIRED SUB-SKILL `superpowers:executing-plans`。按 `- [ ]` 逐步执行。由用户统一审阅调度，另开 Codex 线程实施 T11，再由 Grok 评测。

**Goal**　两端可双向并发传输 3 笔，每个服务最多处理 16 条入站连接和 8 个待决定请求，超限不影响已有传输，名额释放后可立即复用。

**Architecture**　`admission.rs` 用两个 Tokio 信号量管理名额。驱动在接入 TCP 时取连接许可，握手及其后的会话在同一个 `JoinSet` 任务中运行。会话仅在等待本地决定期间借用第二个许可。

**Tech Stack**　Rust 2024、`local-first-core`、Tokio 1（net、sync、time、test-util）、tokio-rustls、serde_json、uuid、tempfile。

**Spec**　[T11 验收](tasks.md#t11-并发传输与入站限额) · [连接与认证](../specs/communication-design.md#连接与认证) · [传输会话](../specs/communication-design.md#传输会话) · [资源上限](../specs/communication-design.md#资源上限) · [时限](../specs/communication-design.md#时限) · [验证方案](../specs/communication-design.md#验证方案) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- 基于 `feature/data-transfer-v03` 预规划，唯一直接前置为 [T06](t06-plan.md)。提交点仅标明审阅边界，不自动提交或改任务表。并发中取消一笔且其余继续的综合验证留给 [T13](tasks.md#t13-本机综合验收)。
- 仅改 Rust Core，使用调用方的 Tokio `Handle`。Windows、macOS 和麒麟 V10 离线可用。不新增依赖、Tauri、桌面监听、IPC 或文件操作。
- 一笔一条 IPv4 TCP + TLS 1.3 连接，`TCP_NODELAY`、ALPN `local-first/1`，身份取自握手。每个服务独立计数，出站不占用。16 条入站含尚未完成 TLS 的连接，第 17 条直接关闭。8 份待决定时第 9 份合法请求回 `reject(busy)`，两处均不排队。
- UUID v4，首帧 `offer`。4 字节大端长度，类型与内容合计最多 1 MiB，文字最多 1 MiB，数据块默认 64 KiB。逐笔确认，`offset = 0`，确认前不读源、不交付，收齐有效 `itemReceived` 才成功。状态按 ID 立即报告，每端终态唯一。

## Review Focus

1. 一条 TCP 迟迟不发 ClientHello，后到的入站和反向出站仍能完成，最初的握手仍可继续。见 `three_way`。
2. 未握手、等首帧、待决定、已接受共用 16 个名额，第 17 条在 TLS 前关闭，已有连接仍可收发。见 `sixteen_inbound`。
3. 任务延迟调度、握手失败或退出都不能延长握手预算或遗留名额。见 `handshake_budget`、`handshake_release`。
4. 两个合法请求争最后一个名额时只放行一个。满额时非法清单仍回 `invalid`。见 `last_slot`、`busy_wire`。
5. 决定已作出但落地端挂起，或取消后调用方仍持有旧句柄，都不能继续占用待决定名额。见 `decision_reuse`、`abandoned`。

---

## 执行入口与文件结构

在仓库根目录用 PowerShell 依次运行 `git branch --show-current`、`git status --short`、`cargo test --locked -p local-first-core --lib transfer::`。Expected 为目标分支、已记录并行改动、T04 握手、T05 请求和 T06 单条目测试实际运行且 `0 failed`。已核对 `fc824b5`、`179b4b6`、`a40ee54`。执行时按已合入源码复核下表，保留并行改动。

路径相对 `crates/core/src/transfer/`。内部接口限 `transfer` 可见。沿用 [T09](t09-plan.md) 和 [T10](t10-plan.md) 中已经合入的参数和出口，未合入的能力不在 T11 补做。

| 任务 | 新建 | 局部修改 |
| --- | --- | --- |
| 1 | `admission.rs` 管理连接许可，`single_tests/connections.rs` 测并发与限额 | `mod.rs` 注册模块并拆开接入与握手，`service.rs` 调度，`session.rs` 持有许可，`loopback_tests.rs` 测时限，`single_tests.rs` 注册测试，`request_tests.rs` 仅将 `offer(id: Uuid) -> Value` 改为 `pub(super)` |
| 2 | `single_tests/decisions.rs` 测拒绝和回收 | `admission.rs` 增加待决定许可，`protocol.rs` 增加拒绝原因，`session.rs` 限制等待范围，`single_tests.rs` 注册测试。已合入 T10 时适配 `session/wait_tests.rs` |

**夹具**　每例 `#[tokio::test]`，独立临时身份、`127.0.0.1:0`、异步内存流。真实回环用 `within_limit` 限 5 秒，推进虚拟时间的部分单独计时。复用 `request_tests` 的 `service`、`endpoint`、`packet`、`read_json` 和 T06 的 `source`、`sink`、`gate`。

**同步**　并发时直接读两端 `Events`，按本端和 UUID 分组，组内核对状态顺序、接收端 `Waiting` 后的一次 `Incoming` 及 `assert_eq!(terminal_count, 1)`。仅单笔有事件时用 `state`、`incoming`。终态可能早于关闭，等 EOF 或在限时内用 `yield_now` 轮询实际余量再验回收。禁止用固定睡眠或仅凭客户端建连成功判定服务已接入。

### Task 1　并行握手，限制从接入到关闭的连接数

**Files**　文件表第 1 组。除 `handshake_budget` 外新测试均放在 `single_tests/connections.rs`。

**Interfaces**

- Consumes　保留异步 `Endpoint::accept(&self) -> Result<Connection, ConnectError>`、`TransferService::send(&self, target_id: &str, addr: SocketAddrV4, items: Vec<OutgoingItem>) -> io::Result<Uuid>`。测试用 `ep.connect_with(b.device_id(), addr(rx.port()), async { Ok(tcp) }).await` 复用已接入的 TCP。
- Produces　`admission.rs` 提供可克隆的 `Admission`，含 `fn new() -> Self`、`fn try_connection(&self) -> Option<Inbound>`。`Inbound` 独占 `OwnedSemaphorePermit`。仅在 `#[cfg(test)]` 下增加 `TransferService` 字段 `pub(super) limits: Admission` 和 `Admission::free_connections(&self) -> usize`。
- Produces　`mod.rs` 私有 `fn accept_tcp(&self, tcp: TcpStream) -> impl Future<Output = Result<Connection, ConnectError>> + Send + 'static + use<>`。调用时立即确定握手截止点。
- Produces　T06 基线为 `async fn run(ep: Arc<Endpoint>, jobs: mpsc::Receiver<Job>, emit: Emit, limits: Admission)`、`async fn inbound(conn: Connection, emit: Emit, slot: Inbound)`。T09 已合入时在 `emit` 后保留 `active: Active`，`run` 返回 `io::Result<()>`。T10 已合入时在 `slot` 前保留 `established: Instant`。

- [x] **Step 1　写 `three_way`。** 先接一条到 B 的静默 TCP，保持打开。用 `tokio::join!` 同时提交 A→B 两笔 `one`、`two` 和 B→A 一笔 `rev`，各一条序号 0 的文字。收齐三份请求再决定。按返回 ID 验 `assert_eq!(ids.len(), 3)`（去重集合）、`assert_eq!(req.peer_id, sender.device_id())`、`assert_eq!(incoming_count, 1)`。

  暂缓 `one`，其余两笔分别卡在 `Stage::Shutdown`。等两道门都触发，验 `assert!(matches!(sent.as_slice(), [Connecting, Waiting, Sending]))`、`assert!(published.is_empty())`。仅放行 `rev`，等它完成后验 `assert!(matches!(two_sent.last(), Some(Sending)))`。放行 `two` 并等它完成，验首笔 `assert_eq!(reads.polls.load(Ordering::SeqCst), 0)`、`assert!(matches!(received.as_slice(), [Waiting]))`，再接受首笔并同样放行。

  每笔验 `assert_eq!(published, input)`、`assert!(matches!(sent.as_slice(), [Connecting, Waiting, Sending, Completed]))`、`assert!(matches!(received.as_slice(), [Waiting, Receiving, Completed]))`。用 T06 的完成条件验证回执归属，Step 6 另读线上回执。最后在原静默 TCP 上完成握手，验 `assert_eq!(peer_id, b.device_id())`。
- [x] **Step 2　写 `loopback_tests.rs` 的 `handshake_budget`。** 用 `tcp_pair` 取静默连接后暂停 Tokio 时钟，记起点并构造 `ep.accept_tcp(tcp)`，推进 6 秒才首次轮询。外限再给 5 秒，验 `assert!(matches!(result, Err(ConnectError::Timeout)))`、`assert!((10..11).contains(&start.elapsed().as_secs()))`。恢复时钟，验 `assert!(read_until_closed(client).await.is_empty())`。
- [x] **Step 3　红灯。** 分别运行 `cargo test --locked -p local-first-core --lib three_way` 和 `cargo test --locked -p local-first-core --lib handshake_budget`。Expected 为串行握手挡住 B 的请求、延迟轮询重开 10 秒预算，两例分别触发外层超时。
- [x] **Step 4　拆开握手。** `mod.rs` 将 `Endpoint.tls` 改为 `Arc<Tls>`。`accept_tcp` 同步克隆 TLS 配置并记 `Instant::now() + CONNECT_TIMEOUT`，返回只持有配置、TCP 和期限的 future。用一次 `timeout_at` 包住原 `set_nodelay(true)` 和 `Tls::accept`，保留错误映射。`Endpoint::accept` 仍接 TCP 后调用它。`silent_inbound_is_closed` 用 `assert_timeout(async { ep.accept_tcp(tcp).await }).await` 保证先停钟再取起点。
- [x] **Step 5　实现连接许可。** 每次 `TransferService::start` 创建一份 `Admission` 传给 `run`，测试保留其克隆。`Arc<Semaphore>` 初值 16，克隆后 `try_acquire_owned().ok()` 成功才构造 `Inbound`。仅测试读 `available_permits()`。
- [x] **Step 6　写 `sixteen_inbound`。** 接入 16 条静默 TCP，等空闲数降至 0。第 17 条用裸 TCP 探测，复用改为 `pub(super)` 的 `loopback_tests::read_until_closed`，2 秒内只允许 EOF、复位或中止，验 `assert!(wire.is_empty())`、`assert_no_events(&mut events)`。在原连接中选 4 条完成 TLS，一条不发首帧，其余逐条发送独立 `offer(id)`，序号分别改为 3、7、11。接受前两笔，逐笔读到 `accept(i, 0)` 和 `Receiving`，末笔待决定。消费完已有事件再做同样的超限探测。

  同样接受末笔，按 11、7、3 交付不同的 3 字节内容。用大端 `8u32` 加 `data_body(i, input)`，逐连接验 `assert_eq!(read_json(&mut stream).await, receipt(i))`、`assert_closed(&mut stream).await`、`assert_eq!(published, input)` 和对应 ID 的 `Completed`。11 结束后保持其余 15 条打开，立即用新连接补位并完成一笔。全部关闭后验 `assert_eq!(rx.limits.free_connections(), 16)`。
- [x] **Step 7　写 `handshake_release`。** 每轮等 `limits.free_connections() == 15`，分别断开裸 TCP、发送 `[0xff,3,3,0,1,0]`、停钟推进 10 秒再恢复、丢弃服务。通过保留的克隆验 `assert_eq!(limits.free_connections(), 16)`、`assert_eq!(event_count, 0)`。T09 已合入时再测 `shutdown().await.unwrap()` 返回即恢复 16。给 `three_way` 补两处检查，先等静默连接占位，再发三笔，收齐请求验 `assert_eq!((tx_a.limits.free_connections(), tx_b.limits.free_connections()), (15, 13))`。
- [x] **Step 8　验证限额红灯。** 运行 `cargo test --locked -p local-first-core --lib transfer::single_tests::connections::`。Expected 为驱动尚未取许可，等空闲数下降时超时。
- [x] **Step 9　接入驱动。** 用可取消的 `ep.listener.accept()` 替换固定的 `ep.accept()`。保留出站队列与 `join_next` 的公平轮询。TCP 接入当轮先取许可，失败立即 drop，不握手、不派生任务。成功就地构造握手 future，连同许可移入原 `sessions.spawn`。握手失败直接返回，成功在同一任务内等待 `session::inbound`。在 `session.close().await` 释放读写两半后 `drop(slot)`，异常返回和任务中止靠 RAII 回收。
- [x] **Step 10　衔接已合入的退出与计时。** T09 的 `Active::stopped()` 在接入和握手阶段均优先，未登记时停止即丢弃 TCP，不派发请求。登记后沿用 `Lease::race`，释放连接许可及登记后才答复取消，退出排空同一 `JoinSet`。T10 的 `established` 改在任务中 TLS 成功瞬间取值，首帧另计 10 秒。
- [x] **Step 11　绿灯。** 重跑 Step 3、Step 8 和 `cargo test --locked -p local-first-core --lib transfer::`。Expected 为四例均 `ok`，T04 原握手和 T05 生命周期测试保留，`0 failed`。
- [x] **Step 12　提交点「并行握手并限制入站连接」。** 运行 `git diff --check -- crates/core/src/transfer`。Expected 为无输出，退出码 0。

### Task 2　限制待决定请求，决定生效即归还名额

**Files**　文件表第 2 组。以下回环测试放在 `single_tests/decisions.rs`。

**Interfaces**

- Consumes　Task 1 的 `Inbound`、`Offer::validate(&self) -> Result<(), WireError>`、`Incoming::accept(self, items: Vec<IncomingItem>) -> bool`、`Incoming::reject(self) -> bool`、`oneshot::Receiver<Decision>`。原 `send_offer` 已将拒绝映射为 `TransferState::Rejected(reason)`。
- Produces　`RejectReason::Busy`。在 `Inbound` 增加 `fn try_decision(&self) -> Option<SemaphorePermit<'_>>`，在 `Admission` 增加仅测试用的 `fn free_decisions(&self) -> usize`。
- Produces　`session.rs` 的 `async fn receive(session: &mut DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>, peer_id: String, emit: &Emit, slot: &Inbound) -> Option<(Uuid, TransferState)>`。如已有 T09、T10，保留现有参数和返回值，只追加 `slot`。

- [x] **Step 1　写满额测试。** 用 `Endpoint` 逐笔送 `packet(&offer(id))`，保留流及对应 `Incoming`。先消费已派发请求的 `Waiting` 和 `Incoming`。满额拒绝时验 `assert_eq!(read_json(&mut peer).await, json!({"type":"reject","reason":"busy"}))`、`assert_closed(&mut peer).await`、`assert_no_events(&mut events)`。

| 测试 | 操作与断言 |
| --- | --- |
| `busy_wire` | 填满 8 份，第 9 份合法请求验 `busy`。换新连接用文字大小 `1_048_577`，验 `assert_eq!(reply, json!({"type":"reject","reason":"invalid"}))`，无事件。再用另一身份的真实服务发送，验 `assert!(matches!(sent.as_slice(), [Connecting, Waiting, Rejected(RejectReason::Busy)]))`、`assert_eq!(reads.polls.load(Ordering::SeqCst), 0)`，接收端无新事件。接受原首笔，按 Task 1 Step 6 验 `receipt(0)` 和内容。 |
| `last_slot` | 留 7 份待决定，两条已认证连接用 `tokio::join!` 同发不同 ID 的请求。首个 `Waiting` 的 ID 记为 `winner`，验 `assert!(ids.contains(&winner))`、`assert_eq!(req.offer.transfer_id, winner)`，另一条验 `busy`。对已派发请求验 `assert!(req.reject())`、`assert_eq!(reply["reason"], "declined")`。消费拒绝终态，再补一笔能进入等待。 |

- [x] **Step 2　写回收测试。** 每轮新建服务。用 Task 1 的单条目回环断言验证补位请求，核对新 ID 的双端 `Completed` 和发布内容。

| 测试 | 操作与断言 |
| --- | --- |
| `decision_reuse` | 两个服务收齐 8 笔待决定请求。接受首笔，用 `gate` 卡住落地端 `Stage::Shutdown`，等 `reached`，验 `assert_eq!((limits.free_connections(), limits.free_decisions()), (8, 1))`。不放行即补一笔，收到新请求后验 `assert_eq!((limits.free_connections(), limits.free_decisions()), (7, 0))`。补位完成后放行首笔并等它完成。余下 7 笔逐一拒绝，两端验 `assert!(matches!(last, Rejected(RejectReason::Declined)))`。收尾后验空闲数 `(16, 8)`。 |
| `abandoned` | 单笔待决定时分轮丢弃句柄、对端关闭、对端发 `cancel(storage)`。分别验 `assert!(matches!(last, Failed(Failure::DecisionDropped)))`、`assert!(matches!(last, Failed(Failure::Io(_))))`、`assert!(matches!(last, Failed(Failure::PeerStorage)))`。后两轮保留旧句柄到回收后，验 `assert_eq!((limits.free_connections(), limits.free_decisions()), (16, 8))`、`assert!(!old.reject())`。每轮再接受并完成新请求。 |

- [x] **Step 3　红灯。** 运行 `cargo test --locked -p local-first-core --lib transfer::single_tests::decisions::`。Expected 为缺少 `Busy` 和 `free_decisions`。
- [x] **Step 4　补齐类型。** `protocol.rs` 的 `RejectReason` 增加 `Busy`，沿用 camelCase 与 `reason_string`。每份 `Admission` 仅创建一次初值 8 的 `Arc<Semaphore>`，`try_connection` 成功时把同一信号量的克隆交给 `Inbound`。`try_decision` 用 `try_acquire().ok()`。测试读 `available_permits()`。
- [x] **Step 5　验证行为红灯。** 重跑 Step 3。Expected 为第 9 份仍进入等待，读取 `busy` 超时或空闲数断言失败。
- [x] **Step 6　限制派发。** `inbound` 借出 `&slot` 给 `receive`。完整 `offer` 校验通过后，在创建通道、上报 `Waiting` 和 `Incoming` 前尝试取待决定许可。已有 T09 时先同步登记，重复 ID 仍回 `invalid`，无名额立即释放临时 `Lease`。满额复用 `invalid` 的写入和关闭路径，仅回一次 `Control::Reject { reason: RejectReason::Busy }`，返回 `None`，接收端无事件或数据交付。
- [x] **Step 7　收紧许可作用域。** 许可只覆盖派发和等待决定，保留就绪违规帧优先。会话取到接受、拒绝、通道关闭或对端异常结果即归还许可，再异步处理响应、数据或收尾。许可不放入 `Incoming`、ID 表或落地端。T09 将它放在 `Lease::race` 可丢弃的工作 future 内，取消或退出时连同决定接收端释放。连接许可仍按 Task 1 回收。
- [x] **Step 8　验证已合入的取消。** 有 T09 时在 `abandoned` 分别于待决定、落地端 `Stage::Shutdown` 挂起时取消单笔。验 `assert!(rx.cancel(id).await)` 返回即空闲 `(16, 8)`，对端 `assert_cancel(&mut peer, "user").await`。前者验 `assert!(!old.reject())`，后者验 `assert_eq!(discarded, 1)`、`assert!(published.is_empty())`。两轮均可再传成功。
- [x] **Step 9　验证已合入的时限。** 有 T10 时给 `session/wait_tests.rs` 的 `receive` 调用传真实 `&slot`。许可跨越整个 `wait_local`，`waiting_limits` 在 5 秒心跳后仍验 `assert_eq!(limits.free_decisions(), 7)`。`first_frame`、`waiting_limits`、`silence_wins` 分别在首帧 10 秒关闭、保活下 60 秒拒绝、静默 15 秒中断后验 `assert_eq!(limits.free_decisions(), 8)`。保留发送方 65 秒自行放弃和原收尾预算。
- [x] **Step 10　绿灯。** 重跑 Step 3 和 `cargo test --locked -p local-first-core --lib transfer::`。Expected 为四项决定测试、Task 1 测试及所有已合入的传输回归均实际运行且 `0 failed`。
- [x] **Step 11　提交点「限制待决定请求并拒绝超额请求」。** 运行以下命令，Expected 为退出码均为 0，测试 `0 failed`，格式与空白检查无输出，Clippy 无新增警告。对照起始状态核对新增文件，回传 T11 差异、实测及尚未验证的组合供统一审阅和 Grok 评测。

```powershell
cargo test --locked -p local-first-core
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo fmt --all --check
cargo clippy --locked -p local-first-core --all-targets
git diff --check -- crates/core/src/transfer
git status --short
```
