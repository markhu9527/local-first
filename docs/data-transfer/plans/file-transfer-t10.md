# T10 传输面板 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在标题栏查看本次运行的全部收发、总进度和逐笔速度，按传输 ID 取消、重发、定位收到的文件或移除已结束记录。

**Architecture:** Rust 沿用串行队列管理记录和私有路径，落地端在成功发布后交回首个文件的实际路径。React 复用 T05 的一次订阅，完整快照决定分组，增量只更新对应设备、明细和总环。发现列表变化不影响面板。

**Tech Stack:** Tauri 2、Rust MSVC、Tokio、tauri-plugin-opener 2、React 19、TypeScript 7、CSS、Node.js 22.22.2、pnpm 10.33.0、Windows 11 x64、WebView2 CDP。

**Spec:** [T10](file-transfer-tasks.md#t10-传输面板) · [传输面板](../specs/file-transfer-design.md#传输面板) · [设备上的进度](../specs/file-transfer-design.md#设备上的进度) · [状态文案](../specs/file-transfer-design.md#状态文案) · [页面接口](../specs/file-transfer-design.md#页面接口) · [原型 transfersButton、panelHTML、handleAct](../specs/file-transfer-prototype.html) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- 只做 T10。基线含 T04、T05、T07、T08。T09 菜单并行开发，保留其入口与焦点逻辑。T11 综合验收和总清单由协调者安排。
- 「传输」「进行中」「已结束」「清除已结束」。记录只保存在内存里，关闭应用后清空。刷新仍从 `transfer_snapshot` 恢复，不持久化。
- 文件路径不经过页面。只在桌面 Rust 侧新增 `tauri-plugin-opener`，不加 JS 插件、页面权限、事件权限或 Core 依赖，不改协议。
- 一笔用 `transferId`，一台设备用完整 `peer.deviceId`。字节为十进制字符串，按 T04 获准净字节用 `BigInt` 计算。Core 同笔进度间隔至少 250 毫秒。
- 验收仅用进程内测试，或通过 WebView2 CDP、精确控件接口操作自行启动且已校验 PID 与目标的实例。禁止全局键鼠输入（SendKeys、SendInput、模拟粘贴等）、剪贴板、抢焦点或向其他窗口输入。无法隔离的原生项标未验。

## Review Focus

1. 跳过原首项、逆序勾选、零字节和重名清洗后，定位首个实际发布文件，文件移走有提示（Task 1、5）。
2. 重发预检期间移除旧 ID，迟到提交不能复活记录。清理路径不删除文件，移除新发送不复活已清的失败标记（Task 2、5）。
3. 部分接收、极大字节、零总量、100% 尚未回执和长时间停传时，总环和速度仍正确（Task 3、4）。
4. 同名设备、多笔双向传输、设备离线及重发换 ID 时，名称、进度和命令目标互不串用（Task 3–5）。
5. 最小窗口、确认框、拖放和设备菜单交替出现时，面板不挡操作，Esc 一次只关闭当前浮层（Task 4、5）。

---

## 文件分工与 Windows 准备

`apps/desktop/src-tauri/src/transfer/` 的 `download.rs`、`receive.rs` 传回发布结果，`queue.rs`、`records.rs` 管资格和清理，`transfer.rs`、`main.rs` 接命令。`apps/desktop/src/transfer.ts` 分流订阅与封装命令，`peer-progress.ts` 保留标记规则，新增 `panel-progress.ts` 管总环和速度、`transfer-panel.tsx` 与 `transfer-panel.css` 管面板。`main.tsx`、`index.css`、`device-list.tsx` 接标题栏及侧栏。`apps/desktop/tests/` 复用 `transfer.test.mjs`、`discovery-sync.mjs`，新建 `transfer-panel.mjs` 收纳验收场景。

在仓库根目录用独立 PowerShell 执行。新环境先运行 `pnpm install --frozen-lockfile`、`cargo fetch --locked --target x86_64-pc-windows-msvc`。按[开发端口说明](../../device-discovery/README.md#验证范围)，本机排除 1420，只设置当前进程环境，不改系统设置、WinNAT 或默认端口。下文「构建 Debug」执行整段，预期得到 `target/debug/local-first.exe` 和有效的 `$peer`。

```powershell
$env:LOCAL_FIRST_TEST_DEV_PORT = '15679'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15679"}}'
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

Debug 验收另用专用进程运行 `pnpm --dir apps/desktop dev --port 15679`，记录 PID 与进程树，核对 `127.0.0.1:15679` 监听归属。端口冲突等释放后复测，尤其 `--transfer` 自行占用回环 TCP 45679，勿终止其他工作树进程。以下提交仅限实施阶段，共享文件有并行改动时按块暂存，每次提交前核对 `git diff --cached` 仅含本任务改动。

### Task 1: 按传输 ID 定位首个实际保存的文件

**Files:**
- Modify: `apps/desktop/src-tauri/Cargo.toml`、`Cargo.lock`、`apps/desktop/src-tauri/src/main.rs`、`apps/desktop/src-tauri/src/transfer.rs`、`apps/desktop/src-tauri/src/transfer/download.rs`、`apps/desktop/src-tauri/src/transfer/receive.rs`、`apps/desktop/src-tauri/src/transfer/queue.rs`、`docs/data-transfer/README.md`
- Test: 上述 `receive.rs`、`queue.rs`、`transfer.rs` 内的 `tests`。

**Interfaces:**
- Consumes: `download::publish(temp: tempfile::TempPath, dir: &Path, name: &str) -> io::Result<PathBuf>`。Core 的 `Incoming::accept` 按原序号升序接收，`receive_items` 按序关闭落地端。
- Produces: `download::FirstPath = Arc<OnceLock<PathBuf>>`，`receive::FirstDownload { name: String, path: FirstPath }`，`receive::Prepared = (Vec<IncomingItem>, FirstDownload)`。`Job::Finish(Uuid, io::Result<Prepared>, oneshot::Sender<Result<(), String>>)` 和 `Job::Reveal(Uuid, oneshot::Sender<Option<PathBuf>>)`。
- Produces: `transfer.rs` 的 `async fn transfer_reveal(state: State<'_, TransferRuntime>, transfer_id: Uuid) -> Result<(), String>`，页面只传 `{ transferId }`，不接受路径参数。

- [ ] **Step 1: 写 first_published_path。** 在 `receive.rs` 临时目录预建 `_CON.txt`，原序号 0 未选，按 2、1 顺序准备 `尾.txt` 和 `CON.txt` 两个零字节文件。解构 `prepare` 的结果为 `(mut items, first)`，按 Core 顺序调用 `AsyncWriteExt::shutdown`。

```rust
assert_eq!(first.name, "CON.txt");
assert!(first.path.get().is_none());
items.sort_by_key(|i| i.index);
for item in &mut items {
    item.sink.shutdown().await.unwrap();
    assert_eq!(first.path.get(), Some(&dir.path().join("_CON (1).txt")));
}
assert!(dir.path().join("尾.txt").is_file());
```

- [ ] **Step 2: 写 reveal_requires_completion 和 moved_file。** 在 `queue.rs` 用临时目录「私有目录」内真实文件 `dst` 的已赋值 `FirstPath` 构造 `saved` 和记录，分别取样未知 ID、发送完成、接收中、接收失败、接收完成。在 `transfer.rs` 用闭包代替资源管理器，覆盖成功、系统错误和移走文件。另扩展 `receive.rs::accepted_zero`，在 Stop 前限时 2 秒从 `pair.events` 转发本笔事件到 Job::Event，直至 Completed，随后发送 Job::Reveal 读取 `path`。

```rust
assert_eq!([unknown, sent, receiving, failed], [None, None, None, None]);
assert_eq!(completed, Some(dst.clone()));
assert!(!serde_json::to_string(&snapshot).unwrap().contains("私有目录"));
assert_eq!(reveal_saved(&dst, |p| { assert_eq!(p, dst.as_path()); Ok(()) }), Ok(()));
assert_eq!(reveal_saved(&dst, |_| Err(())).unwrap_err(), "无法在文件夹中显示");
std::fs::rename(&dst, dst.with_extension("moved")).unwrap();
assert_eq!(reveal_saved(&dst, |_| unreachable!()).unwrap_err(), "文件已被移走或删除");
assert_eq!(path, Some(dir.path().join("空.txt"))); // accepted_zero
```

- [ ] **Step 3: 验红。** `cargo test --locked -p local-first transfer::` 应报 `prepare` 仍返回 Vec 或缺少 `reveal_path`、`reveal_saved`。
- [ ] **Step 4: 传回发布结果。** `download.rs` 给 `DownloadSink` 增加 `first_path: Option<FirstPath>` 和 `track_first(&mut self, path: FirstPath)`，只在 `poll_shutdown` 中 `publish` 返回 `Ok(dst)` 后设置一次。`receive.rs` 的 `prepare(dir: &Path, id: Uuid, files: Vec<OfferedFile>, cleanups: Cleanups) -> io::Result<Prepared>` 只给最小获准原序号的 sink 绑定槽，保留该项原名。空选择沿用拒绝分支。`Inbox::finish(&mut self, id: Uuid, items: io::Result<Prepared>, now: Instant) -> Result<(u32, u128, FirstDownload), String>` 在成功递交后返回三项。保留失败重试与迟到清理。
- [ ] **Step 5: 接入队列。** `queue.rs::drive` 在 Finish 成功后写 `first_file_name` 为所选首项原名，保留原 `file_count` 和 T04 的 `accepted_count/total_bytes`。以私有 `saved: HashMap<Uuid, FirstPath>` 保存槽，接收取消、拒绝或失败即释放。`fn reveal_path(snapshot: &TransferSnapshot, saved: &HashMap<Uuid, FirstPath>, id: Uuid) -> Option<PathBuf>` 只为 receive + completed 且已发布的 ID 克隆路径。Reveal 不发快照。
- [ ] **Step 6: 接入 Rust 命令。** 桌面 `Cargo.toml` 加 `tauri-plugin-opener = "2"`，运行 `cargo check -p local-first` 更新锁文件，核对新增依赖。`transfer_reveal` 经 jobs 和 oneshot 查询，无资格返回「该记录无法在文件夹中显示」，通道或阻塞任务失败返回「无法在文件夹中显示」。在队列和锁外用 `tokio::task::spawn_blocking` 调用 `fn reveal_saved(path: &Path, show: impl FnOnce(&Path) -> Result<(), ()>) -> Result<(), String>`。先检查 `symlink_metadata` 为普通文件，缺失按 Step 2 提示，其他错误不透出路径。生产闭包只用 [Rust 的 reveal_item_in_dir](https://docs.rs/tauri-plugin-opener/latest/tauri_plugin_opener/fn.reveal_item_in_dir.html)，直接传 Path。`main.rs` 只在 `generate_handler!` 注册自有命令，不注册插件前端接口。
- [ ] **Step 7: 验绿。** `cargo test --locked -p local-first transfer::` 全绿，含 `late_prepare`、`accepted_zero`、`prepare_failure_retries`、`publish_failure`。`git diff -- apps/desktop/src-tauri/capabilities apps/desktop/package.json pnpm-lock.yaml` 无本任务改动。
- [ ] **Step 8: 更新传输 README 并提交。** 在接收流程注明所选首名、原文件数和获准数、实际路径只留 Rust、按 ID 定位与移走提示。

```powershell
git add -- Cargo.lock apps/desktop/src-tauri/Cargo.toml apps/desktop/src-tauri/src/main.rs apps/desktop/src-tauri/src/transfer.rs
git add -- apps/desktop/src-tauri/src/transfer/download.rs apps/desktop/src-tauri/src/transfer/receive.rs apps/desktop/src-tauri/src/transfer/queue.rs docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 按接收记录定位首个实际发布的文件"
```

### Task 2: 串行移除终态记录并清理对应路径

**Files:**
- Modify: `apps/desktop/src-tauri/src/transfer/records.rs`、`apps/desktop/src-tauri/src/transfer/queue.rs`、`apps/desktop/src-tauri/src/transfer.rs`、`apps/desktop/src-tauri/src/main.rs`、`apps/desktop/src/transfer.ts`、`apps/desktop/src/peer-progress.ts`、`docs/data-transfer/README.md`
- Test: `queue.rs` 的 `tests`、`apps/desktop/tests/transfer.test.mjs`。

**Interfaces:**
- Consumes: `TransferSnapshot::changed(&mut self) -> Update`、`RecordState::is_terminal(&self) -> bool`、T08 的 `sources: HashMap<Uuid, Vec<PathBuf>>` 和 Task 1 的 `saved`。
- Produces: `Job::Dismiss(Option<Uuid>, oneshot::Sender<Result<(), String>>)`，`transfer.rs` 的 `async fn transfer_dismiss(state: State<'_, TransferRuntime>, transfer_id: Option<Uuid>) -> Result<(), String>`。`queue.rs` 的 `async fn dismiss_records(jobs: &UnboundedSender<Job>, id: Option<Uuid>) -> Result<(), String>` 与 `fn dismiss(snapshot: &mut TransferSnapshot, sources: &mut HashMap<Uuid, Vec<PathBuf>>, saved: &mut HashMap<Uuid, FirstPath>, id: Option<Uuid>) -> Result<Option<Update>, String>`。
- Produces: `transfer.ts` 导出 `revealTransfer(transferId: string): Promise<void>` 和 `dismissTransfer(transferId?: string): Promise<void>`。

- [ ] **Step 1: 写 dismiss_only_terminal。** `queue.rs` 构造 sequence 7，依次放等待入站、100% 仍在发送、失败发送 old、已接收 got、已拒绝、已取消。给在途和 old 填 sources，给 got 填 saved。先尝试移除未知 ID 和两笔在途，再单删 old、清全部、重复清。检查每次返回的 Changed 内容与快照一致。

```rust
assert_eq!(denied, ["该记录无法移除"; 3]);
assert_eq!(sequences, [7, 8, 9, 9]);
assert_eq!(changed, [true, true, false]);
assert!(!sources.contains_key(&old) && sources.contains_key(&live));
assert!(saved.is_empty() && dst.is_file());
assert_eq!(snapshot.records, vec![waiting, sending]);
```

- [ ] **Step 2: 写 dismiss_during_retry。** 沿用 `retry_replaces_once` 的真实队列和临时路径，取得 `retry_source(&tx, old)` 后先 `dismiss_records(&tx, Some(old))`，再用已取得的路径调用 `start_paths`。注入旧 ID 的迟到进度和完成，等 Job::Stop 排空。另测先成功换 ID 再删旧 ID。

```rust
assert_eq!(late.unwrap_err(), "该记录无法重新发送");
assert!(retry_source(&tx, old).await.is_err()); // 在 Stop 前检查
assert_eq!(extra_submits, 0);
assert_eq!(frames_after_lookup.len(), 1);
assert!(frames_after_lookup[0]["records"].as_array().unwrap().is_empty());
assert_eq!(delete_replaced.unwrap_err(), "该记录无法移除");
assert_eq!(remaining_id, new);
```

- [ ] **Step 3: 写 dismissed_send_keeps_errors_cleared 与 panelCommands。** 删除同设备后发且已结束的一笔发送。旧失败已在它开始前结束，另有同名异 ID 失败和晚于它开始才失败的记录。Rust 收集三笔序列化记录的该字段（缺省 false），断言 `assert_eq!(flags, [true, false, false])`。Node 沿用 `peerRecords()` 与 `retryContinuesAfterError` 的 invoke 替身，依次调用定位、单删、清全部，在 finally 恢复 window。

```js
assert.equal(summarizePeer([{...error, hadLaterSend:true}], 70000), undefined);
assert.equal(summarizePeer([error], 70000).kind, "error");
assert.equal(canRetry({...error, hadLaterSend:true}), true);
assert.deepEqual(calls, [["transfer_reveal",{transferId:id}],
  ["transfer_dismiss",{transferId:id}],["transfer_dismiss",{}]]);
```

- [ ] **Step 4: 验红。** `cargo test --locked -p local-first transfer::queue::` 和 `node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 应分别报缺少移除函数和新导出。
- [ ] **Step 5: 在 drive 处理 Dismiss。** `is_terminal` 改 `pub(super)`。Some 只认已结束的精确 ID，None 一次保留所有非终态，含无 pending 的 waiting。同步移除被删 ID 的 sources 和 saved，不碰磁盘、Inbox、Core 或其他 ID。实际删除时只调用一次 changed，放锁后发布并答复。没有终态时清全部成功且不推送。保持 Job::Start 的二次校验和原子替换。通道中断返回「无法移除记录」。
- [ ] **Step 6: 保留已清的标记。** T05 的 `laterSendClears` 依赖仍在列表里的后发记录。单删发送前，对同设备在其开始前已结束的保留记录置 `had_later_send: bool`，同毫秒仅标记登记在它之前的记录。`records.rs` 与 `queue.rs` 各构造处默认 false，序列化省略 false。TS 补 `hadLaterSend?: boolean`，`summarizePeer` 的 error 分支同时检查此位与原判定。面板、重发资格、5 秒完成和 3 秒本端取消的截止时间不变。
- [ ] **Step 7: 连接命令。** `transfer_dismiss` 委托 `dismiss_records`，在 `main.rs` 注册。按 Step 3 封装两个 invoke，仅 `transferId === undefined` 走 `{}` 清全部，未知或无效 ID 不降级为全部。
- [ ] **Step 8: 验绿。** 重跑 Step 4 两条命令，全部通过，原 `retry_replaces_once`、`priorityAndExpiry`、`onlyOnePeerNotified` 仍通过。
- [ ] **Step 9: 更新传输 README 并提交。** 在「状态与进度」说明单删、批量清理、失败标记与路径生命周期。

```powershell
git add -- apps/desktop/src-tauri/src/transfer/records.rs apps/desktop/src-tauri/src/transfer/queue.rs apps/desktop/src-tauri/src/transfer.rs apps/desktop/src-tauri/src/main.rs
git add -- apps/desktop/src/transfer.ts apps/desktop/src/peer-progress.ts apps/desktop/tests/transfer.test.mjs docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 仅移除已结束传输并释放对应路径"
```

### Task 3: 由单笔增量计算总环和最近约 2 秒的速度

**Files:**
- Create: `apps/desktop/src/panel-progress.ts`
- Modify: `apps/desktop/src/transfer.ts`
- Test: `apps/desktop/tests/transfer.test.mjs`

**Interfaces:**
- Consumes: `subscribeTransfers(onSnapshot: (s: TransferSnapshot) => void, onError: (e: unknown) => void, onProgress?: (r: TransferRecord) => void): () => void` 已过滤陈旧快照、未知 ID、终态及不递增的进度。
- Produces: `transfer.ts` 导出 `splitTransfers(records: readonly TransferRecord[]): { active: TransferRecord[]; ended: TransferRecord[] }`、`canReveal(record: TransferRecord): boolean`，将 `sendPercent` 改为导出的 `transferPercent(record: TransferRecord): number` 并复用。`panel-progress.ts` 只用类型导入，导出以下接口。

```ts
type PanelProgress = {
  replace(records: readonly TransferRecord[]): void
  update(record: TransferRecord): void
  percent(): number | null
  get(id: string): TransferRecord | undefined
  rate(id: string): bigint | null
  subscribe(id: string | null, notify: () => void): () => void
  dispose(): void
}
declare function createPanelProgress(now?: () => number): PanelProgress
```

- [ ] **Step 1: 写 panelGroups 和 panelDeltas。** 复用 `peerRecords()`，将 out、inc、wait 的 startedAt 设为 1、2、2，done 与 error 同时结束。再给同名不同 ID 的 B 一笔连接中 c，开始时间 3。通过 subscribeTransfers 第三参依次让 out 从 80 到 90、inc 从 30 到 210，再推 30、未知 ID 和旧序号快照。只统计增量期间的通知。

```js
const list = [out,inc,wait,error,done,c];
const {active,ended} = splitTransfers(Object.freeze(list));
assert.deepEqual(active,[c,wait,inc,out]);
assert.deepEqual(ended,[done,error]);
assert.deepEqual([canReveal(done),canReveal(inc),canReveal({...done,direction:"send"})],[true,false,false]);
assert.deepEqual(ring,[27,30,75]);
assert.deepEqual([outCalls,incCalls,bCalls,headerCalls,reads],[1,1,0,2,1]);
assert.equal(store.get("inc").transferredBytes,"210");
assert.deepEqual([waitingOnly,zeroTotal,huge,fullStillSending],[null,0,99,100]);
```

  四个独立总环样本为仅等待、在传 0/0、9007199254740992/9007199254740993、100/100。再用更大序号快照替换为新 ID，推旧 ID 进度，断言 `assert.equal(store.get("inc"),undefined)`。

- [ ] **Step 2: 写 recentRate。** 注入毫秒时钟。在 0、500、2000、2500 ms 依次设置同一发送的累计 0、1024、4096、7168 字节，分母 10000。中途插一次相同字节的无关快照，在 4500 ms 读取停传速度，随后置为终态、换 ID、dispose。

```js
assert.deepEqual(rates,[null,2048n,2048n,3072n,0n]);
assert.deepEqual([endedRate,newRate,store.get("out"),store.percent()],[null,null,undefined,null]);
```

- [ ] **Step 3: 验红。** `node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 应报找不到 `panel-progress.ts`。
- [ ] **Step 4: 分组和汇总。** 复用 `activeKinds`，进行中按 startedAt、已结束按 endedAt（缺失取 startedAt）倒序，同毫秒后登记者在前，排序副本。定位仅 receive + completed。store.replace 按 ID 建索引，只有 sending、receiving 参与合计。增量替换一条并按字节差更新总环，`floor(Σ已传 × 100 / Σ获准)` 限于 0–100，无在传为 null，总量零为 0。仅通知对应 ID 和百分比变化的 null 订阅者，get 引用稳定。
- [ ] **Step 5: 实现 rate。** 默认用 `Math.floor(performance.now())`。进入在传时建基线，累计增加才追加，同毫秒合并，保留最近 2000 ms（含边界）内样点。按首尾字节差 × 1000 除毫秒差取整 B/s，少于两点为 null。距末次增加满 2000 ms 返回 0n，恢复时丢弃过期基线。快照保留同 ID 在传样点，终态、移除、替换和 dispose 清理，不为历史记录开定时器。
- [ ] **Step 6: 验绿。** 重跑 Step 3 和 `pnpm build`，Node 零失败、类型检查及打包成功。
- [ ] **Step 7: 提交分组、进度模型和单测。**

```powershell
git add -- apps/desktop/src/panel-progress.ts apps/desktop/src/transfer.ts apps/desktop/tests/transfer.test.mjs
git diff --cached --check
git commit -m "feat: 按获准字节汇总总进度并计算逐笔速度"
```

### Task 4: 在标题栏展示笔数、总环和离线仍可见的明细

**Files:**
- Create: `apps/desktop/src/transfer-panel.tsx`、`apps/desktop/src/transfer-panel.css`
- Modify: `apps/desktop/src/main.tsx`、`apps/desktop/src/transfer.ts`、`apps/desktop/src/index.css`、`docs/data-transfer/README.md`
- Test: `apps/desktop/tests/discovery-sync.mjs`、`apps/desktop/tests/transfer-panel.mjs`（新建）

**Interfaces:**
- Consumes: Task 2 的 `dismissTransfer`、Task 3 的导出、`PeerProgress`、`transferStatus(record: TransferRecord): string | undefined`、`pendingReceives(records: readonly TransferRecord[]): PendingReceive[]`、`receive-dialog.tsx` 的 `formatSize(bytes: string): string`。
- Produces: `useTransfers(progress: PeerProgress, panel: PanelProgress): TransferSnapshot | undefined`，`TransferPanel(props: { records: readonly TransferRecord[]; progress: PanelProgress }): React.JSX.Element`、`removeEnded(id?: string): Promise<void>`。新测试模块导出 `async function assertPanel(fixture, tools, scenario)`，返回 `Promise<void>`。

- [ ] **Step 1: 接入 --panel。** 在 `discovery-sync.mjs` 的 import、参数校验、usage 和 main 分支加入 `--panel <debug-exe|release>`。先用 `withDiscoveryFixture(peerExe, f => assertPanel(f, tools, "ui"), {acceptance: variant, pick: "cancel", receive: true})`。沿用 attach 的进程树、桌面 PID、WebView2 回环监听、预期来源唯一 page、WebSocket 目标 ID 与页面来源校验，任一失败就中止。将 `assertTitlebar` 的按钮预期在主题按钮前加 `["传输", 28]`，原高度、双击品牌图标及窗口操作断言保留。所有场景清理后才输出 `T10 desktop panel passed (${variant})`。

```js
const tools = {installProbe,reload,readProbe,readSnapshot,twoFrames,until};
```

- [ ] **Step 2: 写 panelFrames。** 仿 `assertProgressUi` 在 Page.enable 后用 `Page.addScriptToEvaluateOnNewDocument` 注入 `installProbe(false)`，reload 并等首次读取。`async function readPanel(cdp)` 从 `.transfers-button` 读取 aria-expanded、角标和 `.mini-ring .value` 的 stroke-dasharray，从 `.transfer-panel` 读取分组内 `[data-transfer-id]` 顺序、标题、对方、状态、字节、速度、进度宽度、底部按钮状态。每步等 twoFrames 或 until，断言实际 DOM。以独立递增序号派发 discovery-changed（A、B 都叫「同名设备」）和 transfers-changed（Task 3 的 list），ID 换合法 UUID。done 改为部分送达 2/3 的发送。下列 active 和 ended 断言中 c、wait 等代表对应 ID。关面板推 out 到 90，再展开，让 A 从发现中消失，给 inc 推 210、回退的 30。B 保留。

```js
assert.deepEqual([empty.text,empty.clearDisabled,empty.count,empty.dash],["暂无传输",true,null,null]);
assert.deepEqual([first.count,first.dash,reopened.dash,offline.dash],[4,"27 100","30 100","75 100"]);
assert.deepEqual([first.active,first.ended],[[c,wait,inc,out],[done,error]]);
assert.equal(first.doneStatus,"已送达 2/3 个文件");
assert.deepEqual([offline.aRows,offline.aPins,offline.peer,offline.amount,offline.width],
  [0,0,"来自 同名设备","210 B / 300 B","70%"]);
assert.ok(positiveRate.endsWith("/s") && positiveRate !== "0 B/s");
assert.equal(stalledRate,"0 B/s");
assert.deepEqual([probe.transfer.active,probe.transfer.reads.length,probe.transfer.nativeListens],[[1,1],1,0]);
```

  速度另起一个在传 ID，隔 300 ms 推一次有效增量再等停传。探针统计期间不主动调用 `transfer_snapshot`。再测只剩 waiting、只剩终态，分别断言 `[count,dash]` 为 `[1,null]`、`[null,null]`。在 installProbe 的 read 返回 `dismisses`，透传并记录 `transfer_dismiss` 参数。点合成失败行的移除后等「该记录无法移除」，再点清除，断言 `assert.deepEqual(probe.dismisses,[{transferId:error},{}])`。

- [ ] **Step 3: 写 panelFocusAndBounds。** 按 T05 的 CDP 视口覆盖测试 800×540、320×400 与明暗主题，长中文名和 30 条记录时测标题栏、面板、滚动区和页脚，finally 恢复。重新选中 B，独立派发两次可冒泡的 Escape，另测外部点击主题、右键设备、Shift+F10、file-drag enter 和带 pending 的入站快照。每个场景重开面板。只在目标页派发事件，菜单未合入时检查面板已关闭。

```js
assert.ok(box.left >= 7 && box.right <= width-7 && box.bottom <= height-7);
assert.ok(headerFits && body.scrollHeight > body.clientHeight && footerVisible);
assert.deepEqual([afterEsc.open,afterEsc.selected,afterEsc.focus,secondEsc.selected],[false,b,"传输",null]);
assert.deepEqual([outside.open,themeChanged,right.open,key.open,drag.open],[false,true,false,false,false]);
assert.deepEqual([modal.open,dialogHasFocus,afterModal.open],[false,true,false]);
```

- [ ] **Step 4: 验红。** 构建 Debug，启动专用 Vite。`node $sync $peer --panel debug-exe` 应在首次找不到「传输」按钮或空态处失败。端口、附加失败不算验红。
- [ ] **Step 5: 接入同一次订阅。** `main.tsx` 用 `useState(createPanelProgress)` 保存实例。在 `useTransfers` 的已有快照回调同时 replace 两个 store 再 setSnapshot，增量仅调两个 update。卸载先 stop 再 dispose，兼容 StrictMode。主题按钮前挂 TransferPanel。`records` 只在快照变更时重新分组，标题角标取 active.length，零笔隐藏。独立按钮组件用 `useSyncExternalStore` 订阅 null，明细行按 transferId 订阅并取最新记录，折叠时继续采样，禁止二次订阅或轮询 IPC。
- [ ] **Step 6: 实现标题和行。** 按原型用 `.transfers-button`，标注「传输」、aria-expanded、aria-controls。空闲或仅等待显示双箭头，在传显示 14px SVG、viewBox 0 0 16 16、圆心 8,8、半径 6、从顶部起 `pathLength=100`。面板用非模态 region，标题「传输」「本次运行」，仅显示非空组，空态及页脚按断言和「关闭应用后清空」。行显示方向图标、「发送给」或「来自」加记录的 `peer.displayName`，首名后多文件加「 等 N 个文件」，接收取 `acceptedCount ?? fileCount`，发送取 fileCount。状态复用 transferStatus，字节两端分别 formatSize。在传显示 4px 百分条和速度，样点不足时显示「—」，仅展开的在传行每 500 ms 刷新 rate 并清理计时器。等待用不定条，终态不显示速度和进度条。
- [ ] **Step 7: 接入移除。** 每条终态都显示「移除记录」按钮 `button[data-act=dismiss]`，页脚「清除已结束」无终态时禁用。removeEnded 调用 dismissTransfer，单行传明确 ID，清全部只发一次无 ID 命令。用 ref 与 disabled 阻止同 ID 重入和清全部时并发操作，失败在面板 role=alert 提示，finally 解锁。仅以后续快照变更列表。
- [ ] **Step 8: 处理关闭和焦点。** 按钮再次点击切换。展开时 document 捕获 Escape，确认框或设备菜单在场时让其优先，否则阻止默认和传播，收起并恢复按钮页内焦点，避免 `useDeviceView` 清选。外部 pointerdown、click、focusin、contextmenu、菜单键及 Shift+F10 收起，不吞外部动作或抢回焦点。开始拖放或 pendingReceives 非空即关闭，模态期间禁开。监听只在展开时注册并完整清理。面板不用 `data-device-id`，不依赖 T09 模块。
- [ ] **Step 9: 适配窗口。** `index.css` 把主题按钮的 auto 左边距移到传输入口，窄窗收紧间距、保留品牌图标与窗口按钮。新 CSS 按原型将面板右边对齐入口，top 38px、宽 340px、圆角 10px、z-index 6，窄窗按视口留 8px，列表独立滚动。入口与面板 `app-region: no-drag`、`data-tauri-drag-region="false"`，长文本省略并保留 title。复用主题变量及 reduced-motion 规则。
- [ ] **Step 10: 验绿。** `pnpm build`、`node $sync $peer --panel debug-exe` 和 `node $sync $peer` 应退出 0，分别看到构建成功、`T10 desktop panel passed (debug-exe)`、`T04 WebView2 discovery sync passed`。
- [ ] **Step 11: 更新传输 README 并提交。** 说明两组排序、计数、总环、速度窗口、离线记录及移除入口。

```powershell
git add -- apps/desktop/src/main.tsx apps/desktop/src/transfer.ts apps/desktop/src/index.css apps/desktop/src/transfer-panel.tsx apps/desktop/src/transfer-panel.css
git add -- apps/desktop/tests/discovery-sync.mjs apps/desktop/tests/transfer-panel.mjs docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 在标题栏展示本次运行的收发明细与实时进度"
```

### Task 5: 接入逐笔操作、侧栏定位和 Windows 实传验收

**Files:**
- Modify: `apps/desktop/src/transfer-panel.tsx`、`apps/desktop/src/transfer-panel.css`、`apps/desktop/src/device-list.tsx`、`README.md`、`docs/init_design.md`、`docs/data-transfer/README.md`、`docs/device-discovery/README.md`
- Test: `apps/desktop/tests/discovery-sync.mjs`、`apps/desktop/tests/transfer-panel.mjs`

**Interfaces:**
- Consumes: Task 2–4 接口、`canCancel(record: TransferRecord): boolean`、同签名 `canRetry`、`cancelTransfer(transferId: string): Promise<void>`、`retryTransfer(transferId: string): Promise<string>`、`usePeerSummary(progress: PeerProgress, deviceId: string): PeerSummary | undefined`。
- Produces: `transfer-panel.tsx` 的 `runAction(action: "cancel" | "retry" | "reveal", id: string): Promise<void>`，`device-list.tsx` 的 `RevealAction(props: { progress: PeerProgress; deviceId: string; onError: (message?: string) => void }): React.JSX.Element | null`。

- [ ] **Step 1: 扩充 --panel。** `tools` 增加 `readTransferSnapshot, peerFound, transferPortOf, startSend, startReceive, waitCancelEnd, waitDownloads`。Task 4 同一夹具工厂依次追加 `[scenario,pick]` 为 `["duplex","cancel-transfer"]`、`["resend","files"]`、`["receive","cancel"]`，各用独立临时身份、下载目录与回环端口。`installProbe` 增加 `reveals` 记录完整参数。所有夹具都按 Task 4 先注入探针再 reload。仅 receive 场景用测试页 fetch 探针拦截 reveal，返回 Tauri-Response 为 error 的 JSON 字符串「文件已被移走或删除」，不调用真实文件管理器。
- [ ] **Step 2: 写 duplex。** `out = await startSend(fixture,true)`、`inc = await startReceive(fixture,true)` 后按 T05 只用递增序号的 discovery-changed 让设备从 UI 离线，保持真实 TCP。展开后按 transferId 查按钮，暂扣首个 cancel，连续两次点 out 后释放。等 out 终态，清除已结束并读取此时 inc 的 remaining，再取消 inc，在 15 秒 I/O 时限内完成。用 waitCancelEnd 获取对端结果，waitDownloads(downloads,true) 校验已发布文件与无残留。

```js
assert.deepEqual([offline.count,offline.peerName,afterClear.active],[2,originalName,[inc]]);
assert.deepEqual([outEnd,incEnd],[{id:out,by:"sender",reason:"user"},{id:inc,by:"receiver",reason:"user"}]);
assert.deepEqual(probe.cancels,[{transferId:out},{transferId:inc}]);
assert.deepEqual(probe.dismisses,[{}]);
assert.deepEqual([remaining.state.kind,incStatus],["receiving","已取消"]);
```

- [ ] **Step 3: 写 resend。** 仿 `assertResend` 做 LISTEN、核对 peer PID 端口并登记 listenPorts，等双方发现。按 NEXT → 点发送 → PENDING → DECLINE → REJECTED 拒绝一笔 d，面板移除它，核对红标消失。再拒绝两笔 keep、old。每次操作面板前先确保它已展开。发 NEXT，只点 old 的「重新发送」，按 PENDING、ACCEPT、RECEIVING、DRAIN、RECEIVED 让对端逐字节验证样本和空文件。移除新完成项，保存探针读数并 reload，重开面板，旧失败仍能重发，红标不复现。清全部后再刷新。

```js
assert.equal(failedAfterDismiss,false);
assert.deepEqual(probe.resends.map(r => r.args),[{transferId:old}]);
assert.notEqual(next,old);
assert.deepEqual(beforeRemove.records.map(r=>r.transferId),[keep,next]);
assert.deepEqual([received,sent.transferredBytes,sent.state.kind],[next,"65539","completed"]);
assert.deepEqual([afterReload.ended,afterReload.failed,cleared.records],[[keep],false,[]]);
```

- [ ] **Step 4: 写 receive。** 仿 `assertReceive` 执行 GO、peerFound、OFFER_FILES，在确认框取消首项，仅接收后两项，等 FILE_RESULTS。Node 自 `node:fs/promises`、`node:path` 引入 readFile、readdir、join。先点侧栏定位，再点面板定位。检查 5 秒后侧栏入口消失、面板仍可定位，移除后再次校验文件内容。在 ui 场景同时给同名 A、B 各一笔最近完成的接收。点 B 的侧栏定位，Rust 对合成 ID 应报无资格。另测拒绝 invalid 无重发和入站 waiting 无取消。

```js
assert.deepEqual([uiProbe.reveals,uiError],[[{transferId:bReceived}],"该记录无法在文件夹中显示"]);
assert.deepEqual([got.fileCount,got.acceptedCount,got.totalBytes,got.firstFileName],[3,2,"3","CON.txt"]);
assert.equal(title,"CON.txt 等 2 个文件");
assert.deepEqual(probe.reveals,[{transferId:got.transferId},{transferId:got.transferId}]);
assert.deepEqual([sidebarError,panelError],["文件已被移走或删除","文件已被移走或删除"]);
assert.deepEqual([expiredSidebar,panelReveal,invalidActions,inboundActions],[false,true,["dismiss"],[]]);
assert.deepEqual(await readFile(join(downloads,"_CON.txt")),Buffer.alloc(0));
assert.deepEqual(await readFile(join(downloads,"图_片___.txt")),Buffer.from([0,255,1]));
assert.equal((await readdir(downloads)).includes("样本 (2).bin"),false);
```

- [ ] **Step 5: 验红。** `node $sync $peer --panel debug-exe` 应缺少逐笔按钮或侧栏定位入口。
- [ ] **Step 6: 实现逐笔操作。** `[data-transfer-id]` 内按 canCancel 显示「取消发送」或「取消接收」，按 canRetry 显示「重新发送」，按 canReveal 显示「在文件夹中显示」。每条终态保留独立「移除记录」，含可重发和可定位的行。按钮标注 `data-act`、title 和 aria-label，窄窗不遮挡字节与按钮。runAction 直接调对应单 ID 命令，复用移除的忙碌与错误处理。取消以 Core 终态为准，已结束竞态不覆盖结果。重发仅靠新快照换 ID，预检失败显示具体原因并保留原行。离线不禁用操作。
- [ ] **Step 7: 实现侧栏定位。** 在展开行内与 PeerButton 同级渲染 RevealAction，复用 `.row-action`。只在当前设备的 T05 汇总为 done 且 canReveal 时显示，点击用该记录 ID，不改变选择。通过 setSendError 报错，沿用 endedAt + 5000 ms 截止，面板入口不受计时影响。保留原设备级批量取消、重发和 T09 菜单逻辑。
- [ ] **Step 8: 验绿并检查构建。** 重建 Debug，保留专用 Vite。首条应输出 `T10 desktop panel passed (debug-exe)`。以下各命令退出 0，测试零失败，Core 的依赖过滤无输出。

```powershell
node $sync $peer --panel debug-exe
node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs apps/desktop/tests/file-drag.test.mjs
pnpm build
pnpm format:check
pnpm lint
cargo test --workspace --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all | Select-String 'tauri'
```

- [ ] **Step 9: 回归 Debug。** 逐条检查对应 `passed` 且退出 0，含 60 秒超时、部分接收、进度、取消、重发、拖放和发现生命周期。T09 已合入时另跑 `node $sync $peer --menu debug-exe`。

```powershell
node $sync $peer --transfer
node $sync $peer --send
node $sync $peer --receive
node $sync $peer --pair debug-exe
node $sync $peer --progress debug-exe
node $sync $peer --cancel debug-exe
node $sync $peer --resend
node $sync $peer --drop
node $sync $peer
node $sync $peer --acceptance debug-exe
```

- [ ] **Step 10: 验证开发与 Release。** 仅按已核验 PID 关闭本轮外部 Vite，确认 15679 空闲。保留 LOCAL_FIRST_TEST_DEV_PORT，清除 Debug 覆盖。开发验收自启并回收 Vite，Release 全程无 Vite。预期依次看到 `T07 Windows offline lifecycle passed (dev)`、生成 `target/release/local-first.exe`、`T07 Windows offline lifecycle passed (release)`、`T10 desktop panel passed (release)`。

```powershell
Remove-Item -LiteralPath Env:TAURI_CONFIG -ErrorAction SilentlyContinue
node $sync $peer --acceptance dev
pnpm tauri build --no-bundle
node $sync $peer --acceptance release
node $sync $peer --panel release
```

- [ ] **Step 11: 同步已有说明。** 根 README、`docs/init_design.md` 只补当前桌面能力摘要。设备发现 README 补 Esc 优先级、离线入口和侧栏定位，链接传输 README。传输 README 补逐笔与批量边界、`--panel` 实测模式和结果，区分合成离线、真实回环、Rust 替身。资源管理器留手验，检查部分接收、重名后两处入口均选中首个实际保存文件，移走后提示。真实设备从列表消失后的进度与取消、macOS 和麒麟 V10 插件行为未观察时写未验。不改导航、协议、总清单。
- [ ] **Step 12: 提交操作、实传验收和说明。**

```powershell
git add -- apps/desktop/src/transfer-panel.tsx apps/desktop/src/transfer-panel.css apps/desktop/src/device-list.tsx apps/desktop/tests/discovery-sync.mjs apps/desktop/tests/transfer-panel.mjs
git add -- README.md docs/init_design.md docs/data-transfer/README.md docs/device-discovery/README.md
git diff --cached --check
git commit -m "feat: 在传输面板逐笔取消和重发并定位接收文件"
```
