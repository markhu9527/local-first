# T07 部分接收与多条目传输 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 同一份文字、文件和零字节清单可全选、部分接收或拒绝，发送方连续发送获准条目，收齐各自的有效回执才成功。

**Architecture:** 复用 T05 的逐笔决定和 T06 的异步条目流，按原序号匹配并排序。发送方边发数据边核对回执，接收方边收数据边写回执。每个方向只推进一帧，受阻时另一方向仍能前进。

**Tech Stack:** Rust 2024、`local-first-core`、Tokio 1、tokio-rustls、serde_json、uuid、tempfile。

**Spec:** [T07 验收](tasks.md#t07-部分接收与多条目传输) · [分帧](../specs/communication-design.md#分帧) · [传输会话](../specs/communication-design.md#传输会话) · [核心库接口](../specs/communication-design.md#核心库接口) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- 基于 `feature/data-transfer-v03` 提前规划。T06 验收后由用户统一审阅调度，另开 Codex 线程实施 T07，再由 Grok 评测。提交点只标明交付边界，不自动提交或更新任务表。
- 仅改 Rust Core。沿用调用方 Tokio `Handle`、已知目标 ID 和单个 IPv4 地址，每笔独占 TCP + TLS 1.3 连接，ALPN `local-first/1`。Windows、macOS、麒麟 V10 离线可用，不新增依赖或引入 Tauri。
- 4 字节大端长度，类型与内容合计最多 1 MiB。类型 `0` 为 UTF-8 JSON，camelCase，忽略未知字段。类型 `1` 为 4 字节大端 `index` 加数据，默认每块 64 KiB。文字最多 1 MiB，条目数只受 `offer` 单帧上限约束，`offset` 必须为 `0`。
- 逐笔确认，状态变化立即按原 `transfer_id` 报告，每端只有一个终态。复用 T06 的存储错误和对端取消处理。无文件读写、续传、哈希、历史或桌面接入。T08～T12 的发现接入、主动取消、计时、并发限额与进度另行验收。

## Review Focus

1. 双向缓冲同时写满，接收方仍能读下一项，发送方仍能读回执。见 `send_under_pressure`、`blocked_receipts`、`large_duplex`。
2. 首个回执迟到或跨越下一项的发送边界，不能阻塞后项，也不能把提前到达的回执算作有效。见 `delayed_first`、`split_receipt`。
3. 接受顺序与原序号不同，序号不连续或达到 `u32::MAX`，流不能错配，末项非法也不能读源。见 `bad_selection`、`sparse_indices`。
4. 零字节夹在普通条目之间或整单均为零，落地端仍须成功完成，漏掉零字节回执也不能成功。见 `zero_only`、`missing_or_invalid_receipt`。
5. 上一项关闭时下一帧已到，合法数据保留一次，交错或越界数据零交付，所有未完成落地端释放。见 `next_during_finish`、`bad_data`。

---

## 执行入口与文件结构

在仓库根目录用 PowerShell 逐条运行 `git branch --show-current`、`git status --short`、`cargo test --locked -p local-first-core --lib transfer::`。Expected 为目标分支、已记录现有改动、T05 请求和 T06 单条目测试实际运行且 `0 failed`。规划时源码已具备 `Endpoint` 和 `Connection::into_parts`，下文会话签名来自 [T05](t05-plan.md) 和 [T06](t06-plan.md)，执行前按验收源码复核。两份计划中的 `session.rs` 是同一文件，保留已有会话和并行改动。

下列文件相对 `crates/core/src/transfer/`，跨模块内部接口用 `pub(super)`。保持公开 API、帧格式和 T06 单条目断言，单条目也走同一批量路径。

| 任务 | 修改 | 新建测试 |
| --- | --- | --- |
| 1 | `service.rs` 匹配源，`session.rs` 连续发送与回执校验，`mod.rs` 注册测试，`single_tests.rs` 仅开放共用夹具 | `multi_tests.rs` 共用清单和探针，`multi_tests/send.rs` |
| 2 | `protocol.rs` 检查序号唯一，`service.rs` 递交决定，`session.rs` 交付条目，`multi_tests.rs` 注册测试 | `multi_tests/receive.rs` |
| 3 | `session.rs` 分开推进接收和回执写入，`multi_tests.rs` 注册测试 | `multi_tests/pressure.rs` |

**共用夹具**　沿用 T06 的 `#[tokio::test]`、独立 `TempDir` 身份、`127.0.0.1:0`、按 ID 记录事件的双服务。手写对端用 T04 `Endpoint`，独立编解码长度、类型和内容。用 `tokio::io::duplex`、oneshot 和读写探针确定挂起点，检查未就绪时先轮询被测操作一次。外层 `timeout` 限 5 秒，大清单限 30 秒，仅防挂死。

每次从同一份清单新建流。序号 `0` 为文字“甲”（3 字节），`1` 为文字 `skip`（4），`2` 为 `样本.bin`（65_539 字节，第 i 字节为 `(i % 251) as u8`），`3` 为 `空.bin`（0），`4` 为文字“尾!”（4）。按序号记录源读取次数、落地端写入量、成功关闭后发布的字节和未完成即丢弃的次数。所有成功项逐字节比较。

### Task 1　发送获准条目，持续读取回执

**Files** 文件表第 1 组。测试写入 `multi_tests/send.rs`。

**Interfaces**

- Consumes　T05 `TransferService::send(&self, target_id: &str, addr: SocketAddrV4, items: Vec<OutgoingItem>) -> io::Result<Uuid>` 为异步方法。用 `Job.offer`、`Job.sources` 和 T06 `Control::Accept { items: Vec<Accepted> }`，其中 `Accepted { index: u32, offset: u64 }`。
- Consumes　T06 `DataSession::new(frames: FrameReader, rx: R, tx: W) -> Self`、`ItemSource::new(index: u32, item: OutgoingItem) -> Self`。复用 `async fn send_body(&mut self, source: ItemSource) -> Result<(), Failure>` 和 `async fn expect_receipt(&mut self, index: u32) -> Result<(), Failure>`。
- Produces　`service.rs` 的 `fn select_sources(offer: Offer, sources: Vec<Box<dyn AsyncRead + Unpin + Send>>, items: Vec<Accepted>) -> Result<Vec<(u32, OutgoingItem)>, Failure>`，`session.rs` 的 `DataSession::send_items(&mut self, items: Vec<(u32, OutgoingItem)>) -> Result<(), Failure>` 为异步方法。

- [x] **Step 1　在手写对端测试接受和回执。** 每个错误变体单独建连。下表的协议错误在帧边界且可写时都验 `assert_eq!(reply, json!({"type":"cancel","reason":"protocol"}))`、`assert!(matches!(last, Failed(Failure::Protocol)))`，随后 EOF，无成功事件。

| 测试 | 输入与断言 |
| --- | --- |
| `delayed_first` | 返回 `[4,3,2,0]`，偏移全为 0。扣住全部回执直至读完数据，`assert_eq!(chunks, [(0,3),(2,65_536),(2,3),(4,4)])`、`assert_eq!((polls[1], polls[3]), (0,0))`。依次回 `4,3,2`，`assert!(matches!(states.as_slice(), [Connecting, Waiting, Sending]))`。补 `0` 后 `assert!(matches!(states.as_slice(), [Connecting, Waiting, Sending, Completed]))`、`assert!(tail.is_empty())`。 |
| `bad_selection` | 合法首项后加重复序号、`u32::MAX` 或 `offset = 1`，均为协议错误。另回 `accept([])`，`assert!(matches!(last, Rejected(Declined)))`，无取消。各例 `assert_eq!(polls.iter().sum::<usize>(), 0)`，未进入 `Sending`。 |
| `missing_or_invalid_receipt` | 接受 `[0,2,3,4]`，发完后逐次少回其中一项。保持连接时 `assert!(matches!(last, Sending))`，帧间断开后 `assert!(matches!(last, Failed(Failure::Io(_))))`。另在仍缺回执时回 `[2,2]`、`[1]`、`[99]`，或卡住源 2 时提前回 `4`，均为协议错误。 |

- [x] **Step 2　以 `duplex(16)` 直接驱动 `send_items`。** 读完 0，用探针确认分段字节已被读取，再放行下一步。

| 测试 | 输入与断言 |
| --- | --- |
| `split_receipt` | 选 `[0,2,3,4]`。源 2 挂起时送回执头前 2 字节，放行源，读完 2 和 4 才补齐。回执属于 0 时再回 2、3、4，`assert!(result.is_ok())`。属于 2 时 `assert!(matches!(result, Err(Failure::Protocol)))`。 |
| `send_under_pressure` | 选 `[0,2,3]`。源 2 短读 7 字节后暂停，写完大于 16 字节的回执 3 才放行。正向短写挂起时，写完回执 0 才恢复读取，此时 `assert_eq!(consumed[2], 65_536)`。读完验 `assert_eq!(bytes, input[2])`，回 2 后 `assert!(result.is_ok())`。 |

- [x] **Step 3　验证红灯。** Run `cargo test --locked -p local-first-core --lib transfer::multi_tests::send::`。Expected 为缺少 `send_items` 或 T06 拒绝合法多选。
- [x] **Step 4　在 `service.rs` 实现 `select_sources`。** 原清单和源按位置配对，以原 `index` 建 `BTreeMap`，移动 `kind`、`size`、`source`。将接受列表升序排列，逐个验证零偏移并按键取走，未知或重复即整单失败。释放未选源。空选报 `Rejected(Declined)` 并关闭。合法非空才报一次 `Sending` 并进入 `send_items`。
- [x] **Step 5　在 `session.rs` 实现回执判定。** 用 `BTreeMap<u32, bool>` 保存未回执序号及是否零长。零长从接受起即可回执。非零项按 `next_frame` 的净字节数计量，末帧 `write_to` 成功立即更新已发完的最大序号（初始 `None`）。读入反向帧首字节时记住该上限，`FrameReader::has_partial()` 为真时沿用原值。仅移除仍待确认且当时已发完或零长的序号，提前、重复、未知和未选回执均为协议错误。
- [x] **Step 6　实现 `send_items`。** 跳过零长源，逐项构造 `ItemSource`。`send_body` 取块、写帧和刷新期间用 `tokio::select!` 优先读反向帧，固定并继续轮询同一个 `next_frame` 或 `PendingFrame` 写操作。项间不等回执或半帧尾部，仅在最后一个非零项结束时保留 T06 的半帧检查。数据发完后循环取仍待确认的最小序号调用 `expect_receipt`，期间其他有效回执同样移除。集合清空才报 `Completed` 并 `close().await`。
- [x] **Step 7　验证绿灯。** 重跑 Step 3 和 `cargo test --locked -p local-first-core --lib transfer::single_tests::send::`。Expected 为五项新测试及单条目发送测试均 `ok`，`0 failed`。
- [x] **Step 8　提交点 `按原序号连续发送并核对全部回执`。** Run `git diff --check -- crates/core/src/transfer`。Expected 为退出码 0，无输出。

### Task 2　接收全部或部分条目，守住交付边界

**Files** 文件表第 2 组。测试写入 `multi_tests/receive.rs`。

**Interfaces**

- Consumes　`Incoming::accept(self, items: Vec<IncomingItem>) -> bool`、`Incoming::reject(self) -> bool`、`Decision::Accept(Vec<IncomingItem>)`。布尔值只表示决定是否递交。保留 `Offer::validate(&self) -> Result<(), WireError>`。
- Consumes　T06 `ItemSink::new(item: IncomingItem, size: u64) -> Self`、`remaining(&self) -> u64`、`async fn write_frame(&mut self, body: &[u8]) -> Result<usize, Failure>`、`async fn finish(self) -> Result<(), Failure>`。
- Produces　`session.rs` 的 `DataSession::receive_items(&mut self, items: Vec<(IncomingItem, u64)>) -> Result<(), Failure>` 为异步方法。复用 `send_accept(&mut self, items: Vec<Accepted>)`、`receive_body(&mut self, sink: ItemSink)`、`send_receipt(&mut self, index: u32)`，三者均异步返回 `Result<(), Failure>`。

- [x] **Step 1　验证选择与零字节完成条件。** 首例用双服务逐笔核对事件 ID，其余用手写对端。

| 测试 | 输入与断言 |
| --- | --- |
| `mixed_roundtrip` | 全选 `[4,3,2,1,0]`、部分 `[4,3,2,0]`、空选 `[]` 均 `assert!(req.accept(sinks))`。前两笔核对 `assert_eq!(published_indices, selected_sorted)`、逐项 `assert_eq!(published[i], input[i])`，部分选择时 `assert_eq!((polls[1], written[1]), (0,0))`。分别验 `assert!(matches!(tx.as_slice(), [Connecting, Waiting, Sending, Completed]))`、`assert!(matches!(rx.as_slice(), [Waiting, Receiving, Completed]))`。空选验 `assert!(matches!(tx.as_slice(), [Connecting, Waiting, Rejected(Declined)]))`、`assert!(matches!(rx.as_slice(), [Waiting, Rejected(Declined)]))`、`assert!(published_indices.is_empty())`，源均未读。 |
| `sparse_indices` | 手写 `offer` 序号 `[u32::MAX,7,90]`，选首两项，`assert_eq!(accept, json!({"type":"accept","items":[{"index":7,"offset":0},{"index":u32::MAX,"offset":0}]}))`。按 7、最大值发送不同内容，`assert_eq!(acks, [7,u32::MAX])`，核对各自落地内容。另测空选只收到 `assert_eq!(reply, json!({"type":"reject","reason":"declined"}))` 后 EOF。 |
| `invalid_indices` | `offer.items` 中两个条目同序号，验 `assert_eq!(reason, "protocol")`、`assert_eq!(incoming_count, 0)`。合法请求本地选 `[0,0]` 或 `[0,99]`，`assert!(!req.accept(sinks))`、`assert!(matches!(last, Failed(Failure::DecisionDropped)))`、`assert_eq!((written, discarded), (0,2))`，线上无 `accept`。 |
| `zero_only` | 只接受零字节文字和文件，序号 0、1。不发数据，卡住 1 的 `shutdown`，`assert_eq!(acks, [0])`、`assert!(!next_ack_ready)`。放行后 `assert_eq!(acks, [0,1])`，各项 `assert_eq!(ends, ["flush","shutdown"])`、`assert_eq!(writes, 0)`。改为关闭失败，`assert_eq!(reason, "storage")`、`assert_eq!(acks, [0])`、`assert!(matches!(last, Failed(Failure::Storage(_))))`。 |

- [x] **Step 2　验证跨条目边界。** 使用共用清单的部分选择。按序号比较发布和丢弃记录，每个落地端只计一次。

| 测试 | 输入与断言 |
| --- | --- |
| `next_during_finish` | 在 `duplex` 卡住 2 的 `finish`，送入 4 的整帧或仅长度前 2 字节。确认已读到后 `assert_eq!(written[4], 0)`、`assert_eq!(acks, [0])`。放行，先读到 2、3 的回执才补齐半帧，最终 `assert_eq!(acks, [0,2,3,4])`、`assert_eq!(published[4], input[4])`。 |
| `bad_data` | 独立注入未选的 1、先发 2、给零长 3 发数据、未知 99，均 `assert_eq!(written_total, 0)`。另在 0 已写 1 字节时改发 2 或给 0 再发 3 字节，均 `assert_eq!(written_total, 1)`。以上各例 `assert!(published_indices.is_empty())`、`assert_eq!(discarded_indices, [0,2,3,4])`。再测 0 已回执、2 写入 1 字节后重发 0，`assert_eq!(published_indices, [0])`、`assert_eq!(discarded_indices, [2,3,4])`。 |

每个 `bad_data` 分支都验 `assert_eq!(reply, json!({"type":"cancel","reason":"protocol"}))`、`assert!(tail.is_empty())`、`assert!(matches!(rx.as_slice(), [Waiting, Receiving, Failed(Failure::Protocol)]))`，不回执违规项。

- [x] **Step 3　验证红灯。** Run `cargo test --locked -p local-first-core --lib transfer::multi_tests::receive::`。Expected 为 T06 只允许单项或将合法后项判为多余数据。
- [x] **Step 4　扩展 `Offer::validate` 和 `Incoming::accept`。** 保留原校验。重复序号无法唯一匹配流，本计划约定在派发前返回 `WireError::Protocol` 并尽力发 `cancel(protocol)`。接受空列表转交 `reject()`。非空按 `index` 排序，用清单序号集合校验成员和唯一性，本地错误沿用 T06 的 `false` 和决定丢弃路径。有效时递交排序后的 `Decision::Accept`。
- [x] **Step 5　接入 `receive_items`。** `service.rs` 用原序号到声明大小的映射绑定落地端，按序生成 `Accepted { index, offset: 0 }`。保留 `send_accept` 的提前数据检查，刷新成功报一次 `Receiving`。逐项构造 `ItemSink`，只允许当前非零项的连续帧，整帧通过序号和剩余长度校验才写入。零长项直接 `finish`，不等数据或 EOF。每项 `finish` 成功才产生一次回执，全部回执刷新后报 `Completed` 并关闭。
- [x] **Step 6　调整 `receive_body` 的末帧检查。** 缓存下一非零项的序号和大小，连续零项只向前扫描一次。余量归零时优先检查就绪的入站帧，同时推进同一 `finish`。仅可暂存下一非零项首个通过 `data_parts` 和大小检查的完整帧，消费前暂停读帧。半帧留在原 reader 中，有后项时不等补齐就推进前项回执。无后项沿用 T06 的越界检查。遇错立即停止交付，释放所有未完成的流，已完成的保留。
- [x] **Step 7　验证绿灯。** 重跑 Step 3 和 `cargo test --locked -p local-first-core --lib transfer::single_tests::receive::`。Expected 为六项新测试及单条目接收测试均 `ok`，`0 failed`。
- [x] **Step 8　提交点 `支持部分接收和逐项完成落地端`。** Run `git diff --check -- crates/core/src/transfer`。Expected 为退出码 0，无输出。

### Task 3　回执写满仍可接收，验证大清单双向背压

**Files** 文件表第 3 组。测试写入 `multi_tests/pressure.rs`。

**Interfaces**

- Consumes　Task 1 的 `select_sources`、`send_items` 和 Task 2 的 `send_accept`、`receive_items`。沿用 `PendingFrame::control(value: &impl Serialize) -> io::Result<Self>`、`started(&self) -> bool`、`async fn write_to(&mut self, w: &mut (impl AsyncWrite + Unpin)) -> io::Result<()>`。
- Produces　`session.rs` 私有 `ReceiptQueue`，提供 `fn push(&mut self, index: u32)`、`fn is_empty(&self) -> bool`、`async fn write_one(&mut self, tx: &mut (impl AsyncWrite + Unpin)) -> io::Result<()>`。会话结束条件包括队列和在写帧均空。

- [x] **Step 1　用有界流制造背压。** 以 `tokio::join!` 并发驱动两端和读写探针，按实际读写字节统计帧。

| 测试 | 输入与断言 |
| --- | --- |
| `blocked_receipts` | 确认后用 `duplex(16)` 连发 128 项，每项 33 字节。手写端在所有落地端完成前完全不读回执。先验 `assert_eq!(finished, 128)`、`assert!(!receive_done)`，再读回执，`assert_eq!(acks, (0..128u32).collect::<Vec<_>>())`、`assert!(result.is_ok())`。 |
| `abort_partial_receipt` | 同样容量，选 `[0,2,3,4]`。发完 0，等其回执写满 16 字节，保持不读，给 2 一字节后发 4。会话应先返回 `assert!(matches!(result, Err(Failure::Protocol)))`、`assert_eq!(discarded_indices, [2,3,4])`。释放连接后读至 EOF，`assert_eq!(wire.len(), 16)`，没有拼入取消帧。 |
| `large_duplex` | 26_000 个文字项，前 25_999 项为空，末项 65_539 字节。T05 分帧编解码 `offer` 和反序全选 `accept`，分别验 `assert!(body_len <= 1_048_576)`。确认后用 `duplex(256)` 对接两端 `DataSession`，先用 `oneshot` 暂停两端读取，等数据和回执两个 `poll_write` 都返回 `Pending`，`assert!(data_blocked && receipt_blocked)` 再同时放行。验 `assert!(sent.is_ok() && received.is_ok())`、`assert_eq!((finished, ack_count), (26_000,26_000))`、`assert_eq!(data_lengths, [65_536,3])`、`assert_eq!(published_last, input_last)`，零长源均未读。 |

- [x] **Step 2　验证红灯。** Run `cargo test --locked -p local-first-core --lib transfer::multi_tests::pressure::`。Expected 为逐项等待回执写完的实现卡在首个回执，前两例触发外层超时。
- [x] **Step 3　实现 `ReceiptQueue`。** `send_receipt` 将完成序号放入 `VecDeque<u32>`，立即尝试推进队首一次，挂起即交还会话。只为队首编码一个 `Control::ItemReceived { index }`，将 `PendingFrame` 跨轮保留，全部写完并刷新才出队。26_000 项的序号净占 104_000 字节，逐帧缓存完整回执约 1.08 MB。队列至多为获准数，不给每项分配数据块、任务或已编码帧。
- [x] **Step 4　并发推进两个方向。** 借用互不重叠的 reader、落地端、队列和写半端。在等数据、写落地端和 `finish` 时用 `tokio::select!` 同时驱动非空队列的 `write_one`。固定当前操作，短写和刷新从原进度继续。回执卡住仍可收后项，数据卡住仍可送回执。末项完成后继续监听异常入站并排空回执再返回。禁止用两个独占 `&mut self` 的方法互相等待。
- [x] **Step 5　统一失败出口。** 停止入队，丢弃尚未发送的回执。仅在帧边界尽力发送一次 `cancel(protocol)` 或 `cancel(storage)`。已有短写无法完成，或错误出口写入、关闭受阻时，直接释放连接，保留原始错误。收到对端取消不回送。停滞检测交由 T10。
- [x] **Step 6　验证绿灯。** 重跑 Step 2 和 `cargo test --locked -p local-first-core --lib transfer::multi_tests::`。Expected 为三项背压测试通过，多条目测试共 14 项，`0 failed`，无超时。
- [x] **Step 7　提交点 `双向背压下持续收发数据和回执`。** 执行以下回归。Expected 为逐条退出 0，T04～T07 测试实际运行且 `0 failed`，格式和空白检查无输出，Clippy 无新增警告。对照起始状态向用户回传本项差异、实测结果和未验证项，供统一审阅和 Grok 评测。

```powershell
cargo test --locked -p local-first-core --lib transfer::
cargo test --locked -p local-first-core
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo fmt --all --check
cargo clippy --locked -p local-first-core --all-targets
git diff --check -- crates/core/src/transfer
git status --short
```
