# T07 收发双方取消 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用户在侧栏一次取消同一设备上全部可取消的收发，双方分清谁取消、谁退出，接收端保留已发布文件并清理未完成项。

**Architecture:** 桌面队列按单笔传输 ID 校验资格，异步调用已有的 `TransferService::cancel`，只用 Core 事件推进记录、确认框和状态文案。React 从全部记录按完整设备 ID 生成操作，和设备状态展示分开。Windows 用一台桌面实例和独立 Core 进程控制等待、传输与正常退出。

**Tech Stack:** Rust 2024、Tokio、Tauri 2、local-first-core、React 19、TypeScript、Node.js 22.22.2、pnpm 10.33.0、Windows WebView2。

**Spec:** [T07](file-transfer-tasks.md#t07-收发双方取消) · [设备上的进度](../specs/file-transfer-design.md#设备上的进度) · [状态文案](../specs/file-transfer-design.md#状态文案) · [保存与重名](../specs/file-transfer-design.md#保存与重名) · [启动与退出](../specs/file-transfer-design.md#启动与退出) · [页面接口](../specs/file-transfer-design.md#页面接口) · [原型](../specs/file-transfer-prototype.html) · [协议](../protocol.md#校验与会话结束) · [Windows 基线](../../init_design.md#windows-验收)

## Global Constraints

- 仅依赖 T02、T03。侧栏按点击时该设备的全部可取消记录操作，`transfer_cancel` 每次只收 `{ transferId }`。不传路径、内容、设备 ID 或理由，不新增依赖、权限、协议消息和页面订阅。
- 下表是 Rust 和页面共用的资格规则。待确认的接收请求走 `transfer_respond` 接收或拒绝。准备落地端或已答复但尚未进入 `Receiving` 时也不能取消。
- 沿用 60 秒本机决定、65 秒发送方等待、64 KiB 分块、进度至少间隔 250 毫秒、递增快照及十进制字节串。只有完整收到取消帧才按对方取消或退出显示，断线和存储错误保留实际失败。
- 不改 Core 生产代码。兼容 T04 的 `TransferState::Sending { accepted_indices, total_bytes }`，资格只看桌面 `RecordState::Sending`。保留获准条目与总量、T05 汇总及 3 秒恢复规则、T06 拖放和 T08 重发来源。菜单、面板和双桌面综合验收留给 T09 至 T11。
- 按任务分次提交，仅暂存本任务改动，遇到共享文件先核对差异，按块暂存。总清单和文档导航由协调者按分工维护。

| 方向 | 可取消状态 | 其余状态 |
| --- | --- | --- |
| `send` | `connecting`、`waiting`、`sending` | 返回错误 |
| `receive` | `receiving` | 返回错误 |

## Review Focus

1. 同名、同前缀设备及更新的终态记录不能掩盖或扩大同一设备的双向取消范围（Task 3）。
2. 100% 尚未回执仍能取消。若完成先到、取消重复或未知 ID，保留真实终态且不额外推送（Task 1、3）。
3. 发送方撤回队首或恰遇接收方准备文件，迟到答复失效，下一笔沿用原截止时间（Task 1、2）。
4. 第二个文件写到一半时取消或退出，首文件内容和目录中原文件保持不变，Windows 下不遗留临时文件（Task 2、3）。
5. 多笔取消中一笔已结束或收尾受阻，其他笔仍发出请求并处理事件，双击和新到记录不追加调用（Task 1、3）。

---

## 文件分工与 Windows 环境

`transfer/records.rs` 定义资格，`transfer/queue.rs` 调度命令，`transfer.rs` 和 `main.rs` 接入服务。沿用 `receive.rs`、`download.rs`、`receive-dialog.tsx` 的答复、清理与队首逻辑。`transfer.ts` 负责分组和 IPC，`device-list.tsx` 与 `index.css` 负责按钮。测试在现有模块、`transfer.test.mjs`、`discovery-sync.mjs` 及 `peer_child` 下扩展。

在仓库根目录的独立 PowerShell 进程执行。首次运行 `pnpm install --frozen-lockfile` 和 `cargo fetch --locked --target x86_64-pc-windows-msvc`。按[端口说明](../../device-discovery/README.md#验证范围)，本机排除 1420。仅设置当前进程环境，不改项目默认端口、WinNAT 或系统设置。下文“重建 Debug”均执行整段，预期两次构建退出 0，`$peer` 指向本次 Core 测试程序。

```powershell
$env:LOCAL_FIRST_TEST_DEV_PORT = '15677'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15677"}}'
$sync = 'apps/desktop/tests/discovery-sync.mjs'
cargo build --locked -p local-first
if ($LASTEXITCODE -ne 0) { throw 'Debug 构建失败' }
$rows = cargo test --locked -p local-first-core --lib --no-run --message-format=json
if ($LASTEXITCODE -ne 0) { throw 'Core 测试程序构建失败' }
$peer = $rows | ForEach-Object { ConvertFrom-Json -InputObject $_ } |
  Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable } |
  Select-Object -Last 1 -ExpandProperty executable
if (!$peer -or !(Test-Path -LiteralPath $peer)) { throw '未找到 Core 测试程序' }
```

Debug 脚本另起独立进程运行 `pnpm --dir apps/desktop dev --port 15677`，记录进程树并确认 `127.0.0.1:15677` 由其监听。只操作自己启动且校验过 PID 与目标的 WebView2 CDP、精确控件或进程内测试。禁止全局键鼠输入（含 SendKeys、SendInput、模拟粘贴）、剪贴板、抢焦点或向其他窗口输入。无法安全完成的原生项记录未验。端口冲突等待释放再复测，尤其是 `--transfer` 独占的回环 TCP 45679，勿终止其他工作树的进程。

### Task 1: 按传输 ID 校验并请求 Core 取消

**Files:**
- Modify/Test: `apps/desktop/src-tauri/src/transfer/records.rs`、`apps/desktop/src-tauri/src/transfer/queue.rs`、`apps/desktop/src-tauri/src/transfer/receive.rs`
- Modify: `apps/desktop/src-tauri/src/transfer.rs`、`apps/desktop/src-tauri/src/main.rs`、`docs/data-transfer/README.md`

**Interfaces:**
- Consumes: `TransferService::cancel(&self, transfer_id: Uuid) -> bool`、`TransferService::shutdown(self) -> io::Result<()>`（均为 async），`TransferSnapshot::apply(&mut self, event: TransferEvent) -> Option<Update>`、`Inbox::release(&mut self, id: Uuid)`。
- Produces: `impl TransferRecord` 中的 `pub(super) fn can_cancel(&self) -> bool`、`Job::Cancel(Uuid, oneshot::Sender<bool>)`、`async fn cancel_one(jobs: &mpsc::UnboundedSender<Job>, id: Uuid) -> Result<(), String>`、`#[tauri::command] pub(crate) async fn transfer_cancel(state: State<'_, TransferRuntime>, transfer_id: Uuid) -> Result<(), String>`。

- [ ] **Step 1: 写资格与终态测试。** `records.rs` 的 `cancel_scope` 用 `sending_snapshot()` 派生两个方向各八种 `RecordState`，拒绝用 `Declined`、取消用 `Local/User`、失败用 `Io`，`allowed` 取上表。再令发送进度等于总量，注入一次发送方取消事件和迟到事件。

```rust
assert_eq!(record.can_cancel(), allowed);
// sending，100/100，尚未收到最后回执
assert!(s.records[0].can_cancel());
assert!(matches!(s.apply(cancelled), Some(Update::Changed(_))));
let ended = s.clone();
assert!(!s.records[0].can_cancel());
assert!(s.apply(late_completed).is_none() && s.apply(late_progress).is_none());
assert_eq!(s, ended);
```

- [ ] **Step 2: 写队列与竞争测试。** `queue.rs` 在 2 秒超时内用 `tokio::join!` 驱动 `drive` 和调用方。`cancel_does_not_block_events` 用 `batch()` 和提交替身登记两笔 ID，取消替身检查 `snapshot.try_lock().is_ok()` 并记下 ID。第一笔用 `Notify` 暂扣返回值，第二笔立即返回 true。暂扣期间注入第一笔 `Cancelled { by: Sender, reason: User }`，等发布后再次取消该笔和未知 ID，最后放行并送 `Stop`。`cancel_loses_to_completion` 让替身返回 false，随后送 `Completed`。两例都检查快照序号。

```rust
// cancel_does_not_block_events，克隆 tx 后分别 spawn 两个 cancel_one，先等第一笔进入替身
assert_eq!(second.await.unwrap(), Ok(()));
assert_eq!(cancel_one(&tx, a).await.unwrap_err(), "该记录无法取消");
assert_eq!(cancel_one(&tx, Uuid::nil()).await.unwrap_err(), "该记录无法取消");
assert_eq!(calls, [a, b]);
assert_eq!(published.len(), 3); // 两次登记、一次 Core 终态
assert_eq!(published[2]["sequence"], 3);
assert_eq!(published[2]["records"][0]["state"], json!({"kind":"cancelled","by":"local","reason":"user"}));
release.notify_one();
assert_eq!(first.await.unwrap(), Ok(()));
// cancel_loses_to_completion，单次登记，before 为发起取消前的快照
assert_eq!(cancel_one(&tx, a).await.unwrap_err(), "该记录无法取消");
assert_eq!(*snapshot.lock().unwrap(), before);
assert_eq!(ended.records[0].state, RecordState::Completed);
assert_eq!(ended.sequence, before.sequence + 1);
// drive 收到 Stop 并返回后
assert_eq!(cancel_one(&tx, a).await.unwrap_err(), "无法取消传输");
```

- [ ] **Step 3: 补充答复竞争。** 在 `receive.rs` 复用 `late_prepare_case`，给 `late_prepare` 加 `TransferSide::Sender` 的 `CancelReason::User` 和 `Shutdown` 两轮，期望 `RecordState::Cancelled { by: CancelBy::Peer, reason }`。保留重复提交和目录为空的断言，补 `assert_eq!(late_result.unwrap_err(), "请求已失效")` 和 `assert!(snapshot.records[0].pending.is_none())`。
- [ ] **Step 4: 验红。** `cargo test --locked -p local-first transfer::` 应因缺少 `can_cancel`、`cancel_one` 和取消回调而编译失败。
- [ ] **Step 5: 实现资格与队列。** 在 `records.rs` 按表匹配方向和状态。给 `queue.rs` 的 `drive<Fut, C>` 保留原六个参数，末尾追加 `cancel: impl Fn(Uuid) -> C`，`C: Future<Output = bool> + Send + 'static`。同步更新队列、接收及已有重发测试的调用处，无取消的用 `|_| std::future::ready(false)`。处理 `Job::Cancel` 时短锁查 ID 并校验，失效直接回 false。释放锁后创建 future，放进本次 `drive` 的 `tokio::task::JoinSet<()>`，任务只等回执并回送布尔值。每次加入前用 `try_join_next` 回收已结束任务，循环退出后用 `join_next` 收完余项。Core 单笔收尾最多 1 秒，避免多笔串行堵住事件和答复。
- [ ] **Step 6: 接入命令和生命周期。** 在 `transfer.rs` 将服务只在驱动任务内包成 `Arc<TransferService>`，提交继续借用服务，取消闭包克隆一次 Arc 交给 `async move { service.cancel(id).await }`。驱动结束后用 `Arc::into_inner` 取回唯一服务，保持 `Inbox` 存活至 `shutdown().await` 后，再按原流程等 `Cleanups`。保留 `on_run_event` 先停止发现的顺序，退出不批量发用户取消。实现 `cancel_one` 发送 Job 并等 oneshot，true 返回 `Ok(())`，false 报「该记录无法取消」，通道关闭报「无法取消传输」。命令调用该函数并在 `main.rs` 注册。沿用 `Job::Event` 的 `inbox.release`、`apply` 和发布路径，命令本身不写记录或删文件。
- [ ] **Step 7: 验绿。** 重跑 Step 4 及 `cargo test --locked -p local-first-core --lib transfer::single_tests::`，预期 0 failed，确认新增测试、`early_cancel`、`cancel_in_flight`、`shutdown_active` 均执行。
- [ ] **Step 8: 更新传输 README。** 写明逐笔命令、资格与错误、最终状态来自事件、退出通知和未发布文件的清理边界。
- [ ] **Step 9: 提交命令与测试。**

```powershell
git add -- apps/desktop/src-tauri/src/main.rs apps/desktop/src-tauri/src/transfer.rs apps/desktop/src-tauri/src/transfer/records.rs apps/desktop/src-tauri/src/transfer/queue.rs apps/desktop/src-tauri/src/transfer/receive.rs docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 按传输 ID 取消进行中的收发并保留 Core 终态"
```

### Task 2: 用独立 Core 对端验收撤回、在途取消与正常退出

**Files:**
- Create/Test: `crates/core/src/discovery/loopback_tests/cancel_peer.rs`
- Modify/Test: `crates/core/src/discovery/loopback_tests.rs`、`apps/desktop/tests/discovery-sync.mjs`
- Modify: `docs/data-transfer/README.md`

**Interfaces:**
- Consumes: Task 1 命令、`TransferService::send_candidates(&self, target_id: &str, candidates: Vec<SocketAddrV4>, items: Vec<OutgoingItem>) -> io::Result<Uuid>`（async）、`Incoming::accept(self, items: Vec<IncomingItem>) -> bool`、`withDiscoveryFixture(peerExe, verify, options)`、`peer.send(command)`、`peer.waitFor(tag, timeout)`、`readReceiveDialog(cdp)`。
- Produces: `node $sync $peer --cancel [debug-exe|release]`（默认 `debug-exe`）。`async function assertCancel(fixture, scenario)` 调用 `startSend(fixture, hold): Promise<string>`、`startReceive(fixture, accept): Promise<string>` 取得传输 ID，`assertDownloads(downloads, published): Promise<void>` 检查完整目录。A 为真实桌面，B 为 `peer_child`。

- [ ] **Step 1: 限定共用 CDP 入口。** `attach` 如已有 T04、T06 或 T08 的等价校验则复用。等调试端口监听，用 `ownedProcesses`、`isDesktopProcess` 确认本轮进程树内唯一桌面并赋给 `app.desktop`，用 `assertDesktopAndLoopback`、`assertCdpListener` 核对回环监听和 WebView2 归属。只连唯一匹配来源的 page（Debug/dev 用 `devUrl`，Release 用 `releaseOrigin`），核对 WebSocket 主机、端口、目标 ID，首个只读操作断言 `assert.equal(await cdp.evaluate("location.origin"), expectedOrigin)`。不匹配即断开并报错，保留原期限、`inspect` 和清理。
- [ ] **Step 2: 写验收入口与起点。** 在 `main` 的参数校验、usage 和分支接入 `--cancel`。每个场景独立调用 `withDiscoveryFixture(peerExe, f => assertCancel(f, scenario), { acceptance: variant ?? "debug-exe", pick: "cancel-transfer", receive: true })`。新增 pick 值让启动方在 profile 写 `发送.bin`，内容 `Buffer.alloc(65536, 7)`，仅把单路径 JSON 数组交给 `LOCAL_FIRST_TEST_PICK_FILES`。沿用隔离身份、回环 UDP、下载目录、旧文件及 finally。B 发令用 `peer.send`，下表输出均带现有 `DISCOVERY_TEST ` 前缀，等消息用 `peer.waitFor(tag, 22_000)`，DOM、快照和文件用 `until`。

| 指令 | 条件与可观测结果 |
| --- | --- |
| `CANCEL_LISTEN` | B 开始监听和发现，输出 `LISTENING <端口>`。核对 `transferPortOf(peer.child.pid)` 并填 `listenPorts.set(instanceId, port)`。等 `peerFound`、公告和 `readSnapshot(cdp)` 按完整 ID 双向互见 |
| A 点 `.radar-header .send-button` | B 保持答复句柄，输出 `CANCEL_PENDING <id>`。A 的同 ID 成为 send/waiting。此为 `startSend(fixture, false)` |
| `CANCEL_HOLD <id>` | B 接收并阻塞写入，输出 `CANCEL_BLOCKED <id>`。A 为 sending 且字节均为 `"65536"`。这是 `startSend(fixture, true)` 的附加步骤 |
| `CANCEL_OFFER` | B 主动发送并输出 `CANCEL_SENT <id>`。A 该 ID 出现 pending 和确认框。此为 `startReceive(fixture, false)` |
| A 点确认框「接收」 | 等 A 的 receiving、`完成.bin` 内容为 `done`、本笔 `.<id>-1-*.lfpart` 用 `readFile` 读得 65,536 字节，第二项未发布。此为 `startReceive(fixture, true)` 的附加步骤 |
| `CANCEL_USER <id>` | B 执行 `assert!(transfer.cancel(id).await)`。每笔收到 Core 取消终态时输出 `CANCEL_END <JSON>`，字段 id 为传输 UUID，by 按实际角色取 sender/receiver，reason 取 user/shutdown |
| `CANCEL_SHUTDOWN` | B 先停发现再关传输，输出终态后输出 `CANCEL_STOPPED`，等 Node 读完再用 `STOP` 结束进程 |

- [ ] **Step 3: 写等待撤回场景 `withdraw`。** 连续两次 `startReceive(fixture, false)`，每次等登记，取 `[head, next]`。对未知 ID、入站 waiting 和稍后已撤回的 ID 分别核对拒绝与快照不变。B 依次撤回队首和次笔，每次核对 Step 4 的双方终态。首笔撤回后检查队首切换，再次撤回后检查窗口关闭。

```js
// before、after 为每次越界调用紧邻的 transfer_snapshot
assert.equal(await cdp.evaluate(`window.__TAURI_INTERNALS__.invoke("transfer_cancel",
  {transferId:${JSON.stringify(id)}}).catch(String)`), "该记录无法取消");
assert.deepEqual(after, before);
await assert.rejects(respond(cdp, head.transferId, [])); // 撤回后迟到的答复
assert.deepEqual(pending.map(r => [r.transferId, r.pending.expiresAt]), [[next.transferId, next.pending.expiresAt]]);
assert.deepEqual([dialog.dialogCount, dialog.queueHint], [1, undefined]);
assert.deepEqual([lastDialog.dialogCount, toast, rowText], [0, undefined, "对方已取消"]);
```

- [ ] **Step 4: 写在途与退出场景。** 每行用 Step 2 的 true 起点。在 B 的 `CANCEL_END` 取真实角色与原因，A 取同 ID 的快照和 `.device-row .row-status`。并发终态按 ID 建表，断言数量和唯一性，允许任意到达顺序。B 没有页面，文案由 A 互换角色和既有 `sendLabels`、`receiveLabels` 测试核对。

| scenario | 在途方向与触发 | B 终态 by/reason | A 观察 |
| --- | --- | --- | --- |
| `peer-send` | B→A，B 执行 `CANCEL_USER <id>` | sender/user | peer/user，对方已取消 |
| `peer-receive` | A→B，B 执行 `CANCEL_USER <id>` | receiver/user | peer/user，对方已取消 |
| `peer-exit` | B→A，B 执行 `CANCEL_SHUTDOWN` | sender/shutdown | peer/shutdown，对方已退出 |
| `desktop-exit` | A→B 和 B→A 同时在途，正常关闭 A | 各为 sender/shutdown、receiver/shutdown | A 退出码 0，下载清理完成 |

`peer-exit` 等 B 的 goodbye、设备行移除、快照保留终态和 `CANCEL_STOPPED`。用 `stopProcess` 发送 `STOP`，再用 `fixture.startPeer()` 等 WAITING，发 GO，同一设备 ID、新实例重新上线后检查文案。不要要求离线设备继续占行。`desktop-exit` 先断开 CDP，再通过 `updateOwnedProcesses([app.desktop], "close")` 正常关窗，等 `app.exit`、A 的 goodbye 及监听释放，不能以强杀代替退出。

```js
assert.deepEqual(end, {id, by: side, reason}); // withdraw 两笔均为 sender/user
// A 仍在运行时，withdraw 仅最后一笔核对行文案
assert.deepEqual(record.state, {kind:"cancelled", by:"peer", reason});
assert.equal("pending" in record, false);
assert.equal(rowText, reason === "shutdown" ? "对方已退出" : "对方已取消");
// desktop-exit
assert.equal(app.exit.code, 0);
assert.deepEqual(await ipv4ListenersFor(desktopPid), []);
```

- [ ] **Step 5: 写文件验收。** 每个场景在删除 profile 之前调用 `assertDownloads`。仅 A 已接收第一项时令 `published=true`，在途清理用 `until` 限时等目录精确匹配，退出后直接检查。不要在检查前代删文件。

```js
const expected = new Map([["样本.bin", "old0"], ["样本 (1).bin", "old1"]]);
if (published) expected.set("完成.bin", "done");
assert.deepEqual((await readdir(downloads)).sort(), [...expected.keys()].sort());
for (const [name, text] of expected)
  assert.deepEqual(await readFile(join(downloads, name)), Buffer.from(text));
```

- [ ] **Step 6: 验红。** 重建 Debug，保持外部 Vite，运行 `node $sync $peer --cancel`，旧 B 因 `unexpected child command: CANCEL_LISTEN` 退出，不能出现通过标记。
- [ ] **Step 7: 实现独立测试对端。** 在 `loopback_tests.rs` 声明 `mod cancel_peer;`，`peer_child` 持有 `Option<cancel_peer::CancelPeer>`。新模块的 `pub(super) struct CancelPeer` 提供 `pub(super) fn start(identity: &DeviceIdentity, discovery: &mut DiscoveryService, udp: u16) -> Self`、`pub(super) fn step(&mut self, command: &str, discovery: &DiscoveryService)`、`pub(super) fn shutdown(self)`。参照 `DesktopReceiver::start` 监听回环端口 0 并公告实际端口。用专属线程持续运行当前线程 Tokio 的 `rt.block_on(stop_rx)`，主线程用克隆的 Handle 执行命令，单次限时 20 秒，避免同步 stdin 停掉心跳。事件回调把 Incoming 送入通道保活，按表报告真实 ID、角色和原因。进度与非终态允许穿插，不依赖 Core 的 Sending 字段形状，其他终态报 FAILED。
- [ ] **Step 8: 控制数据流与回收。** `CANCEL_HOLD` 从通道取请求并核对 ID、对方身份与单文件清单。用 `duplex(1)` 写端接收，读出一个 7 后保留读端。仅一帧数据，避免多一帧占满预读导致取消帧无法到达。`CANCEL_OFFER` 从发现取得唯一目标与候选，发送 `完成.bin`（`b"done"`）和 `未完.bin`（声明 65,537 字节）。第二项用 `duplex(65_536)` 预写 65,536 个 7，保持写端打开且永不补末字节。各笔管端和未答复句柄保持到终态。`CANCEL_SHUTDOWN`、STOP 和 EOF 均只关一次，先 `discovery.stop()`，再等 `transfer.shutdown()`，最后发 stop 信号并 join 线程。原 LISTEN 和 OFFER 系列命令保持原行为。
- [ ] **Step 9: 验绿。** 重建 Debug，运行 `node $sync $peer --cancel`，五个场景及清理全部通过才输出 `T07 desktop cancel passed (debug-exe)`。`cargo test --locked -p local-first-core --lib discovery::` 应为 0 failed。
- [ ] **Step 10: 记录实测范围。** 在传输 README 写明独立对端、命令、退出与文件验证结论，仅列实际跑过的模式。
- [ ] **Step 11: 提交对端与退出验收。**

```powershell
git add -- crates/core/src/discovery/loopback_tests.rs crates/core/src/discovery/loopback_tests/cancel_peer.rs apps/desktop/tests/discovery-sync.mjs docs/data-transfer/README.md
git diff --cached --check
git commit -m "test: 用独立 Core 对端验证撤回、取消和退出清理"
```

### Task 3: 侧栏一次取消目标设备的全部相关收发

**Files:**
- Modify: `apps/desktop/src/transfer.ts`、`apps/desktop/src/device-list.tsx`、`apps/desktop/src/index.css`
- Test: `apps/desktop/tests/transfer.test.mjs`、`apps/desktop/tests/discovery-sync.mjs`
- Modify: `README.md`、`docs/init_design.md`、`docs/data-transfer/README.md`、`docs/device-discovery/README.md`

**Interfaces:**
- Consumes: Task 1 的 `invoke<void>("transfer_cancel", { transferId })`、`transferStatus(record: TransferRecord): string | undefined`、`DeviceList({ records }: { records: readonly TransferRecord[] })`、Task 2 的场景起点与目录检查。
- Produces: `transfer.ts` 导出 `canCancel(record: TransferRecord): boolean`、`type CancelAction = { ids: string[], label: "取消发送" | "取消接收" | "取消收发" }`、`cancelActionsByPeer(records: readonly TransferRecord[]): Map<string, CancelAction>`、`cancelTransfer(transferId: string): Promise<void>`、`cancelTransfers(ids: readonly string[]): Promise<string[]>`（按输入顺序返回错误）。单笔供 T10，分组和整组执行供 T09。

- [ ] **Step 1: 写资格与分组测试。** `cancelScopeByDevice` 从 `snapshot(1, "42").records[0]` 派生记录，遍历 Task 1 资格表。A、B 完整 ID 不同、前四位和显示名相同。A 依次有 connecting、waiting、sending（100%）、receiving、入站 waiting、一笔已取消和最新已完成。B 只有 receiving。

```js
assert.equal(canCancel(record), allowed);
assert.deepEqual(cancelActionsByPeer(records), new Map([
  [a, {ids:["connect","wait","send","receive"], label:"取消收发"}],
  [b, {ids:["other"], label:"取消接收"}],
]));
assert.deepEqual(cancelActionsByPeer(records.slice(0, 3)).get(a),
  {ids:["connect","wait","send"], label:"取消发送"});
assert.equal(cancelActionsByPeer(records.slice(4)).has(a), false);
```

- [ ] **Step 2: 写并发和迟到事件测试。** `cancelBatchIsBounded` 沿用 `pickOnlyUsesDeviceId` 的 invoke 替身并在 finally 恢复。第一笔返回待释放的 Promise，第二笔拒绝「该记录无法取消」，第三笔成功。另在 `cancelTerminalWins` 把 `snapshot(2, "42")` 的状态换成 peer/user 取消，验证旧快照和更大进度都不能覆盖。保留 `sendLabels`、`receiveLabels` 中三种取消与 IO 断线的精确文案。

```js
const ids = ["one", "two", "three"];
const result = cancelTransfers(ids);
ids.push("late");
assert.deepEqual(calls, ["one", "two", "three"].map(transferId => ["transfer_cancel", {transferId}]));
release();
assert.deepEqual(await result, ["该记录无法取消"]);
assert.equal(calls.length, 3);
// cancelTerminalWins
assert.equal(mergeTransfer(ended, progress("99")), ended);
assert.equal(mergeTransfer(ended, snapshot(1, "50")), ended);
assert.equal(transferStatus(ended.records[0]), "对方已取消");
```

- [ ] **Step 3: 写侧栏验收。** 在 `--cancel` 增加下表四个独立场景。按 `assertSend` 注入 `installProbe` 并 reload 后再启动 B。顶层 `cancels` 只记录 `transfer_cancel` 的请求参数，保持 `probe.transfer` 原形。在 `send-wait` 用探针 `holdNextCancel()` 暂扣转发前的第一笔，连续两次 `.click()`，等禁用且只记录一笔后 `releaseCancel()`。其余场景只点一次。检查前后选择不变，单笔用 `assertSelection(cdp, 0)`。仅 `receive-live`、`both` 的 `published` 为 true。

| scenario | 点击前的起点 | title 与 aria-label | B 的 CANCEL_END.by |
| --- | --- | --- | --- |
| `send-wait` | `startSend(fixture, false)` | 取消发送 | sender |
| `send-live` | `startSend(fixture, true)` | 取消发送 | sender |
| `receive-live` | `startReceive(fixture, true)` | 取消接收 | receiver |
| `both` | 先 `startSend(fixture, true)` 再 `startReceive(fixture, true)` | 取消收发 | 分别为 sender、receiver |

用 `button.row-action[data-act=cancel]` 精确定位，点击前读出 `button` 属性。点击后立即用 `until` 捕捉 A 的「已取消」，再核对下列断言和 Task 2 目录。重复直接调用同一 ID 应得到「该记录无法取消」。在 `withdraw` 的等待中确认无此按钮。

```js
assert.deepEqual([button.title, button.ariaLabel, button.disabled], [label, label, false]);
assert.deepEqual((await readProbe(cdp)).cancels.map(c => c.transferId).sort(), [...ids].sort());
assert.deepEqual([rowText, cancelButtonCount], ["已取消", 0]);
for (const [id, by] of expectedRoles) {
  assert.deepEqual(ends.get(id), {id, by, reason:"user"});
  assert.deepEqual(records.find(r => r.transferId === id).state, {kind:"cancelled", by:"local", reason:"user"});
}
```

- [ ] **Step 4: 验红。** `node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 缺少新导出。保持外部 Vite，`node $sync $peer --cancel` 在 `send-wait` 找不到取消按钮。
- [ ] **Step 5: 实现分组与调用。** `transfer.ts` 按资格表遍历一次，以 `peer.deviceId` 分组，保留登记顺序，有两个方向即用「取消收发」。`cancelTransfer` 只传单个 ID，`cancelTransfers` 对点击时的 ID 使用 `Promise.allSettled(ids.map(cancelTransfer))`，每笔一次，收集拒绝的 `String(reason)`。沿用订阅和 `cancelledLabel`，不补读快照、不推测终态。
- [ ] **Step 6: 接入操作。** 在 `DeviceList` 从全部记录计算分组，保留原状态展示或已接入的 T05 汇总。该设备有目标时，在 `li` 内与 `PeerButton` 并列渲染原生 `button.row-action`，`type="button"`、`data-act="cancel"`，title 和 aria-label 取分组文案。保留重发按钮独立条件。用 `async function handleCancel(deviceId: string, ids: readonly string[]): Promise<void>` 按设备用 ref 防重入、state 禁用，finally 解除。竞争失效的「该记录无法取消」由实际终态解释，其他错误在现有 `.send-error[role=alert]` 展示一次。避免调用 `togglePeer` 或切页。
- [ ] **Step 7: 校验外观和计数。** 在 `index.css` 复用或补齐右侧操作位，按钮 24×24 px、圆角 6px、原型 14px 的 × 图标与可见焦点框。`.device-row` 可收缩，窄屏操作并存时允许换行。将 `inspectUi`、`watchEmptyDeviceDom` 的侧栏选择器收窄至 `li > button.device-row`。在 `send-wait` 复用 `assertSendErrorLayout` 的 CDP 尺寸与主题切换方式，320×400 和 800×540、明暗两色下各断言 `assert.equal((await readUi(cdp)).rows.length, 1)`、`assert.ok(visible && !overlap && !overflow)`，分别以按钮可见、与设备名边界不相交、列表无水平溢出判定，最后恢复尺寸和主题。
- [ ] **Step 8: 验绿和质量检查。** 逐条执行，预期测试无失败，各构建和检查退出 0，Core 依赖过滤无输出。

```powershell
node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs
pnpm build
pnpm format:check
pnpm lint
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all | Select-String 'tauri'
```

- [ ] **Step 9: 复验 Debug。** 重建 Debug，外部 Vite 就绪后依次执行。九个取消场景清理后才输出 `T07 desktop cancel passed (debug-exe)`。随后应依次看到 T01 传输、T02 发送、T03 接收（含 60 秒超时）、发现同步、重试、恢复和离线生命周期的 passed。若 45679 已被占用，等待释放后单独复跑 `--transfer`。

```powershell
node $sync $peer --cancel
node $sync $peer --transfer
node $sync $peer --send
node $sync $peer --receive
node $sync $peer
node $sync $peer --retry
node $sync $peer --recovery
node $sync $peer --acceptance debug-exe
```

- [ ] **Step 10: 复验开发和 Release。** 仅按已核验的进程树关闭自己启动的外部 Vite，确认 15677 空闲。保留 `LOCAL_FIRST_TEST_DEV_PORT`，清除 Debug 覆盖，等开发验收回收进程后构建。预期分别输出 `T07 Windows offline lifecycle passed (dev)`、构建成功、`T07 Windows offline lifecycle passed (release)`、`T07 desktop cancel passed (release)`，Release 无 Vite。

```powershell
Remove-Item -LiteralPath Env:TAURI_CONFIG -ErrorAction SilentlyContinue
node $sync $peer --acceptance dev
pnpm tauri build --no-bundle
node $sync $peer --acceptance release
node $sync $peer --cancel release
```

- [ ] **Step 11: 同步已有说明。** 根 README 和 `docs/init_design.md` 的当前能力补充侧栏取消。传输 README 说明作用范围、等待撤回、三种结果与实际验证边界，区分 Debug/Release 取消和开发生命周期，未验项明确标记。发现 README 的脚本说明链接至传输 README 的验证范围。保留其他任务内容，协议和路线图不变。
- [ ] **Step 12: 提交交互、验收与说明。**

```powershell
git add -- apps/desktop/src/transfer.ts apps/desktop/src/device-list.tsx apps/desktop/src/index.css apps/desktop/tests/transfer.test.mjs apps/desktop/tests/discovery-sync.mjs
git add -- README.md docs/init_design.md docs/data-transfer/README.md docs/device-discovery/README.md
git diff --cached --check
git commit -m "feat: 从侧栏取消同一设备的全部进行中收发"
```
