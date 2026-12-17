# T04 刷新后保持列表一致实施计划

> **执行者** 由 Orca 协调者交给新的 Codex 线程，使用 `superpowers:executing-plans` 按 Task 和 Step 实施，用 `- [ ]` 记录进度。

**Goal** 页面打开、刷新或重新挂载后显示最新设备列表，旧订阅释放，稳定心跳期间没有设备发现 IPC 事件或页面轮询。

**Architecture** 沿用 Tauri 应用级 `DiscoveryService`、先订阅后读取的 React 入口，以及命令和事件共用的快照序号。将整页离开接入已有的清理函数。用 WebView2 控制真实 IPC 的响应交付次序，结合真实回环组播验证订阅和事件计数。

**Tech Stack** Rust 2024、Tauri 2、React、TypeScript、Vite、Windows MSVC、WebView2 DevTools Protocol（CDP）和 Node.js 22。

**Spec** [T04 验收](tasks.md#t04-刷新后保持列表一致)、[状态同步](../specs/design.md#状态同步)、[Windows 本机验收](../specs/design.md#windows-本机验收)、[项目与工具链](../../init_design.md)。

## Global Constraints

- 在 `E:/workspace/voidxing/coding/local-first` 的 `feature/device-discovery` 实施。命令从仓库根目录用 PowerShell 执行。需要 Bash 时使用 `C:/Program Files/Git/bin/bash.exe`。
- 每个进程管理一个发现服务。监听就绪后立即发公告，此后每 3 秒一次，组播 TTL 为 1。Windows 回环用 `127.0.0.1`、组播组 `239.255.42.99`、组播回送和同一个临时 UDP 端口，A 和 B 使用独立进程。
- 快照包含递增序号、本机名称、服务状态和在线设备列表。最后接收时间只在 Core 内用于超时判断。页面从完整快照替换列表，在线数量等于设备行数。
- 沿用 Cargo、pnpm 锁定依赖和现有 Tauri 能力配置。Core 保持独立于 Tauri。T04 只覆盖状态同步，重试、网络恢复及开发版和 Release 的组合验收分别由 T05、T06、T07 承接。

## Review Focus

- React StrictMode 首次效果清理时 `listen()` 尚未返回。已取消的那次注册拿到 ID 后只取消一次，当前订阅随后完成。由 `assertSubscriptionOrderAndLateSnapshot` 覆盖。
- 新加入事件已经渲染时，较旧的初始读取才交付。设备行和在线数量继续使用新序号。由 `assertSubscriptionOrderAndLateSnapshot` 覆盖。
- 整页刷新销毁 JavaScript 上下文，Tauri 侧仍可能保有旧监听 ID。下一次真实 IPC 只路由到当前订阅。由 `assertReloadKeepsOneNativeListener` 覆盖。
- 重复公告持续到达，但展示字段相同。IPC 事件数和页面读命令增量均为零。由 `assertQuietHeartbeats` 覆盖。
- 服务状态改变时已有在线设备，完整快照仍含当前设备。重复设置相同状态不产生事件。由 `status_change_publishes_full_snapshot_once` 和 `assertStatusSnapshotRenders` 覆盖。

---

## 文件与基线

| 文件 | 责任 |
| --- | --- |
| `apps/desktop/src/discovery.ts` | 在现有 `subscribeDiscovery` 上接入整页离开清理 |
| `apps/desktop/src/device-list.tsx`、`apps/desktop/src/main.tsx` | 复用正常入口、函数式序号更新与开发模式的 StrictMode |
| `apps/desktop/tests/discovery-sync.mjs` | 新增可复跑的 Windows 回环验收，使用 Node 内置模块和 T01 的 WebView2 驱动做法 |
| `crates/core/src/discovery/peers.rs`、`crates/core/src/discovery/loopback_tests.rs` | 前者新增状态快照回归。后者复用 `peer_child` 作为独立 Core 对端 |
| `apps/desktop/src-tauri/src/discovery.rs`、`crates/core/src/discovery/mod.rs` | 复核应用级启动、快照只读入口及 Core 变更回调 |
| `.superpowers/sdd/t04-implementation/` | 本机验收日志与记录，沿用现有忽略规则 |

基线 `da0112f` 已记录 T01 至 T03 验收通过。T01 的 `subscribeDiscovery` 已等待 `listen` 后调用 `invoke`，`DeviceList` 只接受更大序号。Tauri `setup` 创建一个 `DiscoveryService`，Core 的 `PeerTable::receive_announcement` 更新 `last_seen` 后，仅在展示内容或成员变化时让 `Shared::update` 发布快照。上游命令和实测见 [T01](t01-implementation.md)、[T02](t02-implementation.md)、[T03](t03-implementation.md) 及各自的 `.superpowers/sdd/t0N-implementation/progress.md`。

计划勘察复用了 T03 的 Debug 可执行文件和 T01 的 CDP 驱动。实测同一 A 进程连续 `Page.reload` 三次后，B 的一次真实加入使 Tauri 分发时查找监听 ID `0`、`1`、`2`、`3`，当前文档只有 ID `3`。以浏览器 `pagehide` 触发同一批 `unlisten` IPC 的探针复跑，同一变化只查找当前 ID。正式回归用真实应用清理路径复现并验证这个差异。

### Task 1 页面刷新、订阅清理与完整快照

**Files** 新建 `apps/desktop/tests/discovery-sync.mjs`。修改 `apps/desktop/src/discovery.ts` 和 `crates/core/src/discovery/peers.rs`。

**Interfaces**

- 消费 `subscribeDiscovery(onSnapshot: (next: DiscoverySnapshot) => void, onError: (error: unknown) => void): () => void` 和 `discovery_snapshot(state: tauri::State<'_, Mutex<DiscoveryService>>) -> DiscoverySnapshot`。`discovery-changed` 事件与命令都返回 `{ sequence, localName, status, peers }`，其中设备为 `{ instanceId, displayName, platform }`，状态 `kind` 为 `starting`、`running` 或带 `message` 的 `failed`。
- 复用 `DiscoveryService::snapshot(&self) -> DiscoverySnapshot`、`Shared::set_status(&self, status: DiscoveryStatus)` 和 `peer_child` 的 `WAITING`、`GO`、`RUNNING`、`SNAPSHOT`、`STOP` 控制流程。交付验收入口 `node apps/desktop/tests/discovery-sync.mjs <Core 测试可执行文件>`。

- [ ] **Step 1** 编写正常入口的 WebView2 回归夹具

  从 `.superpowers/sdd/t01-implementation/gui-acceptance.mjs` 复用 `launch`、`attach`、`until`、`readUi` 和 `closeWindows` 的必要逻辑，使新脚本可独立运行。按 T03 `gui-acceptance.mjs` 的方式，在 A 启动前用 `createSocket({ type: 'udp4', reuseAddr: true })` 绑定 `0.0.0.0:0`，在 `127.0.0.1` 加入组播。A 使用 `target/debug/local-first.exe` 连接 Vite，从 `main.tsx` 挂载 StrictMode。B 用传入的 Core 测试程序，以 `--exact discovery::loopback_tests::peer_child --ignored --nocapture` 启动。给两者传入 `LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT`，解析 B 的 `DISCOVERY_TEST ` 输出。等 `WAITING <实例 ID>`，在测试指定的时点发送 `GO`，再等 `RUNNING`。

  用 T01 的 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` 分配本轮回环 CDP 端口，给 `WEBVIEW2_USER_DATA_FOLDER` 配置独立的临时目录。核对原生窗口标题 `Local First` 和调试端口仅绑定 `127.0.0.1`。在 `finally` 关闭本轮窗口、CDP、观察与发送套接字，向本轮 B 发送 `STOP` 并等待退出，超时只终止本轮子进程。各次门控和等待设有界超时。

  先等 A 页面显示“运行中”。用 `Page.enable` 和 `Page.addScriptToEvaluateOnNewDocument` 在下一次 `Page.reload` 前安装探针。只包装当前文档 `fetch` 中的 `plugin:event|listen`、`plugin:event|unlisten` 和 `discovery_snapshot`，且事件命令限 `discovery-changed`。原请求照发，用响应副本记录结果和单调时刻，遇到门控时暂缓向应用交付原响应。按 `listen` 的 `handler` 包装 `window.__TAURI_INTERNALS__.callbacks` 中的真实回调，记录每次调用的 ID 和 payload，随后执行原回调。预置 `window.__internal_unstable_listeners_object_id__['discovery-changed']` 的 `Proxy`，用 `get` 记录 Tauri 分发时查找的数字 ID 并转发 `Reflect.get`。统计分发前清空初始化和取消监听产生的查找记录。探针安装在新文档首个应用脚本之前。测试保持正常的 Tauri 回调和 React 渲染。

  `assertSubscriptionOrderAndLateSnapshot` 暂扣前两次真实 `listen` 的响应。StrictMode 第一次效果已清理，第二次保持挂载。等两次原生响应到达，按下列断言放行它们。放行第二次后暂扣 `discovery_snapshot` 的真实响应 `old`。此时给 B 发送 `GO`，从匹配其 `WAITING` 实例 ID 的实际公告取得 `peerB`。待 A 处理加入事件 `joined` 且 DOM 显示 B 后放行 `old`。用该快照请求的 `Tauri-Callback` ID 包装成功回调，在实际交付后等两个 `requestAnimationFrame` 再读 DOM。整个场景的应用快照请求数应为 1。

  ```javascript
  assert.equal(readsWhileBothListensHeld.length, 0);
  assert.deepEqual(unlistenIdsAfterReleasingFirst, [firstListenId]);
  assert.equal(cancelledHandlerStillRegistered, false);
  assert.equal(readsWhileCurrentListenHeld.length, 0);
  assert.ok(currentListenReleasedAt <= snapshotRequestedAt);
  assert.equal(old.status.kind, 'running');
  assert.equal(old.localName, initialPage.name);
  assert.deepEqual(old.peers, []);
  assert.deepEqual(joined, { ...old, sequence: old.sequence + 1, peers: [peerB] });
  assert.equal(eventHandledBeforeReadReleased, true);
  assert.equal(pageAfterOldRead.count, '在线设备（1）');
  assert.equal(pageAfterOldRead.timeOrigin, pageBeforeOldRead.timeOrigin);
  assert.deepEqual(pageAfterOldRead.rows, [{ visible: true, values: [peerB.displayName, 'Windows', '在线'] }]);
  ```

  `assertReloadKeepsOneNativeListener` 移除门控脚本，再注册无门控探针。B 持续在线，同一 A PID 上再 `Page.reload` 三次。每次断言新 `timeOrigin`、首份命令快照等于 `joined`、本机名称和“运行中”可见、在线设备与可见行数均为 1、页面收到的设备变更事件数为 0。等 StrictMode 的取消监听完成，取探针记录中仍有回调注册的事件 ID，断言每次恰有一个。保存最后一轮的 `currentListenId` 和 `timeOrigin`，供后续真实变化断言使用。

- [ ] **Step 2** 编写心跳和展示变化的真实 IPC 断言

  `assertQuietHeartbeats` 在三次刷新结束且 B 在线时开始。先确认 B 的 `SNAPSHOT` 只含 A。以真实 UDP 记录为准，从 B 的一份周期公告起观察至少 `9_000 ms`，捕获 B 至少四份连续且内容相同的公告。对 A、B 分别核对连续公告间隔为 `2_500..=4_000 ms`，只用各自实例 ID 与本轮共享源端口的 v1 公告计时。A 从首次公告到观测结束保持同一 PID、实例 ID 和公告节奏。刷新前后用 `netstat.exe -ano -p udp` 核对 A 的 PID 在测试端口恰有一个 UDP 端点。结合 `setup` 只启动一次、`DiscoveryService` 的 `worker: Option<Worker>` 和命令只读取，验证同一组收发循环。

  记录实际报文时间和差值。计数窗口内夹具只查 DOM 和探针。首次诊断读在计数开始前，末次诊断读在取得计数差值后。最后一份公告到达后等两个 `requestAnimationFrame` 再读取计数。比较窗口外的快照和 DOM，并在窗口内核对在线数量持续为 1。

  ```javascript
  assert.ok(windowDurationMs >= 9_000);
  assert.ok(identicalPeerAnnouncements.length >= 4);
  assert.equal(nativeDispatchLookupsDuringWindow, 0);
  assert.equal(appEventCallbacksDuringWindow, 0);
  assert.equal(snapshotRequestsDuringWindow, 0);
  assert.deepEqual(snapshotAfterWindow, snapshotBeforeWindow);
  assert.deepEqual(pageAfterWindow, pageBeforeWindow);
  ```

  `assertFullSnapshotsForVisibleChanges` 复用 T02 的 `sendAndObserve` 做法，用绑定 `127.0.0.1` 且启用组播回送、TTL 1 的发送套接字发送 P 的 v1 公告和下线通知，B 保持在线。P 的 ID 为 `550e8400-e29b-41d4-a716-446655440002`。逐阶段等待上一阶段已渲染后再发送，记录每次变更的序号、原生查找数、应用回调数、完整 payload 和可见行。

  | `delta` | UDP 操作 | `expected` 顺序及在线数 |
  | --- | --- | --- |
  | 1 | 公告 P `T04 Peer` / `Windows` | B、P，2 |
  | 2 | 同一 ID 改名为 `T04 Renamed` | B、改名后的 P，2 |
  | 3 | 同一 ID 平台改为 `macOS` | B、改平台后的 P，2 |
  | 4 | P 发送 `goodbye` | B，1 |

  每阶段按表断言。首行的 ID 断言验证 `assertReloadKeepsOneNativeListener` 在刷新后只保有当前原生订阅。

  ```javascript
  assert.deepEqual(nativeDispatchIds, [currentListenId], 'native discovery listener ids');
  assert.deepEqual(appCallbacks.map(({ id }) => id), [currentListenId]);
  assert.deepEqual(snapshot, {
    sequence: baseline.sequence + delta, localName: baseline.localName,
    status: { kind: 'running' }, peers: expected,
  });
  assert.deepEqual(appCallbacks[0].payload, snapshot);
  assert.equal(page.timeOrigin, currentTimeOrigin);
  assert.equal(page.count, `在线设备（${expected.length}）`);
  assert.deepEqual(page.rows, expected.map(({ displayName, platform }) => ({
    visible: true, values: [displayName, platform, '在线'],
  })));
  ```

- [ ] **Step 3** 编写服务状态的完整快照回归

  在 `crates/core/src/discovery/peers.rs` 的测试模块新增 `status_change_publishes_full_snapshot_once`，用 `running_service()`、`peer(1)` 和一次有效 `encode_announce` 建立 `online`，取走加入事件。调用 `Shared::set_status` 设置 `Failed { message: "T04 状态测试".into() }`，重复一次，再设回 `Running`。逐次读取快照并清空回调收集器。状态回归覆盖生产事件桥接所消费的 Core 回调。真实 Windows IPC 用例覆盖设备增减与展示变化经同一桥接发送。

  ```rust
  let failed = DiscoverySnapshot {
      sequence: online.sequence + 1,
      status: DiscoveryStatus::Failed { message: "T04 状态测试".into() },
      ..online.clone()
  };
  assert_eq!(after_failure, failed);
  assert_eq!(failure_events, vec![failed.clone()]);
  assert_eq!(after_repeated_failure, failed);
  assert!(repeated_failure_events.is_empty());
  let recovered = DiscoverySnapshot { sequence: online.sequence + 2, ..online };
  assert_eq!(after_recovery, recovered);
  assert_eq!(recovery_events, vec![recovered]);
  ```

  在 WebView2 实测的最后加 `assertStatusSnapshotRenders`。以最后的真实快照 `snapshot` 构造 `{ ...snapshot, sequence: snapshot.sequence + 1, status: { kind: 'failed', message: 'T04 状态测试' } }`，由 CDP 调用该文档的 Tauri 分发函数 `window.__internal_unstable_listeners_function_id__({ event: 'discovery-changed', payload }, [currentListenId])`。断言 `role="status"` 显示“运行失败”、`role="alert"` 显示 `T04 状态测试`、本机名称和 B 行保持一致，在线数仍为 `在线设备（1）`。这条渲染测试使用注入的状态快照，单独记录。实际 IPC 计数取 Step 2 的真实报文场景。

- [ ] **Step 4** 在基线上运行并定位旧监听失败

  在独立 PowerShell 终端执行 `pnpm dev`，等 Vite 在 `http://127.0.0.1:1420` 就绪，保持服务运行至验收结束。在另一个终端执行以下命令。直接 `cargo build` 生成使用开发 URL 的原生程序，保留 `main.tsx` 中 StrictMode 的双效果行为。

  ```powershell
  cargo build -p local-first --locked
  if ($LASTEXITCODE -ne 0) { throw '桌面开发版构建失败' }
  $artifacts = cargo test -p local-first-core --locked --lib --no-run --message-format=json
  if ($LASTEXITCODE -ne 0) { throw 'Core 测试夹具构建失败' }
  $peerExe = ($artifacts | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable
  }).executable
  if (@($peerExe).Count -ne 1 -or -not (Test-Path -LiteralPath $peerExe -PathType Leaf)) { throw '未找到唯一的 Core 测试程序' }
  node --check apps/desktop/tests/discovery-sync.mjs
  if ($LASTEXITCODE -ne 0) { throw '验收脚本语法检查失败' }
  node apps/desktop/tests/discovery-sync.mjs $peerExe
  ```

  预期构建和语法检查退出 `0`，订阅门控、乱序与稳定心跳断言通过。最后一个命令在 P 首次加入时因 `native discovery listener ids` 断言退出 `1`，实际数组同时含旧文档 ID 和当前 ID。记录本轮 PID、监听 ID、序号、断言及退出码。若停在其他断言，先定位夹具或实际时序差异，再核对基线失败。

- [ ] **Step 5** 将整页离开接入已有订阅清理

  在 `apps/desktop/src/discovery.ts` 的 `subscribeDiscovery` 内用 `window.addEventListener('pagehide', unsubscribe)` 注册清理，时点在启动 `connect()` 前。`unsubscribe(): void` 同时移除自己注册的 `pagehide` 处理器，立即标记 `active = false`，清空当前 `unlisten` 引用后调用它。保留异步注册完成时的 `!active` 分支，使已经清理但较晚拿到的 `unlisten` 仍执行一次。保留 `listen` 完成后才读取和 `DeviceList` 的严格序号比较。重复调用清理时允许取走异步填入的新句柄，已有句柄只使用一次。

- [ ] **Step 6** 运行同一实测入口及交付检查

  保持 Vite 运行，重跑 Step 4 的构建和验收命令。预期全部退出 `0`，脚本输出 `T04 WebView2 discovery sync passed`。保留 `.superpowers/sdd/t04-implementation/gui-acceptance.log`，写明应用和 Core PID、三次刷新、延迟的真实响应、旧订阅取消、公告周期、零事件区间与每次实际变化的结果。验收结束后关闭本轮 Vite。

  ```powershell
  cargo test -p local-first-core --locked --lib discovery::peers::tests::status_change_publishes_full_snapshot_once -- --exact
  cargo fmt --all --check
  cargo test --workspace --locked
  cargo clippy --workspace --all-targets --locked
  cargo check --locked --manifest-path crates/core/Cargo.toml
  pnpm build
  pnpm format:check
  pnpm lint
  ```

  预期各命令退出 `0`。状态回归 `1 passed`。Windows 工作区 Core `13 passed; 0 failed; 1 ignored`，唯一忽略项 `peer_child` 由父测试和本计划夹具启动。桌面 `1 passed; 0 failed`，前端类型检查与打包成功。

- [ ] **Step 7** 提交 T04 实施及回归

  ```powershell
  git add -- apps/desktop/src/discovery.ts apps/desktop/tests/discovery-sync.mjs crates/core/src/discovery/peers.rs
  git diff --cached --check
  git commit --only -m "fix: 刷新时释放设备发现订阅" -- apps/desktop/src/discovery.ts apps/desktop/tests/discovery-sync.mjs crates/core/src/discovery/peers.rs
  git show --stat --oneline HEAD
  ```

  将提交、可复跑命令、RED 与 GREEN 日志和验收结论交给 Orca 协调者。由协调者更新 [T04 任务状态](tasks.md#t04-刷新后保持列表一致)。

## 独立验收修复

独立验收在基线 `283e149` 暂扣 Tauri 已完成的监听响应后刷新整页。随后真实 UDP 变化在原生侧仍查找旧文档的监听 ID，页面只执行当前文档的回调。修复采用[当前文档内的同步订阅](../specs/design.md#状态同步)。现有手工验收入口沿用 Step 4 的构建与运行命令。

`discovery-sync.mjs` 在真实启动响应被扣住时销毁文档。它在基线暂扣监听响应，在修复版暂扣同步订阅之后的初始读取响应。下一份文档收到 B 的真实加入时，夹具同时检查 Tauri 监听 ID 查找、主窗口事件派发、应用回调和完整快照。修复版预期 Tauri 监听注册、取消请求和 ID 查找均为 0，当前文档仅接收一次完整快照。夹具继续验证乱序读取、React 卸载、三次正常刷新、静默心跳及四类可见变化。实测与裁决记入 `.superpowers/sdd/t04-implementation/progress.md`。
