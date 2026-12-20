# T01 桌面端启动传输服务 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 桌面实例公告可用的传输端口，显式拒绝入站请求，页面能读取和订阅本次运行的收发记录。

**Architecture:** 共用 `DeviceIdentity`，Tauri 先启动传输再启动发现，按相反顺序退出。Rust 持有记录，通过校验来源的主窗口 DOM 事件通知 React。页面先订阅再初读，单独合并进度。

**Tech Stack:** Rust 2024、local-first-core、Tauri 2、Tokio、Serde、React 19、TypeScript、Node.js 22.22.2、WebView2。

**Spec:** [T01](file-transfer-tasks.md#t01-桌面端启动传输服务) · [启动与退出](../specs/file-transfer-design.md#启动与退出) · [页面接口](../specs/file-transfer-design.md#页面接口) · [状态文案](../specs/file-transfer-design.md#状态文案) · [原型](../specs/file-transfer-prototype.html) · [Windows 基线](../../init_design.md#windows-验收)

## Global Constraints

- 仅做 v0.4.0 T01。保留空闲界面。发送记录由 T02 创建，待确认记录、清单和到期时间由 T03 接入，`Sending` 的获准序号由 T04 补充。不实现文件读写，不加插件，不改 Core 生产接口。
- 默认 UDP `239.255.42.99:45678`、TCP `0.0.0.0:45679`。设置 `LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT` 时沿用回环发现，TCP 绑定 `127.0.0.1`，仍首选 `45679`。`LOCAL_FIRST_IDENTITY_DIR` 隔离身份。
- 仅新增无参数命令 `transfer_snapshot`。路径、文件内容、错误原文和候选地址不进页面。保持 `capabilities/titlebar.json` 不变，Core 依赖树不含 Tauri 或其插件。
- 新建、状态变化、移除推送完整快照。沿用 Core 每笔至少间隔 250 毫秒的进度上报，每次只推 ID 和累计字节，不轮询。
- 按序实施，每次只提交列明文件。总清单由协调者维护。

## Review Focus

1. `45679` 被占用，对端仍能通过公告连接，退出后回退端口可重绑（Task 2）。
2. 换网、唤醒及离线后重试，公告仍带原 TCP 端口（Task 2）。
3. 刷新、严格模式重挂载和初读迟到时，无重复监听或快照回退（Task 4）。
4. 先到的 `Waiting`、未知 ID、乱序进度和末块节流不制造记录或丢失完成字节（Task 2–4）。
5. 导航到其他来源时不派发事件，含引号和换行的数据按原值传递（Task 1）。

---

## 文件与复验入口

Tauri 的 `page_events.rs` 统一派发，`discovery.rs` 与 `discovery/network_monitor.rs` 装配和恢复服务，`transfer.rs` 管生命周期和命令，`transfer/records.rs` 映射状态。`transfer.ts` 管页面订阅。验收复用 `discovery-sync.mjs` 与独立 Core `peer_child`。

命令从仓库根目录用 Windows PowerShell 执行，首次运行 `pnpm install --frozen-lockfile` 和 `cargo fetch --locked --target x86_64-pc-windows-msvc`。下文“重建夹具”均执行下列命令，成功时 `$peer` 是本轮测试程序路径。

```powershell
cargo build --locked -p local-first
if ($LASTEXITCODE -ne 0) { throw '桌面构建失败' }
$artifacts = cargo test --locked -p local-first-core --lib --no-run --message-format=json
if ($LASTEXITCODE -ne 0) { throw '对端构建失败' }
$peer = $artifacts | ForEach-Object { ConvertFrom-Json -InputObject $_ } |
  Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable } |
  Select-Object -Last 1 -ExpandProperty executable
if (!$peer -or !(Test-Path -LiteralPath $peer)) { throw '没有找到 Core 测试程序' }
$sync = 'apps/desktop/tests/discovery-sync.mjs'
```

`node $sync $peer` 各模式需要另一终端运行 `pnpm dev` 至 `http://127.0.0.1:1420` 就绪，唯独 `--acceptance dev` 和 `--acceptance release` 要先关闭外部 Vite。

### Task 1: 共用主窗口 DOM 事件派发

**Files:**
- Create/Test: `apps/desktop/src-tauri/src/page_events.rs`
- Modify: `apps/desktop/src-tauri/src/main.rs`、`apps/desktop/src-tauri/src/discovery.rs`、`apps/desktop/src-tauri/Cargo.toml`、`Cargo.lock`
- Test: `apps/desktop/tests/discovery-sync.mjs`

**Interfaces:**
- Consumes: `main_origin(config: &tauri::Config) -> String`，发现回调 `Fn(DiscoverySnapshot) + Send + Sync + 'static`。
- Produces: `page_events::dispatch(app: &tauri::AppHandle, name: &'static str, detail: &impl serde::Serialize) -> ()`。

- [ ] **Step 1: 写来源和转义测试。** `main.rs` 声明 `mod page_events;`。`guarded_custom_event` 对 `discovery-changed`、`transfers-changed`、`transfer-progress` 分别断言。

```rust
let detail = serde_json::json!({"name":"a\"b\n中"});
let js = event_script("http://127.0.0.1:1420", name, &detail).unwrap();
assert!(js.starts_with("if (this.location.protocol + '//' + this.location.host === \"http://127.0.0.1:1420\") {"));
assert!(js.contains(&format!("this.dispatchEvent(new CustomEvent(\"{name}\", {{ detail: {detail} }}))")));
```

- [ ] **Step 2: 验红。** `cargo test --locked -p local-first guarded_custom_event` 应缺少 `event_script`。
- [ ] **Step 3: 实现派发。** 桌面加入 `serde = { version = "1", features = ["derive"] }`。把 `MAIN_WINDOW = "main"` 和 `main_origin` 原样移入 `page_events.rs`。实现 `event_script(origin: &str, name: &str, detail: &impl serde::Serialize) -> serde_json::Result<String>`，三项均用 JSON 编码。仅在 `app.get_webview_window(MAIN_WINDOW)` 存在时 `eval`，在脚本执行时核对来源。发现回调改用 `dispatch(&app_handle, "discovery-changed", &snapshot)`。
- [ ] **Step 4: 验绿。** `cargo test -p local-first guarded_custom_event` 更新桌面锁项并通过 1 项。重建夹具，运行 `node $sync $peer`，预期 `T04 WebView2 discovery sync passed`。
- [ ] **Step 5: 提交派发和测试。**

```powershell
git add -- apps/desktop/src-tauri/src/page_events.rs apps/desktop/src-tauri/src/main.rs apps/desktop/src-tauri/src/discovery.rs apps/desktop/src-tauri/Cargo.toml Cargo.lock
git commit -m "refactor: 共用主窗口来源校验和 DOM 事件派发"
```

### Task 2: 启动监听、公告真实端口并拒绝入站请求

**Files:**
- Create: `apps/desktop/src-tauri/src/transfer.rs`
- Modify: `apps/desktop/src-tauri/src/main.rs`、`apps/desktop/src-tauri/src/discovery.rs`、`apps/desktop/src-tauri/src/discovery/network_monitor.rs`
- Test: `apps/desktop/src-tauri/src/discovery/network_monitor.rs`、`crates/core/src/discovery/loopback_tests.rs`、`crates/core/src/discovery/loopback_tests/transfer_process.rs`、`apps/desktop/tests/discovery-sync.mjs`
- Docs: `README.md`、`docs/init_design.md`、`docs/data-transfer/README.md`、`docs/device-discovery/README.md`

**Interfaces:**
- Consumes: `TransferService::start(runtime: &tokio::runtime::Handle, identity: &DeviceIdentity, config: ListenConfig, on_event: impl Fn(TransferEvent) + Send + Sync + 'static) -> io::Result<Self>`、`port(&self) -> NonZeroU16`、`Incoming::reject(self) -> bool`、`async fn shutdown(self) -> io::Result<()>`。
- Produces: `TransferRuntime::start(app: &mut tauri::App, identity: &DeviceIdentity, interface: Ipv4Addr) -> io::Result<NonZeroU16>` 在应用注册自身，`TransferRuntime::shutdown(&self) -> io::Result<()>`。测试入口 `node $sync $peer --transfer`。

- [ ] **Step 1: 写换网测试。** 在 `network_monitor.rs` 的 `sample_preserves_tcp_port` 中令 `initial` 为 `DiscoveryConfig { transfer_port: std::num::NonZeroU16::new(51001), ..DiscoveryConfig::loopback(45173) }`，用 `parse_loopback_sample` 分别解析 `offline 1`、`online 45174 2`。

```rust
assert_eq!(offline.discovery_config(initial), None);
assert_eq!(online.discovery_config(initial), Some(DiscoveryConfig { port: 45174, ..initial }));
```

- [ ] **Step 2: 扩展独立对端。** `peer_child` 增加 `"OFFER"`，调用 `transfer_process.rs` 的 `pub(super) fn offer_declined(identity: &DeviceIdentity, discovery: &DiscoveryService)`。从 `snapshot().peers` 唯一行取完整 ID `target`，由 `transfer_candidates(&target)` 取 `addrs`。B 在回环端口 0 启动 `TransferService`，原发现公告仍无端口。复用 `run_transfer` 的 20 秒超时与 `sample()`，用 `send_candidates(&target, addrs, vec![item]).await` 请求发送 `样本.bin`（65_539 字节）。

```rust
assert_eq!(addrs.len(), 1);
let addr = addrs[0]; // 在移交 addrs 前保存
assert_eq!(*addr.ip(), Ipv4Addr::LOCALHOST);
// 每条 State 断言 assert_eq!(transfer_id, id)，其他事件失败
assert!(matches!(states.as_slice(), [Connecting, Waiting, Rejected(RejectReason::Declined)]));
```

  等待 `shutdown().await.unwrap()` 后输出 `DISCOVERY_TEST DECLINED ` 加 `json!({"deviceId":target,"address":addr.to_string(),"reason":"declined"})`。
- [ ] **Step 3: 写桌面验收。** 在 `discovery-sync.mjs` 的参数校验、帮助和 `main` 加 `--transfer`。用 `createServer()` 先占住 `127.0.0.1:45679`，再运行 `withDiscoveryFixture(peerExe, assertTransferStartup)`，`finally` 关闭占位监听。`async function assertTransferStartup(fixture)` 等 A 首份公告，解析 `wire` 为 `a`，调用 `peer.send("GO")`、`await peerFound(peer)`、`peer.send("OFFER")`。

```js
assert.notEqual(a.transferPort, 45679);
assert.deepEqual(JSON.parse(await peer.waitFor("DECLINED", 22_000)), {
  deviceId: a.deviceId, address: "127.0.0.1:" + a.transferPort, reason: "declined",
});
cdp.close();
await stopDesktop(app);
await until(() => goodbyes.some((g) => g.instanceId === a.instanceId), "A goodbye", 2000);
assert.deepEqual(await tcpListeners(a.transferPort), []);
```

  在该地址和端口重新监听成功再关闭。保留夹具清理，成功打印 `T01 desktop transfer passed`。
- [ ] **Step 4: 修订发现脚本旧断言。** 以 `async function transferPortOf(pid, host = loopback)` 替换 `assertNoTransferListener` 及调用。用 `until` 等 `ipv4ListenersFor(pid)` 非空，核对只有一个 `host:port`，返回 1–65535 的整数。`withDiscoveryFixture` 在 `attach` 后、`verify` 前读取 `desktopPid` 的 `aPort`。`assertProductionMonitor` 验证 `0.0.0.0`。`launchPeer` 从 `WAITING` 记 B 的实例 ID，`assertDesktopPair` 将 C0/C1 实测端口按实例存入夹具的 `Map`（`cPorts`），同步改首包断言与 `nativeListeners` 日志。

  两张网络全部 `wire` 按 `instanceId` 区分，B 的公告和所有 `goodbye` 断言 `assert.equal(Object.hasOwn(msg,"transferPort"), false)`，桌面公告断言 `assert.equal(msg.transferPort, cPorts.get(msg.instanceId) ?? aPort)`。保留同身份过滤、计时、CDP、UDP 和事件断言。
- [ ] **Step 5: 验红。** `cargo test --locked -p local-first sample_preserves_tcp_port` 应缺少 `discovery_config`。重建夹具（仅 Core 编测试程序），`node $sync $peer --transfer` 应因桌面 PID 无 TCP 监听失败。
- [ ] **Step 6: 启动服务。** `main.rs` 声明 `mod transfer;`。`transfer.rs` 的 `start` 使用 `tauri::async_runtime::handle().inner()`、同一身份和 `ListenConfig { interface, ..Default::default() }`。遇 `TransferEvent::Incoming(req)` 立即 `req.reject()`，不保留句柄或创建待确认记录。先取 `service.port()`，再 `app.manage` 保存 `TransferRuntime { service: std::sync::Mutex<Option<TransferService>> }`。`discovery::setup` 加载身份后、创建发现和监视器前执行 `config.transfer_port = Some(TransferRuntime::start(app, &identity, config.interface)?);`。监听失败返回启动错误，发现失败仍可重试。
- [ ] **Step 7: 保持换网端口。** `network_monitor.rs` 的 `NetworkSample::discovery_config(&self, initial: DiscoveryConfig) -> Option<DiscoveryConfig>` 对 `self.config` 中的 `Some` 只覆盖 `transfer_port` 为 `initial.transfer_port`。`NetworkMonitor::start` 将结果传给 `apply_network_change`，重试沿用更新后的配置。离线保留服务，首次采样失败仍用 `initial`。
- [ ] **Step 8: 按序退出。** `discovery::on_run_event` 仅在 `RunEvent::Exit` 依次停止监视器、`DiscoveryService::stop`、`TransferRuntime::shutdown`。两类状态独立 `try_state`。锁内 `take()` 一次，释放锁后 `tauri::async_runtime::block_on(service.shutdown())`，已取走则成功返回，失败记录错误。
- [ ] **Step 9: 验绿。** `cargo test --locked -p local-first sample_preserves_tcp_port` 通过 1 项，`cargo test --locked -p local-first-core --lib transfer::single_tests::shutdown::` 全过。重建夹具，`node $sync $peer --transfer` 和 `node $sync $peer --recovery` 应见 `T01 desktop transfer passed`、`T06 WebView2 discovery recovery passed`。
- [ ] **Step 10: 同步现状。** 根 README 和 `docs/init_design.md` 仅修订桌面现状。传输 README 首段和验证范围说明监听、退出、自动拒绝。发现 README「报文与实例标识」「网络恢复与重试」「验证范围」说明实际端口与无服务对端仍可省略的区别，去掉旧的无端口结论。
- [ ] **Step 11: 提交生命周期、两端测试和行为说明。**

```powershell
git add -- apps/desktop/src-tauri/src/main.rs apps/desktop/src-tauri/src/transfer.rs apps/desktop/src-tauri/src/discovery.rs apps/desktop/src-tauri/src/discovery/network_monitor.rs
git add -- crates/core/src/discovery/loopback_tests.rs crates/core/src/discovery/loopback_tests/transfer_process.rs apps/desktop/tests/discovery-sync.mjs
git add -- README.md docs/init_design.md docs/data-transfer/README.md docs/device-discovery/README.md
git commit -m "feat: 启动桌面传输服务并公告实际监听端口"
```

### Task 3: 映射收发记录并开放快照与进度

**Files:**
- Create: `apps/desktop/src-tauri/src/transfer/records.rs`
- Modify: `apps/desktop/src-tauri/src/transfer.rs`、`apps/desktop/src-tauri/src/main.rs`、`apps/desktop/src-tauri/Cargo.toml`、`Cargo.lock`、`docs/data-transfer/README.md`
- Test: `apps/desktop/src-tauri/src/transfer/records.rs` 内的 `tests`、`apps/desktop/tests/discovery-sync.mjs`

**Interfaces:**
- Consumes: `TransferEvent::{State, Progress}`，`page_events::dispatch(&tauri::AppHandle, &'static str, &impl serde::Serialize)`，Task 2 的 `start` 签名不变。
- Produces: `#[tauri::command] pub(crate) fn transfer_snapshot(state: tauri::State<'_, TransferRuntime>) -> TransferSnapshot`。`transfers-changed` 与命令同形，`transfer-progress` 只带 `TransferProgress`。结构字段在 Rust 用 snake_case，Serde 输出下列 camelCase。

| 类型 | 字段及 Rust 类型 |
| --- | --- |
| `TransferSnapshot` | `sequence: u64`、`records: Vec<TransferRecord>`，初始为 `0` 和空数组 |
| `TransferRecord` | `transferId: Uuid`、`direction: Direction`（`send/receive`）、`peer: local_first_core::discovery::DeviceInfo`、`fileCount: u32`、`firstFileName: String`、`acceptedCount: Option<u32>`、`transferredBytes: u128`、`totalBytes: u128`、`state: RecordState`、`startedAt: u64`（Unix 毫秒） |
| `TransferProgress` | `transferId: Uuid`、`transferredBytes: u128` |

`RecordState.kind` 为各 Core 状态的小驼峰名称。`rejected` 携带 `reason: RejectReason`，`cancelled` 携带 `by: "local" | "peer"` 与 `reason: CancelReason`，`failed.reason` 为 `connect | storage | peerStorage | io | protocol | decisionTimeout | decisionDropped | unknown`。所有字节字段用十进制字符串。获准数未知为 `null`。

- [ ] **Step 1: 写构造事件测试。** `transfer.rs` 声明 `mod records;`，桌面加入 `uuid = { version = "1", features = ["serde"] }`。在默认快照 `s` 中插入发送记录（`id = Uuid::from_u128(1)`、`connecting`、`样本.bin`、0/100 字节）。测试闭包 `state(x)`、`progress(n)` 构造同 ID 的 `TransferEvent::State`、`Progress`。

```rust
// states_and_reasons，使用 Core 枚举变体
let mapped = |d, x| json!(RecordState::from_core(d, x));
assert_eq!(mapped(Direction::Send, Rejected(Declined)), json!({"kind":"rejected","reason":"declined"}));
assert_eq!(mapped(Direction::Receive, Cancelled { by: Sender, reason: Shutdown }),
           json!({"kind":"cancelled","by":"peer","reason":"shutdown"}));
assert_eq!(mapped(Direction::Send, Cancelled { by: Sender, reason: User }),
           json!({"kind":"cancelled","by":"local","reason":"user"}));
assert_eq!(mapped(Direction::Send, Failed(Failure::DecisionTimeout)),
           json!({"kind":"failed","reason":"decisionTimeout"}));
// monotonic_updates
let added = s.changed();
assert_eq!(added.name(), "transfers-changed");
assert_eq!(json!(added), json!(s));
assert_eq!(json!(added)["records"][0]["firstFileName"], "样本.bin");
assert_eq!(json!(added)["records"][0]["totalBytes"], "100");
assert_eq!(s.sequence, 1);
assert!(s.apply(state(Connecting)).is_none());
assert!(matches!(s.apply(state(Waiting)), Some(Update::Changed(_))));
assert!(matches!(s.apply(state(Sending)), Some(Update::Changed(_))));
let p = s.apply(progress(42)).unwrap();
assert_eq!(p.name(), "transfer-progress");
assert_eq!(json!(p), json!({"transferId":id,"transferredBytes":"42"}));
assert!(s.apply(progress(41)).is_none() && s.apply(progress(42)).is_none());
assert_eq!((s.sequence, s.records[0].transferred_bytes), (3, 42));
assert!(matches!(s.apply(state(Completed)), Some(Update::Changed(_))));
assert_eq!((s.sequence, s.records[0].transferred_bytes), (4, 100));
assert!(s.apply(progress(90)).is_none());
assert!(s.apply(state(Waiting)).is_none());
```

  `states_and_reasons` 同样核对五个无参状态、`busy/timeout/invalid` 和其余失败码，带路径的 `Storage` 仅得 `{"kind":"failed","reason":"storage"}`。`unknown_and_removal` 从序号 1 开始，对 ID 2 的 `Waiting` 和进度均断言 `assert!(s.apply(event).is_none())`，清空并 `s.changed()` 后 `assert_eq!(json!(s), json!({"sequence":2,"records":[]}))`。`large_progress` 令总量与进度均为 `1u128 << 64`，断言 `assert_eq!(json!(p)["transferredBytes"], "18446744073709551616")`。
- [ ] **Step 2: 写命令测试。** 在 `assertTransferStartup` 的拒绝后、`cdp.close()` 前加入 `assert.deepEqual(await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')"), { sequence: 0, records: [] })`。
- [ ] **Step 3: 验红。** 运行 `cargo test -p local-first transfer::records::`，允许更新桌面锁项，应报缺少记录类型。用 Task 2 的可执行文件运行 `node $sync $peer --transfer`，应报命令不存在。
- [ ] **Step 4: 实现记录。** 在 `records.rs` 定义上表类型及 `enum Update { Changed(TransferSnapshot), Progress(TransferProgress) }`。字节用 `serialize_bytes<S: serde::Serializer>(n: &u128, s: S) -> Result<S::Ok, S::Error>` 调 `s.collect_str(n)`。`RecordState::from_core(direction: Direction, state: TransferState) -> Self` 按表映射，发送时 `Sender`、接收时 `Receiver` 为本端。未知非穷举状态或失败转 `failed/unknown`，不序列化底层错误。
- [ ] **Step 5: 实现变更。** `TransferSnapshot::changed(&mut self) -> Update` 在增删或实际状态变化后递增序号并返回完整副本。`TransferSnapshot::apply(&mut self, event: TransferEvent) -> Option<Update>` 只改命中 ID，忽略未知事件、重复状态和终态后的事件。进度仅在累计增加时更新两项字节并返回小事件。`Completed` 补齐总量，失败和取消保留已传量。
- [ ] **Step 6: 接入命令与事件。** `records.rs` 的 `Update` 用 `#[serde(untagged)]`，`Update::name(&self) -> &'static str` 返回对应事件名。在 `transfer.rs` 为运行时增加 `Arc<Mutex<TransferSnapshot>>`。保留立即拒绝分支，其余事件锁内 `apply`，释放锁后调用 `dispatch(&app, update.name(), &update)`。回调只捕获快照共享引用和 `AppHandle`。命令克隆当前快照，在 `main.rs` 注册 `transfer::transfer_snapshot`。
- [ ] **Step 7: 验绿。** `cargo test --locked -p local-first transfer::records::` 四项通过。重建夹具后 `node $sync $peer --transfer` 通过，并确认真实拒绝未生成待确认记录。
- [ ] **Step 8: 在传输 README 补充命令、两种事件和字节编码。**
- [ ] **Step 9: 提交记录通道。**

```powershell
git add -- apps/desktop/src-tauri/src/transfer/records.rs apps/desktop/src-tauri/src/transfer.rs apps/desktop/src-tauri/src/main.rs apps/desktop/src-tauri/Cargo.toml Cargo.lock apps/desktop/tests/discovery-sync.mjs docs/data-transfer/README.md
git commit -m "feat: 提供传输快照并按记录推送进度"
```

### Task 4: 页面合并订阅和初读，复验 Windows 发现

**Files:**
- Create: `apps/desktop/src/transfer.ts`、`apps/desktop/tests/transfer.test.mjs`
- Modify: `apps/desktop/src/main.tsx`、`apps/desktop/tests/discovery-sync.mjs`、`docs/data-transfer/README.md`、`docs/device-discovery/README.md`
- Test: `apps/desktop/tests/transfer.test.mjs`、`apps/desktop/tests/discovery-sync.mjs`

**Interfaces:**
- Consumes: `invoke<TransferSnapshot>("transfer_snapshot")`，`CustomEvent<TransferSnapshot>`（`transfers-changed`）与 `CustomEvent<TransferProgress>`（`transfer-progress`）。按 Task 3 的 JSON 契约定义 TS 类型，复用 `import type { DeviceInfo } from "@/discovery"`，UUID 和字节均为 `string`。
- Produces: `readTransfers(): Promise<TransferSnapshot>`、`mergeTransfer(current: TransferSnapshot | undefined, next: TransferSnapshot | TransferProgress): TransferSnapshot | undefined`、`subscribeTransfers(onSnapshot: (next: TransferSnapshot) => void, onError: (error: unknown) => void): () => void`、`useTransfers(): TransferSnapshot | undefined`。

- [ ] **Step 1: 写页面单测。** `transfer.test.mjs` 用 `node:test`、`node:assert/strict` 直接导入 `../src/transfer.ts`。`snapshot(n, bytes)` 构造序号 n、ID 为 `id` 的单笔 `sending` 记录，`progress(bytes)` 构造对应增量。`mergeOutOfOrder` 断言如下。

```js
const s = snapshot(8, "42");
assert.deepEqual(mergeTransfer(undefined, { sequence: 0, records: [] }), { sequence: 0, records: [] });
for (const stale of [snapshot(7, "0"), snapshot(8, "99"), progress("9"), { ...progress("90"), transferId: "other" }])
  assert.equal(mergeTransfer(s, stale), s);
assert.deepEqual(mergeTransfer(s, progress("100")), snapshot(8, "100"));
assert.deepEqual(mergeTransfer(s, snapshot(9, "40")), snapshot(9, "42"));
assert.deepEqual(mergeTransfer(s, { sequence: 9, records: [] }), { sequence: 9, records: [] });
assert.deepEqual(mergeTransfer(snapshot(8, "9007199254740992"), progress("9007199254740993")), snapshot(8, "9007199254740993"));
```

  `subscribeBeforeRead` 临时将 `globalThis.window` 设为 `EventTarget`，让 `__TAURI_INTERNALS__.invoke` 记录命令并返回可手动完成的 Promise。订阅、立即清理、再次订阅，等一个微任务，依次派发 `snapshot(8,"42")`、`progress("50")`，再释放 `snapshot(7,"0")`。下一轮事件循环断言 `assert.deepEqual(commands, ["transfer_snapshot"])` 和 `assert.deepEqual(seen, [snapshot(8,"42"), snapshot(8,"50")])`。清理后再派发两种事件，`assert.equal(seen.length, 2)`。模拟刷新后重新订阅，仅返回初读，断言 `assert.deepEqual(restored, [snapshot(8,"50")])`，清理并恢复原窗口。
- [ ] **Step 2: 写真实页面刷新断言。** 在 `installProbe` 中单独统计两种传输 DOM 监听的增删、`transfer_snapshot` 返回值及传输的 `plugin:event|listen` 次数，保持发现探针计数独立。`assertTransferStartup` 通过 `Page.addScriptToEvaluateOnNewDocument` 安装 `installProbe(false)`，用现有 `reload` 连续刷新两次，每次等到响应后断言 `assert.deepEqual(probe.transfer, { active: [1, 1], reads: [{sequence:0, records:[]}], nativeListens: 0 })`。手工 IPC 查询放在安装探针之前。
- [ ] **Step 3: 验红。** `node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 报模块缺失。`node $sync $peer --transfer` 因页面尚未订阅或初读而失败，给等待设 5 秒上限。
- [ ] **Step 4: 实现合并。** `transfer.ts` 按 `sequence` 区分快照和增量。首份含 0 的快照可用，之后只接收更大序号。保留仍在新快照中的同 ID 较大累计值，用 `BigInt` 比较。增量只替换已知且进行中、字节上升的记录，保留序号。无变化返回原引用。
- [ ] **Step 5: 接入页面。** `transfer.ts` 参照 `src/discovery.ts` 同步注册两个监听，再用 `queueMicrotask` 做一次读取，两种来源共用 `mergeTransfer`。清理移除监听并屏蔽迟到结果和错误。`useTransfers` 用 `useState` 与 `useEffect` 在 `isTauri()` 时订阅，错误交给 `console.error`。`main.tsx` 的 `App` 调用该钩子，留给后续界面消费，不加调试全局变量。
- [ ] **Step 6: 验绿并检查工作区。** 重跑 Step 3 单测应通过 2 项。以下命令逐条退出 0，Core 依赖过滤无输出，锁文件只增加桌面直接依赖。

```powershell
pnpm build
pnpm format:check
pnpm lint
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all | Select-String 'tauri'
```

- [ ] **Step 7: 复验 Debug。** 重建夹具并保持外部 Vite 运行。逐条执行，预期依次出现 `T01 desktop transfer`、`T04 WebView2 discovery sync`、`T05 WebView2 discovery retry`、`T06 WebView2 discovery recovery`、`T07 Windows offline lifecycle` 的 `passed`，双桌面实例的端口均匹配各自 PID。

```powershell
node $sync $peer --transfer
node $sync $peer
node $sync $peer --retry
node $sync $peer --recovery
node $sync $peer --acceptance debug-exe
```

- [ ] **Step 8: 复验开发启动和 Release。** 在外部 Vite 终端按 Ctrl+C，保留测试终端。以下命令依次执行，开发与 Release 分别输出 `T07 Windows offline lifecycle passed (dev)`、`T07 Windows offline lifecycle passed (release)`，Release 无 Vite，收尾无监听残留。

```powershell
node $sync $peer --acceptance dev
pnpm tauri build --no-bundle
node $sync $peer --acceptance release
```

- [ ] **Step 9: 记录验证结论。** 更新两篇主题 README 的「验证范围」，列明执行模式、回退与换网公告、独立对端 `declined` 和端口释放、页面刷新与构造事件的验证边界。发现计时按新日志更新，缺数据则删去旧表。真实局域网和防火墙仍列未验证。协议、原型、规格与 T11 的导航更新不在本项。
- [ ] **Step 10: 提交页面订阅和验收结果。**

```powershell
git add -- apps/desktop/src/transfer.ts apps/desktop/src/main.tsx apps/desktop/tests/transfer.test.mjs apps/desktop/tests/discovery-sync.mjs docs/data-transfer/README.md docs/device-discovery/README.md
git diff --cached --check
git commit -m "feat: 订阅传输记录并验证 Windows 桌面启动与发现"
```
