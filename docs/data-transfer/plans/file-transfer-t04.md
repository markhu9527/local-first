# T04 部分接收 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 接收方逐项勾选文件，双方按获准文件计算进度，发送方完成时能看到实际送达的数量。

**Architecture:** Core 校验并排序获准条目后，把原序号和进度总量随 `Sending` 交给桌面端。桌面队列在收到 `Sending` 或递交接收决定成功时更新快照，React 按队首传输 ID 隔离选择并复用现有命令。两个独立桌面进程用回环发现验证全收和部分接收。

**Tech Stack:** Rust 2024、Tokio、Tauri 2、React 19、TypeScript、Node.js 22.22.2、pnpm 10.33.0、Windows WebView2 CDP。

**Spec:** [T04 部分接收](file-transfer-tasks.md#t04-部分接收) · [接收确认](../specs/file-transfer-design.md#接收确认) · [状态文案](../specs/file-transfer-design.md#状态文案) · [页面接口与 Core 调整](../specs/file-transfer-design.md#页面接口) · [原型](../specs/file-transfer-prototype.html) · [协议](../protocol.md) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- 以 T02、T03 为基线，只做文件部分接收。保留最近一笔的侧栏规则，设备汇总、取消、重发、面板和 1 GiB 压测归后续任务。总清单由协调者维护。
- 保留单帧 1 MiB、文件名 1 至 255 字节、数据块 64 KiB、每笔进度至少间隔 250 毫秒、本机决定 60 秒、发送方等待 65 秒。沿用原协议、回执和终态。
- 页面仅传 `{ transferId, indices }` 答复。路径和文件内容只在 Rust 与启动夹具中处理。无新增命令、权限、依赖或原生事件订阅，Core 保持独立。
- `transfers-changed` 带递增序号的快照，`transfer-progress` 仍只带 ID 和累计字节。总量用 `u128`，字节在页面侧用十进制字符串和 `BigInt`，勾选不发 IPC。
- 只操作本轮启动且已核对 PID 与目标的 WebView2、精确控件或进程内测试。禁止全局键鼠输入、SendKeys、SendInput、模拟粘贴、剪贴板、抢焦点和操作其他窗口。无法安全验证的原生项标注未验。

## Review Focus

1. 跳过大文件后，首个活动快照、进度分母和完成字节均排除它（Task 1、2、4）。
2. 只选零字节文件时即使没有进度事件，也能按一个文件、零字节完成（Task 1、2）。
3. 同名、稀疏序号、乱序答复不能选错文件或把位置当原序号（Task 1、4）。
4. 全部取消勾选不能误发拒绝，倒计时与同笔重渲染保留选择，换队首恢复全选（Task 4）。
5. 邻近测试同时占用端口时，不能接错窗口、共享身份或把另一轮下载误判为成功（Task 3、4）。

---

## 文件分工与 Windows 夹具

Core 的 `service.rs` 定义事件，`session.rs` 发出事件，`progress.rs` 提供总量。桌面的 `transfer/{receive,queue,records}.rs` 分别负责答复、串行登记、快照。前端 `transfer.ts` 处理选择与文案，`receive-dialog.tsx` 和 `index.css` 负责交互。`discovery-sync.mjs` 管双实例生命周期，新增 `transfer-pair.mjs` 仅写文件互传场景。各任务只提交所列文件。

在仓库根目录使用独立 PowerShell，首次执行 `pnpm install --frozen-lockfile`、`cargo fetch --locked --target x86_64-pc-windows-msvc`。按[端口说明](../../device-discovery/README.md#验证范围)，本机排除 1420，只设置当前进程，不改系统、WinNAT 或项目默认端口。下文「重建 Debug」均执行整段，预期退出 0 且找到本轮 Core 测试程序。

```powershell
$env:LOCAL_FIRST_TEST_DEV_PORT = '15675'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15675"}}'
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

Debug 验收时在另一个专用终端运行 `pnpm --dir apps/desktop dev --port 15675`，确认本轮 Vite 成功监听 `http://127.0.0.1:15675`。若端口被占，等释放再启动，禁止借用别的服务。`--transfer` 脚本自行占位回环 TCP 45679，遇占用也等释放后复测，不结束其他工作树的进程。

### Task 1: 在 Core 发出获准原序号和净字节总量

**Files:**
- Modify: `crates/core/src/transfer/{service,session,progress}.rs`，`apps/desktop/src-tauri/src/transfer/{records,queue}.rs`。
- Test: `crates/core/src/transfer/multi_tests/{receive,send}.rs`、`single_tests/{cancel_local,connections,decisions,heartbeat,progress,receive,send,shutdown}.rs`、`request_tests.rs`、`request_tests/routes.rs`、`load_tests.rs`（均在 `crates/core/src/transfer/`），`crates/core/src/discovery/loopback_tests/transfer_process.rs`。
- Modify: `docs/data-transfer/README.md` 的 Core 接入和状态说明。

**Interfaces:**
- Consumes: `select_sources(offer: Offer, sources: Vec<Box<dyn AsyncRead + Unpin + Send>>, items: Vec<Accepted>) -> Result<Vec<(u32, OutgoingItem)>, Failure>`。
- Produces: `TransferState::Sending { accepted_indices: Vec<u32>, total_bytes: u128 }`，`Progress::total_bytes(&self) -> u128` 仅对传输模块可见。

- [ ] **Step 1: 加强 Core 用例。** 在 `mixed_roundtrip` 中提前计算已有的升序 `expected`，替换非空分支的发送断言。空选仍只到 `Rejected(Declined)`。`delayed_first` 检查手写乱序答复，`selected` 保留两端 3/7、7/7、未选源零读取及 250 毫秒断言。

```rust
// multi_tests::receive::mixed_roundtrip，依次全选、跳过 1、只选 3
let total = match expected.len() { 5 => 65_550, 4 => 65_546, 1 => 0, _ => unreachable!() };
assert!(matches!(states(&mut sending, id, 4).await.as_slice(),
    [Connecting, Waiting, Sending { accepted_indices, total_bytes }, Completed]
    if accepted_indices == &expected && *total_bytes == total));
// multi_tests::send::delayed_first，最后一份回执之前
assert!(matches!(seen.as_slice(), [Connecting, Waiting,
    Sending { accepted_indices, total_bytes: 65_546 }] if accepted_indices.as_slice() == [0, 2, 3, 4]));
// single_tests::progress::selected，pair.finish(id).await 之后
assert!(matches!(pair.sent.state_sequence()[2], Sending { accepted_indices, total_bytes: 7 }
    if accepted_indices.as_slice() == [0, 2, 3]));
```

- [ ] **Step 2: 验红。** `cargo test --locked -p local-first-core --lib transfer::multi_tests::receive::mixed_roundtrip` 应因 `Sending` 缺两个字段编译失败。
- [ ] **Step 3: 扩充事件。** 在 `service.rs` 改上述变体。在 `progress.rs` 增加 `pub(super) fn total_bytes(&self) -> u128` 读取既有总量。`session.rs::send_after_offer` 仅在非空且 `select_sources` 成功后用原有 `Progress::new` 构造一次进度，从 `selected` 顺序收集序号，发出一次 `Sending`，把同一进度交给会话再发送。无需桌面缓存整份出站清单或等待首块。
- [ ] **Step 4: 迁移全部消费者。** 用 `rg -n '\bSending\b' -g '*.rs'` 核对上述文件。仅检查阶段的模式用 `Sending { .. }`，包括进度过滤、压测、发现回环和桌面 `RecordState::from_core(direction: Direction, state: TransferState) -> Self`。桌面 `states_and_reasons`、`monotonic_updates`、`early_events` 构造 `TransferState::Sending { accepted_indices: vec![0], total_bytes: 100 }`。保留页面 `RecordState::Sending` 与 `{"kind":"sending"}`。
- [ ] **Step 5: 验绿。** `cargo test --locked -p local-first-core --lib` 与 `cargo test --locked -p local-first transfer::` 均为 0 failed，确认 Step 1 三个用例实际执行，`bad_selection` 仍不发出 `Sending`。
- [ ] **Step 6: 更新传输 README。** 说明 `Sending` 携带已校验的升序原序号和获准总字节，收到全部回执才算完成。
- [ ] **Step 7: 提交事件与兼容修改。**

```powershell
git add -- crates/core/src/transfer/service.rs crates/core/src/transfer/session.rs crates/core/src/transfer/progress.rs crates/core/src/transfer/load_tests.rs crates/core/src/transfer/request_tests.rs crates/core/src/transfer/request_tests/routes.rs
git add -- crates/core/src/transfer/multi_tests/send.rs crates/core/src/transfer/multi_tests/receive.rs crates/core/src/discovery/loopback_tests/transfer_process.rs
git add -- crates/core/src/transfer/single_tests/cancel_local.rs crates/core/src/transfer/single_tests/connections.rs crates/core/src/transfer/single_tests/decisions.rs crates/core/src/transfer/single_tests/heartbeat.rs crates/core/src/transfer/single_tests/progress.rs crates/core/src/transfer/single_tests/receive.rs crates/core/src/transfer/single_tests/send.rs crates/core/src/transfer/single_tests/shutdown.rs
git add -- apps/desktop/src-tauri/src/transfer/records.rs apps/desktop/src-tauri/src/transfer/queue.rs docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 发送开始时报告获准序号与总字节"
```

### Task 2: 双端快照按获准条目计数并显示送达比例

**Files:**
- Modify/Test: `apps/desktop/src-tauri/src/transfer/{records,queue,receive}.rs`。
- Modify: `apps/desktop/src/transfer.ts`、`docs/data-transfer/README.md`。
- Test: `apps/desktop/tests/transfer.test.mjs`、`apps/desktop/tests/discovery-sync.mjs`。

**Interfaces:**
- Consumes: Task 1 的 `Sending`，`Incoming::accept(self, items: Vec<IncomingItem>) -> bool`，`TransferSnapshot::apply(&mut self, event: TransferEvent) -> Option<Update>`。
- Produces: `Inbox::finish(&mut self, id: Uuid, items: io::Result<Vec<IncomingItem>>, now: Instant) -> Result<(u32, u128), String>` 返回获准数与字节。沿用 `acceptedCount: number | null`、`fileCount: number`、`totalBytes: string` 和 `transferStatus(record: TransferRecord): string | undefined`。

- [ ] **Step 1: 写发送快照断言。** `queue::tests::early_events` 在现有 100 B 样本后追加 900 B 和 0 B 两项，模拟获准 `[0, 2]`，保留原进度和序号断言。`records::tests::zero_only_approved` 用 `sending_snapshot()` 构造 100 B 加空文件，令 `file_count = 2`，复用 `monotonic_updates` 的 `state` 闭包。

```rust
// early_events
assert_eq!(updates[1]["records"][0]["acceptedCount"], json!(null));
assert_eq!(updates[1]["records"][0]["totalBytes"], "1000");
for i in [2, 4] {
    let r = &updates[i]["records"][0];
    assert_eq!(json!([r["fileCount"], r["acceptedCount"], r["totalBytes"]]), json!([3, 2, "100"]));
}
assert_eq!(updates[3], json!({"transferId":id,"transferredBytes":"42"}));
// zero_only_approved，不注入 Progress
s.apply(state(TransferState::Sending { accepted_indices: vec![1], total_bytes: 0 })).unwrap();
s.apply(state(TransferState::Completed)).unwrap();
let r = &s.records[0];
assert_eq!((r.accepted_count, r.total_bytes, r.transferred_bytes), (Some(1), 0, 0));
```

- [ ] **Step 2: 写接收断言。** `receive::tests::accepted_zero` 复用 `prepare_failure_retries` 的 `Pair::offer_zero`、临时目录、队列和 `Job::Begin(id, vec![0], ...)`，这次让 `prepare` 成功。等待 `Job::Finish` 回复后取快照，关闭队列和服务。原 `prepare_failure_retries` 与 `late_prepare_case` 增加失败断言。

```rust
// accepted_zero
assert_eq!(result, Ok(()));
let r = &current.records[0];
assert_eq!((r.accepted_count, r.total_bytes, r.pending.is_none()), (Some(1), 0, true));
// prepare_failure_retries
assert_eq!(current.records[0].accepted_count, None);
// late_prepare_case
assert_eq!(snapshot.records[0].accepted_count, None);
```

- [ ] **Step 3: 写文案与旧脚本断言。** 在 `transfer.test.mjs` 新增 `partialDelivery`。同步修正 `discovery-sync.mjs` 的 `assertSend` 末尾旧空值预期，`assertReceive` 在第一轮完成后按 `first.transferId` 重读快照。两项脚本在 Task 3 校验调试目标后运行。

```js
// partialDelivery
const r = { ...snapshot(1, "42").records[0], fileCount: 3, acceptedCount: 2 };
const done = { ...r, state: { kind: "completed" } };
assert.equal(transferStatus(r), "↑ 42%");
assert.equal(transferStatus({ ...r, direction: "receive", state: { kind: "receiving" } }), "↓ 42%");
assert.equal(transferStatus(done), "已送达 2/3 个文件");
for (const acceptedCount of [3, null]) assert.equal(transferStatus({ ...done, acceptedCount }), "已送达");
assert.equal(transferStatus({ ...done, direction: "receive" }), "已接收");
// assertSend 和 assertReceive 分别断言
assert.deepEqual(records.map(r => r.acceptedCount), [2, null]);
assert.deepEqual([received.acceptedCount, received.totalBytes], [3, "65542"]);
```

- [ ] **Step 4: 验红。** `cargo test --locked -p local-first transfer::` 应见 `None` 或原总量，`node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 应见「已送达」缺少比例。
- [ ] **Step 5: 更新发送记录。** 在 `records.rs::TransferSnapshot::apply` 借用 `&state` 提取获准数和总量，再交给原映射。通过终态和重复状态检查后，在同一次 `changed()` 前写入两字段。长度用 `u32::try_from` 转换，单帧限制保证可表示。保留原 `file_count` 和 `first_file_name`，`Completed` 按获准总量补齐累计值，不另发进度。
- [ ] **Step 6: 更新接收记录。** 在 `receive.rs::Inbox::finish` 移交落地端前取 `items.len()`，只在 `accept` 成功后与 `slot.preparing` 的已选总量一同返回。`queue.rs::drive` 的 `Job::Finish` 成功分支同锁写 `accepted_count`、`total_bytes` 并清 `pending`，沿用原推送。待定、拒绝和获准前失败保持 `None`，答复失效或准备失败不登记选择。
- [ ] **Step 7: 更新发送完成文案。** `transfer.ts::transferStatus` 仅在发送完成且 `acceptedCount !== null && acceptedCount > 0 && acceptedCount < fileCount` 时返回「已送达 n/N 个文件」，其他完成文案和百分比算法不变。
- [ ] **Step 8: 验绿。** 重跑 Step 4 两条命令，新增和已有测试均通过，`pnpm build` 退出 0。
- [ ] **Step 9: 更新传输 README。** 写清原文件数、获准数从未知到确定的时点、净字节进度及部分送达文案。
- [ ] **Step 10: 提交双端统计与文案。**

```powershell
git add -- apps/desktop/src-tauri/src/transfer/records.rs apps/desktop/src-tauri/src/transfer/queue.rs apps/desktop/src-tauri/src/transfer/receive.rs
git add -- apps/desktop/src/transfer.ts apps/desktop/tests/transfer.test.mjs apps/desktop/tests/discovery-sync.mjs docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 按获准文件计算收发进度并显示送达数量"
```

### Task 3: 建立可复用的 Windows 双桌面夹具并验证全收

**Files:**
- Modify/Test: `apps/desktop/tests/discovery-sync.mjs`。
- Create/Test: `apps/desktop/tests/transfer-pair.mjs`。

**Interfaces:**
- Consumes: `launchDesktop(profile, debugPort, discoveryEnv, variant, pickFiles)`、`attach(app, debugPort, { timeout, inspect })`、`readSnapshot(cdp)`（发现快照）、`transferPortOf(pid)`、`stopAcceptanceDesktop(app, label)`。
- Produces: 在 `discovery-sync.mjs` 内提供 `withTransferPair(variant: "debug-exe" | "release", prepareFiles: typeof preparePairFiles, verify: typeof verifyFilePair): Promise<void>`。新模块导出 `preparePairFiles(label: "A" | "B", sourceDir: string): Promise<string[]>` 和 `verifyFilePair({ a, b, port, until }: Pair): Promise<void>` 作为两个回调。下述类型用作 JS 接口约定。

```ts
type Side = { app: ReturnType<typeof launchDesktop>, cdp: Awaited<ReturnType<typeof attach>>,
  pid: number, debugPort: number, transferPort: number, profile: string,
  downloads: string, files: string[], device: { deviceId: string, instanceId: string,
  displayName: string, platform: string } }
type Pair = { a: Side, b: Side, port: number, until: typeof until }
```

- [ ] **Step 1: 写双端用例。** `preparePairFiles` 在 A 的源目录生成 `文1.bin` 至 `文8.bin`，第 i 个用 `Buffer.alloc(i, i)`，共 36 B，B 暂返回 `[]`。`verifyFilePair` 验证隔离并调用模块内 `runPairTransfer(from: Side, to: Side, until: Pair["until"], indices: number[]): Promise<void>`，首轮传 A、B 和 `[0,1,2,3,4,5,6,7]`。

```js
for (const key of ["pid", "debugPort", "transferPort", "profile", "downloads"])
  assert.notEqual(a[key], b[key]);
assert.notEqual(a.device.deviceId, b.device.deviceId);
assert.notEqual(a.device.instanceId, b.device.instanceId);
assert.equal(new Set([a.debugPort, b.debugPort, a.transferPort, b.transferPort]).size, 4);
assert.deepEqual(await readdir(a.downloads), []);
assert.deepEqual(await readdir(b.downloads), []);
```

- [ ] **Step 2: 写全收验收断言。** `runPairTransfer` 在唯一对端行未选中时点击 `.device-row`，等 `.radar-header .send-button` 可用再点击。用 `until` 等对端 `dialog[open]` 和新的 `pending`，记录 ID，核实来源后点击框内 `.send-button`。按该 ID 轮询双方 `transfer_snapshot` 和 `.device-row .row-status` 至完成，按原序号从 `from.files` 取期望文件，`total` 为其字节和的十进制字符串。

```js
assert.deepEqual([sent.transferId, received.transferId], [id, id]);
assert.deepEqual([sent.peer.deviceId, received.peer.deviceId], [to.device.deviceId, from.device.deviceId]);
assert.deepEqual([sent.direction, received.direction], ["send", "receive"]);
for (const r of [sent, received]) {
  assert.deepEqual([r.state.kind, r.fileCount, r.acceptedCount, r.totalBytes, r.transferredBytes],
    ["completed", from.files.length, indices.length, total, total]);
  assert.equal("pending" in r, false);
}
assert.deepEqual([sendText, receiveText, total], ["已送达", "已接收", "36"]);
const paths = indices.map(i => from.files[i]);
assert.deepEqual((await readdir(to.downloads)).sort(), paths.map(p => basename(p)).sort());
for (const p of paths) assert.deepEqual(await readFile(join(to.downloads, basename(p))), await readFile(p));
```

- [ ] **Step 3: 接入用例并验红。** 在 `discovery-sync.mjs` 导入两个回调，扩展 `main` 参数与帮助为 `<Core test executable> --pair <debug-exe|release>`，沿用首参检查，不拉起 Core 对端。调用 `await withTransferPair(variant, preparePairFiles, verifyFilePair)`。重建 Debug，运行 `node $sync $peer --pair debug-exe` 应报 `withTransferPair is not defined`。
- [ ] **Step 4: 核对 CDP 归属。** 在共用 `attach` 保留 `timeout/inspect`。等指定调试端口监听，先用 `ownedProcesses`、`isDesktopProcess` 确认进程树内唯一桌面并赋给 `app.desktop`，用 `assertDesktopAndLoopback`、`assertCdpListener` 核对本轮 WebView2 子进程和回环地址。只连 `/json/list` 中唯一匹配预期来源的 page，Debug/dev 为 `devUrl`，Release 为 `releaseOrigin`。保持 WebSocket 主机、端口检查，核对页面来源后才操作，归属冲突直接失败。
- [ ] **Step 5: 实现双实例启动。** 复用 `withDiscoveryFixture` 中 `observeNetwork` 的做法，`bind` 动态 UDP 端口、`recordAnnouncements` 记录公告、`addMembership(group, loopback)` 加入组播。A、B 分别用 `mkdtemp` 新建 profile，在其中建源目录和空下载目录。逐端取 `freeDebugPort()`、启动并核对监听后再起另一端。共用 `LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT`，各自设置 `LOCAL_FIRST_DOWNLOAD_DIR`，以 `files = await prepareFiles(label, sourceDir)` 的 `JSON.stringify(files)` 传给 `launchDesktop` 的 `pickFiles`。沿用其独立 `WEBVIEW2_USER_DATA_FOLDER` 和 `LOCAL_FIRST_IDENTITY_DIR = join(profile,"identity-a")`，核对两份身份文件均存在。
- [ ] **Step 6: 验证互见再调用回调。** 每侧用 `transferPortOf(pid)` 匹配该进程启动后的 `JSON.parse(packet.wire).transferPort` 并取 `packet.device`。用 `assertSingleEndpoint`、`readSnapshot` 和 `observeRendered` 确认两端只看见对方，`peers` 精确等于 `[rowOf(other.device)]`。不假定 45679 归属，不按显示名或报文先后选设备。调用 `await verify({ a, b, port, until })`。
- [ ] **Step 7: 回收与报告。** 从创建第一份资源起用 `try/finally` 登记并逐项回收，启动第二端失败也关闭已开的 CDP、观察 socket 和两侧自有进程。复用 `stopAcceptanceDesktop` 与 `removeProfile` 的 PID、创建时间、路径和临时目录边界检查。验证本轮 PID 无残留监听、两目录已清理，保留用例与清理错误。仅成功返回后由 `main` 输出 `T04 desktop pair passed (debug-exe)` 或对应的 `(release)`。
- [ ] **Step 8: 验绿。** 外部 Vite 就绪后，依次运行 `node $sync $peer --pair debug-exe`、`node $sync $peer --send`、`node $sync $peer --receive`，预期分别输出 `T04 desktop pair passed (debug-exe)`、`T02 desktop send passed`、`T03 desktop receive passed`。
- [ ] **Step 9: 提交可独立复验的双实例全收场景。**

```powershell
git add -- apps/desktop/tests/discovery-sync.mjs apps/desktop/tests/transfer-pair.mjs
git diff --cached --check
git commit -m "test: 用隔离的双桌面实例验证文件全收"
```

### Task 4: 逐项勾选并验证部分送达

**Files:**
- Modify: `apps/desktop/src/transfer.ts`、`apps/desktop/src/receive-dialog.tsx`、`apps/desktop/src/index.css`。
- Test: `apps/desktop/tests/transfer.test.mjs`、`apps/desktop/tests/transfer-pair.mjs`、`apps/desktop/tests/discovery-sync.mjs`。
- Modify: `README.md`、`docs/init_design.md`、`docs/data-transfer/README.md`。

**Interfaces:**
- Consumes: `pendingReceives(records: readonly TransferRecord[]): PendingReceive[]`、`respondToTransfer(transferId: string, indices: number[]): Promise<void>`、Task 2 快照与 Task 3 的 `runPairTransfer`。
- Produces: `receiveChoice(files: readonly OfferedFile[], selected: ReadonlySet<number>): { indices: number[], all: boolean, mixed: boolean, label: string }`，内部组件 `ReceivePrompt({ head, queued, left }: { head: PendingReceive, queued: number, left: number }): React.JSX.Element`。现有 `ReceiveDialog` 入口不变。

- [ ] **Step 1: 写选择测试。** `transfer.test.mjs` 导入 `receiveChoice`，新增 `choiceUsesOriginalIndices`，用同名且序号不连续的文件验证点击顺序不改变提交顺序。保留 `respondUsesIndices` 的 IPC 参数断言。

```js
const files = [7, 2, 90].map(index => ({ index, name: "同名.bin", size: "0" }));
const choose = (...ids) => receiveChoice(files, new Set(ids));
assert.deepEqual(choose(2, 90, 7), { indices: [7, 2, 90], all: true, mixed: false, label: "接收" });
assert.deepEqual(choose(90, 7), { indices: [7, 90], all: false, mixed: true, label: "接收 2 个" });
assert.deepEqual(choose(), { indices: [], all: false, mixed: false, label: "接收" });
```

- [ ] **Step 2: 扩展双端用例。** `preparePairFiles` 在 B 按顺序生成 `样本.bin`（65,539 B，第 i 字节为 `i % 251`，i 从 0 起）、`跳过.bin`（1,048,576 B）、`空.txt`（0 B）。`verifyFilePair` 在全收后再调 `runPairTransfer(b, a, until, [0, 2])`。按 `indices.length === from.files.length` 区分全收与部分收的文案和字节断言。用 `cdp.evaluate` 从框内读取 `.receive-all input`、`.receive-file input`、`.receive-all .size` 和 `.send-button`，每次点击后等 React 更新。

```js
// 首轮 8 行，按默认选择接收
assert.ok(list.scrollHeight > list.clientHeight && list.clientHeight <= 168);
assert.equal(checked.filter(Boolean).length, 8);
assert.equal(allLabel, "全选");
// 反向，逐次取 [全选.checked, 全选.indeterminate, 已选提示, 接收文案, 接收.disabled]
assert.deepEqual(initial, [true, false, "已选 3 / 3", "接收", false]);
assert.deepEqual(none, [false, false, "已选 0 / 3", "接收", true]); // 点全选清空
assert.deepEqual([afterDisabledClick.transferId, afterDisabledClick.state.kind], [id, "waiting"]);
assert.deepEqual(restored, initial); // 再点全选
assert.deepEqual(partial, [false, true, "已选 2 / 3", "接收 2 个", false]); // 取消第二行
assert.deepEqual(selectedRows, [true, false, true]);
// 反向完成，沿用 Task 3 双端记录、目录精确集合和逐字节断言
assert.deepEqual([sendText, receiveText, total], ["已送达 2/3 个文件", "已接收", "65539"]);
assert.deepEqual((await readdir(to.downloads)).sort(), ["样本.bin", "空.txt"].sort());
```

- [ ] **Step 3: 验证在途总量与队首切换。** 在反向答复前给两页安装一次性记录用的 DOM 监听器，按 ID 收集 `transfers-changed` 的首个活动态和 `transfer-progress`，完成后移除。`discovery-sync.mjs::assertReceive` 在现有 `OFFER_PAIR` 刷新恢复后取消队首第二项，跨一次倒计时检查，再清空并点「拒绝」。保留原超时和下载目录断言。

```js
// runPairTransfer，两侧分别检查 sending / receiving，不能依赖轮询捕捉短暂状态
assert.deepEqual([active.fileCount, active.acceptedCount, active.totalBytes], [3, 2, "65539"]);
assert.ok(progress.length > 0 && progress.every(p => BigInt(p.transferredBytes) <= 65539n));
// assertReceive，readReceiveDialog(cdp) 增加 checked 数组和 acceptText
assert.deepEqual([afterTick.checked, afterTick.acceptText], [[true, false], "接收 1 个"]);
assert.deepEqual([nextDialog.checked, nextDialog.acceptText], [[true, true], "接收"]);
assert.equal(restoredDeadline, next.pending.expiresAt);
```

- [ ] **Step 4: 验红。** `node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 缺 `receiveChoice` 导出。保持外部 Vite，`node $sync $peer --pair debug-exe` 找不到默认勾选行，`node $sync $peer --receive` 缺第二项复选框。
- [ ] **Step 5: 实现选择派生。** `transfer.ts` 按清单顺序遍历 `file.index` 并用集合判断，生成 Step 1 的结果。只在部分选择时显示数量，全选与空选均为「接收」。
- [ ] **Step 6: 隔离队首。** `receive-dialog.tsx` 的 `ReceiveDialog` 保留排队、到期时钟与超时提示，渲染 `key={head.transferId}` 的 `ReceivePrompt`。把原生模态框、保存错误、忙碌保护与选择集合放入该组件，挂载时默认全选并打开，卸载时关闭。新快照或倒计时不重置同笔选择，迟到回复不改变下一笔。保存失败恢复原选择。
- [ ] **Step 7: 绑定交互。** 用原生 `label` 和受控 checkbox，`.receive-all` 显示「全选」和「已选 n / N」，通过 DOM ref 同步 `indeterminate`，部分时点全选恢复全部。每个 `.receive-file` 保留原名、大小和原序号键，切换时复制集合。标题仍显示整份数量和大小。忙碌或到期禁用所有操作，空选额外禁用接收并阻止提交，只有「拒绝」传 `[]`。非空接收只提交一次当前 `indices`。
- [ ] **Step 8: 对齐原型。** `index.css` 保留 `.file-list` 最高 168px 和滚动，首行单独用 `.receive-all`，与文件行共用 `16px minmax(0, 1fr) auto` 三列、15px 复选框与主题强调色。长文件名省略，名称与大小选择器仍只统计文件行。
- [ ] **Step 9: 验绿与工作区检查。** 根目录逐条执行，预期测试无失败，构建及检查退出 0，Core 依赖过滤无输出。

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

- [ ] **Step 10: 复验 Debug。** 重建 Debug，外部 Vite 就绪后顺序执行。预期 `T04 desktop pair passed (debug-exe)`、T01/T02/T03 桌面收发、原发现同步、重试、恢复和 `T07 Windows offline lifecycle passed (debug-exe)` 全部通过。双端清理后再运行占位测试。

```powershell
node $sync $peer --pair debug-exe
node $sync $peer --transfer
node $sync $peer --send
node $sync $peer --receive
node $sync $peer
node $sync $peer --retry
node $sync $peer --recovery
node $sync $peer --acceptance debug-exe
```

- [ ] **Step 11: 复验开发与 Release。** 只关闭自己启动的外部 Vite，确认 15675 释放。保留 `LOCAL_FIRST_TEST_DEV_PORT`，清掉 Debug 覆盖。开发生命周期结束并释放端口后构建 Release。预期两次 `T07 Windows offline lifecycle passed` 分别带 `(dev)`、`(release)`，无外部 Vite 时 `T04 desktop pair passed (release)`。

```powershell
Remove-Item -LiteralPath Env:TAURI_CONFIG -ErrorAction SilentlyContinue
node $sync $peer --acceptance dev
pnpm tauri build --no-bundle
node $sync $peer --acceptance release
node $sync $peer --pair release
```

- [ ] **Step 12: 同步已有说明。** 根 README 和 `docs/init_design.md` 的当前能力改为逐笔确认、可全收或部分接收，所选文件保存到「下载」。传输 README 更新开头与接收段的「全部序号」限制，写明选择规则、`--pair` 用法和实际通过、失败、未验证项，区分双桌面实收与开发生命周期。真实系统多选框等原生项未测就明确标注。协议、导航和总任务清单不改。
- [ ] **Step 13: 提交逐项选择、验收与说明。**

```powershell
git add -- apps/desktop/src/transfer.ts apps/desktop/src/receive-dialog.tsx apps/desktop/src/index.css
git add -- apps/desktop/tests/transfer.test.mjs apps/desktop/tests/transfer-pair.mjs apps/desktop/tests/discovery-sync.mjs
git add -- README.md docs/init_design.md docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 支持逐项接收并验证双桌面部分送达"
```
