# T02 用发送文件按钮发送 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 选中设备后用鼠标或键盘打开系统多选框，选好即发送，检查失败时提示原因，侧栏显示该设备最近一笔发送的状态和百分比。

**Architecture:** Rust 持有路径和异步文件，选完后按完整设备 ID 查询候选地址。一个 Tokio 消费者依次处理发送请求和 Core 事件，先登记成功入队的 ID，再处理可能早到的事件。React 复用 T01 订阅，独立 Core 对端控制确认和回执。

**Tech Stack:** Rust 2024、local-first-core、Tokio、Tauri 2、tauri-plugin-dialog 2、React 19、TypeScript、Node.js 22.22.2、WebView2。

**Spec:** [T02](file-transfer-tasks.md#t02-用发送文件按钮发送) · [发送入口](../specs/file-transfer-design.md#发送入口) · [发送流程](../specs/file-transfer-design.md#发送流程) · [页面接口](../specs/file-transfer-design.md#页面接口) · [状态文案](../specs/file-transfer-design.md#状态文案) · [原型](../specs/file-transfer-prototype.html) · [Windows 基线](../../init_design.md#windows-验收)

## Global Constraints

- 仅做 v0.4.0 T02，基于已验收的 T01。入站仍一律拒绝，T03 再接收。部分接收计数、汇总和进度条、拖放、取消、重发、右键和面板分别留给 T04–T10。总清单由协调者维护。
- 页面只传 `{ deviceId }`。路径、文件内容、候选地址和底层错误不进入页面。仅 Rust 使用对话框，保持 `capabilities/titlebar.json`、前端依赖、Core 生产接口及[协议](../protocol.md)不变。
- 文件名最多 255 个 UTF-8 字节。单帧 1 MiB 计入 1 字节类型，排除 4 字节长度。由 Core 按 64 KiB 分块读取，首块立即上报，后续进度至少间隔 250 毫秒。沿用 `transfers-changed` 和 `transfer-progress`，不轮询。
- 保留[现有选择规则](../../device-discovery/README.md#功能与操作)，包括空列表首次有设备时选中第一台、Esc 取消、离线清除。选择设备不增加 IPC。

## Review Focus

1. 选择期间目标离线或失去端口，不改发给新选中的设备，不留记录（Task 1、2）。
2. 合法文件混入文件夹、丢失文件或无效名称，整批失败且提示只含文件名（Task 1）。
3. Core 在返回 ID 前已发出进度甚至终态，仍只建一笔，不丢事件或死锁（Task 1）。
4. 用户取消多选或连续按键，取消返回空，单次选择只发送一次，按钮随后恢复（Task 2）。
5. 零总量、超出 JS 精确整数范围、同名设备和旧笔迟到进度均不误报百分比或覆盖最新记录（Task 3）。

---

## 文件分工与复验命令

`transfer/send.rs` 负责整批检查，`transfer.rs` 负责选择框、命令和生命周期，`transfer/queue.rs` 串行处理请求和事件，`discovery.rs` 提供目标查询。`transfer.ts` 调用命令和计算状态，`device-list.tsx` 渲染按钮与侧栏。验收扩展 `discovery-sync.mjs` 和现有 `peer_child`。

命令均在仓库根目录用 Windows PowerShell 执行，首次运行 `pnpm install --frozen-lockfile`。本机排除 1420，按[端口说明](../../device-discovery/README.md#验证范围)只在测试进程设置下列变量。每次「重建夹具」执行整段，预期两个构建退出 0 且 `$peer` 指向本次生成的测试程序。

```powershell
$env:LOCAL_FIRST_TEST_DEV_PORT = '15671'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15671"}}'
cargo build --locked -p local-first
if ($LASTEXITCODE -ne 0) { throw '桌面构建失败' }
$artifacts = cargo test --locked -p local-first-core --lib --no-run --message-format=json
if ($LASTEXITCODE -ne 0) { throw '对端构建失败' }
$peer = $artifacts | ForEach-Object { ConvertFrom-Json -InputObject $_ } |
  Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable } |
  Select-Object -Last 1 -ExpandProperty executable
if (!$peer -or !(Test-Path -LiteralPath $peer)) { throw '找不到 Core 测试程序' }
$sync = 'apps/desktop/tests/discovery-sync.mjs'
```

Debug 验收另开终端运行 `pnpm --dir apps/desktop dev --port 15671`，等 `http://127.0.0.1:15671` 就绪。只关闭自己启动的 Vite，不改系统、WinNAT 或项目默认端口。

### Task 1: 用 Rust 命令选取文件并可靠登记发送

**Files:**
- Create/Test: `apps/desktop/src-tauri/src/transfer/send.rs`、`apps/desktop/src-tauri/src/transfer/queue.rs`
- Modify: `apps/desktop/src-tauri/src/transfer.rs`、`apps/desktop/src-tauri/src/discovery.rs`、`apps/desktop/src-tauri/src/main.rs`、`apps/desktop/src-tauri/Cargo.toml`、`Cargo.lock`、`docs/data-transfer/README.md`、`docs/device-discovery/README.md`
- Test: `apps/desktop/src-tauri/src/transfer.rs`、现有 `apps/desktop/tests/discovery-sync.mjs` 的 `--transfer` 模式

**Interfaces:**
- Consumes: `DiscoveryService::snapshot(&self) -> DiscoverySnapshot`、`transfer_candidates(&self, device_id: &str) -> Vec<SocketAddrV4>`、`TransferService::send_candidates(&self, target_id: &str, candidates: Vec<SocketAddrV4>, items: Vec<OutgoingItem>) -> io::Result<Uuid>`（async）、`TransferSnapshot::changed(&mut self) -> Update`、`apply(&mut self, event: TransferEvent) -> Option<Update>`。
- Produces: `pub(crate) async fn transfer_pick_and_send(app: tauri::AppHandle, state: State<'_, TransferRuntime>, discovery: State<'_, DiscoveryState>, device_id: String) -> Result<Option<Uuid>, String>`，取消返回 `null`。T06、T08 共用 `TransferRuntime::send_paths(&self, discovery: &DiscoveryState, device_id: &str, paths: Vec<PathBuf>) -> Result<Uuid, String>`（async，纯 Rust 调用）。

- [ ] **Step 1: 写选取和整批检查测试。** 在桌面 Cargo 加 `tokio = { version = "1", features = ["fs", "rt", "sync", "macros", "io-util", "time"] }`、`tauri-plugin-dialog = "2"` 和开发依赖 `tempfile = "3"`。声明 `mod send;`，两个传输子模块向父模块共享的类型、字段和函数用 `pub(super)`。在临时目录准备 `ok = 样本.bin`（65_539 字节）、`zero = 空.txt`（0 字节）、`dir` 和不存在的 `lost = 丢失.txt`。测试闭包 `target` 返回 `(Some(peer.clone()), vec![addr])`，`peer` 和回环地址 `addr` 沿用 T01 类型。

```rust
// picker_override（transfer.rs）
assert_eq!(test_files(None).unwrap(), None);
assert_eq!(test_files(Some(OsStr::new("[]"))).unwrap(), Some(Vec::<PathBuf>::new()));
assert_eq!(test_files(Some(OsStr::new("bad"))).unwrap_err(), "无法选择文件");
// name_bytes（send.rs）
let n = "中".repeat(85);
assert_eq!(checked_name(OsStr::new(&n)).unwrap(), n);
assert_eq!(checked_name(OsStr::new(&format!("{n}a"))).unwrap_err(), format!("文件名过长：「{n}a」"));
// Windows 用 std::os::windows::ffi::OsStringExt 构造孤立代理项
#[cfg(windows)]
assert_eq!(checked_name(&OsString::from_wide(&[0xd800])).unwrap_err(), "文件名过长：「\u{fffd}」");
// batch_is_atomic（tokio::test）
let b = prepare(vec![ok.clone(), zero], target).await.unwrap();
assert_eq!((&b.peer, b.candidates.as_slice()), (&peer, [addr].as_slice()));
assert_eq!(b.items.iter().map(|i| i.size).collect::<Vec<_>>(), [65_539, 0]);
assert_eq!(b.items[0].kind, ItemKind::File { name: "样本.bin".into() });
for (bad, message) in [(dir, "暂不支持发送文件夹"), (lost, "无法读取「丢失.txt」")] {
    assert_eq!(prepare(vec![ok.clone(), bad], || panic!()).await.err().unwrap(), message);
}
#[cfg(windows)] // 在临时目录创建 long，名为 85 个“中”后加 a，UTF-8 恰为 256 字节
assert_eq!(prepare(vec![ok.clone(), long], || panic!()).await.err().unwrap(), format!("文件名过长：「{}a」", "中".repeat(85)));
for p in [Some(peer), None] {
    assert_eq!(prepare(vec![ok.clone()], || (p, vec![])).await.err().unwrap(), "对方不在线，或对方版本不支持接收");
}
```

- [ ] **Step 2: 写真实清单超限测试。** `oversize_before_enqueue` 用临时身份在 `127.0.0.1:0` 启动 Core 服务，回调写入测试通道。仿照 [invalid_offer](../../../crates/core/src/transfer/request_tests/receiver.rs) 构造 `batch`，候选非空，4096 个 `size: 0`、名称为 `"a".repeat(255)`、源为 `Box::new(tokio::io::empty())` 的文件。

```rust
assert_eq!(enqueue(&service, batch).await.unwrap_err(), "文件太多，请分批发送");
service.shutdown().await.unwrap();
assert!(events.is_empty());
```

- [ ] **Step 3: 验红。** `cargo test -p local-first transfer::` 首次更新锁文件，应报缺少 `test_files`、`checked_name`、`prepare`、`enqueue`。
- [ ] **Step 4: 接入文件选择。** `main.rs` 注册 `.plugin(tauri_plugin_dialog::init())`。在 `transfer.rs` 实现 `test_files(raw: Option<&OsStr>) -> Result<Option<Vec<PathBuf>>, String>`，仅由启动方的 `LOCAL_FIRST_TEST_PICK_FILES` 提供 JSON 路径数组，解析失败返回「无法选择文件」。`async fn pick_files(app: &tauri::AppHandle) -> Result<Vec<PathBuf>, String>` 未设变量时经 `get_webview_window("main")`、`DialogExt` 和 [`file().set_parent(&main).pick_files(...)`](https://docs.rs/tauri-plugin-dialog/2.9.0/tauri_plugin_dialog/struct.FileDialogBuilder.html#method.pick_files) 打开多选框。回调用 Tokio oneshot 返回，取消转空数组，逐个用 `FilePath::into_path` 转换，任一转换失败整批报「无法选择文件」。
- [ ] **Step 5: 实现整批预检。** `send.rs` 定义 `Batch { peer: DeviceInfo, candidates: Vec<SocketAddrV4>, items: Vec<OutgoingItem> }` 和 `async fn prepare(paths: Vec<PathBuf>, lookup: impl FnOnce() -> (Option<DeviceInfo>, Vec<SocketAddrV4>)) -> Result<Batch, String>`。按选择顺序用 `tokio::fs::metadata` 区分目录，用 `checked_name(name: &OsStr) -> Result<String, String>` 检查文件名的 UTF-8 和字节数，显示无效名称用 `to_string_lossy()`。协议禁用名、非普通文件和 I/O 错误只报 `无法读取「文件名」`。从打开的 `tokio::fs::File` 取元数据长度作为 `size`，文件直接装箱为 `source`。失败即释放整批。
- [ ] **Step 6: 取得最新候选并入队。** `discovery.rs` 的 `impl DiscoveryState` 添加 `pub(crate) fn transfer_target(&self, device_id: &str) -> (Option<DeviceInfo>, Vec<SocketAddrV4>)`，短锁内按完整 ID 从快照取设备，保留 Core 候选顺序。文件就绪后 `prepare` 才调用 `lookup`，缺设备或候选为空均返回 Step 1 的离线提示。`send.rs` 的 `async fn enqueue(service: &TransferService, batch: Batch) -> Result<Uuid, String>` 调用 `service.send_candidates(&batch.peer.device_id, batch.candidates, batch.items).await`。前述检查已排除无效名称和空候选，复用 Core 的实际帧编码检查，将 `InvalidInput` 映射为「文件太多，请分批发送」，其他入队错误报「无法开始发送」。
- [ ] **Step 7: 验绿。** `cargo test --locked -p local-first transfer::` 应通过上述四项和 T01 记录测试。
- [ ] **Step 8: 写早到事件测试。** 声明 `mod queue;`。`early_events` 将含一个 100 字节文件的 `Job::Start(batch, reply)` 送入通道。模拟提交函数**先**向同一通道依次送入 ID 1 的 `Connecting, Waiting, Sending, Progress(42/100), Completed`，再送 `Job::Stop`，最后才返回 `Ok(id)`（`id = Uuid::from_u128(1)`）。另一次 `failed_enqueue` 只送 Stop 并返回 `Err("文件太多，请分批发送".into())`。两次用 `tokio::time::timeout(Duration::from_secs(2), drive(...))` 限时，提交和发布闭包均断言 `assert!(snapshot.try_lock().is_ok())`，发布时收集 `serde_json::json!(update)`。

```rust
// early_events
assert_eq!(result.await.unwrap(), Ok(id));
assert_eq!(updates.len(), 5);
assert_eq!(updates[0]["records"].as_array().unwrap().len(), 1);
assert_eq!(updates[0]["records"][0]["state"]["kind"], "connecting");
assert_eq!(updates[1]["records"][0]["state"]["kind"], "waiting");
assert_eq!(updates[2]["records"][0]["state"]["kind"], "sending");
assert_eq!(updates[3], json!({"transferId":id,"transferredBytes":"42"}));
assert_eq!(updates[4]["sequence"], 4);
assert_eq!(updates[4]["records"][0]["transferredBytes"], "100");
assert_eq!(updates[4]["records"][0]["state"]["kind"], "completed");
// failed_enqueue（独立运行）
assert!(result.await.unwrap().is_err() && updates.is_empty());
assert_eq!(*snapshot.lock().unwrap(), TransferSnapshot::default());
```

- [ ] **Step 9: 验红。** `cargo test --locked -p local-first transfer::queue::` 应报缺少 `Job`、`drive`。
- [ ] **Step 10: 先登记记录再处理事件。** `queue.rs` 定义 `enum Job { Start(Batch, oneshot::Sender<Result<Uuid, String>>), Event(TransferEvent), Stop }` 和 `async fn drive<F: Future<Output = Result<Uuid, String>>>(rx: mpsc::UnboundedReceiver<Job>, snapshot: &Mutex<TransferSnapshot>, submit: impl Fn(Batch) -> F, publish: impl FnMut(Update))`。单消费者处理 Start 时先提取对端、`u32` 文件数、首个文件名和合计 `u128` 字节，等待 `submit(batch)`。成功才追加一条 `Send/Connecting`，`started_at` 取 Unix 毫秒、`accepted_count: None`、已传 0。发布 `changed()` 后答复 ID，再取下一条消息。失败仅返回错误。Event 走 T01 `apply` 去重并忽略未知 ID。仅修改或复制快照时加锁，释放后再派发，所有等待均在锁外。
- [ ] **Step 11: 接入生命周期。** `transfer.rs` 的 `start` 让 Core 回调单独匹配 `Incoming(req)` 并立即 `req.reject()`，保留给 T03 替换。其余事件只同步投递 `Job::Event` 到同一 `tokio::sync::mpsc::unbounded_channel`，通道关闭时安全返回。用 `tauri::async_runtime::handle().inner().spawn` 启动单个任务独占服务，执行 `drive(rx, &snapshot, |b| enqueue(&service, b), publish).await`，`publish` 调用 `page_events::dispatch(&app_handle, update.name(), &update)`。收到 Stop 结束循环并 `service.shutdown().await`。`TransferRuntime` 保留共享快照，以发送端和 `Mutex<Option<tokio::task::JoinHandle<io::Result<()>>>>` 替换原服务锁。`shutdown` 取出句柄后释放锁，发 Stop，在原有 `block_on` 等待任务结果，重复退出无害。
- [ ] **Step 12: 注册命令。** 在 `transfer.rs` 用 `#[tauri::command]` 实现本任务接口，空选择直接 `Ok(None)`。其余调用 `send_paths`，以捕获原 ID 的查询闭包执行 `prepare`，投递 Start 后等 oneshot，通道断开报「无法开始发送」。在 `main.rs` 注册 `transfer::transfer_pick_and_send`。
- [ ] **Step 13: 验绿。** `cargo test --locked -p local-first transfer::` 全通过。重建夹具并启动外部 Vite，运行 `node $sync $peer --transfer`，预期 `T01 desktop transfer passed`，确认入站拒绝、空快照和退出后端口释放。
- [ ] **Step 14: 更新已有说明。** 传输 README 说明命令、取消语义、整批检查、启动变量格式和路径边界，修正「快照保持空记录」，保留入站拒绝。设备发现 README 将「候选地址只在 Core 内使用」改为桌面 Rust 查询后传给 Core，页面不接触地址。
- [ ] **Step 15: 提交 Rust 发送和记录。**

```powershell
git add -- apps/desktop/src-tauri/Cargo.toml Cargo.lock apps/desktop/src-tauri/src/main.rs apps/desktop/src-tauri/src/discovery.rs apps/desktop/src-tauri/src/transfer.rs apps/desktop/src-tauri/src/transfer/send.rs apps/desktop/src-tauri/src/transfer/queue.rs docs/data-transfer/README.md docs/device-discovery/README.md
git diff --cached --check
git commit -m "feat: 通过系统多选框发起文件发送并按序登记传输"
```

### Task 2: 用鼠标或键盘发送给独立 Core 对端

**Files:**
- Modify: `apps/desktop/src/transfer.ts`、`apps/desktop/src/device-list.tsx`、`apps/desktop/src/index.css`、`README.md`、`docs/init_design.md`、`docs/data-transfer/README.md`
- Test: `apps/desktop/tests/transfer.test.mjs`、`apps/desktop/tests/discovery-sync.mjs`、`crates/core/src/discovery/loopback_tests.rs`、`crates/core/src/discovery/loopback_tests/transfer_process.rs`

**Interfaces:**
- Consumes: `invoke<string | null>("transfer_pick_and_send", { deviceId })`、`useDeviceView()` 的 `view.selectedId`、`withDiscoveryFixture(peerExe, verify, options)`、`peer.send(command)`、`peer.waitFor(kind, timeout)`。
- Produces: `pickAndSend(deviceId: string): Promise<string | null>`，`node $sync $peer --send`，`async function assertSend(fixture, scenario)` 支持 `"cancel" | "no-port" | "files"`。

- [ ] **Step 1: 写页面调用测试。** 在 `transfer.test.mjs` 的 `pickOnlyUsesDeviceId` 仿照 `subscribeBeforeRead` 临时模拟 `window.__TAURI_INTERNALS__.invoke`，只记录 `[cmd, args]` 并依次返回 `null`、`id`，最后恢复窗口。

```js
const deviceId = "A".repeat(52);
assert.equal(await pickAndSend(deviceId), null);
assert.equal(await pickAndSend(deviceId), id);
assert.deepEqual(calls, Array(2).fill(["transfer_pick_and_send", { deviceId }]));
```

- [ ] **Step 2: 为对端增加逐步确认。** `peer_child` 保留 GO、OFFER 等命令。新增 LISTEN，调用 `transfer_process::DesktopReceiver::start(identity: &DeviceIdentity, discovery: &mut DiscoveryService, udp: u16) -> Self`。参照 `offer_declined` 用单线程 Tokio 运行时和回环 TCP 端口 0 启动传输服务，以实际端口启动原发现服务，输出 `DISCOVERY_TEST LISTENING <port>`。保存运行时、服务、事件接收端、待答复请求和读端。以下指令由 `DesktopReceiver::step(&mut self, command: &str, discovery: &DiscoveryService)` 复用 `run_transfer` 限时推进，指令间返回 stdin 循环。STOP 时停止发现并调用 `DesktopReceiver::shutdown(self)` 等待传输服务退出。

| 指令 | 验收动作与 `DISCOVERY_TEST` 输出 |
| --- | --- |
| NEXT | 等 `Waiting → Incoming`，核对握手 ID 是发现到的 A。暂存请求，输出 `PENDING <uuid>` |
| ACCEPT | 按原序号为两项提供 `duplex(4096)` 写端并全收。等 `Receiving` 并读出首个字节，保留该字节和读端，输出 `RECEIVING`。暂停读取以阻止提前回执 |
| DRAIN | 接续首字节按序读至 EOF，跳过同 ID 进度，等 `Completed` 并逐字节校验，输出 `RECEIVED <uuid>` |
| DECLINE | 对第二笔调用 `reject()`，等 `Rejected(Declined)`，输出 `REJECTED <uuid>` |

```rust
// desktop_receiver（NEXT 按序提取序号、名称和大小，DRAIN 检查两份实收内容）
assert_eq!(request.peer_id, discovery.snapshot().peers[0].device_id);
assert_eq!(manifest, [(0, "样本.bin", 65_539), (1, "空.txt", 0)]);
assert_eq!(received, [sample(), vec![]]);
```

- [ ] **Step 3: 扩展 WebView2 夹具。** `discovery-sync.mjs` 参数、帮助和 main 加 `--send`，三种场景各用独立 `withDiscoveryFixture`。新增选项 `pick`，启动 A 前在 profile 下写 `样本.bin`（`Buffer.from(Array.from({length: 65539}, (_, i) => i % 251))`）和 `空.txt`。仅 A 的启动环境传入 `LOCAL_FIRST_TEST_PICK_FILES`，值为 `JSON.stringify([samplePath, zeroPath])`，取消用 `"[]"`，其他模式清掉继承值。按 B 的 instanceId 记录 LISTENING 端口并与 `transferPortOf(peer.child.pid)` 比对，夹具收尾仅对此实例断言公告匹配，其他 B 和全部 goodbye 仍断言无端口，保留 A/C 校验和清理。
- [ ] **Step 4: 写按钮验收。** `assertSend` 仿照 `assertTransferStartup` 加载 `installProbe(false)` 并刷新。探针用独立 `sends` 数组记录发送命令参数和响应，业务错误单独记录。取消和无端口用 GO，文件场景用 LISTEN。等 `peerFound` 和 A 显示 B，从 `packets` 按 `instanceId` 取 B 的公告 `b`，按 Esc 清空选择，聚焦侧栏设备后用 CDP `Input.dispatchKeyEvent` 发送 Enter、Tab、Enter（虚拟键码 13、9、13，每键按下再抬起）。仅文件场景在每次按发送前发 NEXT，首笔键盘发送、第二笔鼠标点击。等 PENDING 后分别走 ACCEPT/DRAIN 和 DECLINE。用 `until` 等页面，Core 消息上限 22 秒。取消场景暂扣命令响应，重复触发按钮，断言仍只有一次发送，再释放响应。

```js
// assertSend，Esc 后采集 button.text = textContent.trim()、disabled 和外层 title，首笔发起后检查 sends
assert.equal(button.text, "发送文件");
assert.equal(button.disabled, true);
assert.equal(hint, "先在扫描图或列表中选择设备，也可以把文件直接拖到设备上");
assert.equal(sends.length, 1);
assert.deepEqual(sends[0].args, { deviceId: b.deviceId });
// cancel / no-port，等待命令结束后读一次 transfer_snapshot
assert.deepEqual(snapshot, { sequence: 0, records: [] });
assert.equal(buttonAfter.disabled, false);
if (scenario === "cancel") assert.deepEqual([sends[0].result, alert], [null, undefined]);
if (scenario === "no-port") assert.equal(alert, "对方不在线，或对方版本不支持接收");
// files，first、second 为各次 IPC 结果，与 PENDING 及终态 ID 交叉核对。等终态事件后再读快照。
assert.deepEqual([first, second], [firstPendingId, secondPendingId]);
assert.deepEqual([first, second], [receivedId, rejectedId]);
assert.notEqual(first, second);
assert.deepEqual(records.map(r => r.transferId), [first, second]);
assert.deepEqual(records.map(r => r.state), [{kind:"completed"}, {kind:"rejected", reason:"declined"}]);
assert.deepEqual([records[0].fileCount, records[0].firstFileName, records[0].transferredBytes, records[0].totalBytes], [2, "样本.bin", "65539", "65539"]);
assert.deepEqual(records[0].peer, rowOf(b));
assert.equal(records[0].acceptedCount, null);
```

- [ ] **Step 5: 验红。** `node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 缺少 `pickAndSend`。重建夹具，保持 Vite 运行，`node $sync $peer --send` 应因缺少发送按钮失败。
- [ ] **Step 6: 接入按钮。** `transfer.ts` 导出 `pickAndSend`，只调用 `invoke<string | null>("transfer_pick_and_send", { deviceId })`。在 `device-list.tsx` 的 `.radar-header` 右侧将原发现状态和常驻原生按钮「发送文件」并排。以在线列表中的选中项决定启用和 `发送给 ${peer.displayName}` 提示，未选时由外层 span 提供 Step 4 原文。点击捕获当前 ID，参照 `handleRetry` 用 ref 防重入并禁用至命令结束，取消静默，失败用独立 `.send-error[role=alert]` 显示提示，再次发送清除。不得等待传输终态才恢复按钮。
- [ ] **Step 7: 补齐样式。** 在 `index.css` 按原型设置 `.send-button` 高 30px、圆角 8px、15px 发送图标、`--accent` 与 `--on-accent`。保留焦点框，禁用按钮允许外层命中悬停。窄窗让标题和发现状态分行，按钮保持右侧。错误提示可换行且不覆盖按钮。
- [ ] **Step 8: 验绿。** 重跑 Step 5，单测全绿，三个场景均通过后打印 `T02 desktop send passed`。
- [ ] **Step 9: 更新已有说明。** 在根 README 和 `docs/init_design.md` 的当前能力摘要补充按钮发送，保持版本路线图。传输 README 说明按钮操作、仅文件、无端口提示、入站仍拒绝。
- [ ] **Step 10: 提交按钮和对端验收。**

```powershell
git add -- apps/desktop/src/transfer.ts apps/desktop/src/device-list.tsx apps/desktop/src/index.css apps/desktop/tests/transfer.test.mjs apps/desktop/tests/discovery-sync.mjs crates/core/src/discovery/loopback_tests.rs crates/core/src/discovery/loopback_tests/transfer_process.rs README.md docs/init_design.md docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 支持键盘和按钮多选发送并验证独立对端收件"
```

### Task 3: 在侧栏显示该设备最近一笔状态和百分比

**Files:**
- Modify: `apps/desktop/src/transfer.ts`、`apps/desktop/src/main.tsx`、`apps/desktop/src/device-list.tsx`、`apps/desktop/src/index.css`、`docs/data-transfer/README.md`
- Test: `apps/desktop/tests/transfer.test.mjs`、`apps/desktop/tests/discovery-sync.mjs`

**Interfaces:**
- Consumes: T01 的 `useTransfers(): TransferSnapshot | undefined`、`TransferRecord`、`RecordState`、Task 2 的 `assertSend`。
- Produces: `latestByPeer(records: readonly TransferRecord[]): Map<string, TransferRecord>`、`transferStatus(record: TransferRecord): string | undefined`、`DeviceList({ records }: { records: readonly TransferRecord[] })`、`PeerButtonProps.transfer?: TransferRecord`，T03 在同一状态函数增加接收方向。

- [ ] **Step 1: 写状态用例。** `transfer.test.mjs` 用 `const r = snapshot(1, "42").records[0]`，`label(state)` 调用 `transferStatus({ ...r, state })`。

```js
// sendLabels
assert.equal(label({kind:"connecting"}), "连接中");
assert.equal(label({kind:"waiting"}), "等待对方确认");
assert.equal(transferStatus(r), "↑ 42%");
assert.equal(label({kind:"completed"}), "已送达");
for (const [reason, text] of Object.entries({declined:"对方已拒绝", timeout:"对方未响应", busy:"对方正忙", invalid:"对方无法接收这些文件"}))
  assert.equal(label({kind:"rejected", reason}), text);
for (const [reason, text] of Object.entries({connect:"无法连接对方", storage:"读取文件失败", peerStorage:"对方保存失败", io:"连接中断", protocol:"连接中断", decisionTimeout:"对方未响应", decisionDropped:"连接中断", unknown:"连接中断"}))
  assert.equal(label({kind:"failed", reason}), text);
for (const [by, reason, text] of [["local","user","已取消"], ["peer","user","对方已取消"], ["peer","shutdown","对方已退出"]])
  assert.equal(label({kind:"cancelled", by, reason}), text);
// latestAndBytes，两个设备同名，旧笔后续进度比新笔大，时间戳相同
const next = { ...r, transferId:"next", transferredBytes:"0" };
const other = { ...r, transferId:"other", peer:{ ...r.peer, deviceId:"B".repeat(52) } };
const latest = latestByPeer([{...r, transferredBytes:"99"}, next, other]);
assert.equal(latest.get(r.peer.deviceId), next);
assert.equal(latest.get(other.peer.deviceId), other);
assert.equal(transferStatus({...next, totalBytes:"0"}), "↑ 0%");
assert.equal(transferStatus({...r, transferredBytes:"9007199254740992", totalBytes:"9007199254740993"}), "↑ 99%");
```

- [ ] **Step 2: 扩展真实页面断言。** `inspectUi` 从按钮内的 `.device-name` 单独取名，保留现有发现断言。`assertSend` 用 `until` 等待预期文案出现在 `.device-row .row-status`，分别在 PENDING 与 ACCEPT 之间、RECEIVING 与 DRAIN 之间和两次终态断言。只在第一笔完成后用原 `reload` 刷新一次，确认已送达恢复，读第二笔时取刷新后的探针。

```js
// assertSend(files)，在相应阶段采集
assert.equal(waiting, "等待对方确认");
assert.match(sending, /^↑ (?:99|100)%$/u); // 第一块为 65_536 / 65_539，最后一块可能被节流
assert.deepEqual([done, restored, refused], ["已送达", "已送达", "对方已拒绝"]);
assert.equal(probe.transfer.reads.length, 1); // 每次加载各一次，在手动读快照前断言
assert.equal(probe.transfer.nativeListens, 0);
```

- [ ] **Step 3: 验红。** `node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 缺少两个导出，外部 Vite 就绪时 `node $sync $peer --send` 等待状态行超时。
- [ ] **Step 4: 实现纯函数。** 在 `transfer.ts` 导出两个函数。按登记顺序遍历记录，用完整 `peer.deviceId` 覆盖 Map，更新进度不重排。发送文案按 Step 1，接收暂返回 `undefined`。用 `BigInt` 做字节乘百后整除，零总量显示 0%，上限 100%，完成仅看终态。
- [ ] **Step 5: 渲染状态。** `main.tsx` 消费原有一次 `useTransfers()`，传 `records={snapshot?.records ?? []}`。在 `DeviceList` 构建一次 Map，仅为侧栏 `PeerButton` 传入最新记录。在设备名下用 `.row-status` 展示 `transferStatus`，`data-kind` 取 `state.kind`，按原型使用 11px、`--accent-ink`，等待和失败分别使用 `--muted`、`--danger`。保留设备按钮、焦点顺序和扫描图布局。
- [ ] **Step 6: 验绿并检查构建。** 重跑页面单测应全部通过。以下命令逐条退出 0，最后的 Core 依赖过滤无输出。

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

- [ ] **Step 7: 复验 Debug。** 重建夹具，保持外部 Vite 运行。依次预期 `T02 desktop send`、`T01 desktop transfer`、`T04 WebView2 discovery sync`、`T05 WebView2 discovery retry`、`T06 WebView2 discovery recovery`、`T07 Windows offline lifecycle` 均有 `passed`。

```powershell
node $sync $peer --send
node $sync $peer --transfer
node $sync $peer
node $sync $peer --retry
node $sync $peer --recovery
node $sync $peer --acceptance debug-exe
```

- [ ] **Step 8: 复验开发启动和 Release。** 在外部 Vite 终端按 Ctrl+C。保留测试终端的 `LOCAL_FIRST_TEST_DEV_PORT`，清除 Debug 覆盖。预期 `T07 Windows offline lifecycle passed (dev)` 和 `T07 Windows offline lifecycle passed (release)`，Release 构建退出 0。两项只验证生命周期。

```powershell
Remove-Item -LiteralPath Env:TAURI_CONFIG -ErrorAction SilentlyContinue
node $sync $peer --acceptance dev
pnpm tauri build --no-bundle
node $sync $peer --acceptance release
```

- [ ] **Step 9: 手验原生多选。** 按[双实例说明](../../device-discovery/README.md#设备身份与多实例)在两个未设置 `LOCAL_FIRST_TEST_PICK_FILES` 的终端运行 `.\target\release\local-first.exe`。确认 Esc 后按钮置灰且悬停提示正确，Tab、Enter 可重新选设备并打开主窗口所属的多选框。取消无记录，选取多个文件后立即发送且无二次确认，同版本另一实例仍拒绝，侧栏显示「对方已拒绝」。复核 320×400、800×540 和明暗主题，不具备交互环境时明确记录未验项。
- [ ] **Step 10: 记录验证范围。** 修正传输 README 中「真实发送记录和待确认接收不在本阶段」，补充最近一笔规则、`--send` 复验方法及实测结果，区分独立对端接收、同版本桌面拒绝、真实系统对话框和未验证平台。设备发现规则与协议未变，导航留给 T11。
- [ ] **Step 11: 提交侧栏和验证结论。**

```powershell
git add -- apps/desktop/src/transfer.ts apps/desktop/src/main.tsx apps/desktop/src/device-list.tsx apps/desktop/src/index.css apps/desktop/tests/transfer.test.mjs apps/desktop/tests/discovery-sync.mjs docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 在设备侧栏显示最近一笔发送进度和结果"
```
