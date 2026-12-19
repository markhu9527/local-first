# T08 从发现结果发起跨进程传输 Implementation Plan

> **For agentic workers**　REQUIRED SUB-SKILL `superpowers:executing-plans`。按 `- [ ]` 逐步执行。由用户统一审阅，另开 Codex 线程实施 T08，安排 Grok 评测。

**Goal**　从发现列表选定设备，按公告从新到旧尝试地址，只向首个身份匹配的对端发送一次请求，并在 Windows 双进程中验证回执和内容。

**Architecture**　调用方先启动传输，用实际监听端口启动发现。发送时从 T03 取一次候选快照，独立模块只负责取得一条已认证连接。原出站会话持有唯一的传输 ID、请求帧和数据源，继续处理确认、传输和回执。

**Tech Stack**　Rust 2024、`local-first-core`、Tokio 1、tokio-rustls、uuid、tempfile、`std::process` 和现有 Windows IPv4 组播夹具。

**Spec**　[T08 验收](tasks.md#t08-从发现结果发起跨进程传输) · [发现公告 v2](../specs/communication-design.md#发现公告-v2) · [连接与认证](../specs/communication-design.md#连接与认证) · [时限](../specs/communication-design.md#时限) · [核心库接口](../specs/communication-design.md#核心库接口) · [双进程验证](../specs/communication-design.md#验证方案) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- 基于 `feature/data-transfer-v03` 预规划，直接前置为 [T03](t03-plan.md) 和 [T06](t06-plan.md)。两项验收后执行。提交点仅标识交付边界，不自动提交或改任务表。
- 仅改 Rust Core。Windows、macOS 和麒麟 V10 离线可用。保留发现线程与调用方的 Tokio `Handle`，不新增依赖、Tauri、桌面监听或 IPC。
- 公告 v2 最多 512 字节。来源 IPv4 与公告的 `transferPort` 组成候选，各来源满 12 秒过期。沿用 T03 过滤和排序，不把地址放入页面快照，不跨 `await` 持有发现锁。
- 每个地址独享 TCP 建连和 TLS 握手合计 10 秒。沿用 [T04](t04-plan.md) 的 TLS 1.3、ALPN `local-first/1` 和完整 52 字符目标 ID 校验。一次只连一个地址，首次成功即结束选址。
- 沿用 [T05](t05-plan.md) 的 UUID v4、首帧 `offer` 和逐笔决定。确认前不读源，`offset = 0`，收到全部获准条目的 `itemReceived` 才成功。保持 [T07](t07-plan.md) 的多条目入口，按 ID 取消与退出留给 [T09](tasks.md#t09-双方取消与服务退出)。

## Review Focus

1. 握手成功后，对端只读到部分请求就断线、明确拒绝或回执前掉线，均不得切换地址或再发 `offer`。见 `no_replay_after_connect`。
2. 最新地址指向错误设备时，该设备拿不到应用流，后续正确设备只收到原 ID 的一笔请求。见 `failed_job`、`fallback_once`。
3. 身份不符后仍可成功。全部失败才优先报身份不符，否则保留最后一个具体错误。见 `error_priority`、`failed_job`。
4. 前一地址耗尽 10 秒不挤占下一地址的时限。丢弃正在等待的连接操作后不得后台续拨。见 `two_deadlines`、`drop_stops_dialing`。
5. 默认 TCP 端口被占用时，双向公告仍须指向实际监听，缺端口不能猜地址。见 `empty_candidates`、`discovered_roundtrip`。

---

## 执行入口与文件结构

仓库根目录用 PowerShell 依次运行 `git branch --show-current`、`git status --short`、`cargo test --locked -p local-first-core --lib discovery::`、`cargo test --locked -p local-first-core --lib transfer::`。Expected 为目标分支、已记录现有改动、T03 候选和 T06 单条目测试均执行且 `0 failed`。已核对 `179b4b6` 的 `service.rs` 和 `session.rs`。执行前按验收源码复核 `Job` 和 `outbound` 的位置，保留并行改动。

下表路径相对 `crates/core/src/`。三个既有测试父模块各只增加一条 `mod` 声明。

| 任务 | 新建 | 局部修改 |
| --- | --- | --- |
| 1 | `transfer/candidates.rs` 负责顺序与错误选择，`transfer/loopback_tests/candidate_order.rs` 验证拨号 | `transfer/mod.rs`、`transfer/loopback_tests.rs` 注册模块 |
| 2 | `transfer/request_tests/routes.rs` 验证真实请求次数和终态 | `transfer/service.rs` 提交任务，`transfer/session.rs` 替换单次拨号，`transfer/request_tests.rs` 注册测试 |
| 3 | `discovery/loopback_tests/transfer_process.rs` 组合两个真实服务和子进程 | `discovery/loopback_tests.rs` 注册 Windows 测试，保留桌面脚本使用的 `peer_child` |

### Task 1　按顺序建连并选择最终错误

**Files**　文件表第 1 组。

**Interfaces**

- Consumes　T04 `Endpoint::connect(&self, target_id: &str, addr: SocketAddrV4) -> Result<Connection, ConnectError>` 为异步方法。测试另用私有异步 `connect_with(&self, target_id: &str, addr: SocketAddrV4, dial: impl Future<Output = io::Result<TcpStream>>) -> Result<Connection, ConnectError>`。
- Produces　`candidates.rs` 提供以下内部函数。生产调用的 `T` 为 `Connection`，顺序测试可直接返回命中的地址。

```rust
pub(super) async fn connect_first<T, F>(
    addresses: &[SocketAddrV4],
    mut attempt: impl FnMut(SocketAddrV4) -> F,
) -> Result<T, ConnectError>
where
    F: Future<Output = Result<T, ConnectError>>
```

- [x] **Step 1　注册模块并写顺序测试。** 在 `candidate_order.rs` 用 `#[tokio::test]`。`a,b,c` 依次取 `127.0.0.3:41002`、`127.0.0.1:41003`、`127.0.0.2:41001`，无需绑定。创建 future 时记录 `calls`。导入 `ConnectError::*` 和 `io::ErrorKind::{ConnectionRefused, InvalidData}`。

| 测试 | 输入与断言 |
| --- | --- |
| `first_success` | 首次分别返回 `Io(ConnectionRefused.into())`、`Handshake(InvalidData.into())`、`IncompatibleVersion`、`Timeout`、`IdentityMismatch`，第二次成功。逐例 `assert_eq!(result.unwrap(), b)`、`assert_eq!(calls, [a,b])`。首项成功时 `assert_eq!(calls, [a])`。 |
| `error_priority` | 依次返回 `Timeout`、`IncompatibleVersion`、`Io(io::Error::from_raw_os_error(123))`，验 `assert!(matches!(result, Err(Io(e)) if e.raw_os_error() == Some(123)))`。用 `IdentityMismatch` 替换首项或中项，均验 `assert!(matches!(result, Err(IdentityMismatch)))`。每轮 `assert_eq!(calls, [a,b,c])`。空切片另验 `assert!(matches!(result, Err(Io(e)) if e.kind() == ErrorKind::InvalidInput))`、`assert!(calls.is_empty())`。 |
| `drop_stops_dialing` | 首次拨号等 `oneshot`，在内层作用域用 `tokio::select!` 的 `biased` 先轮询 `connect_first`，再让 `std::future::ready(())` 胜出。退出作用域后 `assert!(tx.is_closed())`、`assert_eq!(calls, [a])`，后续调用直接 `panic!()`。 |

- [x] **Step 2　写 `two_deadlines`。** 用父模块 `tcp_pair(&ep)` 预建可写 TCP 对，裸对端静默。`tokio::time::pause()` 后用 `connect_first` 驱动 T04 `connect_with`。第一次拨号等 `oneshot::channel::<TcpStream>()` 的接收端，第二次交入预建流。两次均验 `assert!(matches!(r, Err(Timeout)))` 并返回 `r.map(|_| addr)`，第三次返回 `Ok(c)`。用 Tokio `Instant` 记录开始的整秒，外层限 21 秒。

  ```rust
  assert_eq!(starts, [0, 10, 20]);
  assert_eq!(result.unwrap(), c);
  assert!(tx.is_closed());
  tokio::time::resume();
  assert!(!read_until_closed(peer).await.is_empty()); // 已进入 TLS 且超时释放
  ```

- [x] **Step 3　验证红灯。** Run `cargo test --locked -p local-first-core --lib transfer::loopback_tests::candidate_order::`。Expected 为缺少 `connect_first` 导致编译失败。
- [x] **Step 4　实现 `connect_first`。** 按切片顺序逐个创建并直接等待 `attempt(addr)`，遇 `Ok` 立即返回。仅保存一个错误，已保存 `IdentityMismatch` 就不再覆盖，其余用最新错误替换。空切片防御性返回 `ConnectError::Io(io::ErrorKind::InvalidInput.into())`。不启动子任务、不另计总超时、不接触帧、事件或条目。
- [x] **Step 5　验证绿灯。** 重跑 Step 3。Expected 为四项 `ok`，`0 failed`，不实际等待 20 秒。
- [x] **Step 6　提交点「顺序尝试候选并保留认证错误」。** Run `git diff --check -- crates/core/src/transfer`。Expected 为退出码 0。

### Task 2　一笔任务只递交一次请求

**Files**　文件表第 2 组。

**Interfaces**

- Consumes　Task 1 的 `connect_first`。保留 `TransferService::send(&self, target_id: &str, addr: SocketAddrV4, items: Vec<OutgoingItem>) -> io::Result<Uuid>` 和 `session::outbound(ep: Arc<Endpoint>, job: Job, emit: Emit) -> ()` 两个异步入口。
- Produces　`TransferService` 新增 `pub async fn send_candidates(&self, target_id: &str, candidates: Vec<SocketAddrV4>, items: Vec<OutgoingItem>) -> io::Result<Uuid>`。`Job.addr` 改成 `candidates: Vec<SocketAddrV4>`，保留 `target_id`、`offer`、`frame`、`sources`。入队即返回 ID，建连结果通过 `TransferEvent::State { transfer_id, state }` 报告。

**夹具**　`routes.rs` 用 `#[tokio::test]`，沿用父模块的独立身份、`127.0.0.1:0` 和事件通道。每轮限 25 秒，含虚拟时间。`tracked(ItemKind::Text)` 提供 `b"abc"`，`counts.snapshot()` 记录读取和释放次数。逐事件核对 ID，终态后用 `assert_no_events` 检查余项。Step 2、3 在候选末尾追加非阻塞 `std::net::TcpListener` 的地址，终态后验 `assert_eq!(spare.accept().unwrap_err().kind(), ErrorKind::WouldBlock)`。

- [x] **Step 1　写入队和全失败测试。**

| 测试 | 输入与断言 |
| --- | --- |
| `empty_candidates` | 用 `vec![]` 和合法条目发起。另用非空候选和非法文件名 `"../x"`。均验 `assert_eq!(err.kind(), ErrorKind::InvalidInput)`、`assert_eq!(counts.snapshot(), (0,1))`、`assert_no_events(&mut events)`，监听器无连接。 |
| `failed_job` | 首地址用 `tokio::net::TcpSocket::new_v4()` 绑定但不监听，末地址用静默 TCP 对端。验 `assert!(matches!(states.as_slice(), [Connecting, Failed(Failure::Connect(ConnectError::Timeout))]))`。首地址换为错误身份的 `Endpoint`，验 `assert!(wrong.accept().await.is_err())`，同一序列的最终错误改为 `ConnectError::IdentityMismatch`。两轮均须收到 ClientHello，终态后 `assert_eq!(counts.snapshot(), (0,1))`。 |

静默端用裸 `tokio::net::TcpListener`，`read_u8().await` 成功后保持打开，用 `tokio::time::pause()`、`advance(Duration::from_secs(10)).await`、`resume()` 推进超时。正常握手使用实时时钟。

- [x] **Step 2　写 `fallback_once`。** 首地址分三轮用拒连端口、静默端口、错误身份的真实 `TransferService`，其次是正确服务。始终传正确服务的完整 ID。确认前验 `assert_eq!(counts.snapshot(), (0,0))`、`assert_eq!(req.peer_id, sender.device_id())`。用 `duplex(16)` 读至 EOF。错误服务在正确方收到请求和终态后均验 `assert_no_events(&mut wrong_events)`。

```rust
assert_eq!(id.get_version_num(), 4);
assert_eq!(req.offer.transfer_id, id);
assert!(req.accept(vec![IncomingItem { index: 0, sink: Box::new(writer) }]));
// 终态后检查两边全部事件
assert_eq!(received, b"abc");
assert_eq!(incoming_ids, [id]);
assert!(matches!(tx.as_slice(), [Connecting, Waiting, Sending, Completed]));
assert!(matches!(rx.as_slice(), [Waiting, Receiving, Completed]));
assert_eq!(counts.snapshot().1, 1);
```

- [x] **Step 3　写 `no_replay_after_connect`。** 用正确身份的 T04 `Endpoint` 作首地址，逐轮新建请求。每轮 `assert_eq!(connecting_count, 1)`、`assert_eq!(terminal_count, 1)`。读完整请求时验 `assert_eq!(msg["type"], "offer")`、`assert_eq!(msg["transferId"], id.to_string())`。未确认的轮次在终态后验 `assert_eq!(counts.snapshot(), (0,1))`。

| 对端动作 | 同一连接上的断言 |
| --- | --- |
| 仅读请求头第 1 字节就断开 | 验 `assert!(matches!(last, Failed(Failure::Io(_))))`。允许已刷新进入 `Waiting`，验 `assert!(waiting_count <= 1)`、`assert_eq!(sending_count, 0)`。 |
| 回 `reject(declined)` | `assert!(matches!(states.as_slice(), [Connecting, Waiting, Rejected(Declined)]))`，`assert_closed(&mut stream).await` 验证没有第二帧。 |
| 回 `accept([{index:0, offset:0}])` | 读完整帧，`assert_eq!(body, b"\x01\0\0\0\0abc")`。分别在不给回执时关闭写端、回 `itemReceived(0)`，前者 `assert!(matches!(last, Failed(Failure::Io(_))))`，后者 `assert!(matches!(last, Completed))`。两轮均验 `assert_closed(&mut stream).await`。 |

- [x] **Step 4　验证红灯。** Run `cargo test --locked -p local-first-core --lib transfer::request_tests::routes::`。Expected 为缺少 `send_candidates` 导致编译失败。
- [x] **Step 5　修改 `service.rs`。** 让 `send` 用 `vec![addr]` 转交 `send_candidates`。空候选按本计划约定在生成 UUID 前返回 `InvalidInput`。其余沿用原整单校验、编码和入队，只生成一个 UUID、一个 `PendingFrame` 和一个 `Job`，队列关闭仍返回 `BrokenPipe`。移动候选和源，不复制数据或按候选拆单。
- [x] **Step 6　修改 `session.rs`。** 在唯一的 `Connecting` 后用 `candidates::connect_first(&job.candidates, |addr| ep.connect(&job.target_id, addr)).await` 替换原拨号。全部失败只报一次 `Failed(Failure::Connect(e))`。成功后仅在原 `Ok(conn)` 分支消费 `job.frame`，刷新才报 `Waiting`，首帧写失败也不得重拨。保留 T06/T07 的源匹配、会话与清理。T09 可按 `job.offer.transfer_id` 中止整个等待。
- [x] **Step 7　验证绿灯。** 重跑 Step 4 和 `cargo test --locked -p local-first-core --lib transfer::`。Expected 为四项新测试、原单地址和单条目测试均 `ok`，已合入的 T07 多条目测试也通过，`0 failed`。
- [x] **Step 8　提交点「多地址共用一笔传输和一次请求」。** Run `git diff --check -- crates/core/src/transfer`。Expected 为退出码 0。

### Task 3　用真实公告完成 Windows 父子进程传输

**Files**　文件表第 3 组。只在测试中组合服务，沿用 `#[cfg(all(test, windows))]`。

**Interfaces**

- Consumes　`TransferService::start(runtime: &Handle, identity: &DeviceIdentity, config: ListenConfig, on_event: impl Fn(TransferEvent) + Send + Sync + 'static) -> io::Result<Self>`、`port(&self) -> NonZeroU16`、Task 2 的 `send_candidates` 和 T06 `Incoming::accept(self, items: Vec<IncomingItem>) -> bool`。
- Consumes　`DiscoveryService::new(identity: &DeviceIdentity, on_change: impl Fn(DiscoverySnapshot) + Send + Sync + 'static) -> Self`、`start(&mut self, config: DiscoveryConfig) -> io::Result<()>`、`snapshot(&self) -> DiscoverySnapshot`、T03 `transfer_candidates(&self, device_id: &str) -> Vec<SocketAddrV4>`、`stop(&mut self)`。
- Produces　测试私有 `fn start_node(rt: &Handle, identity: &DeviceIdentity, udp: u16) -> (TransferService, DiscoveryService, tokio::sync::mpsc::UnboundedReceiver<TransferEvent>)`，父测试 `discovered_roundtrip` 和 `#[ignore]` 子入口 `receiver_child`。

- [ ] **Step 1　建立夹具。** 两端各建当前线程 Tokio 运行时和 `TempDir` 身份。`start_node` 先用 `ListenConfig { interface: Ipv4Addr::LOCALHOST, ..Default::default() }` 启动传输，回调只投递事件。同身份的发现先用 `DiscoveryConfig::loopback(udp)`。父进程用 `observer()` 保留动态 UDP 端口，启动父服务后复绑 `127.0.0.1:45679` 必须报 `AddrInUse`。子服务同样首选 45679，验 `assert_ne!(transfer.port().get(), 45679)`。
- [ ] **Step 2　启动子入口。** 父进程用 `Command::new(std::env::current_exe().unwrap())` 传 `--exact discovery::loopback_tests::transfer_process::receiver_child --ignored --nocapture`。只传 `PORT_ENV` 的 UDP 端口、`IDENTITY_DIR_ENV` 的子目录路径。父进程持有两个临时目录至回收，绝不读取子身份。关闭标准输入，独立线程读 `Stdio::piped()` 并提取成功标记。守卫持有 `Child`，正常用 `try_wait` 限 5 秒回收，异常或超时在 `Drop` 内 `kill` 后 `wait`。
- [ ] **Step 3　验证双向公告与选址。** 子进程在 `start_node` 前用 `open_socket(DiscoveryConfig::loopback(udp), &[Ipv4Addr::LOCALHOST]).unwrap().socket` 观察实包。两端在 `block_on` 外用 `receive_packet`、`decode_packet` 收集本机和对端的 `Message::Announce`，从 `SocketAddr::V4(source)` 取来源。验 `assert_eq!(local.transfer_port, Some(transfer.port()))`。收包与等待 `Running`、唯一对端共用 `DISCOVERY_TIMEOUT`，发现失败立即报错。

两端只从 `snapshot().peers` 唯一行取 `device_id` 作为 `target`。观察套接字仅供交叉检查。父端在 `block_on` 内发起。

```rust
assert_ne!(target, identity.device_id());
let addrs = discovery.transfer_candidates(&target);
assert_eq!(remote.device.device_id, target);
assert_eq!(*source.ip(), Ipv4Addr::LOCALHOST);
assert_eq!(addrs, [SocketAddrV4::new(*source.ip(), remote.transfer_port.unwrap().get())]);
// 仅父进程检查子进程的回退端口并发起
assert_ne!(addrs[0].port(), 45679);
let id = transfer.send_candidates(&target, addrs, vec![item]).await.unwrap();
```

- [ ] **Step 4　验证单笔收发与回执。** 两端独立生成 `65_539` 字节，第 `i` 字节为 `(i % 251) as u8`。父端用 `std::io::Cursor<Vec<u8>>` 送 `样本.bin`。子端验 `assert_eq!(req.peer_id, target)`、`assert_eq!(req.offer.items, [Item { index: 0, size: 65_539, kind: ItemKind::File { name: "样本.bin".into() } }])`，再显式 `accept` 到 `duplex(4096)`，读至 EOF。两端 `block_on` 内各限 20 秒，按 ID 核对 Task 2 `fallback_once` 的完整成功序列。
- [ ] **Step 5　核对进程结果。** 子端验 `assert_eq!(incoming_count, 1)`、`assert_eq!(received, expected)` 且 `Completed` 后才输出 `T08_OK <transfer_id> 65539`。父端须先凭回执进入 `Completed`，再验 `assert!(status.success())`、`assert_eq!(markers, [format!("T08_OK {id} 65539")])`。先 `discovery.stop()` 再释放传输服务。控制通道不传设备 ID、地址、TCP 端口或内容。
- [ ] **Step 6　验证红灯。** 在 Windows 运行 `cargo test --locked -p local-first-core --lib discovery::loopback_tests::transfer_process::discovered_roundtrip -- --exact --nocapture`。Expected 为真实公告缺 `transferPort`，`None` 与 `Some(实际端口)` 的比较失败。编译错误、组播失败、超时或 `0 tests` 均不能作为此证据。
- [ ] **Step 7　接入实际端口。** 在 `start_node` 中给发现传入 `DiscoveryConfig { transfer_port: Some(transfer.port()), ..DiscoveryConfig::loopback(udp) }`。保留原始 UDP 端口，禁止用配置首选值或本机地址补候选。
- [ ] **Step 8　验证绿灯。** 重跑 Step 6 两次。Expected 为每轮父测试 `1 passed; 0 failed`，子进程成功且唯一标记匹配。只有子入口可被默认测试集忽略，父测试必须执行。
- [ ] **Step 9　提交点「真实发现驱动双进程传输」。** 在 Windows 逐条运行以下回归。Expected 为逐条退出 0，发现和传输均实际执行、`0 failed`，格式与差异检查无输出，Clippy 无新增警告。对照起始状态核对新增文件，向用户回传实测结果、变更边界和未验证项，供统一审阅与 Grok 评测。Windows 回环不能代替物理多网卡或跨平台实测。

```powershell
cargo test --locked -p local-first-core
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo fmt --all --check
cargo clippy --locked -p local-first-core --all-targets
git diff --check -- crates/core/src
git status --short
```
