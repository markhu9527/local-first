# T12 进度节流与大流量验收 Implementation Plan

> **For agentic workers**　REQUIRED SUB-SKILL `superpowers:executing-plans`。按 `- [ ]` 逐步执行。由用户统一审阅调度，另开 Codex 线程实施 T12，再由 Grok 评测。

**Goal**　收发两端及时报告状态和限频进度，用可复跑的 1 GiB 回环验证逐字节一致、事件频率和内存趋势，供 T13 复验。

**Architecture**　每笔会话在整块交付后累计净字节，节流器只管进度。小样本和压测共用生成流、在线校验和事件统计。Windows 每个样本用新进程运行一对真实服务。

**Tech Stack**　Rust 2024、`local-first-core`、Tokio 1（含现有 `test-util`）、tokio-rustls、uuid、tempfile、serde_json、Windows 测试用 windows-sys。

**Spec**　[T12 验收](tasks.md#t12-进度节流与大流量验收) · [会话与状态](../specs/communication-design.md#传输会话) · [核心库接口](../specs/communication-design.md#核心库接口) · [性能估算](../specs/communication-design.md#性能估算) · [验证方案](../specs/communication-design.md#验证方案) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- `feature/data-transfer-v03` 提前规划，唯一直接前置 [T06](t06-plan.md) 已完成。提交点仅划分审阅范围，不自动提交或改任务表。
- 仅 Rust Core 和测试。Windows、macOS、麒麟 V10 离线可用，沿用调用方 Tokio `Handle`。不新增运行时依赖、Tauri、IPC、文件落地、续传或文件级哈希。
- 每笔独占 IPv4 TCP + TLS 1.3，ALPN `local-first/1`。首帧 `offer`，UUID v4，逐笔确认，`offset = 0`。类型与内容合计最多 1 MiB，文字最多 1 MiB，数据块默认 64 KiB。
- 同一笔传输的进度最多每 250 毫秒报告一次，状态变化立即报告。发送方收齐获准项的 `itemReceived` 才成功，每端终态唯一。
- 进度只走本地 `TransferEvent`。大流量也要实测事件频率，不存整份数据或逐块日志。

## Review Focus

1. 249/250 毫秒边界遇到短尾块，被合并的字节要计入累计量，结束时不能额外发一次进度。见 `burst_boundary`、`timed_pair`。
2. 源已读完、网络刷新挂起或落地端短写失败，未完成的块不计数。见 `commit_points`。
3. 首报后立即完成、失败或取消，终态不得延迟，之后无回调。见 `timed_pair`、`ends`。
4. 同 ID 两端及不同 ID 独立计时，换项不重置，未选项和零字节不计量。见 `scope`、`selected`。
5. 重复块、截断须检出，逐块存样、沿用旧峰值或明显增长都不能通过。见 `stream_faults`、`load_smoke`、`measurement_guard`、`compare`。

---

## 执行入口与文件结构

仓库根目录用 PowerShell 运行 `git branch --show-current`、`git status --short`、`cargo test --locked -p local-first-core --lib transfer::`。Expected 为目标分支、已记录并行改动，`single_tests` 实际运行且 `0 failed`。已核对 T06 `a40ee54` 和 T07 发送端 `4033e1e`，执行时按合入情况复核接入点。

表内 Rust 路径相对 `crates/core/src/transfer/`，内部类型及方法限 `transfer` 可见。各组先注册对应模块，再跑红灯。

| 任务 | 新建 | 修改 |
| --- | --- | --- |
| 1 | `progress.rs` 封装计数、节流及单测 | `mod.rs` 注册，`service.rs` 增加事件 |
| 2 | `session/progress_tests.rs` 测写入，`single_tests/progress.rs` 测双端事件 | `session.rs`、`single_tests.rs` 接入和注册，`request_tests.rs`、`single_tests/{send,receive}.rs`、已有的 `multi_tests/{send,receive}.rs` 适配旧夹具 |
| 3 | `load_tests/stream.rs` 生成与校验，`load_tests.rs` 双服务与统计 | `mod.rs` 注册 `#[cfg(test)] mod load_tests;` |
| 4 | `load_tests/windows.rs` 隔离运行、取峰值和对照 | `load_tests.rs` 注册 `#[cfg(windows)] mod windows;`，`crates/core/Cargo.toml`、`Cargo.lock` 仅 Windows 测试依赖边 |

### Task 1　独立进度模块和事件契约

**Files**　文件表第 1 组。

**Interfaces**

- Consumes　`service::Emit = Arc<dyn Fn(TransferEvent) + Send + Sync>`。
- Produces　`TransferEvent::Progress { transfer_id: Uuid, transferred_bytes: u128, total_bytes: u128 }`。`progress::Progress` 提供 `fn new(transfer_id: Uuid, sizes: impl IntoIterator<Item = u64>, emit: Emit) -> Self`、`fn record(&mut self, n: usize)`。

- [x] **Step 1　注册模块并写单测。** `#[tokio::test(start_paused = true)]` 配 `advance`，在同步回调内取 Tokio `Instant` 并核对 ID 和总量。

| 测试 | 输入与断言 |
| --- | --- |
| `burst_boundary` | 总量 `1_048_591`。0 ms 连记 16 次 `65_536`，在 249、250、499、500、500 ms 再记 1、2、3、4、5。丢弃计数器再进 1 秒，验 `assert_eq!(reports, [(0,65_536),(250,1_048_579),(500,1_048_586)])`，二元组为毫秒和累计净字节。 |
| `scope` | A 两端各传 `[3,0,4]`，B 传 `[u64::MAX,1]`。同刻 A 两端各记 3、0、1，B 记 1。250 ms 时 A 各记 3。验 `assert_eq!(tx, [(3,7),(7,7)])`、`assert_eq!(rx, tx)`、`assert_eq!(b, [(1,1u128 << 64)])`。另用 `[0]` 调 `record(0)`，验 `assert!(reports.is_empty())`。 |

- [x] **Step 2　红灯。** Run `cargo test --locked -p local-first-core --lib transfer::progress::`。Expected 为缺少 `Progress` 或事件变体。
- [x] **Step 3　定义事件和 `new`。** 仅对获准大小转 `u128` 后一次求和，避免多项 `u64` 溢出。保留 ID、总量、累计量、回调和下次允许时刻。注明确认成功以终态为准。
- [x] **Step 4　实现 `record`。** 首个非空成功块立即报告。其后先累计，距上次回调返回满 250 ms 才构造最新事件，用 Tokio 单调时钟。零增量、空闲和结束不补报。不建定时任务、锁或队列。
- [x] **Step 5　绿灯。** 重跑 Step 2。Expected 为两例 `ok`，`0 failed`。
- [x] **Step 6　提交点「按会话合并进度事件」。** Run `git diff --check -- crates/core/src/transfer`。Expected 为退出码 0，无输出。

### Task 2　按真实收发结果计量，立即报告状态

**Files**　文件表第 2 组。

**Interfaces**

- Consumes　Task 1 的 `Progress`，T06 异步 `ItemSource::next_frame(&mut self) -> io::Result<Option<(PendingFrame, usize)>>`、`DataSession::write_guarded(&mut self, frame: PendingFrame) -> Result<(), Failure>`、`ItemSink::write_frame(&mut self, body: &[u8]) -> Result<usize, Failure>`。
- Produces　`DataSession<R,W>` 加 `progress: Option<Progress>`，保持 `new(frames: FrameReader, rx: R, tx: W) -> Self`。`send_offer` 末尾追加 `emit: &Emit`，`receive` 已有此参数。测试用 `request_tests::state_service(identity: &DeviceIdentity) -> (TransferService, Events)`。

- [x] **Step 1　写 `single_tests/progress.rs` 的 `timed_pair`。** 用 `request_tests::identity`、`LOOPBACK`、`addr` 启动双服务。按端和 UUID 收集回调入口的 Tokio `Instant` 与原始事件。实时时钟等双方 `Waiting` 和唯一 `Incoming` 后 `pause()`。源和落地端各用 `duplex(65_536)`。接受时为 0 ms，在 0、249、250、250 ms 依次喂 65_536、65_536、65_536、3 字节，每次读回逐字节核对后才推进。

  停钟时固定 I/O future 与 `yield_now` 同轮轮询，避免空闲自动跳时，墙钟限 5 秒。等终态后核对两端事件，进 1 秒验无新事件再 `resume()`。

  ```rust
  assert!(matches!(tx.as_slice(), [Connecting, Waiting, Sending, Completed]));
  assert!(matches!(rx.as_slice(), [Waiting, Receiving, Completed]));
  assert_eq!(active_ms, 0);
  assert_eq!(progress, [(0,65_536,196_611),(250,196_608,196_611)]);
  assert_eq!((terminal_ms, terminal_count), (250,1));
  ```

- [x] **Step 2　写 `ends`。** 分轮拒绝、接收零字节，两端分别验 `assert!(matches!(last, Rejected(Declined)))`、`assert!(matches!(last, Completed))`，均 `assert_eq!(progress_count,0)`。另声明 `65_539`，读回首块同刻关闭源，验 `assert!(matches!(tx_last, Failed(Failure::Storage(_))))`、`assert!(matches!(rx_last, Failed(Failure::PeerStorage)))`。两端验 `assert_eq!((terminal_ms,progress_count,completed),(0,1,0))`，再进 1 秒无回调。
- [x] **Step 3　红灯。** Run `cargo test --locked -p local-first-core --lib transfer::single_tests::progress::`。Expected 为 `timed_pair` 缺进度，超时不算。
- [x] **Step 4　安装计数器。** `DataSession::new` 初值 `None`。`outbound` 传 `&emit` 给 `send_offer`，移动 `job.offer` 前取 ID。报 `Sending` 或 `Receiving` 后各装一次 `Progress::new(transfer_id, sizes, emit.clone())`。T06 单项取 `[item.size]` 或 `[entry.size]`。T07 的 `send_items` 前取 `select_sources` 结果的 `selected.iter().map(|(_,item)| item.size)`，`receive_items` 前取 `items.iter().map(|(_,size)| *size)`。所有状态直接走原回调。
- [x] **Step 5　写 `session/progress_tests.rs` 的 `commit_points`。** 停钟，给 `DataSession` 装计数器。发 16 字节，`BufWriter::with_capacity(32, tx)` 和 `duplex(16)` 使 25 字节帧卡在刷新。收 3 字节，落地端 `duplex(2)` 卡在短写。单步轮询 `send_body`、`receive_body` 至挂起，进 250 ms 后 `assert!(reports.is_empty())`。排空后分别验 `assert_eq!(reports,[16])`、`assert_eq!(reports,[3])`。另轮关闭受阻下游，验 `assert!(result.is_err() && reports.is_empty())`。
- [x] **Step 6　验证计量红灯。** Run `cargo test --locked -p local-first-core --lib transfer::session::progress_tests::`。Expected 为成功排空后计数仍为空。
- [x] **Step 7　记录净字节。** `send_body` 保留 `Some((frame,n))` 的 `n`，在 `write_guarded(frame).await?` 刷新成功后 `record(n)`。`receive_body` 合并写入结果后仅对 `Ok(n)` 调一次。读源、预读、短写、帧头、控制帧和 `finish` 均不计。
- [x] **Step 8　适配旧测试。** `state_service` 仅在该 ID 已进入 `Sending` 或 `Receiving` 且未终结时略过 `Progress`。用于旧单项和多项的 `offered`、`pending_offer`、`text_and_named_file`、`storage_failure_discards_prefix`、`mixed_roundtrip`。不放宽 `service`、`state` 或 `assert_no_events`。T12 始终收全量事件。
- [x] **Step 9　验证已合入的组合。** 不补做相邻任务。

| 相邻计划 | 接入与验证 |
| --- | --- |
| [T07](t07-plan.md) | 多项接收可用时加 `selected`，条目大小依次为 `[3,99,0,4]`，选序号 `[3,2,0]`。沿用 `timed_pair`，同刻发完两端验 `assert_eq!(progress,[(0,3,7)])`、`assert!(matches!(last, Completed))`。末项延至 250 ms 再测，验 `assert_eq!(progress,[(0,3,7),(250,7,7)])`。 |
| [T08](t08-plan.md) · [T11](t11-plan.md) | 保持 `send`、候选与许可不变。旧双进程及并发测试在本端按 ID 分出进度后再核对全状态序列，保留未知 ID 失败。 |
| [T09](t09-plan.md) · [T10](t10-plan.md) | 沿用 `Lease::race`、`SessionError`，只计已成功 `flush_frame` 的数据。`ends` 另测首报后 `assert!(tx.cancel(id).await)`，两端验 `assert!(matches!(last, Cancelled { by: Sender, reason: User }))`。有心跳时另测首块后停供 5 秒，验 `assert_eq!(terminal_count,0)`。两个场景均验 `assert_eq!(progress_count,1)`。 |

- [x] **Step 10　绿灯。** 重跑 Step 3、6 和 `cargo test --locked -p local-first-core --lib transfer::`。Expected 为三个基线用例及已有传输回归均 `ok`，`0 failed`。
- [x] **Step 11　提交点「按已刷新和已写入的净字节报告进度」。** Run `git diff --check -- crates/core/src/transfer`。Expected 为退出码 0。

### Task 3　共用生成流、在线校验和双端统计

**Files**　文件表第 3 组。默认小样本与实测均用当前线程 Tokio 运行时和实时时钟。

**Interfaces**

- Consumes　`TransferService::start(runtime: &Handle, identity: &DeviceIdentity, config: ListenConfig, on_event: impl Fn(TransferEvent) + Send + Sync + 'static) -> io::Result<Self>`、`port(&self) -> NonZeroU16`、`async fn send(&self, target_id: &str, addr: SocketAddrV4, items: Vec<OutgoingItem>) -> io::Result<Uuid>`、`Incoming::accept(self, items: Vec<IncomingItem>) -> bool`。
- Produces　`stream.rs` 提供 `fn byte_at(offset: u64) -> u8`、`Generator::new(bytes: u64) -> Self` 实现 `AsyncRead`、`Verifier::new(bytes: u64) -> (Self, oneshot::Receiver<(u64,u64)>)` 实现 `AsyncWrite`。通知值是校验字节数和完整写入次数。
- Produces　`load_tests.rs` 提供 `async fn run_sample(root: &Path, bytes: u64) -> Sample`。`Sample { bytes: u64, verified: u64, blocks: u64, elapsed_ns: u64, mib_s: f64, tx: Stats, rx: Stats }`，`Stats { count: u64, min_gap_ns: Option<u64> }`。两结构支持 serde 编解码。

- [x] **Step 1　写 `stream_faults`。** `65_539` 字节按 7 字节短读、不同边界写入。验 `assert_eq!(head,[0,158,60,218])`、偏移 65_535 起 `assert_eq!(tail,[219,121,23,182])`、再读 `assert_eq!(n,0)`、关闭后 `assert_eq!(verified,65_539)`。翻转一字节、超长 1 字节、声明 `131_072` 却重复首个满块，各验 `assert_eq!(err.kind(),InvalidData)`。少 1 字节就关闭验 `assert_eq!(err.kind(),UnexpectedEof)`。失败后丢弃流，验 `assert!(done.await.is_err())`。
- [x] **Step 2　红灯。** Run `cargo test --locked -p local-first-core --lib stream_faults`。Expected 为尚无生成器和校验端。
- [x] **Step 3　实现 `stream.rs`。** 沿用 T06 `sample` 模式 `((offset as u32).wrapping_mul(0x9e37_79b9) >> 24) as u8`。两端独立维护 `u64` 偏移。直接填 `ReadBuf`，长度取余量、可写空间和 65_536 的最小值。校验端原位逐字节比较，整片匹配才前移并返回全长，出错报告首个坏字节偏移。`poll_shutdown` 仅足量时通知一次。禁止复用暂存全量的 T06 `Sink`。
- [x] **Step 4　绿灯。** 重跑 Step 2。Expected 为 `stream_faults ... ok`。
- [x] **Step 5　写 `load_smoke`。** 验 `assert_eq!(rate(1_073_741_824,2_000_000_000),512.0)`。用临时目录跑 `2_097_155` 字节，验 `assert_eq!(s.blocks,33)`。以下断言放在 `run_sample` 内覆盖所有样本 `s`，`side` 遍历 `[&s.tx,&s.rx]`。

  ```rust
  assert_eq!((s.bytes,s.verified,s.blocks), (bytes,bytes,bytes.div_ceil(65_536)));
  assert!(s.elapsed_ns > 0 && s.mib_s.is_finite() && s.mib_s > 0.0);
  assert!((1..s.blocks).contains(&side.count));
  assert!(side.count <= 1 + s.elapsed_ns / 250_000_000);
  assert_eq!(side.min_gap_ns.is_some(), side.count >= 2);
  assert!(side.min_gap_ns.is_none_or(|gap| gap >= 250_000_000));
  ```

- [x] **Step 6　红灯。** Run `cargo test --locked -p local-first-core --lib transfer::load_tests::load_smoke -- --exact`。Expected 为缺少 `run_sample`。
- [x] **Step 7　实现双端观测。** 回调入口取 `std::time::Instant::now()`，各端用容量 8 的 `mpsc::channel`，`try_send((at,event))` 失败置错误标记。并行消费，核对 UUID、Task 2 成功序列、唯一入站和终态。进度限于 `Sending` 或 `Receiving` 至终态之间。验 `assert_eq!(total_bytes,u128::from(bytes))`、`assert!(last < transferred_bytes && transferred_bytes <= total_bytes)`。只留上次值和时间、次数与最小间隔。
- [x] **Step 8　实现 `run_sample`。** `root/a`、`root/b` 独立身份，双服务绑定 `127.0.0.1:0`。发送一项 `ItemKind::File { name: "load.bin".into() }`，核对身份、序号 0、种类和大小。挂上校验端，调用 `assert!(req.accept(items))` 前记 `t0`。取双方 `Completed` 较晚的回调时刻为 `t1`。须收到校验通知，释放服务后查通道至关闭，无余项或溢出。外限 120 秒，不用 `within_limit`。
- [x] **Step 9　实现 `fn rate(verified: u64, elapsed_ns: u64) -> f64`。** `elapsed_ns` 取 `t1 - t0` 纳秒数。`mib_s = verified as f64 * 1e9 / elapsed_ns as f64 / 1_048_576.0`，净载荷只算一次。包含接受、生成、TLS 收发、校验、回执，排除建连、等待决定和进程启停。
- [x] **Step 10　绿灯。** 重跑 Step 6 和 `cargo test --locked -p local-first-core --lib transfer::load_tests::`。Expected 为两项 `ok`，`0 failed`。
- [x] **Step 11　提交点「可复用的流式回环和进度统计」。** Run `git diff --check -- crates/core/src/transfer`。Expected 为退出码 0。

### Task 4　Windows 隔离进程测峰值并交付 T13 复跑入口

**Files**　文件表第 4 组。

**Interfaces**

- Consumes　Task 3 的 `run_sample`、`Sample`，参考 `crates/core/src/discovery/loopback_tests.rs` 的 `current_exe` 和子进程回收方式。
- Produces　`windows.rs` 私有 `fn peak_bytes() -> io::Result<u64>`、`fn isolated(bytes: u64) -> Reading`、`Reading { pid: u32, sample: Sample, peak_working_set_bytes: u64 }`。仅 `sample_child` 和 `compare` 使用 `#[test] #[ignore]`。

- [x] **Step 1　写 `measurement_guard`。** `fn parse(output: &str, pid: u32, bytes: u64) -> io::Result<Reading>` 提取唯一 `T12_SAMPLE ` 后的 JSON，兼容行首 libtest 名称。验 `assert_eq!(r.sample.verified,67_108_864)`。缺行、重复、PID 或字节数不符、零峰值均验 `assert!(parse(output,pid,bytes).is_err())`。

  同测 `fn trend(rounds: [[u64;3];3]) -> Trend`，每行按 64、256、1024 MiB 排列峰值。验 `assert_eq!(trend([[10,11,10],[11,10,11],[10,10,10]]),Stable)`、`assert_eq!(trend([[10,14,30];3]),Growing)`、`assert_eq!(trend([[10,10,30];3]),Unclear)`。
- [x] **Step 2　红灯。** Windows 运行 `cargo test --locked -p local-first-core --lib transfer::load_tests::windows::measurement_guard -- --exact`。Expected 为缺少 `Reading` 或 `parse`，`0 tests` 不算通过。
- [x] **Step 3　接入测试绑定。** `[target.'cfg(windows)'.dev-dependencies]` 使用已锁 `windows-sys 0.61.2`，启用 `Win32_Foundation`、`Win32_System_Threading`、`Win32_System_ProcessStatus`。执行 `cargo check --offline -p local-first-core`、`git diff -- Cargo.lock`。Expected 为只加 Core 依赖边，版本不变。
- [x] **Step 4　实现 `peak_bytes` 和 `sample_child`。** 从 `LOCAL_FIRST_T12_BYTES`、`LOCAL_FIRST_T12_DIR` 取大小和目录。只跑一次 `run_sample`，断言通过后在本进程内调 `K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, cb)`。`PROCESS_MEMORY_COUNTERS.cb` 和 `cb` 均取结构字节数，注明安全条件。失败取 `last_os_error()`，成功将 `PeakWorkingSetSize` 字节数、PID 和样本输出为唯一结果行。
- [x] **Step 5　实现 `parse` 和 `trend`。** 每档取中位数 `M`，以三档极差的中位数 `J` 估计波动。任一档极差达到该档中位数判 `Unclear`。否则两次升档各增长超过 `J` 判 `Growing`。若 `max(M256,M1024) <= M64 + J` 且并非三轮都随档位严格递增，判 `Stable`。其余判 `Unclear`。重跑 Step 2，Expected 为 `measurement_guard ... ok`。
- [x] **Step 6　实现 `isolated`。** 每次新建 `TempDir`，给 `current_exe()` 单独传上述环境和 `--exact transfer::load_tests::windows::sample_child --ignored --nocapture --test-threads=1`。关闭 stdin，持续排空 stdout，继承 stderr。限 150 秒，异常时 `kill` 后 `wait`，回收后才释放目录。验 `assert!(status.success())`，按实际子 PID 和请求大小 `parse`。
- [x] **Step 7　实现 `compare`。** 同一 Release 程序按 MiB 轮换 `[64,256,1024]`、`[256,1024,64]`、`[1024,64,256]`，串行九次。逐次输出 `T12_RESULT`、轮次和完整 `Reading`。按大小汇总峰值最小值、中位数、最大值和吞吐中位数。按档位还原每轮顺序再验 `assert_eq!(trend(rounds),Stable)`。

#### T13 复跑入口

- [x] **Step 8　运行 [T13](tasks.md#t13-本机综合验收) 共用命令。** 同机空闲时记录版本、环境和全部原始行。

  ```powershell
  git rev-parse --short HEAD
  git status --short
  Get-CimInstance Win32_OperatingSystem | Select-Object Caption,Version,OSArchitecture
  Get-CimInstance Win32_Processor | Select-Object Name
  rustc -Vv
  cargo test --locked --release -p local-first-core --lib transfer::load_tests::windows::compare -- --exact --ignored --nocapture --test-threads=1
  ```

  Expected 为父测试 `1 passed`、`0 failed`，9 个新进程，三档分别 `67_108_864 / 268_435_456 / 1_073_741_824` 字节、`1_024 / 4_096 / 16_384` 块。每次 `verified == bytes`，两端均通过 Task 3 断言。普通 `cargo test` 不执行大流量。

- [x] **Step 9　复核内存结论。** 峰值是子进程从启动到取数的工作集高水位，含测试框架、两端 Core、Tokio、TLS、分配器与夹具，不含父进程和 Cargo。Step 5 是本计划的对照方法。`Growing` 判失败，`Unclear` 保留原值、空闲后整组复跑，仍不明确标未验证。`Stable` 还须结合下一步确认。
- [x] **Step 10　核对单笔缓冲。** 运行 `cargo test --locked -p local-first-core --lib backpressure_and_reverse_cancel`、`cargo test --locked -p local-first-core --lib blocked_sink_does_not_prefetch_next_payload`。Expected 为短写只读 `65_536` 字节，落地挂起至多探测下帧 5 字节。已有单帧前读则第二条改跑 `one_frame_ahead`，不得读第三帧。核对 `item.rs`、`frame.rs`、`session.rs` 的同时在途量。T06 满块时源缓冲 65_536、待写帧 65_545、接收帧体 65_541 字节，另列实际前读和 TLS 缓冲，固定一项不随载荷增长。`1 MiB` 缓冲估算和 `125 MB/s` 线速均非验收阈值。
- [x] **Step 11　提交点「Windows 吞吐与峰值对照」。** 执行下列回归。Expected 为退出 0，测试 `0 failed`，格式及空白检查无输出，Clippy 无新增警告。回传差异、九行记录、分档统计、缓冲核对、判读和未验证项，供 Grok 评测与 T13 复核。回环结果不外推到千兆双机。

```powershell
cargo test --locked -p local-first-core
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo fmt --all --check
cargo clippy --locked -p local-first-core --all-targets
git diff --check -- crates/core Cargo.lock
git status --short
```

## 执行记录

### Windows Release 回环

2026-12-19 15:26:15（UTC+8）在 `feature/data-transfer-v03` 上运行，基于 T11 第二部分 `4e6f5b0` 及本项工作区改动。环境为 Windows 11 专业版 `10.0.26300` x64、Intel Core i9-13900K、`rustc 1.100.1`（`20ddd0171`，目标 `x86_64-pc-windows-msvc`）和 Cargo `1.100.1`。Release 构建完成后，运行前总 CPU 使用率抽样为 3%。

按上面的 T13 复跑命令执行。一个 Release 父测试用同一个可执行文件串行启动 9 个新子进程。父测试 `1 passed / 0 failed`，用时 6.02 秒。下列是原始样本与汇总，峰值用字节记录。

```text
T12_RESULT round=1 {"pid":10020,"sample":{"bytes":67108864,"verified":67108864,"blocks":1024,"elapsed_ns":142195400,"mib_s":450.0848831959402,"tx":{"count":1,"min_gap_ns":null},"rx":{"count":1,"min_gap_ns":null}},"peak_working_set_bytes":8830976}
T12_RESULT round=1 {"pid":60648,"sample":{"bytes":268435456,"verified":268435456,"blocks":4096,"elapsed_ns":410949800,"mib_s":622.947133688835,"tx":{"count":2,"min_gap_ns":250269200},"rx":{"count":2,"min_gap_ns":250398400}},"peak_working_set_bytes":8908800}
T12_RESULT round=1 {"pid":55444,"sample":{"bytes":1073741824,"verified":1073741824,"blocks":16384,"elapsed_ns":1315567000,"mib_s":778.3716070713236,"tx":{"count":6,"min_gap_ns":250002400},"rx":{"count":6,"min_gap_ns":250006200}},"peak_working_set_bytes":8843264}
T12_RESULT round=2 {"pid":61072,"sample":{"bytes":268435456,"verified":268435456,"blocks":4096,"elapsed_ns":395572700,"mib_s":647.1629614480473,"tx":{"count":2,"min_gap_ns":250063900},"rx":{"count":2,"min_gap_ns":250052400}},"peak_working_set_bytes":8867840}
T12_RESULT round=2 {"pid":55680,"sample":{"bytes":1073741824,"verified":1073741824,"blocks":16384,"elapsed_ns":1338493000,"mib_s":765.0394884396109,"tx":{"count":6,"min_gap_ns":250023800},"rx":{"count":6,"min_gap_ns":250016500}},"peak_working_set_bytes":8896512}
T12_RESULT round=2 {"pid":52876,"sample":{"bytes":67108864,"verified":67108864,"blocks":1024,"elapsed_ns":155193300,"mib_s":412.3889368935386,"tx":{"count":1,"min_gap_ns":null},"rx":{"count":1,"min_gap_ns":null}},"peak_working_set_bytes":8900608}
T12_RESULT round=3 {"pid":47412,"sample":{"bytes":1073741824,"verified":1073741824,"blocks":16384,"elapsed_ns":1318614700,"mib_s":776.57256513218,"tx":{"count":6,"min_gap_ns":250009300},"rx":{"count":6,"min_gap_ns":250027500}},"peak_working_set_bytes":8896512}
T12_RESULT round=3 {"pid":62612,"sample":{"bytes":67108864,"verified":67108864,"blocks":1024,"elapsed_ns":134103700,"mib_s":477.2426115013978,"tx":{"count":1,"min_gap_ns":null},"rx":{"count":1,"min_gap_ns":null}},"peak_working_set_bytes":8863744}
T12_RESULT round=3 {"pid":59096,"sample":{"bytes":268435456,"verified":268435456,"blocks":4096,"elapsed_ns":392412500,"mib_s":652.3747332207816,"tx":{"count":2,"min_gap_ns":250033400},"rx":{"count":2,"min_gap_ns":250015500}},"peak_working_set_bytes":8912896}
T12_SUMMARY mib=64 peak_min_bytes=8830976 peak_median_bytes=8863744 peak_max_bytes=8900608 median_mib_s=450.085
T12_SUMMARY mib=256 peak_min_bytes=8867840 peak_median_bytes=8908800 peak_max_bytes=8912896 median_mib_s=647.163
T12_SUMMARY mib=1024 peak_min_bytes=8843264 peak_median_bytes=8896512 peak_max_bytes=8896512 median_mib_s=776.573
T12_TREND Stable
```

九次样本均逐字节验证，三档分别完成 1,024、4,096、16,384 次整块写入。各 1 GiB 样本的发送端和接收端都只上报 6 次进度。全组相邻报告的最小间隔为 250.0024 毫秒。

三档工作集峰值极差依序为 69,632、45,056、53,248 字节，极差中位数 `J = 53,248` 字节。后两档峰值中位数的最大值 8,908,800 字节低于首档中位数加 `J` 的 8,916,992 字节，三轮峰值均未随三个档位严格递增。按 Task 4 的规则判为 `Stable`。工作集高水位自每个子进程启动累计到取值，覆盖同一进程内的测试框架、两端 Core、Tokio、TLS、夹具和分配器。实测速率适用于本机回环。千兆双机吞吐、Windows 防火墙、macOS 与麒麟实机均待验证。

### 单笔缓冲核对

- `backpressure_and_reverse_cancel` 通过。发送端在网络短写挂起时只从源读取首个 65,536 字节。满块时，`ItemSource` 持有 65,536 字节源缓冲，`FrameWriter` 持有一份 65,545 字节的待发帧。
- `one_frame_ahead` 通过。第 1 帧写了 2 字节后挂起，读探针停在已完整读入前两帧的 22 字节，放行后才继续第 3 帧。接收侧的当前帧体和至多一份正在前读或已暂存的下一帧体各 65,541 字节，满块时四处缓冲合计 262,163 字节，另有帧头、会话与控制消息开销。
- 锁定的 rustls `0.23.49` 每端默认接收明文队列阈值为 16 KiB，待发 TLS 队列阈值为 64 KiB。普通记录读取缓冲上限为 18,437 字节，拼接握手消息时单独受 65,535 字节上限约束。队列阈值、记录缓冲和进程工作集分别度量。样本保持一个条目。生成和校验都直接使用传入的缓冲区，进度观测只保留最近时刻和少量统计。

### 回归与交接

- 隔离副本先跑预期红灯与绿灯。共享工作区适配 T11 的 `receive_after_offer` 和许可作用域后，`transfer::` 127 项通过，2 项显式采样用例默认忽略。双向并发按本端与 ID 核对进度和全状态序列。
- 核心库默认回归 162 项通过，4 项辅助或显式采样用例默认忽略。Rust 工作区回归另验桌面端 7 项，全部通过。独立 Core 构建、离线检查、格式和空白检查通过。Clippy 通过，保留 `discovery/peers.rs` 第 208、262 行的两条已有警告。
- 首报同刻取消和停供 5 秒分别验证。额外将取消与心跳安排在同一刻时，对端曾报告 Windows 10053。在隔离副本恢复 T10（`78572bd`）会话实现后也复现，日志见台账。进度验收的空闲场景继续输送尾块并完整结束。
- 执行台账、命令日志和审阅包位于本地 `.superpowers/sdd/t12-plan/`。本项实现验证结束后，由用户安排 Grok 终审及验收。
