# T11 本机综合验收 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在一台 Windows 电脑上复验文件收发、设备发现和构建，留下能分辨通过、失败与未验证的证据。

**Architecture:** 复用 WebView2 双桌面夹具，补齐真实双向收发与中止场景。两个 Release 主进程分别计量，另用仅改变发送端读法的 Core 回环测试估计异步读取影响。独立 Core 对端、合成事件和 Windows 原生观察分别记录。

**Tech Stack:** Windows 11 x64、Rust MSVC、Tokio、Tauri 2、WebView2 CDP、Node.js 22.22.2、pnpm 10.33.0、PowerShell。

**Spec:** [T11 及实机待验](file-transfer-tasks.md#t11-本机综合验收) · [文件收发设计](../specs/file-transfer-design.md#验收) · [开销估算](../specs/file-transfer-design.md#开销估算) · [交互原型](../specs/file-transfer-prototype.html) · [Windows 验收](../../init_design.md#windows-验收) · [构建与检查](../../../README.md#构建与检查)

## Global Constraints

- T01–T10 已集成（产品基线 `9b41e66`）。仅一个新 Grok 线程按 executing-plans 顺序执行一次。样本重复和针对失败的复测属于本轮，协调者按证据收口，不派子代理或独立第二轮验收。
- 只补验收代码和验证说明。不改产品、协议、依赖、权限、默认端口或总清单，不创建正式文档，不换分支、不建工作树、不合并、不推送。产品缺陷保留最小复现、预期、实际、日志和受阻项，交协调者派回原实现线程，继续其余独立项。
- 只用进程内测试或本轮自行启动且核验 PID、创建时间、可执行路径与目标的 WebView2 CDP、精确控件接口。禁止全局键鼠（SendKeys、SendInput、模拟粘贴等）、剪贴板、抢焦点、向其他窗口输入或驱动用户桌面。不改变系统、网络、WinNAT、防火墙或提权。无法隔离的原生项写未验及原因。
- 每端独立 `LOCAL_FIRST_IDENTITY_DIR`、`WEBVIEW2_USER_DATA_FOLDER`、`LOCAL_FIRST_DOWNLOAD_DIR`。共用本轮随机回环发现端口，`LOCAL_FIRST_TEST_PICK_FILES` 仅由启动方传 JSON 数组。路径、文件内容不经页面或 IPC。按完整设备 ID 和传输 ID 配对，字节字段为十进制字符串。
- 只收发文件，等待接收方决定 60 秒。数据按 64 KiB 分块，同一笔首块立即报告，之后 Core 进度间隔至少 250 毫秒。完成以双端终态和逐字节校验为准。每例在夹具删除目录前检查两端完整目录，无 `.lfpart`、多余文件或占位文件。

## Review Focus

1. 等待时接收方中止请求走「拒绝」，发送方撤回后迟到的答复不能写盘（Task 1）。
2. 两个方向必须真的重叠，重发只替换发送方旧 ID，同名文件不得互相覆盖（Task 1）。
3. 在途取消保留已发布条目，设备从发现列表消失后仍能逐笔取消（Task 1）。
4. 跨块或末字节错误、瞬时峰值、PID 混用、短样本首事件会误导结论（Task 1–3）。
5. 跳过首项或重名后，应定位首个实际接收文件，移走后两处入口都提示（Task 1、4）。

---

## 文件分工与执行约定

`apps/desktop/tests/discovery-sync.mjs` 管参数、实例与清理。新建同目录 `transfer-acceptance.mjs` 管场景和分块校验，`transfer-load.mjs` 管计量，`transfer-acceptance.test.mjs` 验证检查器。`apps/desktop/src-tauri/tests/transfer_read.rs` 只跑文件源对照。过程证据追加到本计划末尾，正式结论只更新 `docs/data-transfer/README.md` 和 `docs/README.md`。

在仓库根目录的独立 PowerShell 中工作，下方各段逐条查退出码，除验红外非零记失败。先记 `git rev-parse HEAD`、`git status --short`、系统、CPU、内存、临时卷类型与余量、工具和 WebView2 版本。缺依赖时执行 `pnpm install --frozen-lockfile`、`cargo fetch --locked --target x86_64-pc-windows-msvc`。下列提交仅供实施，按任务核对 `git diff --cached --check` 和 `git diff --cached --stat`，只提交列出的本任务改动。

按[端口说明](../../device-discovery/README.md#验证范围)，本机排除 1420，只覆盖当前进程。Task 1 前执行下段一次，预期前端构建成功、生成 `target/debug/local-first.exe` 且 `$peer` 为可执行文件。另用专用进程启动 `pnpm --dir apps/desktop dev --port 15680`，记录其进程树，核对 `Get-NetTCPConnection -LocalPort 15680 -State Listen` 的地址与所有者。端口冲突等待释放后复测，特别是 `--transfer` 自行占位的回环 TCP 45679，勿终止其他工作树进程。

```powershell
$env:LOCAL_FIRST_TEST_DEV_PORT = '15680'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15680"}}'
$sync = 'apps/desktop/tests/discovery-sync.mjs'
pnpm build
if ($LASTEXITCODE -ne 0) { throw '前端构建失败' }
cargo build --locked -p local-first
if ($LASTEXITCODE -ne 0) { throw 'Debug 构建失败' }
$rows = cargo test --locked -p local-first-core --lib --no-run --message-format=json
if ($LASTEXITCODE -ne 0) { throw 'Core 测试程序构建失败' }
$peer = $rows | ForEach-Object { ConvertFrom-Json -InputObject $_ } |
  Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable } |
  Select-Object -Last 1 -ExpandProperty executable
if (!$peer -or !(Test-Path -LiteralPath $peer -PathType Leaf)) { throw '缺少 Core 测试程序' }
```

### Task 1: 双桌面真实收发、拒绝重发、超时和取消

**Files:**
- Modify: `apps/desktop/tests/discovery-sync.mjs`
- Create: `apps/desktop/tests/transfer-acceptance.mjs`、`apps/desktop/tests/transfer-acceptance.test.mjs`
- Test: 复用 `apps/desktop/tests/transfer-pair.mjs`、`apps/desktop/tests/transfer-progress.mjs`，核对 `apps/desktop/src/transfer.ts`、`apps/desktop/src-tauri/src/transfer/records.rs`。

**Interfaces:**
- Consumes: `withTransferPair(variant, prepareFiles, verify): Promise<void>`。`prepareFiles(label, sourceDir): Promise<string[]>`，`verify({a,b,port,until}): Promise<void>`。每端 `Side` 有 `label, app, pid, cdp, debugPort, transferPort, device, profile, downloads, files`。`until(probe, description, timeout=12000)` 返回首个真值。`readTransferSnapshot(cdp)`、`respond(cdp, transferId, indices)`、`readDeviceProgress(cdp, deviceId)` 已有。
- Produces: 从 `transfer-acceptance.mjs` 导出 `runFlows(tools): Promise<void>`、`writePattern(path, bytes, seed): Promise<void>`、`compareFiles(source, saved, bytes): Promise<void>`、`offer(from, to, until): Promise<string>`。`tools` 由 main 传 `{withTransferPair, readTransferSnapshot, respond, readSnapshot, readDeviceProgress, replaceNetworkState}`，`offer` 只依赖两端 CDP 与 until。新增 `node $sync $peer --pair-flow`，只跑 Debug。

- [ ] **Step 1: 为校验器写反例。** 在 Node 测试 `byte comparison` 中用独立临时目录生成两份同种子 1,048,577 字节样本，分别改偏移 65,536、1,048,576 处的一个字节，每次先还原。覆盖截短、追加和空文件。运行 `node --test apps/desktop/tests/transfer-acceptance.test.mjs`，应因缺新模块或导出失败。

```js
await compareFiles(src, copy, 1_048_577);
await assert.rejects(compareFiles(src, changed, 1_048_577), /offset/);
await assert.rejects(compareFiles(src, short, 1_048_577), /size/);
await assert.rejects(compareFiles(src, longer, 1_048_577), /size/);
await compareFiles(empty, emptyCopy, 0);
```

- [ ] **Step 2: 实现流式校验。** 用 `node:fs/promises` 的 FileHandle，按 1 MiB 循环写入带种子和块号的确定性非零数据，处理短读写。先查两边长度，逐块比较实际字节和 EOF，错误报首个差异 offset 或 size，finally 关句柄。大文件不用 `readFile`、整文件 Buffer、仅比较哈希或 T04 的小文件读取逻辑。重跑上条测试应零失败。
- [ ] **Step 3: 固定已有部分接收证据并验红。** `node $sync $peer --pair debug-exe` 应打印 `T04 desktop pair passed (debug-exe)`。核对 A→B 全收 8 个文件共 36 字节，B→A 选 `[0,2]`，含零字节、跳过中项，双方 `[fileCount,acceptedCount,totalBytes,transferredBytes]` 为 `[3,2,"65539","65539"]`，文案「已送达 2/3 个文件」「已接收」。在接入前跑 `node $sync $peer --pair-flow` 预期提示 usage。构建或端口错误不算验红。
- [ ] **Step 4: 接入独立场景。** 在 main 的无 variant 列表、usage、分支接 `--pair-flow`。每例用 `withTransferPair("debug-exe", prepareFiles, verify)` 新建一对。临时目录创建后立即登记到清理列表，造文件失败也要回收。复用 `attach` 的进程树、回环监听、唯一 page、URL 来源和 target ID 校验与 `stopAcceptanceDesktop` 清理。核对 PID、身份、实例、目录、CDP 与传输端口互异，双方只发现对方且公告端口归属正确。`offer` 用 Node 将 `{deviceId:to.device.deviceId}` 序列化为参数，在发送页用 `window.__TAURI_INTERNALS__.invoke("transfer_pick_and_send", args)` 发起，等两端同一非空 ID 的 `send/receive` 均为 `waiting`、收方有 pending 和单一 `dialog[open]`。禁止依赖记录位置。状态文案用 `.row-status` 或面板 `[data-transfer-id] .t-status` 等实际渲染，DOM 与快照分别等待。
- [ ] **Step 5: 实现 withdraw。** 与 timeout 均由 A 发一个 65,539 字节样本。等待时核对「等待对方确认」「请求发送」。先在 B 调 `transfer_cancel({transferId})`，在页内捕获原始错误字符串并确认仍可答复。再由 A 撤回，B 确认框关闭，迟到的 `transfer_respond({transferId,indices:[0]})` 失效。双端目录为空。`local/remote` 指发起取消方与另一方，所有取消场景沿用终态和文案断言。

```js
assert.deepEqual([denied, late, dialogs], ["该记录无法取消", "请求已失效", 0]);
assert.deepEqual([local.state, remote.state], [
  {kind:"cancelled", by:"local", reason:"user"}, {kind:"cancelled", by:"peer", reason:"user"}
]);
assert.deepEqual([localText, remoteText], ["已取消", "对方已取消"]);
```

- [ ] **Step 6: 实现 declineRetry。** 用 65,539 字节 `样本.bin`。B 预置不同内容的原文件，点 `dialog[open] .ghost-button` 拒绝（空 indices）。两端 `rejected/declined`、A「对方已拒绝」、B「已拒绝」，目录不变。A 调 `transfer_retry({transferId:old})`，等 B 收到相同新 ID 后全收，取两端快照。完成后再发一次同名文件并接收，逐字节比对两个副本，核对原文件未变。

```js
assert.notEqual(next, old);
assert.deepEqual(senderAfterRetry.records.map(r => r.transferId), [next]);
assert.deepEqual(receiverAfterRetry.records.map(r => r.transferId), [old, next]);
assert.deepEqual([sent.state.kind, got.state.kind, sent.transferredBytes, got.transferredBytes],
  ["completed","completed","65539","65539"]);
assert.deepEqual(names.sort(), ["样本.bin","样本 (1).bin","样本 (2).bin"].sort());
```

- [ ] **Step 7: 实现 timeout。** A→B 不答复，监测倒计时递减，真实等待，Node 外层 until 给 75,000 ms，CDP 每次只做短查询。按 `--receive` 的观测容差核验，收方提示 `.receive-toast` 并关闭弹框，均无 pending、无落盘。发送方 65 秒 `failed/decisionTimeout` 是兜底，单列异常，不冒充正常超时回执。

```js
assert.equal(waiting.pending.expiresAt - waiting.startedAt, 60_000);
assert.ok(got.endedAt - got.startedAt >= 59_000 && got.endedAt - got.startedAt < 65_000);
for (const r of [sent, got]) assert.deepEqual(r.state, {kind:"rejected",reason:"timeout"});
assert.deepEqual([sendText, receiveText, toast, dialogs], ["对方未响应","已超时","已超时，自动拒绝",0]);
```

- [ ] **Step 8: 实现 duplex。** A、B 各备 128 MiB、不同种子和名称。先监听两页 `transfers-changed`。`Promise.all` 同时 offer，双方都待确认后同时 respond 各自入站 `[0]`。两页分别捕获同一快照内两笔方向相反的活跃记录，并用 readDeviceProgress 核实扫描图和侧栏。禁止暂扣或伪造事件凑重叠。两笔四条记录均完成后交叉逐字节比较，两端都只收到对方的文件。

```js
assert.notEqual(ab, ba);
assert.deepEqual([aOut.state.kind, aIn.state.kind, bOut.state.kind, bIn.state.kind],
  ["sending","receiving","sending","receiving"]);
assert.match(view.pin, /^⇅ \d+%$/u);
assert.equal(view.row, view.pin);
for (const r of ended) assert.deepEqual([r.state.kind,r.totalBytes,r.transferredBytes],
  ["completed","134217728","134217728"]);
```

- [ ] **Step 9: 实现 senderLive 与 receiverLive。** 两例各发 `完成.bin`（4 字节）和 `在途.bin`（256 MiB），全收。等 `sending/receiving`、首项已发布、第二项 `.lfpart` 长度在 0 与 268435456 之间，分别由发送方和接收方调 `transfer_cancel`。验 Step 5 的状态及文案，再用 until 等异步清理。`assert.deepEqual(await readdir(to.downloads),["完成.bin"])` 并比对 4 字节。抢先完成记未命中，保留证据后增大样本重试，不能计取消成功。
- [ ] **Step 10: 实现 offlinePanel。** 给 withTransferPair 增加第 4 参 `{monitorA=false}={}`。仅此 Debug 例给 A 在启动前设置 `LOCAL_FIRST_DISCOVERY_NETWORK_STATE_FILE` 为 `join(profile,"network-state")`，用 `replaceNetworkState` 写 `online <本轮 UDP 端口> 0`。B→A 全收 1 GiB，进入在传后将 A 的样本改为 `offline 1`。用 until 等监视器下一次采样生效（周期 2 秒）。`assert.deepEqual((await readSnapshot(a.cdp)).peers,[])`，对应 `.pin` 和 `.device-row` 均消失。展开 `.transfers-button`，同 ID 行 `.t-peer` 仍含原名，离线后同 ID 两次 `transfer-progress` 字节递增、`.t-amount` 更新且仍在接收，再点该行 `button[data-act=cancel]`。验 Step 5 终态与两端空目录，A 从面板读取文案。若完成太快，按 Step 9 处理。记录为模拟网络状态触发真实发现清表与 TCP 收发。
- [ ] **Step 11: 实现 moved。** 新开一对，由 A 发送 3 个小文件，B 仅选 `[1,2]`。核对首个获准原名、两个落盘文件字节并将两件移至本例 profile 内独立留存目录。确认下载目录已空，完成 5 秒内点 `.device-list button[aria-label="在文件夹中显示"]`，再点面板对应行 `button[data-act=reveal]`。不拦截 IPC，逐次等提示。`assert.deepEqual([sidebarError,panelError],["文件已被移走或删除","文件已被移走或删除"])`，分别读 `.send-error` 和 `.panel-error`，不得含路径。5 秒后只保留面板入口。此例不调用成功打开资源管理器的分支。
- [ ] **Step 12: 验绿并提交。** `node $sync $peer --pair-flow` 逐例打印场景、PID、ID、终态、已核字节和目录清单，全部通过且清理成功后输出 `T11 desktop flows passed (debug-exe)`。失败时先打印证据再释放本例资源。只提交双桌面夹具和测试。

```powershell
git add -- apps/desktop/tests/discovery-sync.mjs apps/desktop/tests/transfer-acceptance.mjs apps/desktop/tests/transfer-acceptance.test.mjs
git diff --cached --check
git commit -m "test: 补齐 Windows 双桌面收发与取消验收"
```

### Task 2: 两个 Release 桌面实例互传 1 GiB 并分端计量

**Files:**
- Modify: `apps/desktop/tests/discovery-sync.mjs`、`apps/desktop/tests/transfer-acceptance.test.mjs`
- Create: `apps/desktop/tests/transfer-load.mjs`
- Test: `apps/desktop/tests/transfer-acceptance.mjs` 的文件与 offer 工具，`crates/core/src/transfer/progress.rs` 的 `burst_boundary`、`scope`。

**Interfaces:**
- Consumes: Task 1 的 `tools`、`Side`、`offer`、`writePattern`、`compareFiles`。`transfers-changed.detail` 是 `{sequence,records}`，`transfer-progress.detail` 只有 `{transferId,transferredBytes}`。
- Produces: `runLoad(tools): Promise<void>`，`summarize(bytes: number, elapsedMs: number, events: {at:number, transferredBytes:string}[]): {mibS:number, count:number, hz:number|null}`。`node $sync $peer --pair-load release` 输出 `T11_SAMPLE` JSON 和分方向汇总。

- [ ] **Step 1: 写计量反例，验红。** 在 Node 测试 `progress clock` 导入 summarize，`G=1_073_741_824`。运行 `node --test apps/desktop/tests/transfer-acceptance.test.mjs`，预期缺少计量模块。

```js
const first = {at:10, transferredBytes:"65536"};
const second = {at:260, transferredBytes:"131072"};
assert.deepEqual(summarize(G,2000,[first,second]), {mibS:512,count:2,hz:4});
assert.equal(summarize(G,2000,[first]).hz, null);
assert.throws(() => summarize(G,2000,[second,{...first,at:510}]));
assert.throws(() => summarize(G,0,[first]));
assert.throws(() => summarize(G,2000,[]));
```

- [ ] **Step 2: 实现计量。** 校验时长为正、事件非空、累计字节严格递增且不越界。`mibS = bytes / 1048576 / (elapsedMs / 1000)`。各端独立按 ID 排除首块带来的偏差，`hz = (N-1)*1000/(last.at-first.at)`，不足两次或时间跨度为零填 null。保留首末时间和相邻间隔，另报 N / 传输秒数。重跑 Step 1 应零失败。
- [ ] **Step 3: 接入 Release 专用模式。** 新模式在 main 仅接受 `--pair-load release`，更新 usage。runLoad 依次执行 3 组 A→B、B→A 单向样本，每笔新启一对 Release，发送端实际写 1 GiB `<方向>-<轮次>.bin`，另一端文件列表为空。再用新一对同时双向各发 1 GiB 一次，按 Task 1 duplex 证实重叠，每笔改验 1,073,741,824 字节，独立报告。每例先核实临时卷余量覆盖源和目标（并发至少 4 GiB 另留运行余量），不足则记录阻塞，勿清用户文件。
- [ ] **Step 4: 采集两端内存。** 在 `transfer-load.mjs` 定义 `startSampler(a,b): Promise<{stop():Promise<void>,samples:{pid:number, at:number, ws:number, peak:number}[]}>`。用 `spawn` 和 `windowsHide:true` 为一对实例启动一个 PowerShell 子进程。以 `side.app.desktop` 核实各自 `local-first.exe` 的 pid、path、created（沿用 updateOwnedProcesses 的 UTC ticks 差小于 10），不含 WebView2、Node 和采样器。复用两个 Get-Process 对象，每 50 ms Refresh，按行输出时间、PID、`WorkingSet64`、`PeakWorkingSet64`，Node 收行打单调时戳。记录至少 10 次闲置样本的中位数，以答复前的最后一条作为传输基线，双端完成后继续 1 秒。finally 用 profile 内专属停止标记结束并等待退出，总超时 300 秒，进程更换、退出、采样缺失均判证据无效。
- [ ] **Step 5: 观测真实传输。** offer 前两页分别装只读事件监听，用页面 `performance.now()` 按 ID 记录状态、进度及详情 JSON 的 UTF-8 字节数。在两页用 MutationObserver 记录扫描图与侧栏实际百分比、方向和最长停顿。活动笔集合固定时断言两处百分比一致、在 0～100 内且不回退。Node `performance.now()` 在发出 `respond(...,[0])` 前记 t0，首次读到双方该 ID 的 `completed` 记 t1。用 until（180 秒）短查页面缓存，避免高频 IPC 和单次 CDP 超时。并发分别计每笔，合计用最早 t0 到最晚 t1。不得跨进程相减页面时间。排除启动、造文件、等待决定及事后校验，保留答复往返与最后一次未完成至观测完成的间隔，量化约 35 ms 轮询和调度影响。finally 清监听。
- [ ] **Step 6: 验算每个样本。** 对应发送和接收页都出现正确在传状态，确认完成快照，再按 Task 1 流式比较源与实际落盘文件整整 1,073,741,824 字节。两端按各自 PID 报基线、传输窗口采样最大值与增量、开始和结束时的进程生命周期峰值、结束后值、采样次数与最大采样间隔，单位 MiB。生命周期峰值可能来自启动，采样峰值可能漏短峰。按传输时间四等分报告工作集中位数，空段注明无样本。下列 `tx/rx` 合并各自主进程内存和本笔进度统计，窗口内没有采样或 PID 不同于核验值均报错。

```js
assert.notEqual(a.pid, b.pid);
for (const r of [sent, got]) assert.deepEqual([r.state.kind, r.totalBytes, r.transferredBytes],
  ["completed","1073741824","1073741824"]);
for (const side of [tx, rx]) {
  assert.ok(side.baseline > 0 && side.windowCount > 0 && side.peakAfter >= side.windowMax);
  assert.ok(side.count > 0 && side.mibS > 0);
}
```

- [ ] **Step 7: 完成所有依赖外部 Vite 的回归。** 在同一 PowerShell 逐条执行。Task 1 已验的 `--pair debug-exe`、`--pair-flow` 不重复。预期依次看到发现 sync、retry、recovery、offline lifecycle 和传输 T01、T02、T03、T06、T08、T05、T07、T09、T10 各自 `passed`。`--recovery` 还检查原生网络监视器启动，不操作防火墙提示。`--menu` 与 `--panel` 独立执行。

```powershell
node $sync $peer
node $sync $peer --retry
node $sync $peer --recovery
node $sync $peer --acceptance debug-exe
node $sync $peer --transfer
node $sync $peer --send
node $sync $peer --receive
node $sync $peer --drop
node $sync $peer --resend
node $sync $peer --progress debug-exe
node $sync $peer --cancel debug-exe
node $sync $peer --menu debug-exe
node $sync $peer --panel debug-exe
```

- [ ] **Step 8: 切换构建模式。** 核实并仅关闭自己启动的外部 Vite，保留进程级 `LOCAL_FIRST_TEST_DEV_PORT=15680`。清除 Debug 覆盖。下段 dev 自启和回收 Vite，Release 无外部 Vite。预期 `T07 Windows offline lifecycle passed (dev)`、`target/release/local-first.exe`、同条生命周期 `(release)`，以及 T04 pair、T05 progress、T07 cancel、T09 menu、T10 panel 各自 `passed (release)`。

```powershell
Remove-Item -LiteralPath Env:TAURI_CONFIG -ErrorAction SilentlyContinue
if (Get-NetTCPConnection -LocalPort 15680 -State Listen -ErrorAction SilentlyContinue) { throw '等待 15680 释放' }
node $sync $peer --acceptance dev
if (Get-NetTCPConnection -LocalPort 15680 -State Listen -ErrorAction SilentlyContinue) { throw '开发服务尚未释放' }
pnpm tauri build --no-bundle
if ($LASTEXITCODE -ne 0) { throw 'Release 构建失败' }
node $sync $peer --acceptance release
node $sync $peer --pair release
node $sync $peer --progress release
node $sync $peer --cancel release
node $sync $peer --menu release
node $sync $peer --panel release
```

- [ ] **Step 9: 验绿并提交。** 单独运行 `node $sync $peer --pair-load release`，应有 6 个单向样本和 1 组双向样本，二者分列，最终 `T11 desktop load passed (release)`。每方向报告 n、最小值、中位数、最大值及异常原始值。按[开销估算](../specs/file-transfer-design.md#开销估算)核对每笔约 4 Hz、约 100 字节、约 5–8 次快照，三笔约 12 条/秒仅为估算。按端列明 DOM detail 大小、完整快照总数及同 ID 状态变化次数，DOM 排队可缩短相邻到达间隔，Core 250 ms 下限由 Rust 测试验证，末事件无需达 100%。不得把估值当通过阈值。

```powershell
git add -- apps/desktop/tests/discovery-sync.mjs apps/desktop/tests/transfer-load.mjs apps/desktop/tests/transfer-acceptance.test.mjs
git diff --cached --check
git commit -m "test: 记录双桌面 Release 回环吞吐、工作集和进度事件"
```

### Task 3: 对照异步读取对吞吐的影响

**Files:**
- Create / Test: `apps/desktop/src-tauri/tests/transfer_read.rs`（Windows 集成测试，沿用桌面包已启用的 `tokio/fs`）。
- Read: `apps/desktop/src-tauri/src/transfer/send.rs`、`crates/core/src/transfer/item.rs`、`crates/core/src/transfer/load_tests.rs`、`crates/core/src/transfer/load_tests/windows.rs`。

**Interfaces:**
- Consumes: `TransferService::start(&Handle, &DeviceIdentity, ListenConfig, on_event) -> io::Result<TransferService>`、`async fn send(&self, target_id: &str, addr: SocketAddrV4, items: Vec<OutgoingItem>) -> io::Result<Uuid>`、`Incoming::accept(self, Vec<IncomingItem>) -> bool`、`async fn shutdown(self) -> io::Result<()>`。仅用 Core 公开接口。
- Produces: `enum Mode { Direct, Tokio }`，`async fn sample(src: &Path, dst: &Path, mode: Mode) -> (u64, f64)` 返回实际校验字节数、MiB/s。`paired_read` 输出每组耗时、吞吐和配对差值。

- [ ] **Step 1: 写 source_smoke，验红。** 用 `#[tokio::test(flavor = "current_thread")]`、tempdir 和跨块样本。运行 `cargo test --locked -p local-first --test transfer_read source_smoke`，预期缺少 sample。

```rust
for mode in [Mode::Direct, Mode::Tokio] {
    let (verified, mib_s) = sample(&src, &dst, mode).await;
    assert_eq!(verified, 65_539);
    assert!(mib_s.is_finite() && mib_s > 0.0);
}
```

- [ ] **Step 2: 固定变量。** 参照 run_sample 用两个临时身份和 `ListenConfig { interface: Ipv4Addr::LOCALHOST, port: 0 }`，相同运行时、TLS、64 KiB 分块、同一源文件和同卷 `tokio::fs::File::create` 落地端。唯一变量是 `OutgoingItem.source`，生产读法 `Box::new(tokio::fs::File::open(src).await.unwrap())`，对照为测试专用 `Direct(std::fs::File)`，实现 `AsyncRead::poll_read` 同步 Read 到 `ReadBuf::initialize_unfilled()` 后 advance 实读长度。同步读会占用测试运行时线程，此比较包含调度和缓冲差异。
- [ ] **Step 3: 实现 sample 并验绿。** 回调以 `Instant` 给事件打点并送入 mpsc，核对单文件 index 0、相同 ID。从调用 accept 前到两端 Completed 回调较晚者计时，超时 180 秒。关闭两端后分块比对源、目标和 EOF，计时不含校验。重跑 source_smoke 应 `1 passed`。
- [ ] **Step 4: 运行配对样本。** 标有 `#[tokio::test(flavor = "current_thread")]`、`#[ignore]` 的顶层函数 paired_read 在临时卷分块生成同一份 1 GiB 文件，每次先顺序预读，再从头打开。四对依次 Direct/Tokio、Tokio/Direct、Tokio/Direct、Direct/Tokio。无其他压测并行。运行 `cargo test --locked --release -p local-first --test transfer_read paired_read -- --exact --ignored --nocapture --test-threads=1`。预期 8 次各验 `1_073_741_824` 字节、1 项通过。记录各模式范围和中位数，逐对算 `100 × (Tokio / Direct - 1)%`。
- [ ] **Step 5: 判读并提交。** 全部配对降速且两组范围分离时报告本机可复现降速。全部配对无降速时只报告本机未观察到降速。其余情况列出差值与离散度，写明能否排除明显损失，证据不足保留未决。并列 Task 2 实测，比较千兆线速折算上限约 119 MiB/s 与每秒约 1,800 次调度估算。热缓存、同机读写竞争、单进程调度和 CDP 开销限制外推。旧 Core 生成器与校验器同进程的 779 MiB/s、8.4 MiB 仅作背景，不能替代本轮任一结果。

```powershell
git add -- apps/desktop/src-tauri/tests/transfer_read.rs
git diff --cached --check
git commit -m "test: 对照相同回环链路上的两种文件读取方式"
```

### Task 4: 核对 Windows 每项证据、完整检查和正式说明

**Files:**
- Modify: `docs/data-transfer/plans/file-transfer-t11.md`（仅追加本轮执行记录）、`docs/data-transfer/README.md` 的「验证范围」、`docs/README.md` 的「局域网数据传输」行。
- Test: `apps/desktop/tests/device-menu.test.mjs`、`apps/desktop/tests/file-drag.test.mjs`、`apps/desktop/tests/transfer.test.mjs`、`apps/desktop/tests/transfer-acceptance.test.mjs`，根 `README.md` 的检查集。其余说明、协议、总清单只读。

**Interfaces:**
- Consumes: Task 1–3 的逐例输出、T11_SAMPLE、配对读法和已有各模式的退出码、断言及清理结果。
- Produces: 本计划末尾 `## 本轮验收记录`，逐项含环境、提交、命令与退出码、测试对象、观察值、判定、失败复现或未验原因。正式说明只保留可复验入口、当前结论与限制。

- [ ] **Step 1: 逐行执行或查验本轮已有证据。** 按[Windows 手动验收](../specs/file-transfer-design.md#windows-手动验收)七项及前置保留项分别填「本机实测」「自动化覆盖」「原生未验与原因」。已有同一证据直接引用。只在可验证归属且无需激活窗口的隔离条件下补测。需真实选择框时，专属测试实例启动环境必须移除 `LOCAL_FIRST_TEST_PICK_FILES`，保留回环、独立身份和下载目录。无法安全隔离则不开系统窗口。

| 项 | 操作与预期 | 可复核的自动化边界 |
| --- | --- | --- |
| 1 拖放 | 资源管理器单个、多选拖到扫描图、展开及折叠侧栏。核对文件数、同步高亮、松开发送、空白无发送和文件夹禁放，记实际 DPI | `--drop` 只合成 file-drag，Rust 覆盖 125%、150% 换算与一次性序号。不能据此判原生拖放通过 |
| 2 发送与菜单 | 未选置灰和悬停提示，选中后通过按钮或键盘打开系统多选框、取消无记录、多选立即发。右键无默认菜单，Shift+F10、菜单键、方向键、回车、Esc 与失焦关闭 | `--send`、`--menu` 的预置路径、CDP、合成事件和 Core 实传分列。物理按键、窗口切换、系统框单记 |
| 3 接收与超时 | 核对部分选择「接收 2 个」与「已送达 2/3 个文件」、60 秒不答复双方状态。核对排队、遮罩、标题图标、焦点、明暗主题和 320×400、800×540 布局，后台任务栏闪烁 | `--pair`、`--pair-flow` 为双桌面，`--receive` 为 Core 对端。可在受控页读取实际 DOM 或 CDP 截图，未观察的原生提醒与实窗布局单记 |
| 4 取消 | 等待时发送方撤回、接收方拒绝。在传时双方分别取消，核对两端文案和目录 | Task 1 的真实终态与目录。`--cancel` 另有独立 Core 对端退出「对方已退出」 |
| 5 保存 | 保留旧文件，依次发布 `样本 (1).bin`、`样本 (2).bin`。`CON.txt`、`图<片>?*.txt. ` 应落成 `_CON.txt`、`图_片___.txt` | 重名有双桌面实传。Windows 源不能直接建非法名，由 `--receive` 独立 Core 报清单，实查目标字节 |
| 6 大文件 | 两个 Release 实例互传，检查进度是否平滑、各端内存趋势和文件一致性 | Task 2，列出原始数据和最长停顿，区分 DOM 变化与肉眼流畅度。Task 3 单列 |
| 7 设备消失 | 行和图标消失后面板名称保留、字节继续增加、能取消 | Task 1 是 Debug 模拟换网清表，`--panel` 合成页面离线。真实设备掉线未观察则未验 |
| 8 定位 | 部分接收且重名，侧栏 5 秒内和面板均应在真实资源管理器选中首个实际保存文件。移走后两处均提示，5 秒后仅保留面板入口 | 成功定位须观察真实选中项，不能操作用户资源管理器。Task 1 实测移走，`--panel` 拦截定位，Rust `moved_file` 使用替身 |

- [ ] **Step 2: 执行仓库检查。** 各命令退出 0，Node 和 Rust 零失败，记录 ignored 数量及单跑项，Core 单独编译和完整依赖树检查均通过。核对测试输出含 `windows_names`、`concurrent_names`、`publishes_on_shutdown`、`short_or_dropped`、`batch_is_atomic`、`name_bytes`、`oversize_before_enqueue`、`latest_drop_once`、`states_and_reasons`、`monotonic_updates`、`mixed_roundtrip` 及 discovery 全套。需要定位发现失败时用 `cargo test --locked -p local-first-core --lib discovery::` 单独复现。检查失败保留原输出，不替别的任务修产品。

```powershell
node --experimental-strip-types --test apps/desktop/tests/device-menu.test.mjs apps/desktop/tests/file-drag.test.mjs apps/desktop/tests/transfer.test.mjs apps/desktop/tests/transfer-acceptance.test.mjs
pnpm build
pnpm format:check
pnpm lint
cargo test --workspace --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
$tree = cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
if ($LASTEXITCODE -ne 0 -or !$tree -or ($tree -match '\btauri\b')) { throw 'Core 依赖树检查失败' }
$tree | Select-Object -First 1
```

- [ ] **Step 3: 整理结论。** 在执行记录按总清单四项给出证据索引，含失败、复测、清理和未验原因，不收录身份密钥或大文件。传输 README 合并重复验证段，保留有效旧结论并区分本轮覆盖、性能口径和局限。导航摘要补桌面文件收发、确认、面板与 Windows 本机验证。千兆局域网双机吞吐、防火墙首次放行、Windows 与 macOS/麒麟 V10 互传、dialog/opener 在两平台的行为仍按实机清单另列，不阻塞 T11。
- [ ] **Step 4: 核对后提交证据。** `git diff --check` 无输出，`git status --short` 无新增产品文件或测试残留，导航链接可达。再向协调者报告提交号、逐项结论、异常证据和未确认项，由协调者维护总清单。缺项不得报全部通过。

```powershell
git add -- docs/data-transfer/plans/file-transfer-t11.md docs/data-transfer/README.md docs/README.md
git diff --cached --check
git commit -m "docs: 记录 Windows 本机文件传输验收结果与边界"
```

## 本轮验收记录

环境：Windows 11 专业版 10.0.26300 x64，i9-13900K，Node v22.22.2，pnpm 10.33.0，rustc/cargo 1.100.1，WebView2 159.0.4402.72。BASE `0f75117ec1b3fa484e145833954589a4ac1c36ed`。测试端口 `LOCAL_FIRST_TEST_DEV_PORT=15680`，`CARGO_BUILD_JOBS=3`。临时目录在 C: NTFS。未改系统端口、WinNAT 或默认 1420。

提交：`82f8c3c` 双桌面场景，`0e5fbb2` Release 负载计量，`8477208` 两种读法对照，`78175d3` 夹具格式。本记录随文档提交写入。

### 首轮结果与后续复验

以下保留首轮数据。当前性能与测试数量见[定向复验](#基线-419a94f-定向复验)，Windows 项目按最新证据汇总在[手动验收表](#windows-手动验收)。

1. 双实例自动化：`--pair-flow` 两次完整通过，输出 `T11 desktop flows passed (debug-exe)`。覆盖撤回、拒绝后重发与重名、60 秒超时、双向重叠、双方在途取消、模拟换网后清表仍可取消、移走后两处入口提示。发现与既有传输回归在 Debug/Release 下通过。
2. Release 1 GiB：`--pair-load release` 两次通过。第二次 A→B 吞吐 916.5 / 952.8 / 953.8 MiB/s，B→A 943.0 / 955.5 / 973.2 MiB/s，双向各约 750.1 MiB/s。主进程工作集约 28–31 MiB。进度约 4 Hz，相邻间隔约 250 ms，进度事件约 80–85 字节，单向完整快照 4 次。`paired_read` 显示本机 Tokio 读法慢于同步 Direct，但两者都高于千兆线速约 119 MiB/s。
3. Windows 手动验收：自动化与受控 CDP 已覆盖的项目见下表。真实资源管理器拖放、物理按键、任务栏闪烁和真实设备掉线未观察。系统多选与真实资源管理器定位见后文补测。
4. 仓库检查：Node 29 项、前端构建、format、lint、`cargo test --workspace --locked`、fmt、clippy、Core 独立编译和依赖树均完成。桌面 52 通过，`transfer_read` 1 通过 / 1 ignored，Core 168 通过 / 4 ignored。clippy 仍只有 `peers.rs` 两处既有 `cloned_ref_to_slice_refs` 警告。

本轮不能报全部通过，因为手动验收中的原生项仍未验证。

### Windows 手动验收

| 项 | 本机实测 | 自动化覆盖 | 原生未验与原因 |
| --- | --- | --- | --- |
| 1 拖放 | 未手验 | `--drop` 合成页面拖放事件，Rust 覆盖 125% 和 150% 缩放换算 | 仍需用资源管理器拖入单个文件、多个文件和文件夹，并核对实际 DPI 下的命中与提示 |
| 2 发送与菜单 | [系统多选与取消](#win32-系统多选复测)通过。取消无记录，两文件落盘字节一致 | 独立实例的 [WebView2 右键、Shift+F10 和菜单键](#cdp-菜单路径)均能打开菜单 | 物理键鼠、系统默认菜单和切换窗口未观察 |
| 3 接收与超时 | `--pair-flow` 复测 60.016 秒后双方均为 `rejected/timeout` | CDP 核对明暗主题、320×400 和 800×540 下的对话框均在视口内 | 后台任务栏闪烁与实窗观感未观察 |
| 4 取消 | 等待时发送方撤回、接收方拒绝。在途时双方分别取消，保留已发布文件并清除临时文件 | `--pair-flow` 核对两个桌面实例，`--cancel` 另测独立对端退出 | 已核对双端终态与目录 |
| 5 保存 | 双桌面重名得到 `样本.bin`、`样本 (1).bin`、`样本 (2).bin` | `--receive` 由独立 Core 发送非法名并核对落盘 | Windows 源不能直接创建非法名 |
| 6 大文件 | 两个 Release 实例共传输 8 个 1 GiB 样本，逐字节一致 | [单向](#单向-1-gib)和[双向](#双向-1-gib)分别计时，在传 DOM 进度约 250 ms 更新一次 | 实际屏幕的流畅度未由人观察 |
| 7 设备消失 | Debug 下模拟网络状态后列表清空，面板保留名称、进度继续并可取消 | Task 1 `offlinePanel`；`--panel` 合成离线 | 真实设备掉线未观察 |
| 8 定位 | [侧栏和面板](#资源管理器真实定位)均观察到选中 `中 (1).bin`。移走文件后两处均提示，5 秒后只保留面板入口 | `--pair-flow` 实测移走，`--panel` 拦截定位，双实例补测用真实资源管理器 | Windows 复用了已有窗口，未在关窗后独立复验面板打开新窗口 |

### 失败、复测与清理

- `--pair-flow` 首次在撤回场景超时，原因是夹具把 `until` 返回值 `0` 当成失败。修正后复跑通过。
- `pnpm format:check` 首次因夹具换行失败，格式化后通过。
- 本轮自行启动的 Vite 15680 已关闭。验收结束时由本线程启动的桌面进程均已退出。

### 未验证

真实资源管理器拖放、物理键鼠、任务栏闪烁、真实设备掉线、开发模式 `--pair`/`--progress`/`--panel`/`--cancel`、千兆局域网双机、防火墙首次放行、Windows 与 macOS/麒麟 V10 互传，以及 dialog/opener 在后两平台的行为。系统多选与取消、真实资源管理器定位见后文补测。

## 基线 419a94f 定向复验

新 BASE `419a94fe8e278a0cb5983e16889e4831080cdf4d`，已含计量修复 `fce7d4e` 与读取修复 `832e82a`。Debug / Release 均按该基线重建。`--pair-flow` 打印 `T11 desktop flows passed (debug-exe)`。`--pair-load release` 打印 `T11 desktop load passed (release)`。日志在 `.superpowers/sdd/file-transfer-t11/retest-pair-flow.log`、`retest-pair-load.log`、`retest-dialog-layout.log`。

旧记录里双向两方向共用同一合计耗时、速度相同，以及把完成后 5 秒 DOM 变化算进停顿，不再作为当前结论。完成观察含约 35 ms 轮询误差，页面时钟与 Node 时钟不交叉相减。

### 单向 1 GiB

| 方向 | 轮次 | 耗时 ms | 吞吐 MiB/s | 发送端基线 / 窗口峰值 / 生命周期峰值 MiB | 接收端基线 / 窗口峰值 / 生命周期峰值 MiB | 进度 Hz | DOM 最长间隔 ms |
| --- | --- | --- | --- | --- | --- | --- | --- |
| A→B | 1 | 901.9 | 1135.4 | 28.31 / 31.95 / 31.95 | 28.19 / 29.64 / 30.31 | 3.98 | 253.4 |
| A→B | 2 | 952.5 | 1075.1 | 28.46 / 32.09 / 32.09 | 28.17 / 29.66 / 30.29 | 4.00 | 250.7 |
| A→B | 3 | 875.6 | 1169.4 | 28.28 / 31.93 / 31.93 | 28.23 / 29.67 / 30.31 | 4.00 | 250.6 |
| B→A | 1 | 872.4 | 1173.7 | 28.34 / 32.01 / 32.01 | 28.33 / 29.62 / 30.21 | 3.98 | 254.9 |
| B→A | 2 | 895.5 | 1143.5 | 28.28 / 31.94 / 31.94 | 28.26 / 29.80 / 30.16 | 3.96 | 257.7 |
| B→A | 3 | 895.5 | 1143.5 | 28.31 / 32.05 / 32.05 | 28.17 / 29.67 / 30.11 | 3.99 | 252.2 |

A→B 中位 1135.4 MiB/s，B→A 中位 1143.5 MiB/s。六次均逐字节校验 1,073,741,824 字节。内存采样约 50 ms，最大采样间隔约 93–107 ms。

### 双向 1 GiB

| 方向 | 独立耗时 ms | 吞吐 MiB/s | 进度 Hz | DOM 最长间隔 ms |
| --- | --- | --- | --- | --- |
| A→B | 1176.2 | 870.6 | 4.00 | 251.1 |
| B→A | 1135.5 | 901.8 | 4.00 | 251.2 |
| 合计窗口 | 1176.2 | — | — | — |

两端均看到重叠的 sending/receiving。A 峰值 32.78 MiB，B 峰值 32.86 MiB。两文件均逐字节校验。

### 读取对照

当前生产路径是 `FileSource`：打开只留句柄，首次读取分配 1 MiB `BufReader`。`paired_read` 的 Tokio 模式走同一读法。本轮未重跑 `paired_read`，采用协调者已核对的配对日志。

| 基线 | Direct 中位 MiB/s | 对照读法中位 MiB/s | 四对差值 |
| --- | --- | --- | --- |
| `ffc1483` 未缓冲 Tokio | 382.464 | 329.794 | -7.538 / -13.396 / -17.822 / -9.457% |
| `832e82a` 第一轮 | 373.859 | 372.469 | +3.705 / +3.656 / -7.302 / -6.787% |
| `832e82a` 复跑 | 385.559 | 378.166 | +1.361 / +5.384 / -4.333 / -2.784% |

修后范围重叠，不能宣称零影响。应用层 1 MiB 不是 Tokio 内部缓冲或进程峰值上限。

### 受控布局与检查

自启 Debug 双实例 CDP：收件确认框在 light/dark 与 320×400、800×540 下均完整落在视口内。仓库检查通过：Node 35 项，桌面 56 通过，`transfer_read` 5 通过 / 1 ignored，Core 168 通过 / 4 ignored。clippy 仍只有 `peers.rs` 两处既有警告。

复现：

```powershell
$env:CARGO_BUILD_JOBS = '3'
$env:LOCAL_FIRST_TEST_DEV_PORT = '15680'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15680"}}'
cargo build --locked -p local-first
pnpm --dir apps/desktop dev --port 15680
node apps/desktop/tests/discovery-sync.mjs <Core 测试程序> --pair-flow
# 关闭上述 Vite 并清除 TAURI_CONFIG 后
pnpm tauri build --no-bundle
node apps/desktop/tests/discovery-sync.mjs <Core 测试程序> --pair-load release
```

本轮仍不能报全部通过：原生拖放、物理键鼠、任务栏闪烁和真实设备掉线未验。系统多选与真实资源管理器定位见后文。

## 原生项限定尝试

BASE `551611333860e468827f2c379859691804aab749`。未重跑性能或全套模式。探针和日志在 `.superpowers/sdd/file-transfer-t11/`。

### 系统多选与取消

发送实例去掉 `LOCAL_FIRST_TEST_PICK_FILES`，使用本轮临时目录中的 `甲.bin`、`乙.bin`。双 Debug 实例互相发现后，从已选设备页点击「发送文件」。发送按钮变为不可用，说明选择流程已开始。

文件对话框挂在该实例 PID 的 `Local First` 主窗口下，且只有一个 `#32770`。但文件名控件 `AutomationId=1148` 有 3 个 Pane，均无 ValuePattern 和子 Edit；打开、取消分别是 AutomationId `1`、`2` 的 Pane，且这两个 ID 在对话框内各出现 2 次，Pane 也不支持 InvokePattern。按约束放弃 SetValue / Invoke，没有确认选文件，也没有把取消记为通过。未使用预设路径，未核对接收字节。桌面上另有不属于本实例的 `#32770`，未操作。

### CDP 菜单路径

仅向自启 WebView2 发送 `Input.dispatchMouseEvent` 右键，以及 `Input.dispatchKeyEvent` 的 Shift+F10 和菜单键。三次都打开菜单，项目为「发送文件…」「取消发送」「重新发送」。这与 `--menu` 的 JS 合成事件、以及物理键鼠分开记录。

### 仍未验

当时未验：真实资源管理器拖放、系统多选确认与取消、物理右键和物理 Shift+F10/菜单键、任务栏闪烁、真实资源管理器定位、真实设备掉线。系统多选因 UIA 控件不唯一且缺少约定的 Value/Invoke 模式而停止。

## Win32 系统多选复测

BASE `0ac3dbabdf8b3f6e949fa820609569d16602e4f7`。上一轮 UIA 看到 `1148` 三层和 `1`/`2` 各两项，其中只有一项是对话框 Pane。本轮改用 Win32：核对发送 PID、路径、创建时间，只接受该实例 `Local First` 主窗口直接拥有且唯一的可见 `#32770`，再用 `EnumChildWindows`、类名、`GetDlgCtrlID`、可见/启用和父链定位。文件名 Edit 的自身或祖先控件 ID 为 1148，且唯一；打开、取消分别是 ID 1、2 的 Button，文字含「打开」「取消」。

先 `BM_CLICK` 取消：对话框消失，发送按钮恢复，发送端无记录。再以 Base64 JSON 传入 `"甲.bin" "乙.bin"` 的完整路径，`WM_SETTEXT` 后 `WM_GETTEXT` 与预期逐字一致，才点击打开。接收端清单为 `甲.bin`、`乙.bin`，落盘字节与源文件一致。日志：`.superpowers/sdd/file-transfer-t11/win32-picker.log`。

仍未验：真实资源管理器拖放、物理键鼠、任务栏闪烁、真实设备掉线。真实资源管理器定位见下一节。

## 资源管理器真实定位

BASE `4fe40a81295935e5d8151c1db224a062da1f8cc0`。未重跑已验模式。沿用此前按 15680 构建的 Debug 可执行文件和本机 Vite `http://127.0.0.1:15680`。自启双实例，页面不拦截 `transfer_reveal`，也不绕过产品 opener。探针和日志在 `.superpowers/sdd/file-transfer-t11/`。

B 的下载目录预置 `中.bin`。A 发送 `先.bin`、`中.bin`、`后.bin`，B 只收后两件。落盘为原件 `中.bin`、`中 (1).bin`、`后.bin`，后两件与源文件逐字节一致，原件内容未变。接收记录 `firstFileName` 为 `中.bin`。

完成后 17 ms 内用 CDP 点击 B 侧栏「在文件夹中显示」，页面无错误。事先启动的隐蔽 PowerShell `-STA` 辅助用 `Shell.Application` 只读核对本轮唯一测试目录：匹配窗口只有 1 个标签，`Document.SelectedItems()` 的完整路径对应该目录下首个实际发布文件 `中 (1).bin`。随后从面板点击同一操作，选中项仍是 `中 (1).bin`。第一次尝试在完成后 21 ms 点击侧栏，同样选中该文件。

资源管理器复用了点击前已有的窗口。为保留用户的窗口和标签，测试没有关闭该窗口，也未在关窗后重新从面板打开。保留了 T11 工作树忽略目录 `.superpowers/sdd/file-transfer-t11/reveal-run/` 下的样本。选中路径和复用情况见日志 `.superpowers/sdd/file-transfer-t11/explorer-reveal.log`。

仍未验：真实资源管理器拖放、物理键鼠、任务栏闪烁、真实设备掉线。
