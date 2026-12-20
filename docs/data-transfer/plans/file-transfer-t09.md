# T09 设备右键菜单 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在扫描图或侧栏右键在线设备，或聚焦后按 Shift+F10、菜单键，向该设备发送文件、取消全部进行中收发或重发全部可重发的发送。

**Architecture:** `DeviceList` 保存触发按钮、完整设备 ID 和可选指针坐标，用现有 `selectPeer` 同步选择与页码。菜单从当前收发分组和忙碌状态生成三个选项，复用标题行及侧栏的处理函数。定位和键盘顺序用纯函数验证，交互及真实传输用已校验的 WebView2 和独立 Core 对端验证。

**Tech Stack:** React 19、TypeScript 7、CSS、Tauri 2、Node.js 22.22.2、pnpm 10.33.0、Windows 11 x64、Rust MSVC、WebView2 CDP。

**Spec:** [T09 设备右键菜单](file-transfer-tasks.md#t09-设备右键菜单) · [发送入口](../specs/file-transfer-design.md#发送入口) · [设备上的进度](../specs/file-transfer-design.md#设备上的进度) · [状态文案](../specs/file-transfer-design.md#状态文案) · [页面接口](../specs/file-transfer-design.md#页面接口) · [原型 menuHTML、positionOverlays](../specs/file-transfer-prototype.html) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- 只做 T09。保留 T05 的设备进度、T06 的拖放与折叠行为、T07/T08 的资格和防重入逻辑。T10 负责传输面板和逐笔操作。总清单由协调者维护。
- 「发送文件…」使用单个省略号。取消按方向显示「取消发送」「取消接收」「取消收发」。第三项为「重新发送」。选好文件立即发送，无二次确认。
- 只用完整 `deviceId` 标识在线设备。只向 `transfer_pick_and_send` 传 `{ deviceId }`，向 `transfer_cancel`、`transfer_retry` 逐笔传 `{ transferId }`。文件路径不经过页面。
- 不新增依赖、Tauri 命令、权限或发现和传输订阅。打开、定位、导航、关闭均不发起 IPC，沿用已有记录和变更事件。
- 只操作本轮启动并校验 PID 与目标的 WebView2，用实例内 DOM/CDP 事件及进程内测试。禁止全局键鼠输入（SendKeys、SendInput、模拟粘贴等）、剪贴板、抢焦点或向其他窗口输入。

## Review Focus

1. 原先选中同名 A，右键第 9 台 B 或再次右键 B，两个视图都选中 B，立即操作只作用于 B（Task 1、2）。
2. 进行中的双向收发与旧失败并存，最新一笔已完成，取消和重发仍可同时用，打开期间资格变化立即生效（Task 1、2）。
3. 键盘唤起后跟随系统 `contextmenu`，只出现一个设备旁菜单。方向键跳过禁用项，第一次 Esc 保留设备选择（Task 2）。
4. 小窗边角和缩放后菜单完全可见。设备下线、收到确认请求或开始拖放时关闭，折叠侧栏仍可接收拖放（Task 1、2）。
5. 命令未返回时重开菜单或点击原按钮不会重复提交，批次执行期间新出现的记录留到下次操作（Task 2）。

---

## 文件分工与验收准备

`apps/desktop/src/device-menu-model.ts` 只做选项、导航和坐标计算。`device-menu.tsx` 与 `device-menu.css` 负责临时菜单和焦点，`device-list.tsx` 连接已有按钮与命令。单测和 WebView2 场景分别放在 `apps/desktop/tests/device-menu.test.mjs`、`apps/desktop/tests/device-menu.mjs`，共用的 `discovery-sync.mjs` 只加导入、参数和调度。保持 `main.tsx`、`transfer.ts`、`index.css`、Rust 及 T10 的入口不变。

在仓库根目录的独立 PowerShell 执行。新环境先运行 `pnpm install --frozen-lockfile`、`cargo fetch --locked --target x86_64-pc-windows-msvc`。本机排除 1420，按[端口说明](../../device-discovery/README.md#验证范围)，只设进程环境，不改 WinNAT、系统设置或项目默认值。下文「构建 Debug」执行整段，预期生成 `target/debug/local-first.exe` 和有效的 `$peer`。

```powershell
$env:LOCAL_FIRST_TEST_DEV_PORT = '15678'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15678"}}'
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

Debug 验收在另一专用进程运行 `pnpm --dir apps/desktop dev --port 15678`，记录进程树并核对 `127.0.0.1:15678` 监听归属。端口冲突等待释放后复测，特别是 `--transfer` 需占用的回环 TCP 45679。禁止终止其他工作树进程。每个提交仅包含本任务改动，共用文件有并行改动时按块暂存并核对差异。

### Task 1: 按当前设备生成菜单项、键盘顺序和窗口内坐标

**Files:**
- Create: `apps/desktop/src/device-menu-model.ts`
- Test: `apps/desktop/tests/device-menu.test.mjs`（新建）

**Interfaces:**
- Consumes: `transfer.ts` 的 `cancelActionsByPeer(records: readonly TransferRecord[]): Map<string, CancelAction>`、`retryIdsByPeer(records: readonly TransferRecord[]): Map<string, string[]>`。生产模块只用 `import type` 引入 `CancelAction`，由调用方传入已计算的分组。
- Produces: 在 `device-menu-model.ts` 导出以下类型和函数。

```ts
type DeviceMenuState = {
  cancelActions: ReadonlyMap<string, CancelAction>
  retryIds: ReadonlyMap<string, readonly string[]>
  sending: boolean
  cancelling: ReadonlySet<string>
  resending: ReadonlySet<string>
}
type DeviceMenuItem = { label: string; disabled: boolean } &
  ({ key: "send" } | { key: "cancel" | "retry"; ids: readonly string[] })
type MenuPoint = { x: number; y: number }
type MenuSize = { width: number; height: number }
declare function deviceMenuItems(deviceId: string, state: DeviceMenuState): DeviceMenuItem[]
declare function nextMenuIndex(items: readonly DeviceMenuItem[], from: number, step: 1 | -1): number
declare function placeDeviceMenu(anchor: MenuPoint | Pick<DOMRectReadOnly, "left" | "right" | "top">, size: MenuSize, viewport: MenuSize): MenuPoint
```

- [ ] **Step 1: 写 `menuUsesAllEligibleRecords`。** 在新测试中用 `node:test`、`node:assert/strict`，直接导入 `../src/transfer.ts` 和模型。按 `transfer.test.mjs` 的记录形状为同名不同 ID 的 A、B 构造数据。B 依次有发送等待 w、接收中 r、发送被拒 d、发送失败 f、入站等待、发送 rejected/invalid 和已送达。A 有独立在传和失败。用两个现有分组函数构造 `state`，初始空闲。

```js
const items = deviceMenuItems(b, state);
assert.deepEqual(items, [
  { key:"send", label:"发送文件…", disabled:false },
  { key:"cancel", label:"取消收发", disabled:false, ids:["w","r"] },
  { key:"retry", label:"重新发送", disabled:false, ids:["d","f"] },
]);
const busy = { ...state, sending:true, cancelling:new Set([b]), resending:new Set([b]) };
assert.deepEqual(deviceMenuItems(b, busy).map(i => i.disabled), [true,true,true]);
assert.deepEqual(deviceMenuItems(a, busy).map(i => i.disabled), [true,false,false]);
assert.deepEqual(deviceMenuItems("empty", state).map(i => [i.label,i.disabled]),
  [["发送文件…",false],["取消发送",true],["重新发送",true]]);
```

- [ ] **Step 2: 写 `skipDisabledAndWrap` 与 `clampToViewport`。** 沿用上组 `items`，只禁用取消得到 `two`，全禁用得到 `none`。

```js
assert.deepEqual([nextMenuIndex(two,-1,1), nextMenuIndex(two,0,1), nextMenuIndex(two,2,1),
  nextMenuIndex(two,0,-1), nextMenuIndex(none,0,1)], [0,2,0,2,-1]);
const place = anchor => placeDeviceMenu(anchor,{width:176,height:136},{width:320,height:400});
assert.deepEqual(place({x:34,y:44}), {x:34,y:44});
assert.deepEqual(place({x:0,y:0}), {x:8,y:8});
assert.deepEqual(place({x:319,y:399}), {x:136,y:256});
assert.deepEqual(place({left:12,right:120,top:50}), {x:132,y:50});
assert.deepEqual(place({left:260,right:305,top:32}), {x:72,y:32});
```

- [ ] **Step 3: 验红。** 运行 `node --experimental-strip-types --test apps/desktop/tests/device-menu.test.mjs`，应因缺少 `device-menu-model.ts` 失败。
- [ ] **Step 4: 实现三个纯函数。** 按接口和断言生成固定顺序三项，取消取 `cancelActions.get(deviceId)` 的 label 和 ids，重发取 `retryIds.get(deviceId)`，无匹配时 ids 为空。发送只看全局 sending，其余各自检查集合和 ID 数量。导航最多绕一圈。定位用 CSS 像素，键盘优先在右侧留 12px，放不下换左侧，再按视口四边 8px 限制坐标。
- [ ] **Step 5: 验绿。** `node --experimental-strip-types --test apps/desktop/tests/device-menu.test.mjs apps/desktop/tests/transfer.test.mjs` 应零失败，`pnpm build` 类型检查和打包成功。
- [ ] **Step 6: 提交菜单规则与单测。**

```powershell
git add -- apps/desktop/src/device-menu-model.ts apps/desktop/tests/device-menu.test.mjs
git diff --cached --check
git commit -m "feat: 按设备收发分组计算菜单项、导航和位置"
```

### Task 2: 从两处设备打开菜单并验证发送、批量取消和重发

**Files:**
- Create: `apps/desktop/src/device-menu.tsx`、`apps/desktop/src/device-menu.css`
- Modify: `apps/desktop/src/device-list.tsx`
- Test: `apps/desktop/tests/device-menu.mjs`（新建）、`apps/desktop/tests/discovery-sync.mjs`
- Modify: `README.md`、`docs/init_design.md`、`docs/device-discovery/README.md`、`docs/data-transfer/README.md`

**Interfaces:**
- Consumes: Task 1 的全部导出。沿用 `selectPeer(id: string): void`、`pickAndSend(deviceId: string): Promise<string | null>`、`pendingReceives(records: readonly TransferRecord[]): PendingReceive[]`、`handleCancel(deviceId: string, ids: readonly string[]): Promise<void>` 和同签名的 `handleResend`。
- Produces: `device-list.tsx` 中 `handleSend(deviceId: string): Promise<void>`、`PeerButtonProps.onOpenMenu: (target: DeviceMenuTarget) => void`。在 `device-menu.tsx` 导出以下接口。

```ts
type DeviceMenuTarget = { deviceId: string; trigger: HTMLButtonElement; point?: MenuPoint }
declare function DeviceMenu(props: {
  target: DeviceMenuTarget
  name: string
  items: readonly DeviceMenuItem[]
  icons: Record<DeviceMenuItem["key"], React.ReactNode>
  onAction: (item: DeviceMenuItem) => void
  onClose: (restoreFocus: boolean) => void
}): React.JSX.Element
```

- Produces: `device-menu.mjs` 导出 `async function assertDeviceMenu(fixture, tools, scenario)`，返回 `Promise<void>`。脚本入口为 `node $sync $peer --menu <debug-exe|release>`。

- [ ] **Step 1: 接入隔离场景。** 在 `discovery-sync.mjs` 的 import、main 参数校验、usage 和分支加 `--menu`，与 `--pair` 一样必传构建类型。依次调用 `withDiscoveryFixture(peerExe, fixture => assertDeviceMenu(fixture, tools, scenario), { acceptance: variant, pick, receive: true })`，三组 `[scenario,pick]` 为 `["ui","cancel"]`、`["delivery","files"]`、`["duplex","cancel-transfer"]`。沿用临时身份、下载目录、选框替身和回环发现。保持 `attach` 对进程树、桌面 PID、WebView2 回环监听、唯一匹配来源的 page、WebSocket 目标 ID 和页面来源的校验，任一不符即中止。三个夹具清理通过才打印 `T09 desktop menu passed (${variant})`。

```js
const tools = { installProbe, reload, readProbe, readSnapshot, readTransferSnapshot, twoFrames,
  until, peerFound, transferPortOf, startSend, startReceive, waitCancelEnd, waitDownloads };
```

- [ ] **Step 2: 写菜单读数和事件工具。** 在新测试模块按 `file-drag.mjs` 用 `Page.addScriptToEvaluateOnNewDocument` 注入 `installProbe(false)`，`reload(cdp, oldTimeOrigin)` 后等发现运行及一次初始传输读取。用 `cdp.evaluate` 向具体按钮或其 SVG 派发可冒泡、可取消的 `new MouseEvent("contextmenu", {button:2, clientX, clientY, bubbles:true, cancelable:true})`，向页内 `document.activeElement` 派发 `new KeyboardEvent("keydown", {key, shiftKey, bubbles:true, cancelable:true})`。每步用 `twoFrames(cdp)` 或 `until(probe, description)` 等待 DOM 稳定。`async function readMenu(cdp)` 返回 `{count,name,labels,disabled,focus,box,row,pin,title}`，分别读 `.device-menu[role=menu]` 数量、标题、三项文本和 disabled、焦点元素的 `data-action`、`getBoundingClientRect().toJSON()`、两处 `aria-pressed=true` 的完整 ID 及 `.radar-header .send-button` 的 title，缺值用 null。

- [ ] **Step 3: 写 `openAndDismiss`。** ui 夹具按 T06 注入递增序号的 `discovery-changed`，9 台设备中第 1、9 台同名 `Windows · K7QD`，ID 分别为 a、b。确认 A 默认选中，滚动 B 可见，右键第 9 行内图标，再右键已选的 B 扫描图。每次记录 `defaultPrevented` 和 `m = await readMenu(cdp)`。另测本机与空白不开菜单，侧栏操作按钮留到 Step 5。

```js
assert.deepEqual([prevented,m.count,m.name,m.row,m.pin,m.title],
  [true,1,"Windows · K7QD",b,b,"发送给 Windows · K7QD"]);
assert.deepEqual(m.labels, ["发送文件…","取消发送","重新发送"]);
assert.deepEqual([m.disabled,m.focus], [[false,true,true],"send"]);
assert.deepEqual([firstEscape.count,firstEscape.row,focusReturned,secondEscape.row], [0,b,true,null]);
assert.deepEqual([outside.count,clicked.count,blur.count,offline.count,rejoined.count], [0,0,0,0,0]);
assert.deepEqual([local.count,blank.count,themeChanged], [0,0,true]);
for (const key of [shiftF10,menuKey]) {
  assert.deepEqual([key.prevented,key.first.count,key.followUp.count],[true,1,1]);
  assert.deepEqual(key.followUp.box,key.first.box);
}
```

分别重开后测试外部 pointerdown、外部 `.click()`（主题仍切换）、`window.dispatchEvent(new Event("blur"))`、发现移除 B 再上线。聚焦行发 Shift+F10、聚焦图标按钮发 ContextMenu，均跟发一次非右键的 contextmenu，断言仍只一份且锚点不变。Esc 用两次独立按键。

- [ ] **Step 4: 写 `boundsAndInterlocks`。** 用 CDP `Emulation.setDeviceMetricsOverride` 覆盖 800×540、320×400、明暗主题。分别测窗口内指针点、四角和键盘定位，菜单打开中缩小窗口。用矩形实测，普通点取指针坐标，键盘右侧有余量时取触发区域的 right + 12、top，允许 1px 误差。在 finally 清除覆盖并恢复主题。

```js
assert.ok(box.width > 0 && box.height > 0 && box.left >= 7 && box.top >= 7);
assert.ok(box.right <= width - 7 && box.bottom <= height - 7);
if (unclamped) assert.ok(Math.abs(box.left - expectedX) <= 1 && Math.abs(box.top - expectedY) <= 1);
assert.deepEqual([dragMenuCount,collapsed,targetId,afterLeaveCount], [0,true,b,0]);
assert.deepEqual([modalMenuCount,blockedOpenCount,dialogHasFocus,afterDialogCount], [0,0,true,0]);
```

折叠侧栏后从扫描图打开，派发 `file-drag` enter，待临时行出现后将 B 滚动到可见位置，向其图标中心发 over，再发 leave。验证 `data-drop-target` 和折叠保持。另在开菜单后用 `transfers-changed` 推入接收 waiting 且含 `pending:{files:[{index:0,name:"样本.bin",size:"1"}],expiresAt:Date.now()+60000}` 的记录，等 `dialog[open]` 后尝试再开，清空记录后菜单不得复现。恢复展开侧栏供后续场景使用。

- [ ] **Step 5: 写 `liveActions`。** 在 ui 页用独立递增序号的 `transfers-changed` 和 Task 1 的数据，传输 ID 换为合法 UUID，终态带 `endedAt`。保持菜单打开，依次让 B 只有连接中、等待发送、发送中、接收中，再切换到双向、双向加失败、仅已完成或不可重发，最后只留可重发的失败。记录 DOM 值，禁用项 `.click()`、开关菜单和导航前后比较探针，无额外快照或动作。双向加失败时聚焦取消项，切为仅完成后应退回发送。仅留失败时从首项依次按 ↓、↓、↑。关闭后右键 B 的重发 `.row-action`，应保持关闭。

```js
for (const m of [connecting,waiting,sending,receiving,both])
  assert.deepEqual(m.disabled,[false,false,true]);
assert.deepEqual([connecting,waiting,sending,receiving,both].map(m => m.labels[1]),
  ["取消发送","取消发送","取消发送","取消接收","取消收发"]);
assert.deepEqual([mixed.disabled,retryOnly.disabled,done.disabled],
  [[false,false,false],[false,true,false],[false,true,true]]);
assert.deepEqual([lostCancel.focus,...focusOrder], ["send","retry","send","retry"]);
assert.equal((await readMenu(cdp)).count,0);
assert.deepEqual([probe.transfer.reads.length,probe.sends,probe.cancels,probe.resends],[1,[],[],[]]);
```

- [ ] **Step 6: 写 `pendingActions`。** ui 页选 A 后立即从 B 的菜单用 Enter 发送。事先调用页内探针 `holdNextSend()`，待命令有结果后重开菜单，尝试点击禁用项与标题行，`releaseSend()` 后选框返回 null，标题行恢复，无错误。再给 B 两笔可重发记录 d、f，A 也有一笔。用 `holdNextResend()` 暂扣首个重发，从菜单用键盘执行重发，等探针记录第一笔后给 B 追加失败 g，重开菜单并尝试点侧栏重发，`releaseResend()` 后等第二次答复。合成 ID 在 Rust 无记录，借此核对错误和批次边界。

```js
assert.deepEqual([sendHeld.disabled[0],headerDisabled,retryHeld.disabled[2],rowRetryDisabled],
  [true,true,true,true]);
assert.deepEqual(probe.sends.map(s => [s.args,s.result]), [[{deviceId:b},null]]);
assert.deepEqual(probe.resends.map(s => s.args), [{transferId:d},{transferId:f}]);
assert.equal(alert,"该记录无法重新发送（2 笔失败）");
assert.deepEqual((await readTransferSnapshot(cdp)).records,[]);
```

- [ ] **Step 7: 写 `delivery` 真实收发。** 复用 `assertResend` 的 LISTEN 流程，核对 `Number(await peer.waitFor("LISTENING",22000))` 与 `await transferPortOf(peer.child.pid)`，填 `fixture.listenPorts.set(fixture.instanceId, port)`。等 `peerFound(peer)`，从 `fixture.packets` 逐条解析 `JSON.parse(packet.wire)`，按 `fixture.instanceId` 取 B 的完整 ID b，等页面出现对应设备。对端 NEXT，A 右键扫描图并点击「发送文件…」，等 PENDING 得 old，DECLINE 后等 REJECTED 及页面出现 B 的重发按钮。再 NEXT，A 聚焦侧栏用 Shift+F10、↓、Enter 重发，等 PENDING 得 next 后 ACCEPT，等 RECEIVING 后 DRAIN，等 RECEIVED。独立对端会逐字节校验「样本.bin」65,539 字节和「空.txt」0 字节。等快照完成再重开菜单。

```js
assert.deepEqual(probe.sends.map(s => [s.args,s.result]), [[{deviceId:b},old]]);
assert.deepEqual(probe.resends.map(s => [s.args,s.result]), [[{transferId:old},next]]);
assert.notEqual(old,next);
assert.deepEqual([rejected,received,completed.disabled],[old,next,[false,true,true]]);
assert.deepEqual(after.records.map(r => [r.transferId,r.peer.deviceId,r.state.kind,r.transferredBytes]),
  [[next,b,"completed","65539"]]);
```

- [ ] **Step 8: 写 `duplex` 真实取消。** 用现有 `out = await startSend(fixture,true)` 和 `inc = await startReceive(fixture,true)` 建立同一设备在途双向收发。确认框消失后在行上按菜单键，↓ 选「取消收发」并 Enter。两次 `waitCancelEnd(peer)` 按 id 索引为 Map，等本端两笔终态后检查 `await waitDownloads(fixture.downloads,true)` 保留「完成.bin」和原文件、清除临时文件。

```js
assert.deepEqual([before.labels[1],before.disabled[1],closed.count],["取消收发",false,0]);
assert.deepEqual(probe.cancels.map(c => c.transferId).sort(), [out,inc].sort());
for (const [id,by] of [[out,"sender"],[inc,"receiver"]]) {
  assert.deepEqual(ends.get(id),{id,by,reason:"user"});
  assert.deepEqual(after.records.find(r => r.transferId === id).state,
    {kind:"cancelled",by:"local",reason:"user"});
}
```

- [ ] **Step 9: 验红。** 构建 Debug，保持专用 Vite，执行 `node $sync $peer --menu debug-exe`，应在首个设备右键的 `defaultPrevented` 或菜单数量断言失败。启动、端口或夹具失败须先排除。
- [ ] **Step 10: 共用发送入口。** 在 `device-list.tsx` 把 `handleSend` 改为上述显式参数，先确认 ID 仍在 `peers` 且 `sendPending.current` 未占用。标题行用 `onClick={() => selected && handleSend(selected.deviceId)}`。保留 sending、选框取消返回 null、错误提示及 finally 释放逻辑。
- [ ] **Step 11: 在两处 PeerButton 绑定入口。** 接入 `onOpenMenu` 和 `aria-haspopup="menu"`。设备上 `onContextMenu` 先 preventDefault，用 currentTarget 和 clientX/clientY 打开。聚焦后 `onKeyDown` 识别 `event.shiftKey && event.key === "F10"` 或 `event.key === "ContextMenu"`，阻止默认行为、忽略 repeat，省略 point。键盘已打开时吞掉同目标随后的非右键 contextmenu，菜单自身也阻止默认菜单。保留普通点击的 `togglePeer`。
- [ ] **Step 12: 管理目标生命周期。** 在 `DeviceList` 保存唯一 `DeviceMenuTarget | undefined`。实现 `openMenu(target: DeviceMenuTarget): void`，在线且触发按钮可见时直接 `selectPeer(target.deviceId)` 并保存目标。每次渲染按此 ID 从 peers 查当前名称。若 `drag` 存在、`pendingReceives(records).length > 0`、`dialog[open]` 已打开、按钮隐藏或设备下线，拒绝打开和执行，已打开的立即卸载并清空目标。折叠时沿用 `hidden={collapsed && !drag}`，不常驻行图标。菜单不带 `data-device-id`，避免遮挡拖放命中。
- [ ] **Step 13: 接上当前操作。** 在 `.workbench` 内与侧栏、扫描图并列渲染 `DeviceMenu`。用 `deviceMenuItems(target.deviceId,{cancelActions,retryIds,sending,cancelling,resending})` 供给每次渲染，传入 `icons={{send:<SendIcon/>,cancel:<CancelIcon/>,retry:<RetryIcon/>}}`。实现 `runMenuAction(item: DeviceMenuItem): void`，忽略禁用项，固定执行时的设备 ID 和传输 ID 列表，用 `closeMenu(false)` 关菜单再分别调用 `handleSend(id)`、`handleCancel(id,item.ids)` 或 `handleResend(id,item.ids)`。复用原有 ref、忙碌集合和错误处理。菜单不依赖 `selected` 更新、`latestByPeer` 或进度摘要。
- [ ] **Step 14: 渲染和定位。** 在 `device-menu.tsx` 按接口实现 `.device-menu[role=menu]`，用可见设备名作标题和无障碍名称。三项为 `button[type=button][role=menuitem]`，设 `data-action={item.key}`、`disabled` 和 `tabIndex={-1}`。打开及窗口 resize 时在布局阶段测量真实菜单，传指针点或触发按钮矩形（扫描图取 `.pin-marker`）给 `placeDeviceMenu`。目标切换重新定位，避免每条进度触发布局读取。
- [ ] **Step 15: 实现焦点与关闭。** 首次聚焦第一个可用项，资格变化后保留仍可用的焦点，失效时移到首个可用项，全禁用时聚焦带 `tabIndex={-1}` 的菜单容器。↑↓ 用 `nextMenuIndex` 循环，Enter 阻止默认行为且忽略 repeat，仅调用当前可用按钮的 `.click()` 一次。菜单在场时用 window 捕获 Escape，阻止默认和传播，避免触发 `useDeviceView` 的 document 清空选择。实现 `closeMenu(restoreFocus: boolean): void`，Esc 时仅向仍可见且已连接的原按钮恢复页内焦点。外部 pointerdown、click、焦点移出或 window blur 关闭且不抢焦点，不吞外部动作。失焦监听不用捕获，所有监听在卸载时清理，兼容 StrictMode。
- [ ] **Step 16: 应用原型样式。** 由组件引入 `device-menu.css`。菜单 fixed、z-index 5、最小宽 176px、内边距 4px、圆角 8px、字号 13px，最大宽高留出两侧各 8px，必要时内部滚动。标题 11px、图标 14px、按钮内边距 6px 10px、禁用透明度 0.4。沿用 `.app` 的 `--surface`、`--line`、`--ink`、`--muted`、`--hover`，保留可见焦点。
- [ ] **Step 17: 验绿。** 重跑 `node $sync $peer --menu debug-exe`，须出现 `T09 desktop menu passed (debug-exe)` 并退出 0。
- [ ] **Step 18: 回归前端和构建。** 以下各命令应退出 0，Node 零失败，Core 依赖过滤无匹配。

```powershell
node --experimental-strip-types --test apps/desktop/tests/device-menu.test.mjs apps/desktop/tests/transfer.test.mjs apps/desktop/tests/file-drag.test.mjs
pnpm build
pnpm format:check
pnpm lint
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all | Select-String 'tauri'
```

- [ ] **Step 19: 回归 Debug。** 保持本轮 Vite，依次验证发现选择、拖放、发送、取消、重发、传输启动和 Debug 生命周期，每条均输出对应 `passed` 并退出 0。若 T05 的入口已合入，再执行 `node $sync $peer --progress debug-exe`。

```powershell
node $sync $peer
node $sync $peer --drop
node $sync $peer --send
node $sync $peer --cancel debug-exe
node $sync $peer --resend
node $sync $peer --transfer
node $sync $peer --acceptance debug-exe
```

- [ ] **Step 20: 验证开发和 Release。** 只按已核验的 PID 关闭本轮外部 Vite，确认 15678 空闲。保留 `LOCAL_FIRST_TEST_DEV_PORT`，移除 Debug 覆盖。开发验收自启并回收 Vite，Release 全程无 Vite。依次预期 `T07 Windows offline lifecycle passed (dev)`、生成 `target/release/local-first.exe`、`T07 Windows offline lifecycle passed (release)`、`T09 desktop menu passed (release)`。

```powershell
Remove-Item -LiteralPath Env:TAURI_CONFIG -ErrorAction SilentlyContinue
node $sync $peer --acceptance dev
pnpm tauri build --no-bundle
node $sync $peer --acceptance release
node $sync $peer --menu release
```

- [ ] **Step 21: 同步已有说明和验证边界。** `README.md` 与 `docs/init_design.md` 在桌面能力摘要补第三个入口。`docs/device-discovery/README.md` 补右键和键盘选中、跨页及 Esc 优先级，链接传输说明。`docs/data-transfer/README.md` 在现有发送、取消和重发段更新设备级作用范围、忙碌与错误行为，验证范围记录 `--menu` 的实际结果。区分 DOM 事件、回环实传与原生实机，单列未验证的真实鼠标右键及 WebView 默认菜单、物理 Shift+F10 和菜单键、切换窗口、系统多选框与资源管理器拖放。不改协议、导航和总任务清单。
- [ ] **Step 22: 提交设备菜单、桌面验收与说明。**

```powershell
git add -- apps/desktop/src/device-list.tsx apps/desktop/src/device-menu.tsx apps/desktop/src/device-menu.css
git add -- apps/desktop/tests/device-menu.mjs apps/desktop/tests/discovery-sync.mjs
git add -- README.md docs/init_design.md docs/device-discovery/README.md docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 从扫描图和侧栏设备菜单发送、批量取消及重新发送"
```
