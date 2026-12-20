# T05 扫描图与侧栏显示进度 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 用户在扫描图和侧栏看到同一设备的收发方向、按获准字节汇总的进度，以及按时恢复或保留的结束标记。

**Architecture:** 桌面记录首次进入终态的时间，刷新后沿用原截止点。React 共用一次收发订阅，完整快照更新确认框和设备记录，进度增量只通知对应设备的图标和侧栏行。用独立 Core 对端实传，另用可控的 DOM 事件复验乱序、并发和标记切换。

**Tech Stack:** Rust 2024、Serde、Tauri 2、React 19、TypeScript、SVG、CSS、Node.js 22.22.2、pnpm 10.33.0、Windows WebView2 CDP。

**Spec:** [T05](file-transfer-tasks.md#t05-扫描图与侧栏显示进度) · [设备上的进度](../specs/file-transfer-design.md#设备上的进度) · [状态文案](../specs/file-transfer-design.md#状态文案) · [页面接口](../specs/file-transfer-design.md#页面接口) · [原型](../specs/file-transfer-prototype.html) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- 只依赖 T02、T03。保留 T04 的获准总量和完成文案、T06 拖放目标、T07 取消和 T08 重发入口。按钮范围仍取全部相关记录。面板、移除命令和压测留给 T10、T11。总任务清单由协调者维护。
- 复用 `transfer_snapshot`、`transfers-changed` 和 `transfer-progress`。每笔首块立即上报，之后至少间隔 250 毫秒。三笔并发约每秒 12 条进度，不轮询、不新增命令、权限、依赖或 Core 协议字段。文件路径和内容不进入页面。
- 用完整 `peer.deviceId` 分组，`transferId` 区分各笔。字节为十进制字符串。设备离线时沿用发现规则移除图标和行，收发记录与 TCP 连接保持。每页仍为 8 台。
- 仅用本轮启动且校验 PID 与目标的 WebView2 CDP、精确控件接口或进程内测试。禁止全局键鼠输入（SendKeys、SendInput、模拟粘贴等）、剪贴板、抢焦点或向其他窗口输入。无法安全完成的原生项记为未验证。

## Review Focus

1. 同名设备同时传输时，只有目标设备的两处显示更新，其他设备、队首确认和选择不受影响（Task 2、3）。
2. 进度先于发送状态到达、旧快照晚到或记录已移除时，保留有效累计值，不能回退或复活记录（Task 2）。
3. 同设备大小悬殊、零字节或超过安全整数的多笔收发，按获准字节合计，100% 仍等终态（Task 2、3）。
4. 长传输结束后刷新或收到无关快照，5 秒和 3 秒均从终态起算，旧计时器不能撤掉新状态（Task 1、2、3）。
5. 一笔失败被更高优先级遮住后应恢复。新入站不清错，新发送成功登记后旧错误不再出现（Task 2、3）。

---

## 文件分工与 Windows 准备

`transfer/records.rs` 和 `transfer/queue.rs` 补终态时间，`transfer.ts` 管单次订阅与增量合并。新增 `peer-progress.ts` 管设备汇总、订阅与过期，`main.tsx` 持有实例，`device-list.tsx`、`index.css` 展示。`transfer.test.mjs` 测事件和时间边界，`discovery-sync.mjs` 管实例与实传，新增 `transfer-progress.mjs` 测两处 DOM。每次提交只暂存本任务改动，共享文件有其他变更时用 `git add -p` 分开。

在仓库根目录使用独立 PowerShell，首次执行 `pnpm install --frozen-lockfile` 和 `cargo fetch --locked --target x86_64-pc-windows-msvc`。按[端口说明](../../device-discovery/README.md#验证范围)，本机排除 1420，仅设置当前进程，不改系统、WinNAT 或项目默认端口。下文「重建 Debug」执行整段，预期构建退出 0 且取得本轮 Core 测试程序。

```powershell
$env:LOCAL_FIRST_TEST_DEV_PORT = '15676'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15676"}}'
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

Debug 验收另起专用终端运行 `pnpm --dir apps/desktop dev --port 15676`，记录进程树，确认由本轮 Vite 监听 `127.0.0.1:15676`。端口被占用时等待释放再试。`--transfer` 自行占位回环 TCP 45679，冲突时等释放后单独复测，勿终止其他工作树进程。

### Task 1: 让刷新后的结束标记沿用原截止时间

**Files:**
- Modify/Test: `apps/desktop/src-tauri/src/transfer/records.rs`、`apps/desktop/src-tauri/src/transfer/queue.rs`
- Modify: `apps/desktop/src/transfer.ts`、`docs/data-transfer/README.md`

**Interfaces:**
- Consumes: `TransferSnapshot::apply(&mut self, event: TransferEvent) -> Option<Update>`、`RecordState::is_terminal(&self) -> bool`。
- Produces: `TransferRecord.ended_at: Option<u64>`，页面 `TransferRecord.endedAt?: number`，终态首次被桌面接受时的 Unix 毫秒。`startedAt` 只表示开始时间，单靠它无法恢复刷新前剩余的展示时间。

- [ ] **Step 1: 写终态时间测试。** 在 `records.rs` 增加 `terminal_time_once`，用 `sending_snapshot()` 分别注入 `Completed`、`Rejected(Declined)`、`Failed(Protocol)`、`Cancelled { by: Sender, reason: User }`。`id` 为 `Uuid::from_u128(1)`。在 `clears_pending` 补接收断言，在 `queue.rs::early_events` 复核实际发布。

```rust
// terminal_time_once，s 为每轮新快照
assert!(json!(s)["records"][0].get("endedAt").is_none());
let update = s.apply(TransferEvent::State { transfer_id: id, state }).unwrap();
let ended = json!(update)["records"][0]["endedAt"].as_u64().unwrap();
assert!(ended > 1);
assert!(s.apply(TransferEvent::State { transfer_id: id, state: TransferState::Waiting }).is_none());
assert_eq!(json!(s.changed())["records"][0]["endedAt"], ended);
// clears_pending，终态与 Receiving 分开
assert_eq!(json!(snapshot.records[0])["endedAt"].is_u64(), snapshot.records[0].state.is_terminal());
// early_events
assert!(updates[2]["records"][0].get("endedAt").is_none());
assert_eq!(updates[3], json!({"transferId":id,"transferredBytes":"42"}));
assert!(updates[4]["records"][0]["endedAt"].is_u64());
```

- [ ] **Step 2: 验红。** `cargo test --locked -p local-first transfer::` 应在终态缺少 `endedAt` 处失败。
- [ ] **Step 3: 补时间字段。** `records.rs` 的接收入站、测试构造和 `queue.rs` 的发送登记都初始化为 `None`，Serde 用 `skip_serializing_if = "Option::is_none"`。在 `apply` 排除未知、重复和已结束事件后，仅当 `next.is_terminal()` 时按 `queue.rs` 的 `SystemTime::now()` 方式写一次时间。保留完成补齐字节、清除 pending 和单次 `changed()`。同步 TypeScript 可选字段。
- [ ] **Step 4: 验绿。** 重跑 Step 2，确认上述三项执行且 0 failed。`pnpm build` 应完成类型检查与 Vite 构建。
- [ ] **Step 5: 更新快照说明。** 在传输 README 现有页面接口段补充 `endedAt` 的单位、出现条件及刷新语义，进度事件仍只含 ID 和累计字节。
- [ ] **Step 6: 提交终态时间。**

```powershell
git add -- apps/desktop/src-tauri/src/transfer/records.rs apps/desktop/src-tauri/src/transfer/queue.rs apps/desktop/src/transfer.ts docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 在桌面快照保留首次终态时间"
```

### Task 2: 汇总同设备记录并按设备通知进度

**Files:**
- Create: `apps/desktop/src/peer-progress.ts`
- Modify: `apps/desktop/src/transfer.ts`
- Test: `apps/desktop/tests/transfer.test.mjs`

**Interfaces:**
- Consumes: Task 1 的 `TransferRecord`、`mergeTransfer(current: TransferSnapshot | undefined, next: TransferSnapshot | TransferProgress): TransferSnapshot | undefined`。保留 `transferStatus(record: TransferRecord): string | undefined` 的单笔文案。
- Produces: `transfer.ts` 的 `subscribeTransfers(onSnapshot: (next: TransferSnapshot) => void, onError: (error: unknown) => void, onProgress?: (record: TransferRecord) => void): () => void`。提供第三参时仅完整快照走第一参，省略时保持原两参行为。
- Produces: `peer-progress.ts` 只用 `import type` 引入记录类型，导出下列类型、`summarizePeer(records: readonly TransferRecord[], now: number): PeerSummary | undefined`（输入为一台设备的登记顺序）和 `createPeerProgress(): PeerProgress`。

```ts
type PeerSummary =
  | { kind: "moving"; arrow: "↑" | "↓" | "⇅"; percent: number }
  | { kind: "waiting" | "error"; record: TransferRecord }
  | { kind: "done" | "local"; record: TransferRecord; expiresAt: number };
type PeerProgress = {
  replace(records: readonly TransferRecord[]): void;
  update(record: TransferRecord): void;
  get(deviceId: string): PeerSummary | undefined;
  subscribe(deviceId: string, notify: () => void): () => void;
  dispose(): void;
};
```

- [ ] **Step 1: 写 `progressAcrossStates`。** 复用 `subscribeBeforeRead` 的 EventTarget、延迟初读和清理。新订阅以 `snapshots`、`updates` 分收两类回调。按序派发 8 号 waiting 快照、进度 42、9 号 sending 快照（字节仍为 0）、进度 55、55、54、未知 ID、旧 8 号快照、10 号 completed（100）、进度 110、11 号空快照、进度 120。最后释放 7 号初读。保留两参测试。

```js
assert.deepEqual(snapshots.map(s => [s.sequence, s.records[0]?.transferredBytes]),
  [[8, "0"], [9, "42"], [10, "100"], [11, undefined]]);
assert.deepEqual(updates.map(r => [r.state.kind, r.transferredBytes]),
  [["waiting", "42"], ["sending", "55"]]);
assert.deepEqual(commands, ["transfer_snapshot"]);
```

- [ ] **Step 2: 验红。** `node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs` 应显示旧实现仍向第一参推送进度，第三参未收到记录。
- [ ] **Step 3: 写 `weightedDirections` 和 `priorityAndExpiry`。** 从 `snapshot(1,"80").records[0]` 派生 `out`（80/100）和 `inc`（receive/receiving，30/300，fileCount 3、acceptedCount 2）。以下各笔 ID 唯一。`wait` 为入站 waiting，`error` 为发送 rejected/declined，`done` 为入站 completed，`local` 为本端 cancelled/user。终态均设 `endedAt=10000`，原始 `startedAt=1`。`next` 为新发送，startedAt 10001，完成于 10002。

```js
const at = (records, now = 10000) => summarizePeer(records, now);
assert.deepEqual(at([out, inc, wait, error, done]), {kind:"moving", arrow:"⇅", percent:27});
assert.deepEqual(at([inc]), {kind:"moving", arrow:"↓", percent:10});
assert.deepEqual(at([out, {...inc, direction:"send", state:{kind:"sending"}}]),
  {kind:"moving", arrow:"↑", percent:27});
assert.equal(at([{...out, transferredBytes:"0", totalBytes:"0"}]).percent, 0);
assert.equal(at([{...out, transferredBytes:"9007199254740992", totalBytes:"9007199254740993"}]).percent, 99);
assert.deepEqual(at([{...out, transferredBytes:"101"}]), {kind:"moving", arrow:"↑", percent:100});
assert.equal(at([error, done, wait]).record, wait);
assert.equal(at([error, done]).record, error);
assert.equal(at([error, done], 70000).record, error);
assert.equal(at([error, next], 10003).record, next);
assert.equal(at([error, next], 15002), undefined);
assert.equal(at([{...error, endedAt:10003}, next], 15002).kind, "error");
assert.equal(at([done], 14999).kind, "done");
assert.equal(at([done], 15000), undefined);
assert.equal(at([local], 12999).kind, "local");
assert.equal(at([local], 13000), undefined);
assert.equal(at([{...error, direction:"receive"}]).kind, "local");
for (const state of [{kind:"rejected",reason:"timeout"}, {kind:"failed",reason:"io"},
  ...["user","shutdown"].map(reason => ({kind:"cancelled",by:"peer",reason}))])
  assert.equal(at([{...out, state, endedAt:10000}], 70000).kind, "error");
```

- [ ] **Step 4: 写 `onlyOnePeerNotified`。** 用 `t.mock.timers.enable({apis:["Date","setTimeout"], now:10000})`。A、B 同名，ID 分别为 52 个 A 和 51 个 A 加 Q。B 的 `other` 用独立传输 ID。`store.replace([out,other])` 后订阅 A 两次、B 一次，计数 `pin,row,b`，保存 B 的引用。测试末尾退订、销毁并恢复时钟。

```js
store.update({...out, transferredBytes:"90"});
assert.deepEqual([pin, row, b], [1,1,0]);
assert.equal(store.get(B), previousB);
store.replace([done, other]);
t.mock.timers.tick(4000);
const reloaded = createPeerProgress();
reloaded.replace([done]);
assert.equal(reloaded.get(A).expiresAt, 15000);
store.replace([{...done}, other]);
t.mock.timers.tick(1000);
assert.equal(store.get(A), undefined);
assert.equal(reloaded.get(A), undefined);
reloaded.dispose();
store.replace([{...local, endedAt:15000}, other]);
t.mock.timers.tick(2999);
assert.equal(store.get(A).kind, "local");
store.replace([inc, other]);
t.mock.timers.tick(1);
assert.equal(store.get(A).arrow, "↓");
store.replace([other]);
assert.equal(store.get(A), undefined);
```

- [ ] **Step 5: 验红。** 导入 `../src/peer-progress.ts` 后重跑 Step 2，应缺少该模块。
- [ ] **Step 6: 分流增量。** `transfer.ts` 提取 `advanceProgress(record: TransferRecord | undefined, next: TransferProgress): TransferRecord | undefined`，仅同 ID、活动态且字节严格变大时返回新记录，供 `mergeTransfer` 与订阅共用。订阅私有快照用独立数组，完整快照调用 `mergeTransfer` 后重建 ID 到下标的 Map，保留更大的累计值，序号不增则忽略。增量只替换命中槽位，不改序号。对外发快照时浅拷贝数组，避免污染旧快照。保留先订阅再微任务初读、清理和迟到响应保护。
- [ ] **Step 7: 实现 `summarizePeer`。** 先取全部 sending/receiving，仅用其 `totalBytes` 和 `transferredBytes`，不从文件数推算。用 `BigInt` 先求和再乘 100 整除，限制在 0 至 100，分母零取 0。只按活动方向选箭头。活动集合固定时单调，加入或离开一笔后按新集合重算。其次取最后登记的 connecting/waiting。
- [ ] **Step 8: 实现终态选择。** 失败优先于短暂反馈，同级按 `endedAt` 最新、同毫秒取后登记者。发送被拒、超时、failed 和 peer 取消或退出归 error。该设备后续发送的 `startedAt` 晚于错误结束时才清掉旧错误，同毫秒按登记顺序判断。新入站、选择文件取消或预检失败不清错。completed 归 done，保留 5000 ms。本端取消归 local，保留 3000 ms。设计未单列本机主动拒收，暂沿用「已拒绝」并按 local 恢复。只判断最新短暂反馈，到期返回 undefined，不回放更早记录。移除或替换以新快照为准，展示过期不删底层记录。
- [ ] **Step 9: 实现 `createPeerProgress`。** 完整快照按设备分组，缓存每组摘要及在传记录。增量按设备和传输 ID 更新，仅重算该组在传项。等待期间的累计由 Step 6 留给下一帧。`get` 返回缓存引用，显示不变不通知。每个短暂标记只设一个按 `expiresAt - Date.now()` 计算的定时器，回调核对当前 ID、截止点再撤销。换状态、移除与 `dispose` 清理计时器，退订只移除对应回调。
- [ ] **Step 10: 验绿。** 重跑 Node 测试及 `pnpm build`，预期 0 fail，既有 `mergeOutOfOrder`、`subscribeBeforeRead`、收发文案和新用例均通过，类型检查通过。
- [ ] **Step 11: 提交汇总和订阅。**

```powershell
git add -- apps/desktop/src/transfer.ts apps/desktop/src/peer-progress.ts apps/desktop/tests/transfer.test.mjs
git diff --cached --check
git commit -m "feat: 按设备汇总收发进度并隔离增量通知"
```

### Task 3: 同步展示扫描图和侧栏并验收真实双向收发

**Files:**
- Modify: `apps/desktop/src/main.tsx`、`apps/desktop/src/transfer.ts`、`apps/desktop/src/device-list.tsx`、`apps/desktop/src/index.css`
- Create/Test: `apps/desktop/tests/transfer-progress.mjs`
- Modify/Test: `apps/desktop/tests/discovery-sync.mjs`
- Modify: `README.md`、`docs/init_design.md`、`docs/data-transfer/README.md`、`docs/device-discovery/README.md`

**Interfaces:**
- Consumes: Task 2 的 `PeerProgress`、`PeerSummary`、`subscribeTransfers`、`transferStatus`。沿用 `withDiscoveryFixture(peerExe, verify, options)`、`installProbe(gateResponses, snapshotError)`、`reload(cdp, oldTimeOrigin)`、`twoFrames(cdp)`、`readProbe(cdp)` 和 `until(probe, description, timeout)`。
- Produces: `useTransfers(progress: PeerProgress): TransferSnapshot | undefined` 返回最近完整快照。`DeviceList(props: { records: readonly TransferRecord[]; progress: PeerProgress }): React.JSX.Element`，`PinMarker(props: { platform: Platform; summary?: PeerSummary }): React.JSX.Element`。`node $sync $peer --progress debug-exe` 和 `--progress release` 分别复验两种构建。

- [ ] **Step 1: 限定验收实例。** 在 `discovery-sync.mjs` 复用其他任务已有的同等校验，缺少时补在共用 `attach`。用 `ownedProcesses(app)`、`isDesktopProcess` 找到本次进程树内唯一匹配路径的桌面 PID 并设 `app.desktop`。`assertDesktopAndLoopback`、`assertCdpListener` 核实调试端口唯一监听属于该实例的 WebView2，再连接预期源唯一的 page（Debug/dev 用 `devUrl`，Release 用 `releaseOrigin`）。核对 WebSocket 主机、端口和目标 ID，连接后先断言 `assert.equal(await cdp.evaluate("location.origin"), expectedOrigin)`。不符关闭连接并中止，保留原 `inspect`、超时和清理。
- [ ] **Step 2: 增加测试入口。** 在 `main` 参数校验、usage 和分支中加入 `--progress <debug-exe|release>`，不改发现的 `--retry`。依次用 `withDiscoveryFixture` 跑两个独立场景 `async function assertProgressUi(fixture)`（`{acceptance:variant}`）和 `async function assertProgressDuplex(fixture)`（另传 `pick:"files", receive:true`）。均按 `assertSend` 注入探针、reload 并等首次读取。两次清理均通过后才打印 `T05 desktop progress passed (debug-exe)` 或 `(release)`。
- [ ] **Step 3: 写双视图读数。** `transfer-progress.mjs` 导出 `async function readDeviceProgress(cdp, deviceId)`。在单次 evaluate 中以完整 `data-device-id` 找 `.peers .pin` 和 `.device-row`，返回 `pin,row` 两处状态文本、`dash`（`.pin-ring .value` 的 stroke-dasharray）、`width`（`.row-bar > span` 内联宽度）、`waiting`（虚线与不定条均存在）、`badge`（done/failed）和 `selected`（两处 aria-pressed）。缺值统一 null。读取真实 DOM，不从事件反推显示值。
- [ ] **Step 4: 写 `progressFrames`。** 同文件导出 `async function progressFrames({cdp, discovery, transfers, twoFrames, until})`，传入 `await readSnapshot(cdp)` 和 `(await readProbe(cdp)).transfer.reads[0]`。参照 `assertDeviceControls` 派发同名 A、B 的 `discovery-changed`，以递增序号派发 `transfers-changed`。各场景用新 ID，B 始终有独立的在传记录，增量只发 `transfer-progress`，每次等两帧再读。给 A 单笔 sending 依次传 0、42、41、100/100，再切为单笔 receiving 42/100。按 Task 2 构造 out、inc、等待和失败记录。对 out 推 90、对 inc 推 210、过期的 30。对 B 两节点仅在增量期间设 MutationObserver，结束断开。

```js
assert.deepEqual(single.map(v => [v.pin, v.row, v.badge]), [0,42,42,100].map(p => ["↑ "+p+"%", "↑ "+p+"%", null]));
assert.deepEqual([receive.pin, receive.row], ["↓ 42%", "↓ 42%"]);
assert.deepEqual(both.map(v => [v.pin,v.row,v.dash,v.width]),
  [27,30,75,75].map(p => ["⇅ "+p+"%", "⇅ "+p+"%", p+" 100", p+"%"]));
assert.equal(mutationsB, 0);
assert.deepEqual(both.at(-1).selected, ["true","true"]);
// assertProgressUi 和 assertProgressDuplex 各自在场景结束时从 readProbe 取 transfer
assert.deepEqual(transfer.active, [1,1]);
assert.equal(transfer.reads.length, 1);
assert.equal(transfer.nativeListens, 0);
```

- [ ] **Step 5: 写 `progressFrames` 的状态与布局断言。** 逐帧切换连接、双方等待、失败、完成和本端取消。用 `Date.now()` 设 `endedAt`，短读配合 `until` 等消失（超时 8 秒），精确边界由 Task 2 覆盖。错误超过 5 秒仍保留，插入新的发送后清除。移除记录再发迟到进度，标记不能复活。A 发送中下线，推 90/100，再让同 ID 重上线。用 `Emulation.setDeviceMetricsOverride` 检查 800×540 和 320×400，点击本页主题按钮切换明暗，传输中测几何、失败时测角标色，`finally` 清除覆盖。

```js
assert.deepEqual(waits.map(v => [v.row,v.waiting]), [["连接中",true],["等待对方确认",true],["请求发送",true]]);
assert.deepEqual([rejected.row, after5s.badge, newSend.badge], ["对方已拒绝","failed",null]);
assert.deepEqual([done.row,done.badge,expired.pin,expired.row], ["已接收","done",null,null]);
assert.deepEqual([local.row,local.badge,after3s.row,removed.pin], ["已取消",null,null,null]);
assert.deepEqual([offlinePinCount,offlineRowCount,back.pin,back.row], [0,0,"↑ 90%","↑ 90%"]);
assert.equal(d, expectedRingPath); // Step 10 的原型路径，getAttribute("d")
assert.deepEqual([ringWidth,ringHeight,barHeight], [compact?48:64,compact?48:64,3]);
assert.ok(centerDeltaX <= 1 && centerDeltaY <= 1 && insidePlot && insideRow);
assert.equal(errorBackground, dark ? "rgb(255, 175, 162)" : "rgb(159, 50, 40)");
```

- [ ] **Step 6: 写 `assertProgressDuplex` 实传。** 按 `assertSend` 让 B `LISTEN`，核对端口和 `listenPorts`。B `NEXT`，A 发送测试文件，等 PENDING、`ACCEPT`、等 RECEIVING，暂不 DRAIN。记录 A 的单笔进度。仅在此测试页临时包装 `window.dispatchEvent`，从入站 waiting 快照取 `incomingId`，暂存其 completed 快照及之后的收发事件，其余照常派发。让同一 B 执行 `OFFER_FILES`，确认入站框与出站进度并存，再点击 `dialog[open] .send-button`。等首块进度和暂存终态，读双向汇总，在 finally 恢复派发函数并按序释放。读出站单笔，立即 DRAIN，整个暂停小于 15 秒 I/O 时限。等 RECEIVED、FILE_RESULTS，复用 `assertReceive` 的目录及逐字节校验，B 的 DRAIN 自带出站逐字节校验。

```js
assert.match(outgoing.pin, /^↑ (99|100)%$/u);
assert.equal(outgoing.row, outgoing.pin);
assert.match(duringOffer.row, /^↑ (99|100)%$/u);
assert.match(duplex.pin, /^⇅ (99|100)%$/u);
assert.equal(duplex.row, duplex.pin);
assert.match(remaining.row, /^↑ (99|100)%$/u);
assert.deepEqual([receivedId, results[incomingId]], [pendingId, "completed"]);
assert.deepEqual([final.pin, final.row, final.badge], ["已送达","已送达","done"]);
```

- [ ] **Step 7: 验红。** 重建 Debug，启动专用 Vite，运行 `node $sync $peer --progress debug-exe`，预期通过目标核验后缺扫描图状态或进度环。运行 `--send` 时保留原有的「已送达」刷新断言。
- [ ] **Step 8: 接入单一订阅。** `main.tsx` 的 App 以 `useState(createPeerProgress)` 持有稳定实例，传给 `useTransfers` 与 DeviceList。`transfer.ts` 用类型导入，快照回调先 `progress.replace(next.records)` 再 `setSnapshot(next)`，第三参只调用 `progress.update(record)`。清理先停订阅再 dispose，兼容 StrictMode 重挂。ReceiveDialog 与设备操作仍接收完整记录。
- [ ] **Step 9: 接入设备组件。** `device-list.tsx` 给两个 PeerButton 传同一 `progress`，根按钮均设 `data-device-id={peer.deviceId}`。以 `useSyncExternalStore` 订阅该 ID 并取 `progress.get(id)`，用 `useCallback` 稳定订阅函数。移除展示用的 `latestByPeer` 与 `transfer` 单笔属性。moving 显示「箭头 空格 整数%」，其他状态复用 `transferStatus`，两处分别用 `.pin-status`、`.row-status`。保留原生按钮、选择、标题、平台图标和已有拖放提示优先级。本机及确认框不传 summary。
- [ ] **Step 10: 按原型绘制。** `PinMarker` 内加装饰性 `svg.pin-ring`，`viewBox="0 0 64 64"`，两条 path 共用下列 d。moving 显示 track 和 value，`pathLength="100"`，`strokeDasharray` 为「百分数 空格 100」，零时隐藏前景，100% 在途仍无对勾。waiting 仅显示流动虚线。done 显示满环与右上角 `.pin-badge.done` 对勾，error 只显示 `.pin-badge.failed` 的红底 !，local 只显示弱色文字。侧栏只在 moving 和 waiting 时加 `.row-bar > span`，后者加 `data-indeterminate`。装饰元素 aria-hidden 且不拦截点击。

```text
M32,3 H41 A20,20 0 0 1 61,23 V41 A20,20 0 0 1 41,61 H23 A20,20 0 0 1 3,41 V23 A20,20 0 0 1 23,3 Z
```

- [ ] **Step 11: 适配主题和窗口。** `index.css` 将 64px 环绝对居中于 48px、圆角 15px 的图标，36px 紧凑图标配 48px 环。描边 3px、圆头，虚线 2.5px、间隔 `5 6`，0.9s 线性循环到偏移 -11。角标 20px，top/right -9px。状态行至少 54px，细条高 3px，左 39px、右 9px、底 5px，给并列操作留位。进度过渡 250ms，不定条宽 35%、周期 1.4s。用现有 `--ring`、`--accent`、`--danger`、`--muted` 等主题色。紧凑及密集布局下限制长文案宽度，完整文案可悬停查看。`prefers-reduced-motion: reduce` 停止动画和过渡，保留静态状态。
- [ ] **Step 12: 验绿并复查构建。** 以下逐条退出 0，测试无失败，依赖过滤无输出。确认执行的是含新场景的 Node 测试。

```powershell
node --experimental-strip-types --test apps/desktop/tests/transfer.test.mjs
pnpm build
pnpm format:check
pnpm lint
cargo test --locked -p local-first transfer::
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all | Select-String 'tauri'
```

- [ ] **Step 13: 复验 Debug。** 重建 Debug，保持外部 Vite 运行。以下依次预期 T05 desktop progress、T01 desktop transfer、T02 desktop send、T03 desktop receive（含 60 秒超时）、T04 发现同步、T05 发现重试、T06 网络恢复、T07 离线生命周期均 passed。核对明暗主题下角标与文字、进度单调、完成与取消恢复、清理无残留。

```powershell
node $sync $peer --progress debug-exe
node $sync $peer --transfer
node $sync $peer --send
node $sync $peer --receive
node $sync $peer
node $sync $peer --retry
node $sync $peer --recovery
node $sync $peer --acceptance debug-exe
```

- [ ] **Step 14: 复验开发和 Release。** 仅按已核验 PID 关闭本轮外部 Vite，确认 15676 空闲。保留 `LOCAL_FIRST_TEST_DEV_PORT`，清除 Debug 覆盖，等开发脚本回收进程后再构建。预期出现 `T07 Windows offline lifecycle passed (dev)`，构建退出 0，无 Vite 时出现 `T07 Windows offline lifecycle passed (release)` 和 `T05 desktop progress passed (release)`。

```powershell
Remove-Item -LiteralPath Env:TAURI_CONFIG -ErrorAction SilentlyContinue
node $sync $peer --acceptance dev
pnpm tauri build --no-bundle
node $sync $peer --acceptance release
node $sync $peer --progress release
```

- [ ] **Step 15: 更新现有说明。** 传输 README 在「状态与进度」写汇总、截止与清错规则，替换「验证范围」中最近一笔的描述，记录实际执行的命令、构建模式、失败和未验证项。区分可控 DOM 事件、独立 Core 对端实传与生命周期。根 README 和 `docs/init_design.md` 的当前能力摘要补一句设备进度，发现 README 的「功能与操作」链接到传输规则并说明离线行为。保留其他任务的能力和实测结论。无新增正式文档，不改导航、协议或总清单。
- [ ] **Step 16: 提交界面、验收和说明。** 核对暂存区仅含 T05，`git diff --cached --check` 无输出再提交。

```powershell
git add -- apps/desktop/src/main.tsx apps/desktop/src/transfer.ts apps/desktop/src/device-list.tsx apps/desktop/src/index.css
git add -- apps/desktop/tests/discovery-sync.mjs apps/desktop/tests/transfer-progress.mjs
git add -- README.md docs/init_design.md docs/data-transfer/README.md docs/device-discovery/README.md
git diff --cached --check
git commit -m "feat: 同步显示扫描图和侧栏的收发进度与结果"
```
