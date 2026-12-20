# T06 拖放发送 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 从资源管理器把一个或多个文件拖到扫描图、展开或折叠侧栏中的在线设备上，松开即发送，拖入文件夹时提前提示并阻止整批发送。

**Architecture:** Tauri 主窗口接收原生拖放，Rust 只暂存最近一次松开的路径，通过现有带来源校验的 DOM 事件通道发布拖放信息。React 按 CSS 坐标和完整设备 ID 命中目标，松开时只回传序号与 ID。Rust 一次性取出路径，调用 T02 的 `TransferRuntime::send_paths`。

**Tech Stack:** Rust 2024、Tauri 2.13.1、Tokio、React 19、TypeScript、Node.js 22.22.2、pnpm 10.33.0、Windows 11 x64、WebView2。

**Spec:** [T06 拖放发送](file-transfer-tasks.md#t06-拖放发送) · [发送入口](../specs/file-transfer-design.md#发送入口) · [发送流程](../specs/file-transfer-design.md#发送流程) · [页面接口](../specs/file-transfer-design.md#页面接口) · [原型的 drag、folder 场景](../specs/file-transfer-prototype.html) · [Windows 手动验收](../specs/file-transfer-design.md#windows-手动验收) · [工程基线](../../init_design.md#windows-验收)

## Global Constraints

- 仅做 v0.4.0 T06，唯一直接前置为 T02。保留 T03 的入站队列、确认框及验收，与 T08 并行，共用发送入口，保留合入时已有的重发命令、侧栏操作和测试。总清单由协调者维护。
- 只发文件，无二次确认。沿用 T02 整批检查、255 字节 UTF-8 文件名上限、单帧 1 MiB、64 KiB 分块、候选地址查询、记录和进度。Core、协议、依赖、窗口默认拖放配置及 `capabilities/titlebar.json` 不变。
- 路径和文件内容不进入页面。只向 `main` 中来源匹配的文档派发 `file-drag`，不授予 Tauri 事件监听或文件权限。悬停仅坐标变化时推送，期间页面不轮询、不发起 IPC。
- 验收只用进程内测试或本次启动且核实 PID 和目标的 WebView2 CDP、精确控件接口。禁止全局键鼠输入（SendKeys、SendInput、模拟粘贴等）、读写剪贴板、抢焦点、操作其他窗口或驱动用户桌面。不能安全完成的原生项记为未验证。

## Review Focus

1. 125% 和 150% 缩放下坐标保留小数，同点悬停去重，同点松开仍生效（Task 1）。
2. 新拖放覆盖旧序号，迟到的检查结果、错号和重复调用都不能消费新文件（Task 1）。
3. 文件夹混拖时提前禁用整批，松开时以实际路径重新检查，已删除文件由 T02 拒绝（Task 1、2）。
4. 同名设备、嵌套 SVG、跨页及折叠侧栏按完整 ID 区分，松开位置优先于上次悬停和当前选择（Task 2）。
5. 拖出、目标离线、落在本机或空白、收件确认框打开时均不误发，清除临时高亮（Task 2）。

---

## 文件分工与 Windows 复验

`transfer/drag.rs` 管原生事件、序号和命令，`transfer.rs` 只声明模块，`main.rs` 注册，`page_events.rs` 补来源测试。`file-drag.ts` 管订阅和命中，`device-list.tsx` 接入两处设备，`file-drag.css` 限定拖动样式。`discovery-sync.mjs` 共用启动、探针和清理，`file-drag.mjs` 只写场景。

仓库根目录用独立 PowerShell 进程。首次执行 `pnpm install --frozen-lockfile` 和 `cargo fetch --locked --target x86_64-pc-windows-msvc`。本机排除 1420，按[端口说明](../../device-discovery/README.md#验证范围)只设当前进程变量，不改系统、WinNAT 或默认端口。首次测试前和每次「重建 Debug」执行整段，预期两次构建退出 0 且 `$peer` 为本次测试程序。

```powershell
$env:LOCAL_FIRST_TEST_DEV_PORT = '15673'
$env:TAURI_CONFIG = '{"build":{"devUrl":"http://127.0.0.1:15673"}}'
$sync = 'apps/desktop/tests/discovery-sync.mjs'
cargo build --locked -p local-first
if ($LASTEXITCODE -ne 0) { throw '桌面构建失败' }
$artifacts = cargo test --locked -p local-first-core --lib --no-run --message-format=json
if ($LASTEXITCODE -ne 0) { throw '对端构建失败' }
$peer = $artifacts | ForEach-Object { ConvertFrom-Json -InputObject $_ } |
  Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable } |
  Select-Object -Last 1 -ExpandProperty executable
if (!$peer -or !(Test-Path -LiteralPath $peer)) { throw '找不到 Core 测试程序' }
```

Debug 桌面验收在另一终端运行 `pnpm --dir apps/desktop dev --port 15673`，记录进程树，确认由它监听 `127.0.0.1:15673`。端口被占用时不得接管或停止其他进程。

### Task 1: 主窗口派发拖放信息并按一次性序号发送

**Files:**
- Create/Test: `apps/desktop/src-tauri/src/transfer/drag.rs`
- Modify: `apps/desktop/src-tauri/src/transfer.rs`、`apps/desktop/src-tauri/src/main.rs`、`docs/data-transfer/README.md`
- Test: `apps/desktop/src-tauri/src/page_events.rs`

**Interfaces:**
- Consumes: `crate::page_events::dispatch(app: &tauri::AppHandle, name: &'static str, detail: &impl serde::Serialize)`、`TransferRuntime::send_paths(&self, discovery: &DiscoveryState, device_id: &str, paths: Vec<PathBuf>) -> Result<Uuid, String>`（async）。
- Produces: `pub(crate) struct DragState(Mutex<Session>)`（Default）、`pub(crate) fn on_window_event(window: &tauri::Window, event: &tauri::WindowEvent)`、`pub(crate) async fn transfer_send_drop(drag: State<'_, DragState>, state: State<'_, TransferRuntime>, discovery: State<'_, DiscoveryState>, drop_id: u64, device_id: String) -> Result<Uuid, String>`。
- Produces: `file-drag` 的 `detail` 对应 `type FileDrag = { phase: "enter" | "over" | "drop" | "leave"; x: number; y: number; fileCount: number; hasFolder: boolean; dropId: number | null }`。仅松开带正整数序号，其他阶段为 `null`。离开沿用最后坐标与摘要，无数据用 `0, 0, 0, false`。

- [ ] **Step 1: 写坐标、阶段和隐私测试。** 在 `transfer.rs` 声明 `pub(crate) mod drag;`。在 `drag.rs` 用 `tempfile::tempdir()` 创建 `paths`（`样本.bin` 和 `空.txt`）及子目录 `folder`。测试辅助 `put(s: &mut Session, phase: Phase, paths: Vec<PathBuf>) -> Detail` 在 `(80.5, 41.0)` 调用 `begin`，将 `contains_folder(&paths)` 与路径交给 `finish` 并解包。`page_events.rs` 的 `guarded_custom_event` 名称列表加 `"file-drag"`，复用其来源判断和转义断言。

```rust
// css_and_phases
assert_eq!(css(PhysicalPosition::new(101., 50.), 1.25), Some((80.8, 40.)));
assert_eq!(css(PhysicalPosition::new(120.75, 61.5), 1.5), Some((80.5, 41.)));
assert_eq!(css(PhysicalPosition::new(1., 1.), 0.), None);
let mut s = Session::default();
let enter = put(&mut s, Phase::Enter, paths.clone());
assert_eq!(json!(enter), json!({"phase":"enter","x":80.5,"y":41.0,"fileCount":2,"hasFolder":false,"dropId":null}));
assert!(s.over((80.5, 41.)).is_none());
let over = s.over((81., 41.)).unwrap();
assert_eq!(json!(over), json!({"phase":"over","x":81.0,"y":41.0,"fileCount":2,"hasFolder":false,"dropId":null}));
assert!(s.over((81., 41.)).is_none());
assert_eq!(json!(s.leave()), json!({"phase":"leave","x":81.0,"y":41.0,"fileCount":2,"hasFolder":false,"dropId":null}));
assert!(s.over((82., 41.)).is_none());
// mixed_folder，独立 Session
let mixed = vec![paths[0].clone(), folder];
assert!(put(&mut s, Phase::Enter, mixed.clone()).has_folder);
assert!(s.over((82., 41.)).unwrap().has_folder);
let dropped = put(&mut s, Phase::Drop, mixed.clone());
assert!(dropped.has_folder && s.take(dropped.drop_id.unwrap()).is_err());
put(&mut s, Phase::Enter, mixed);
let changed = put(&mut s, Phase::Drop, paths);
assert!(changed.has_folder && s.take(changed.drop_id.unwrap()).is_err());
```

- [ ] **Step 2: 写一次性消费和乱序测试。** 每个用例从 `Session::default()` 开始，`stale` 为 `"拖放已失效，请重新拖入文件"`，`one` 为只含 `空.txt` 的路径数组。末例核对松开时实际路径和顺序。删除文件沿用 T02 的 `batch_is_atomic` 对 `无法读取「丢失.txt」` 的断言。

```rust
// latest_drop_once
assert_eq!(s.take(1).unwrap_err(), stale);
put(&mut s, Phase::Enter, paths.clone());
assert!(s.take(1).is_err());
let first = put(&mut s, Phase::Drop, paths.clone()).drop_id.unwrap();
let next = put(&mut s, Phase::Drop, one.clone());
let id = next.drop_id.unwrap();
assert!(id > first);
assert_eq!(json!(next), json!({"phase":"drop","x":80.5,"y":41.0,"fileCount":1,"hasFolder":false,"dropId":id}));
assert_eq!(s.take(first).unwrap_err(), stale);
assert_eq!(s.take(id).unwrap(), one);
assert_eq!(s.take(id).unwrap_err(), stale);
// late_check
let old = put(&mut s, Phase::Drop, paths.clone()).drop_id.unwrap();
let t = s.begin(Phase::Enter, (10., 20.));
assert!(s.take(old).is_err() && s.over((20., 30.)).is_none());
s.leave();
assert!(s.finish(t, paths.clone(), false).is_none());
let t = s.begin(Phase::Drop, (1., 2.));
let id = put(&mut s, Phase::Drop, one.clone()).drop_id.unwrap();
assert!(s.finish(t, paths.clone(), false).is_none());
assert_eq!(s.take(id).unwrap(), one);
// drop_rechecks_paths
put(&mut s, Phase::Enter, one.clone());
let id = put(&mut s, Phase::Drop, paths.clone()).drop_id.unwrap();
assert_eq!(s.take(id).unwrap(), paths);
put(&mut s, Phase::Enter, one);
let changed = put(&mut s, Phase::Drop, vec![paths[0].clone(), folder]);
assert!(changed.has_folder && s.take(changed.drop_id.unwrap()).is_err());
```

- [ ] **Step 3: 验红。** `cargo test --locked -p local-first transfer::drag::` 应因缺少 `Session`、`Phase`、`css` 等失败。
- [ ] **Step 4: 实现事件数据。** `drag.rs` 定义可序列化的 `Phase { Enter, Over, Drop, Leave }` 和 `Detail`，字段按接口映射为 camelCase，坐标 `f64`、数量 `usize`、目录标志 `bool`、序号 `Option<u64>`。`fn css(position: tauri::PhysicalPosition<f64>, scale: f64) -> Option<(f64, f64)>` 各轴除以当前正有限缩放比，保留小数，异常返回 `None`。`fn contains_folder(paths: &[PathBuf]) -> bool` 用 `any` 检查 `is_dir()`，不可读文件交 T02。
- [ ] **Step 5: 实现 `Session` 的生命周期。** `fn begin(&mut self, phase: Phase, at: (f64,f64)) -> u64` 对进入和松开递增代号，清除旧暂存。`fn finish(&mut self, ticket: u64, paths: Vec<PathBuf>, has_folder: bool) -> Option<Detail>` 只接纳当前未完成代号，松开用该代号作序号，合并本轮进入和松开已检出的目录标志。仅当两阶段均未发现目录时按原序暂存松开时的非空路径。`fn over(&mut self, at: (f64,f64)) -> Option<Detail>` 只在进入后处理，目录检查中仅记最新点供进入事件使用，此后按 CSS 坐标去重。`fn leave(&mut self) -> Detail` 使在途检查和暂存失效。未命中的路径至多留一批，下次进入、松开、离开或进程退出时释放。
- [ ] **Step 6: 接入原生拖放。** `main.rs` 在 Builder 上 `.manage(transfer::drag::DragState::default()).on_window_event(transfer::drag::on_window_event)`。`drag.rs` 仅匹配 `window.label() == "main"` 的 `WindowEvent::DragDrop`，保留其他事件兜底。`DragDropEvent::Enter` 和 `Drop` 各自使用原生 `paths`，均将 `position` 与当前 `window.scale_factor()` 的成功值交给 `css`，空数组或缩放失败按离开处理。同步 `begin` 后用 `tauri::async_runtime::spawn_blocking` 在锁外检查目录，`AppHandle::run_on_main_thread` 回到窗口线程调用 `finish` 并派发，避免慢路径阻塞窗口或旧结果覆盖新拖放。Over 只取 `window.scale_factor()` 换算并更新坐标，Leave 无位置。仅在锁外调用 `crate::page_events::dispatch(window.app_handle(), "file-drag", &detail)`，异步回调用克隆的 `AppHandle`。
- [ ] **Step 7: 注册命令。** `drag.rs` 实现 `Session::take(&mut self, drop_id: u64) -> Result<Vec<PathBuf>, String>`，先比对再取走，错号不动当前项，空槽和错号均报 Step 2 原文。`#[tauri::command]` 在一次短锁内取走路径，释放锁后直接返回 `state.send_paths(&discovery, &device_id, paths).await`，失败不放回。`main.rs` 的 `generate_handler!` 追加 `transfer::drag::transfer_send_drop`。不改 `Job::Start`、`drive`、`transfer_respond` 或快照结构。
- [ ] **Step 8: 验绿。** `cargo test --locked -p local-first` 应通过五个新用例、`guarded_custom_event`、T02 发送前检查和 T03 收件测试。重建 Debug。
- [ ] **Step 9: 更新传输说明。** 在 `docs/data-transfer/README.md` 补充四阶段、CSS 坐标、最近一笔暂存的失效和一次性取用规则、命令参数与路径边界，链接现有发送前检查。
- [ ] **Step 10: 提交原生事件和命令。**

```powershell
git add -- apps/desktop/src-tauri/src/transfer/drag.rs apps/desktop/src-tauri/src/transfer.rs apps/desktop/src-tauri/src/main.rs apps/desktop/src-tauri/src/page_events.rs docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 在主窗口按一次性拖放序号发送文件"
```

### Task 2: 在扫描图和两种侧栏状态下命中设备并立即发送

**Files:**
- Create: `apps/desktop/src/file-drag.ts`、`apps/desktop/src/file-drag.css`
- Create/Test: `apps/desktop/tests/file-drag.test.mjs`、`apps/desktop/tests/file-drag.mjs`
- Modify: `apps/desktop/src/device-list.tsx`、`apps/desktop/tests/discovery-sync.mjs`、`README.md`、`docs/init_design.md`、`docs/device-discovery/README.md`、`docs/data-transfer/README.md`

**Interfaces:**
- Consumes: Task 1 的 `FileDrag`、`invoke<string>("transfer_send_drop", { dropId, deviceId })`，现有 `DeviceInfo`、`onlinePeers(snapshot?: DiscoverySnapshot): DeviceInfo[]`、`withDiscoveryFixture(peerExe, verify, options)` 和 `installProbe(gateResponses, snapshotError)`。
- Produces: `file-drag.ts` 导出 `sendDrop(dropId: number, deviceId: string): Promise<string>`、`useFileDrag(peers: readonly DeviceInfo[], select: (id: string) => void, report: (message: string | undefined) => void): DragView | undefined`，`type DragView = { fileCount: number; hasFolder: boolean; targetId?: string }`。
- Produces: `node $sync $peer --drop`，由 `file-drag.mjs` 导出 `async function assertFileDrag({ cdp }, { installProbe, reload, readProbe, readSnapshot, twoFrames, until })`。

- [ ] **Step 1: 写命令契约测试。** `file-drag.test.mjs` 从 `../src/file-drag.ts` 导入 `sendDrop`，按 `transfer.test.mjs` 的 `pickOnlyUsesDeviceId` 模拟 `window.__TAURI_INTERNALS__.invoke`，记录调用并返回测试 UUID `id`，在 `finally` 恢复。`file-drag.ts` 的 `DeviceInfo` 只用类型导入，保证 Node 能剥离类型直接运行。

```js
// sendDropOnlyIds
const deviceId = "A".repeat(52);
assert.equal(await sendDrop(41, deviceId), id);
assert.deepEqual(calls, [["transfer_send_drop", { dropId: 41, deviceId }]]);
```

- [ ] **Step 2: 限定 WebView2 测试目标。** 复用 `discovery-sync.mjs` 的 `attach`，若 T08 已有同等校验则直接沿用。连接前用 `ownedProcesses(app)`、`isDesktopProcess` 确认启动树内唯一桌面 PID 并设置 `app.desktop`，用 `tcpListeners(debugPort)`、`assertCdpListener` 核实唯一 `127.0.0.1` 监听归本实例的 WebView2。`/json/list` 等到唯一 `type === "page"` 且来源匹配的目标，Debug 和 dev 用 `devUrl`，Release 用 `releaseOrigin`。核对 WebSocket 主机、端口和目标 ID，将待返回对象赋给 `cdp`，先核对 `location.origin`，不匹配关闭连接并中止。保留原有超时、`inspect` 和清理逻辑。

```js
// attach，expectedOrigin 由 app.desktopPath === releaseExecutable 决定
assert.equal(matches.length, 1);
assert.equal(url.pathname, "/devtools/page/" + target.id);
assert.equal(await cdp.evaluate("location.origin"), expectedOrigin);
```

- [ ] **Step 3: 扩展现有验收入口。** 参数校验、帮助和 `main` 增加 `--drop`，通过 `withDiscoveryFixture` 调用 `assertFileDrag` 并传入接口列出的已有辅助函数。`installProbe` 单列 `drops`，按 `sends` 的方式记录真实 `transfer_send_drop` 请求和结果，业务拒绝放 `record.error`。另记 `file-drag` 有效 DOM 监听数 `dragActive` 和 `file-drag`、`tauri://drag-*` 原生监听次数 `dragNative`，三项置于 `read()` 顶层，保持 `probe.transfer`、`sends` 及其他模式的断言。夹具成功清理后打印 `T06 desktop drop passed`。
- [ ] **Step 4: 写命中和同步高亮验收。** `file-drag.mjs` 安装 `installProbe(false)` 并 `reload`，等启动快照。对端留在 WAITING。仿 `assertDeviceControls` 用递增 `discovery-changed` 发布 9 台设备，第一、二台 `a,b` 同名 `Windows · K7QD` 且 ID 不同，第九台为 `c`。用元素 `getBoundingClientRect()` 中心坐标经 `cdp.evaluate` 派发 `window.dispatchEvent(new CustomEvent("file-drag", { detail }))`，每步等待 `twoFrames(cdp)`，异步结果用 `until`。先取未命中时的背景和描边，命中后再测高亮。布局变化后重测坐标。

```js
// dropTargets，3 个文件先进入空白，再移到 b 的 .pin-marker svg，a 仍选中
assert.equal(hint, "拖到设备上发送 3 个文件");
assert.equal(plotChanged && allPeerMarkersAndRowsDashed && localUnchanged, true);
assert.deepEqual([pinTarget, rowTarget, selected], [b.deviceId, b.deviceId, a.deviceId]);
assert.equal(tip, "松开发送给 Windows · K7QD");
assert.equal(rowHint, "松开发送 3 个文件");
assert.ok(markerScale > 1 && hintIgnoresPointer && tipIgnoresPointer);
assert.equal((await readProbe(cdp)).drops.length, 0);
// 最后悬停 b，实际松开在 a 的扫描图图标（41），再在 b 展开行名称（42）松开。
// 收起侧栏，重新进入并滚动第九行至可见，悬停其图标再松开（43）。
assert.deepEqual([compactIconVisible, radarTarget, stillCollapsed], [true, c.deviceId, true]);
const probe = await readProbe(cdp); // 等三个命令均有响应后采集
assert.deepEqual(probe.drops.map(d => d.args), [
  { dropId: 41, deviceId: a.deviceId }, { dropId: 42, deviceId: b.deviceId },
  { dropId: 43, deviceId: c.deviceId },
]);
assert.ok(probe.drops.every(d => d.error === "拖放已失效，请重新拖入文件"));
assert.equal(alert, "拖放已失效，请重新拖入文件");
assert.deepEqual([probe.dragActive, probe.dragNative, probe.transfer.reads.length, probe.sends.length], [1, 0, 1, 0]);
```

只合成页面事件，Rust 没有对应的原生暂存，真实命令应拒绝。禁止用测试命令塞入路径或伪造成功。每次松开前先派发该次进入事件，`dropId` 只在松开时赋值。

- [ ] **Step 5: 写拒绝、离开和布局验收。** `dropGuards` 记录已有命令数 `before`。分别测混拖悬停后在设备上松开、有效悬停后离开、落在本机或标题空白处、移除最后一台设备后在原空位松开、页面存在 `dialog[open]` 时松开。各轮先恢复展开侧栏和第一页，用临时 `<dialog open>` 元素检验遮挡，不转移系统焦点。`dropLayout` 参照 `assertSendErrorLayout` 通过 CDP 在 320×400、800×540 与明暗主题下检查，恢复视口和主题。

```js
// dropGuards，folder 进入及悬停
assert.equal(folderHint, "暂不支持发送文件夹，请只拖入文件");
assert.deepEqual([pinOpacity, rowOpacity, targetCount], ["0.45", "0.45", 0]);
// 离开后、每次松开后检查临时状态，本机、空白及原空位另查提示
assert.deepEqual([dragAttribute, targetCount, hintCount], [null, 0, 0]); // getAttribute("data-drag")
assert.equal(miss, "请把文件拖到设备上");
assert.equal((await readProbe(cdp)).drops.length, before);
assert.deepEqual(await cdp.evaluate("window.__TAURI_INTERNALS__.invoke('transfer_snapshot')"), { sequence: 0, records: [] });
// dropLayout，按边界矩形检查提示可见，命中点穿过提示仍指向目标
assert.ok(hintInside && tipInside && noHorizontalOverflow && hitThroughHint);
```

- [ ] **Step 6: 验红。** `node --experimental-strip-types --test apps/desktop/tests/file-drag.test.mjs` 应缺少 `file-drag.ts`。使用 Task 1 构建的 Debug，按文首启动外部 Vite，`node $sync $peer --drop` 应通过目标校验，在缺少拖放提示或监听器处失败。
- [ ] **Step 7: 实现订阅和命中。** `file-drag.ts` 实现接口。`useEffect` 注册唯一 `window` 监听并对称移除，`useEffectEvent` 读取最新设备和回调。`function hitDevice(x: number, y: number, peers: readonly DeviceInfo[]): DeviceInfo | undefined` 从 `document.elementFromPoint(x,y)?.closest<HTMLElement>("[data-device-id]")` 取完整 ID，只匹配在线项。坐标已经换算。进入和移动时用 ref 记最后坐标，仅在数量、目录标志或目标改变时更新视图，含目录时不设目标。离开、`dialog[open]`、空批次直接清除拖动状态。
- [ ] **Step 8: 处理松开。** 在清除视图之前用松开坐标重新命中。含目录、未命中分别通过 `report` 给出 Step 5 原文并返回。仅有效命中且序号为正安全整数时，清掉旧错误，选中目标，立即调用一次 `sendDrop`，失败通过 `report(String(error))` 显示。允许向已有传输的设备再发一笔。不要复用选择框防重锁。
- [ ] **Step 9: 接入两处设备。** `device-list.tsx` 的 `useDeviceView` 新增 `selectPeer(id: string): void`，按当前在线项索引设置选择和每页 8 台的页码，重复命中同一设备保持选中。`DeviceList` 用 `useFileDrag(peers, selectPeer, setSendError)`，悬停时临时显示目标所在页，离开或目标下线时恢复，保留 `togglePeer`、`PinMarker` 导出和收发操作。`PeerButtonProps` 加 `dropCount?: number`，仅当前目标传数量。远端 `.pin` 和 `.device-row` 根按钮挂 `data-device-id` 和仅命中时存在的 `data-drop-target`。展开行临时显示 `松开发送 N 个文件`，不改变命中行高度，结束后恢复原状态。
- [ ] **Step 10: 实现拖动样式。** 在 `device-list.tsx` 导入 `./file-drag.css`。`.workbench[data-drag]` 取 `files` 或 `folder`。按原型用主题变量给 `.radar-plot` 加浅底、在线图标和行加虚线，目标图标 `scale(1.14)`、2px 强调边，目标行 1px 强调边，目录时两处 `opacity: 0.45` 且无目标。`.drop-hint` 在绘图区顶部显示 `拖到设备上发送 N 个文件` 或 Step 5 的目录提示。`.drop-tip` 在目标上方显示 `松开发送给 ${peer.displayName}`，窄窗限宽换行并避开裁切，两者绝对定位且 `pointer-events: none`。
- [ ] **Step 11: 让折叠侧栏可放置。** `device-list.tsx` 中 `.sidebar-devices` 改为 `hidden={collapsed && !drag}`，拖动期间在原 52px 栏内仅显示可滚动的设备图标，保留名称供辅助技术读取，隐藏行内操作且不把操作按钮标为投放目标。`file-drag.ts` 用 `useLayoutEffect` 在图标显现后按最后坐标补一次命中，避免首个点被去重。离开或松开恢复原折叠状态。
- [ ] **Step 12: 验绿。** 重跑 Step 6，预期 `sendDropOnlyIds` 通过且 `T06 desktop drop passed`。以下命令逐条退出 0，最后依赖过滤无输出。

```powershell
node --experimental-strip-types --test apps/desktop/tests/file-drag.test.mjs apps/desktop/tests/transfer.test.mjs
pnpm build
pnpm format:check
pnpm lint
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked
cargo check --locked --manifest-path crates/core/Cargo.toml
cargo tree --locked --manifest-path crates/core/Cargo.toml --target all | Select-String 'tauri'
```

- [ ] **Step 13: 复验 Debug。** 重建 Debug，保持外部 Vite 运行。依次应有 `T06 desktop drop`、`T02 desktop send`、`T03 desktop receive`、`T01 desktop transfer`、`T04 WebView2 discovery sync`、`T05 WebView2 discovery retry`、`T06 WebView2 discovery recovery` 和 `T07 Windows offline lifecycle passed (debug-exe)` 的通过输出。`--send` 仍由独立 Core 对端逐字节校验，`--receive` 保留确认、拒绝和超时。如已接入 T08，再运行 `node $sync $peer --resend` 验证重发。

```powershell
node $sync $peer --drop
node $sync $peer --send
node $sync $peer --receive
node $sync $peer --transfer
node $sync $peer
node $sync $peer --retry
node $sync $peer --recovery
node $sync $peer --acceptance debug-exe
```

- [ ] **Step 14: 复验开发与 Release 生命周期。** 按已核实的 PID 只关闭自己启动的外部 Vite，确认 15673 空闲。保留 `LOCAL_FIRST_TEST_DEV_PORT=15673`，清掉 Debug 覆盖，等 dev 脚本自行回收进程再构建。预期构建成功，分别打印 `T07 Windows offline lifecycle passed (dev)` 和 `T07 Windows offline lifecycle passed (release)`。

```powershell
Remove-Item -LiteralPath Env:TAURI_CONFIG -ErrorAction SilentlyContinue
node $sync $peer --acceptance dev
pnpm tauri build --no-bundle
node $sync $peer --acceptance release
```

- [ ] **Step 15: 更新已有正式文档。** 根 `README.md` 和 `docs/init_design.md` 当前能力摘要补充拖放，`docs/device-discovery/README.md` 补折叠侧栏及选择行为。`docs/data-transfer/README.md` 记录操作、提示、`--drop` 命令和实测范围。按[设计限制](../specs/file-transfer-design.md#能力限制)说明提权窗口可能拦截普通资源管理器拖放，可用「发送文件」。分开记录 Rust 测试、Debug 合成事件、按钮实传与生命周期。资源管理器真实单选、多选、文件夹、两种侧栏及实机 DPI 拖放留作人工验收，未观察均标未验，不用模拟输入补测。
- [ ] **Step 16: 提交页面、验收和说明。** 仅暂存本任务改动，检查共享文件保留 T03 及已有 T08 变更，`git diff --cached --check` 无输出再提交。

```powershell
git add -- apps/desktop/src/file-drag.ts apps/desktop/src/file-drag.css apps/desktop/src/device-list.tsx apps/desktop/tests/file-drag.test.mjs apps/desktop/tests/file-drag.mjs apps/desktop/tests/discovery-sync.mjs
git add -- README.md docs/init_design.md docs/device-discovery/README.md docs/data-transfer/README.md
git diff --cached --check
git commit -m "feat: 支持向扫描图和侧栏设备拖放发送文件"
```
