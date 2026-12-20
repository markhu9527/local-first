# T08 重新发送 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用户在侧栏点一次「重新发送」，即可向原设备逐笔重发所有符合条件的文件批次，无法发起的保留原记录并提示原因。

**Architecture:** Rust 仅在单消费者队列内按传输 ID 保存原路径，命令在队列外重新打开整批文件、查询最新候选。队列在提交前复核旧 ID，Core 返回新 ID 后一次替换记录并推送快照。React 按完整设备 ID 分组，逐笔调用同一个命令。

**Tech Stack:** Rust 2024、local-first-core、Tokio、Tauri 2、React 19、TypeScript、Node.js 22.22.2、Windows WebView2。

**Spec:** [T08](file-transfer-tasks.md#t08-重新发送) · [设备上的进度](../specs/file-transfer-design.md#设备上的进度) · [状态文案](../specs/file-transfer-design.md#状态文案) · [发送流程](../specs/file-transfer-design.md#发送流程) · [页面接口](../specs/file-transfer-design.md#页面接口) · [原型](../specs/file-transfer-prototype.html) · [Windows 基线](../../init_design.md#windows-验收)

## Global Constraints

- 仅依赖 [T02](file-transfer-t02.md)。保留 T06 调用的 `send_paths` 签名、当前 T03 的入站队列、确认框及验收。设备状态仍显示最近一笔，汇总、取消、右键菜单、传输面板分别留给 T05、T07、T09、T10。
- 仅文件，整笔从头重发，无二次选取、断点续传或持久化。复用文件名 1 至 255 字节、单帧 1 MiB、64 KiB 分块、进度间隔至少 250 毫秒的现有检查和传输流程。无新依赖、权限或协议变化。
- 页面只传 `{ transferId }`。路径、文件内容、候选地址不进入 IPC、快照、DOM 事件或错误。保留 `transfers-changed` 递增序号、`transfer-progress` 增量和十进制字符串字节数。
- Rust 与页面按下表判断，Rust 做最终校验。按[状态文案](../specs/file-transfer-design.md#状态文案)下方列举的情形，排除未列出的 `rejected(invalid)`，双方取消按 `cancelled` 处理。
- 按任务单独提交，只暂存本项改动，核对 `git diff --cached`，保留并行改动。总清单由协调者维护。

| 方向 | 状态 | `allowed` |
| --- | --- | --- |
| `send` | `rejected` 的 `declined`、`timeout`、`busy`，全部 `failed` 和 `cancelled`（含 `peer/shutdown`） | `true` |
| `send` | `rejected(invalid)`、`connecting`、`waiting`、`sending`、`receiving`、`completed` | `false` |
| `receive` | 全部 | `false` |

## Review Focus

1. 多文件中一个被删、改名或换成目录时整笔不发，原路径恢复后仍能重发（Task 1、2）。
2. 原文件内容和大小改变、设备重新公告不同端口时，使用当前内容、大小及同一设备的新候选（Task 1）。
3. 双击、并发提交同一旧 ID 或旧事件晚到，不产生重复发送或覆盖新记录（Task 1、2）。
4. 同名设备、入站拒绝、已送达与多笔失败并存时，只重发目标设备符合条件的发送，一笔出错不漏掉后续项（Task 1、2）。
5. 无候选、清单超限或 Core 入队失败时保留旧记录、序号与路径，刷新页面后仍可操作且看不到本机目录（Task 1、2）。

---

## 文件分工与 Windows 验收环境

`transfer/records.rs` 定义资格，`transfer/send.rs` 共用预检，`transfer/queue.rs` 管路径与原子替换，`transfer.rs` 和 `main.rs` 接入命令。`transfer.ts` 负责分组与 IPC，`device-list.tsx` 和 `index.css` 提供侧栏操作。扩展现有 Rust 模块测试、`transfer.test.mjs` 和 `discovery-sync.mjs`，沿用独立 Core 对端。

仓库根目录使用独立 PowerShell 进程。首次运行 `pnpm install --frozen-lockfile`。按[端口说明](../../device-discovery/README.md#验证范围)，本机排除 1420，以下环境变量仅在验收进程中设置，不改默认端口、WinNAT 或系统设置。每次“重建 Debug”运行整段，预期两个构建退出 0，取得本轮 Core 测试程序。

```powershell
$env:LOCAL_FIRST_TEST_DEV_PORT = '15674'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15674"}}'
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

Debug 验收另开独立进程运行 `pnpm --dir apps/desktop dev --port 15674`，记录进程树，确认由它监听 `127.0.0.1:15674`。端口被占用时不接管。仅使用自己启动且校验 PID 和目标的 WebView2 CDP、精确控件接口或进程内测试。禁止全局键鼠输入（含 SendKeys、SendInput、模拟粘贴）、剪贴板、抢焦点或向其他窗口输入。无法安全核验的原生项记录未验。

### Task 1: 在 Rust 侧按原路径重发并原子替换记录

**Files:**
- Modify/Test: `apps/desktop/src-tauri/src/transfer/records.rs`、`apps/desktop/src-tauri/src/transfer/send.rs`、`apps/desktop/src-tauri/src/transfer/queue.rs`
- Modify: `apps/desktop/src-tauri/src/transfer.rs`、`apps/desktop/src-tauri/src/main.rs`、`docs/data-transfer/README.md`

**Interfaces:**
- Consumes: `DiscoveryState::transfer_target(&self, device_id: &str) -> (Option<DeviceInfo>, Vec<SocketAddrV4>)`、`async fn enqueue(service: &TransferService, batch: Batch) -> Result<Uuid, String>`、`TransferSnapshot::apply(&mut self, event: TransferEvent) -> Option<Update>` 与 `changed(&mut self) -> Update`。
- Preserves: `pub(crate) async fn send_paths(&self, discovery: &DiscoveryState, device_id: &str, paths: Vec<PathBuf>) -> Result<Uuid, String>` 和 `drive(rx, snapshot, submit, publish, inbox, attention)`。
- Produces: `#[tauri::command]` 的 `pub(crate) async fn transfer_retry(state: State<'_, TransferRuntime>, discovery: State<'_, DiscoveryState>, transfer_id: Uuid) -> Result<Uuid, String>`。返回新 ID，未知、过期、无路径或不符合条件统一报「该记录无法重新发送」。

- [ ] **Step 1: 写资格表测试。** 在 `records.rs` 的 `retry_scope` 用 `sending_snapshot()` 的记录遍历 Global Constraints 中的状态，覆盖四种拒绝、本端取消、对方取消及退出、现有全部 `FailReason`、四种进行态和完成。每行断言如下，`allowed` 直接取表中布尔值。

```rust
record.state = state;
record.direction = Direction::Send;
assert_eq!(record.can_retry(), allowed);
record.direction = Direction::Receive;
assert!(!record.can_retry());
```

- [ ] **Step 2: 写重新打开与回滚测试。** 在 `queue.rs` 的 `retry_keeps_source_on_error` 用 `tokio::join!` 并行运行 `drive` 和最终发 `Job::Stop` 的测试调用方，沿用 `Inbox::default()`、空提醒、超时及 `try_lock` 断言。用 `tempfile` 创建 `私有目录/样本.bin`（`b"old"`）与 `空.txt`，按 Step 6 的 `start_paths` 首发，模拟成功后送 `Rejected(Declined)`。用 Step 5 的 `retry_source` 等队列处理完，存下快照 `before`。逐轮改名第二项、原处建目录、还原但候选为空、模拟提交返回清单超限和普通错误。每轮用取得的原路径和 `Some(old)` 调 `start_paths`。

```rust
let expected = ["无法读取「空.txt」", "暂不支持发送文件夹", "对方不在线，或对方版本不支持接收",
                "文件太多，请分批发送", "无法开始发送"];
assert_eq!(result.unwrap_err(), expected[i]);
assert_eq!(retry_submits, [0, 0, 0, 1, 2][i]);
assert_eq!(*snapshot.lock().unwrap(), before);
assert_eq!(retry_source(&tx, old).await.unwrap(), (peer().device_id, paths.clone()));
assert!(!serde_json::to_string(&before).unwrap().contains("私有目录"));
```

- [ ] **Step 3: 写替换与并发测试。** `queue.rs` 的 `retry_replaces_once` 沿用上述首发，在它之后登记无关记录 `other`，再取 `before`。两次取得同一旧 ID 的来源后，把样本改为 `b"fresh!"`，模拟同设备端口从 9 变 10，按两份来源连续提交。模拟 `submit` 用 `AsyncReadExt::read_to_end` 读新数据，返回 `Ok(new)` 前排入新 ID 的 `Waiting` 及旧 ID 的完成和进度。`updates` 仅收集这两次重发期间发布的 `json!(update)`，`first` 为首帧。

```rust
assert_eq!((batch.candidates[0].port(), batch.items[0].size), (10, 6));
assert_eq!(bytes.as_slice(), b"fresh!");
assert_eq!(retry_submits, 1);
assert_ne!(new, old);
assert_eq!(second.unwrap_err(), "该记录无法重新发送");
assert_eq!(first["sequence"], before.sequence + 1);
assert_eq!(first["records"].as_array().unwrap().len(), 2);
assert_eq!(first["records"][0], json!(other));
let r = &first["records"][1];
assert_eq!(r["transferId"], json!(new));
assert_eq!(r["state"]["kind"], "connecting");
assert_eq!(r["transferredBytes"], "0");
assert_eq!(r["totalBytes"], "6");
assert!(r["acceptedCount"].is_null() && r.get("pending").is_none());
assert_eq!(updates[1]["records"][1]["state"]["kind"], "waiting");
assert_eq!(updates.len(), 2);
assert!(!serde_json::to_string(&updates).unwrap().contains("私有目录"));
```

再断言 `assert!(retry_source(&tx, old).await.is_err())`，新 ID 等待中同样拒绝。给新 ID 送 `Failed(Failure::PeerStorage)` 后断言 `assert_eq!(retry_source(&tx, new).await.unwrap().1, paths)`。测试调用方最后发送 `Job::Stop`。

- [ ] **Step 4: 验红。** `cargo test --locked -p local-first transfer::` 应报缺少 `can_retry`、`retry_source` 和 `start_paths`。
- [ ] **Step 5: 增加来源查询。** `records.rs` 实现 `TransferRecord::can_retry(&self) -> bool`（`pub(super)`）。在 `queue.rs` 的 `drive` 内维护 `HashMap<Uuid, Vec<PathBuf>>`，不扩充快照。新增 `Job::RetrySource(Uuid, oneshot::Sender<Option<(String, Vec<PathBuf>)>>)`，核对记录资格后返回原完整设备 ID 和路径副本，保留原值。`transfer.rs` 实现 `async fn retry_source(jobs: &mpsc::UnboundedSender<Job>, id: Uuid) -> Result<(String, Vec<PathBuf>), String>`，空值用接口错误，通道断开报「无法开始发送」。
- [ ] **Step 6: 共用发送前检查。** `send.rs` 的 `prepare` 改为 `pub(super) async fn prepare(paths: &[PathBuf], lookup: impl FnOnce() -> (Option<DeviceInfo>, Vec<SocketAddrV4>)) -> Result<Batch, String>`，相应调整测试调用。`transfer.rs` 从 `send_paths` 提取 `async fn start_paths(jobs: &mpsc::UnboundedSender<Job>, paths: Vec<PathBuf>, replaces: Option<Uuid>, lookup: impl FnOnce() -> (Option<DeviceInfo>, Vec<SocketAddrV4>)) -> Result<Uuid, String>`。队列外调用 `prepare(&paths, lookup)`，重新打开每个文件并从句柄读取大小，最后查询候选。普通发送传 `None`。成功后移动路径进 `Job::Start { batch: Batch, paths: Vec<PathBuf>, replaces: Option<Uuid>, reply: oneshot::Sender<Result<Uuid, String>> }`，同步调整 `early_events` 和 `failed_enqueue`。
- [ ] **Step 7: 在队列内一次完成替换。** `queue.rs` 的 `Start` 若带旧 ID，在 `submit` 前复核旧记录仍可重发、设备 ID 和保存路径均相同，否则回复接口错误。单消费者保证复核与提交间没有其他写入。不要持锁等待或发布。提交失败原样回错，不改路径、记录和序号。成功才移除旧 ID 及路径，以新 ID 保存整批路径，持同一把快照锁移除旧记录并在末尾追加全新 `Connecting` 记录，时间重取、累计归零、`accepted_count` 和 `pending` 为空，只调用一次 `changed()`，发布后回复。后续终态归新 ID，若再次失败可用新 ID 重发。
- [ ] **Step 8: 回收路径。** `Job::Event` 保留入站 `inbox.release` 与原 `apply` 流程。仅在 `apply` 实际接受完成或不可重发的拒绝时删除对应路径，忽略迟到事件。队列退出释放余项。
- [ ] **Step 9: 接入 IPC。** `transfer.rs` 实现接口中的 `transfer_retry`，先 `retry_source`，再用 `Some(transfer_id)` 和 `|| discovery.transfer_target(&device_id)` 调 `start_paths`，不调用选择框。在 `main.rs` 追加 `transfer::transfer_retry` 并保留现有注册。
- [ ] **Step 10: 验绿。** 重跑 Step 4，新增三项及原发送、接收测试全部通过，`cargo clippy --locked -p local-first --all-targets` 无新增警告。
- [ ] **Step 11: 更新现有传输说明。** 在 `docs/data-transfer/README.md` 发送流程旁写明命令参数、资格、路径仅本次运行保留、复查与替换时机，区分重新发起失败和入队后再次失败。
- [ ] **Step 12: 提交命令和测试。**

```powershell
git add -- apps/desktop/src-tauri/src/main.rs apps/desktop/src-tauri/src/transfer.rs apps/desktop/src-tauri/src/transfer/records.rs apps/desktop/src-tauri/src/transfer/send.rs apps/desktop/src-tauri/src/transfer/queue.rs docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 按原路径重新发送并在入队成功后替换记录"
```

### Task 2: 侧栏按设备重发全部符合条件的发送

**Files:**
- Modify: `apps/desktop/src/transfer.ts`、`apps/desktop/src/device-list.tsx`、`apps/desktop/src/index.css`
- Test: `apps/desktop/tests/transfer.test.mjs`、`apps/desktop/tests/discovery-sync.mjs`
- Modify: `docs/data-transfer/README.md`、`README.md`、`docs/init_design.md`、`docs/device-discovery/README.md`

**Interfaces:**
- Consumes: Task 1 的 `invoke<string>("transfer_retry", { transferId })`、`latestByPeer(records: readonly TransferRecord[]): Map<string, TransferRecord>`、`withDiscoveryFixture(peerExe, verify, { pick: "files" })` 与现有 [DesktopReceiver](../../../crates/core/src/discovery/loopback_tests/transfer_process.rs)。
- Produces: `transfer.ts` 导出 `canRetry(record: TransferRecord): boolean`、`retryIdsByPeer(records: readonly TransferRecord[]): Map<string, string[]>`、`retryTransfer(transferId: string): Promise<string>`、`retryTransfers(ids: readonly string[]): Promise<string[]>`（按顺序返回错误信息）。`node $sync $peer --resend` 专测文件重发，`--retry` 仍测发现重试。

- [ ] **Step 1: 写分组和 IPC 测试。** 在 `transfer.test.mjs` 加 `retryScopeByDevice`，用 `snapshot(1, "42").records[0]` 构造 Task 1 的状态表。A 依次有被拒 `a1`、已取消 `a2`、失败 `a3`、接收拒绝、进行中和已送达，B 与 A 同名但 ID 不同，只有正忙 `b1`。另写 `retryContinuesAfterError`，沿用 `pickOnlyUsesDeviceId` 的 mock 和 `finally` 恢复，第一笔拒绝 Promise，后两笔返回新 ID。

```js
// retryScopeByDevice
assert.equal(canRetry({ ...r, state }), allowed);
assert.equal(canRetry({ ...r, direction: "receive", state }), false);
assert.deepEqual(retryIdsByPeer(records), new Map([[a, ["a1", "a2", "a3"]], [b, ["b1"]]]));
assert.equal(latestByPeer(records).get(a).state.kind, "completed");
// retryContinuesAfterError
assert.deepEqual(await retryTransfers(["a1", "a2", "a3"]), ["无法读取「空.txt」"]);
assert.deepEqual(calls, ["a1", "a2", "a3"].map(transferId => ["transfer_retry", { transferId }]));
```

- [ ] **Step 2: 限定验收实例。** `discovery-sync.mjs` 的 `attach` 与 T06 共用一处校验，已有则复用。连接前用 `ownedProcesses(app)`、`isDesktopProcess` 找出本轮进程树内唯一匹配路径的桌面 PID，填 `app.desktop`。用 `assertDesktopAndLoopback`、`assertCdpListener` 核实回环监听属于该实例的 WebView2。只选预期源（Debug/开发用 `devUrl`，Release 用 `releaseOrigin`）的唯一 `page`，核对 WebSocket 主机、端口和目标 ID。连接后先断言 `assert.equal(await cdp.evaluate("location.origin"), expectedOrigin)`。归属不符停止该场景，保留原期限、`inspect` 及清理。
- [ ] **Step 3: 扩展验收入口。** 在参数校验、usage 和 main 加 `--resend`，为 `"accepted"`、`"deleted"` 各启动一个独立夹具，调用 `async function assertResend(fixture, scenario)`。将 `pick: "files"` 的 `zeroPath` 仅传给 Node 侧 `verify`。在 `installProbe` 返回值顶层加 `resends` 和 `changes`，按 `sends` 形式记录重发参数、结果及业务错误，记录 `transfers-changed` 的 detail。沿用 `gates` 增加 `holdNextResend()`、`releaseResend()`，在请求转发前暂扣一次，保留原 `transfer` 对象形状和发现探针。
- [ ] **Step 4: 写拒绝与刷新验收。** 复用 `assertSend` 的探针注入、`reload` 和 `LISTEN` 流程。核对 `LISTENING` 与 `transferPortOf(peer.child.pid)`，填 `listenPorts.set(instanceId, peerPort)`。等双向发现后给 B 发 `NEXT`，A 对选中的 B 点击 `.send-button`，等 `PENDING` 再 `DECLINE`。用 `peer.waitFor(tag, 22_000)` 核对 `REJECTED`、`PENDING` 与首发返回的 `old` 一致。等侧栏「对方已拒绝」，读 `transfer_snapshot` 为 `before`，刷新并等按钮恢复，后续从新探针计数。点击已选设备取消选择，重发不得改变选择或弹选框。

```js
assert.deepEqual(before.records.map(r => [r.transferId, r.state]), [[old, {kind:"rejected", reason:"declined"}]]);
assert.deepEqual((await readProbe(cdp)).transfer.reads, [before]);
await assertSelection(cdp, undefined);
```

- [ ] **Step 5: 写删除后恢复验收。** 仅 `deleted` 分支在 Node 侧 `await rm(zeroPath)`，点击 `button.row-action[aria-label="重新发送"]`。不发 `NEXT`，等错误和按钮恢复，读快照 `afterError`，用 `await writeFile(zeroPath, Buffer.alloc(0))` 还原第二个文件，随后也走 Step 6。

```js
assert.equal((await readSendButton(cdp)).alert, "无法读取「空.txt」");
assert.deepEqual(afterError, before);
assert.deepEqual((await readProbe(cdp)).changes, []);
```

- [ ] **Step 6: 写成功替换验收。** 暂扣下一次重发，用 CDP 在该页连续调用两次重发按钮的 `.click()`，等 disabled，断言只新增一条请求。给 B 发 `NEXT`，释放请求，等 `PENDING` 得 `next`，再 `ACCEPT`、等 `RECEIVING`、`DRAIN`、等 `RECEIVED` 得 `received`。对端已逐项断言 `样本.bin` 65,539 字节及 `空.txt` 0 字节，并逐字节比对后才输出成功。用 `until` 等「已送达」、按钮消失和错误清空，读快照 `after`，核对刷新后的探针。两轮清理完成才打印 `T08 desktop resend passed`。

```js
const { resends, sends, changes } = await readProbe(cdp);
assert.deepEqual(sends, []);
assert.deepEqual(resends.map(x => x.args), Array(scenario === "deleted" ? 2 : 1).fill({transferId: old}));
assert.notEqual(next, old);
assert.deepEqual([resends.at(-1).result, received], [next, next]);
assert.equal(changes[0].sequence, before.sequence + 1);
assert.equal(changes[0].records[0].state.kind, "connecting");
for (const s of [...changes, after]) assert.deepEqual(s.records.map(r => r.transferId), [next]);
const [r] = after.records;
assert.deepEqual(r.peer, before.records[0].peer);
assert.deepEqual([r.state.kind, r.fileCount, r.transferredBytes, r.totalBytes], ["completed", 2, "65539", "65539"]);
await assertSelection(cdp, undefined);
```

- [ ] **Step 7: 验证命令拒绝越界操作。** 在 `assertTransferStartup` 已拒绝的入站记录、Step 6 的旧 ID 和已送达新 ID 上分别执行以下断言。用当前快照作 `prior`，确认拒绝无副作用。

```js
const id = JSON.stringify(transferId);
assert.equal(await cdp.evaluate('document.querySelector(".row-action[aria-label=重新发送]") === null'), true);
assert.equal(await cdp.evaluate(`window.__TAURI_INTERNALS__.invoke("transfer_retry", {transferId: ${id}}).catch(String)`), "该记录无法重新发送");
assert.deepEqual(await cdp.evaluate('window.__TAURI_INTERNALS__.invoke("transfer_snapshot")'), prior);
```

- [ ] **Step 8: 验红。** `node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 应缺少重发导出。重建 Debug 并保持外部 Vite，`node $sync $peer --resend` 应在拒绝后找不到重发按钮。
- [ ] **Step 9: 实现分组和逐笔调用。** 在 `transfer.ts` 按接口实现四个导出。资格与 Rust 同表，遍历所有记录一次，按 `peer.deviceId` 保留登记顺序。每个 ID 调一次 `retryTransfer`，逐笔等待入队答复并收集 `String(error)`，不等待终态，不额外拉取快照。状态更新沿用原订阅。
- [ ] **Step 10: 在侧栏接入按钮。** `device-list.tsx` 的 `DeviceList` 保留 `latestByPeer` 状态行，在同一 `li` 内将按钮与 `PeerButton` 并列，仅该设备有匹配 ID 时显示。`async function handleResend(deviceId: string, ids: readonly string[]): Promise<void>` 固定点击时的 ID 列表，按设备用 ref 防重入、state 禁用至本批命令结束，`finally` 解除。开始清空 `sendError`，失败用现有 `.send-error[role=alert]` 显示首个具体原因，多笔失败附笔数。不触发 `togglePeer`、翻页或发现重试。
- [ ] **Step 11: 对齐原型及设备选择器。** 在 `index.css` 为列表项留右侧操作位，`.device-row` 可收缩。原生 `button.row-action` 用 `type="button"`，`title` 和 `aria-label` 均为「重新发送」，24×24 px、圆角 6px，内置 14px 的原型 `ICON.retry`，保留键盘焦点框。将 `inspectUi` 和 `watchEmptyDeviceDom` 中的侧栏选择器收窄到 `li > button.device-row`，避免操作按钮计入设备。用已核验的 CDP 在 320×400、800×540 及明暗主题检查按钮可见、与名称不重叠、设备计数不变。
- [ ] **Step 12: 验绿。** 重跑 Step 8 两条测试，预期 Node 全绿和 `T08 desktop resend passed`。`node $sync $peer --transfer` 应输出 `T01 desktop transfer passed`，覆盖入站拒绝。
- [ ] **Step 13: 复验构建与静态检查。** 每条命令退出 0，Core 依赖过滤无输出。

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

- [ ] **Step 14: 回归 Debug。** 重建 Debug，保持本次外部 Vite。依次预期 T08 重发、T02 发送、T03 接收、T01 传输、设备发现同步、发现重试、网络恢复和 Debug 生命周期均输出 `passed` 且退出 0。

```powershell
node $sync $peer --resend
node $sync $peer --send
node $sync $peer --receive
node $sync $peer --transfer
node $sync $peer
node $sync $peer --retry
node $sync $peer --recovery
node $sync $peer --acceptance debug-exe
```

- [ ] **Step 15: 回归开发和 Release 生命周期。** 通过进程管理接口按已核验 PID 关闭自己启动的外部 Vite，确认 15674 空闲。保留 `LOCAL_FIRST_TEST_DEV_PORT`，移除 Debug 覆盖。开发验收自启并清理 Vite，Release 无 Vite。预期两次 `T07 Windows offline lifecycle passed` 分别带 `(dev)`、`(release)`，构建退出 0。

```powershell
Remove-Item -LiteralPath Env:TAURI_CONFIG -ErrorAction SilentlyContinue
node $sync $peer --acceptance dev
pnpm tauri build --no-bundle
node $sync $peer --acceptance release
```

- [ ] **Step 16: 更新已有正式文档。** `docs/data-transfer/README.md` 说明按设备重发范围、部分失败提示、`--resend` 及实测边界，区分 Debug 真传、开发与 Release 生命周期、未验原生项。`README.md` 和 `docs/init_design.md` 仅在当前桌面能力摘要补入口，`docs/device-discovery/README.md` 的侧栏操作处注明重发不改变选择并链接传输说明。保留收件说明，协议与导航不动。
- [ ] **Step 17: 提交侧栏、验收及文档。**

```powershell
git add -- apps/desktop/src/transfer.ts apps/desktop/src/device-list.tsx apps/desktop/src/index.css apps/desktop/tests/transfer.test.mjs apps/desktop/tests/discovery-sync.mjs
git add -- docs/data-transfer/README.md README.md docs/init_design.md docs/device-discovery/README.md
git diff --cached --check
git commit -m "feat: 从设备侧栏重发未成功的发送并验证真实收件"
```
