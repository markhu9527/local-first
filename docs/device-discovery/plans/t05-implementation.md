# T05 发现失败与重试实施计划

> **执行者** 由 Orca 协调者交给新的 Codex 线程，使用 `superpowers:executing-plans` 按 Task 和 Step 实施，用 `- [ ]` 记录进度。

**Goal** 用户能区分正常空列表、无可用网络、绑定失败和公告发送失败，排除故障后在当前页面重试，并在同一进程中重新发现对端。

**Architecture** Core 在实际组播加入、绑定和发送操作处保留错误原因，沿用单个 `DiscoveryService` 和完整快照。手动重试在同一把服务锁内回收失败线程并重新启动，页面把命令结果与当前文档的事件按同一序号合并。Windows Debug 夹具对 A 注入指定操作的 I/O 错误，并观察 A 与独立对端 B 的真实回环组播恢复。

**Tech Stack** Rust 2024、Tauri 2、React、TypeScript、Node.js 22、Windows MSVC、WebView2 CDP。

**Spec** [T05 验收](tasks.md#t05-发现失败与重试)、[设备发现设计](../specs/design.md#状态同步)、[Windows 本机验收](../specs/design.md#windows-本机验收)、[项目版本与 Windows 工具链](../../init_design.md)。

## Global Constraints

- 在 `E:/workspace/voidxing/coding/local-first` 的 `feature/device-discovery` 分支实施。命令从仓库根目录用 PowerShell 执行，需要 Bash 时用 `C:/Program Files/Git/bin/bash.exe`。
- 每个进程管理一个发现服务。监听就绪后立即发公告，此后每 3 秒一次，TTL 为 1。Windows 夹具在 `127.0.0.1` 上启用组播回送，两个独立进程共享 `239.255.42.99` 和同一个临时 UDP 端口。双方就绪后 5 秒内各自显示对方。
- 快照包含递增序号、本机名称、服务状态和在线设备列表。最后接收时间留在 Core，页面在线数量等于设备行数。保留 v1、256 字节报文上限和现有失联判定。
- 沿用锁定依赖、当前文档的 `discovery-changed` 事件和主窗口来源校验。Core 独立于 Tauri。T05 覆盖手动重试，自动重建由 [T06](tasks.md#t06-网络变化后自动恢复) 承接，开发版与 Release 的联合验收由 [T07](tasks.md#t07-windows-本机验收) 承接。

## Review Focus

- 同步启动失败时没有线程句柄，故障持续时同一服务能再次尝试。由 `retry_keeps_failed_start_retriable` 覆盖。
- 快照已是失败状态时旧线程可能仍未退出，下一轮先等待旧线程，随后保持新线程唯一。由 `retry_reaps_failed_worker` 覆盖。
- 组播接口不可用与端口绑定失败可以发生在同一启动阶段，已成功收包的服务也可能在下一次周期发送时失败。由 `assertFaultRetry` 的 `network`、`bind`、`send` 场景覆盖。
- 快速点击跨越重试回执和快照事件。由 `assertFaultRetry` 与 `assertLateRetryResponse` 核对单次按钮调用、原生命令重复调用、序号保护和真实收发数量。
- 本机发送失败后，B 仍持有上一次收到的 A 记录。由 `assertFaultRetry` 的 `send` 场景等待 B 正常过期，再验证同一个 A 实例真正重新加入。

---

## 文件与基线

| 文件 | 责任 |
| --- | --- |
| `crates/core/src/discovery/transport.rs` | 在生产操作边界形成可读 I/O 错误，提供仅 Debug 回环启用的故障注入 |
| `crates/core/src/discovery/mod.rs` | 让同一个服务按失败状态回收、再启动并返回完整快照 |
| `crates/core/src/discovery/loopback_tests.rs` | 复用 `observer()` 验证重试生命周期，继续提供 `peer_child` |
| `apps/desktop/src-tauri/src/discovery.rs`、`apps/desktop/src-tauri/src/main.rs` | 保存启动配置，在同一应用级服务上注册 `discovery_retry` |
| `apps/desktop/src/discovery.ts`、`apps/desktop/src/device-list.tsx` | 连接重试命令、按钮和快照更新 |
| `apps/desktop/tests/discovery-sync.mjs` | 复用 Windows WebView2、独立 B、UDP 旁听与 IPC 探针，增加 `--retry` 验收入口 |
| `.superpowers/sdd/t05-implementation/` | 本机 RED、GREEN 和 T07 复用证据，沿用现有忽略规则 |

基线为 `8410d50`。T01 至 T03 已验证真实回环、报文处理和离线计时，T04 的 `cc4e593` 已切换至当前文档 DOM 事件，调试脚本可观测实际完整快照、进程端点和公告节奏。T04 的 GUI 故障提示使用了手工状态事件，本项由真实命令和 Core 错误触发。基线 `start` 将套接字打开错误统一包裹，运行中发送失败的线程退出后 `worker` 槽仍保留，现有 `stop()` 已提供信号与 `join()`。上游实测见 `.superpowers/sdd/t01-implementation/gui-acceptance.log`、`t02-implementation/gui-acceptance.log`、`t03-implementation/gui-acceptance.log` 和 `t04-implementation/race-green.log`（均在 `.superpowers/sdd/` 下）。[T01](t01-implementation.md) · [T02](t02-implementation.md) · [T03](t03-implementation.md) · [T04](t04-implementation.md)

### Task 1 Core 故障原因与单线程重试

**Files** 修改 `crates/core/src/discovery/transport.rs`、`crates/core/src/discovery/mod.rs` 和 `crates/core/src/discovery/loopback_tests.rs`。

**Interfaces**

- 消费 `DiscoveryService::start(&mut self, config: DiscoveryConfig) -> io::Result<()>`、`stop(&mut self)`、`snapshot(&self) -> DiscoverySnapshot`、`DiscoveryConfig::loopback(port: u16) -> DiscoveryConfig` 和 `transport::open_socket(config: DiscoveryConfig) -> io::Result<UdpSocket>`。
- 交付 `DiscoveryService::retry(&mut self, config: DiscoveryConfig) -> DiscoverySnapshot`。`Failed` 触发一次重建，`Starting` 或 `Running` 直接返回当前快照。启动和线程内收发错误继续用现有 `DiscoveryStatus::Failed { message: String }` 发布。
- 交付 `transport::send_announcement(socket: &UdpSocket, packet: &[u8], config: DiscoveryConfig) -> io::Result<usize>`。夹具通过 A 的 `LOCAL_FIRST_DISCOVERY_FAULT_DIR` 指定标记目录，文件名为 `network`、`bind` 或 `send`。

- [ ] **Step 1** 编写重试生命周期回归

  在 `loopback_tests.rs` 新增 `retry_keeps_failed_start_retriable`。用 `DiscoveryConfig::loopback(0)` 调用真实 `start`，收集第一个失败快照 `first` 并用相同配置重试两次。每次断言对应的 `Starting` 和 `Failed` 回调按顺序各发布一次，快照序号分别为前次失败序号 `+ 1` 和 `+ 2`。第二个测试 `retry_reaps_failed_worker` 使用 `observer()` 分配端口并以正常配置启动同一服务。建立一个带一行设备的 `Running` 快照，随后以 `Shared::set_status` 将它置为 `Failed`，保留旧线程运行来固定“失败已发布、线程仍在”的时序。测试使用真实线程和套接字，三种故障的来源由 Task 2 端到端验证。

  ```rust
  // retry_keeps_failed_start_retriable
  assert_eq!(start_error.kind(), ErrorKind::InvalidInput);
  assert_eq!(first.sequence, 1);
  assert_eq!(first.status, DiscoveryStatus::Failed { message: "设备发现端口必须大于 0".into() });
  assert!(first.peers.is_empty());
  assert_eq!(after_two_retries.sequence, first.sequence + 4);
  assert_eq!(after_two_retries.status, first.status);
  assert_eq!(after_two_retries.local_name, first.local_name);
  assert!(after_two_retries.peers.is_empty());
  assert!(service.worker.is_none());

  // retry_reaps_failed_worker
  assert!(!old_worker_is_finished);
  assert!(old_stopping.load(Ordering::Relaxed));
  assert_ne!(new_thread_id, old_thread_id);
  assert_eq!(service.shared.local, original_local);
  assert_eq!(starting, DiscoverySnapshot {
      sequence: failed.sequence + 1, local_name: failed.local_name.clone(),
      status: DiscoveryStatus::Starting, peers: vec![],
  });
  assert_eq!(running, DiscoverySnapshot {
      sequence: failed.sequence + 2, status: DiscoveryStatus::Running, ..starting.clone()
  });
  assert!(retry_response == starting || retry_response == running);
  for _ in 0..8 {
      assert_eq!(service.retry(config), running);
      assert_eq!(service.worker.as_ref().unwrap().thread.thread().id(), new_thread_id);
  }
  assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
  ```

  用一份不同 ID 的有效 v1 公告建立在线行，可直接走 `Shared::receive_datagram`；等到 `Running` 回调后再送入。读取失败回调后才开始收集重试回调。各次回调等待沿用 `READY_TIMEOUT`，用新的线程 ID 和原 `stopping` 证明回收，再由夹具析构释放套接字。

- [ ] **Step 2** 运行 Core RED

  ```powershell
  $ledger = '.superpowers/sdd/t05-implementation'
  New-Item -ItemType Directory -Force -Path $ledger | Out-Null
  cargo test -p local-first-core --locked --lib discovery::loopback_tests::retry_ -- --nocapture 2>&1 |
    Tee-Object -FilePath "$ledger/core-red.log"
  ```

  预期退出 `101`，两个测试的 `DiscoveryService::retry` 调用报 `E0599`。记录退出码与缺失入口。若先报其他错误，修正测试再确认 RED。

- [ ] **Step 3** 接通操作级错误和确定性注入

  在 `transport.rs` 增加 `bind_socket(socket: &Socket, config: DiscoveryConfig) -> io::Result<()>` 和 `join_multicast(socket: &Socket, config: DiscoveryConfig) -> io::Result<()>`。前者绑定 `0.0.0.0:port`，后者用 `config.interface` 加组并设置组播发送接口。`open_socket` 分别处理这两个结果。绑定错误前缀为 `无法绑定设备发现端口 {port}`。组播配置遇 `NetworkDown`、`NetworkUnreachable` 或 `AddrNotAvailable` 使用 `无可用网络`，其余错误使用 `无法配置设备发现组播`。套接字创建、复用、回送、TTL 与超时设置的错误使用 `无法打开设备发现套接字`。各前缀以 `：` 接原错误文本，保留原 `ErrorKind`。`spawn_worker` 直接传播 `open_socket(config)?`。

  将 `run_discovery` 的端口参数改为 `config: DiscoveryConfig`。立即发送与周期发送都调用 `transport::send_announcement`，用配置端口向原组播组发送；由现有错误返回路径形成 `无法发送设备公告：{error}`。下线通知仍使用 `socket.send_to`。

  在 `transport.rs` 定义 `#[cfg(debug_assertions)] fn check_loopback_fault(config: DiscoveryConfig, marker: &str, kind: io::ErrorKind) -> io::Result<()>`。在三个操作函数的真实系统调用前使用同样的编译门控调用它。仅当接口是显式回环 `127.0.0.1`、环境变量存在且目录内相应标记为文件时，返回 `io::Error::new(kind, format!("T05 注入 {marker} ({kind:?})"))`。`join_multicast` 用 `network` / `NetworkUnreachable`，`bind_socket` 用 `bind` / `AddrInUse`，`send_announcement` 用 `send` / `PermissionDenied`。有标记和无标记走同一份错误映射、线程退出和失败快照逻辑。A 现场增删标记即可恢复真实 UDP，端口仍可由 B 正常复用。

- [ ] **Step 4** 实现失败后回收并再启动

  在 `mod.rs` 实现 `retry`。先读取快照，只有 `Failed` 才调用 `stop()`、尝试 `start(config)` 并返回最新快照。沿用 `start` 发布 `Starting`、清空旧设备和传播启动失败，以及首份公告成功后发布 `Running` 的现有路径。以 `Failed` 快照判定是否回收，这也覆盖错误已发布但 `JoinHandle::is_finished()` 尚未为真的间隙。等旧线程退出后再绑定，保留 `shared`、实例 ID、本机名称和快照计数。运行时失败沿用当时的设备快照，重试进入 `Starting` 时清表，随后以新收到的公告重建。

- [ ] **Step 5** 复跑 Core GREEN

  ```powershell
  cargo test -p local-first-core --locked --lib discovery::loopback_tests::retry_ -- --nocapture 2>&1 |
    Tee-Object -FilePath '.superpowers/sdd/t05-implementation/core-green.log'
  cargo test -p local-first-core --locked --lib discovery::loopback_tests:: -- --nocapture
  cargo fmt --all --check
  ```

  预期第一条 `2 passed; 0 failed`，回环模块 `8 passed; 0 failed; 1 ignored`，格式检查退出 `0`。

- [ ] **Step 6** 提交 Core 实施

  ```powershell
  git add -- crates/core/src/discovery/mod.rs crates/core/src/discovery/transport.rs crates/core/src/discovery/loopback_tests.rs
  git diff --cached --check
  git commit --only -m 'feat: 支持发现服务故障重试' -- crates/core/src/discovery/mod.rs crates/core/src/discovery/transport.rs crates/core/src/discovery/loopback_tests.rs
  ```

### Task 2 桌面重试与 Windows 回环验收

**Files** 修改 `apps/desktop/src-tauri/src/discovery.rs`、`apps/desktop/src-tauri/src/main.rs`、`apps/desktop/src/discovery.ts`、`apps/desktop/src/device-list.tsx`、`apps/desktop/tests/discovery-sync.mjs`。

**Interfaces**

- 消费 Task 1 的 `retry` 和故障标记。保留 `subscribeDiscovery(onSnapshot: (next: DiscoverySnapshot) => void, onError: (error: unknown) => void): () => void`。快照 JSON 为 `{ sequence, localName, status, peers }`，其中 `status.kind` 为 `starting`、`running` 或带 `message` 的 `failed`。
- 交付 `pub(crate) struct DiscoveryState { config: DiscoveryConfig, service: Mutex<DiscoveryService> }`、`discovery_retry(state: State<'_, DiscoveryState>) -> DiscoverySnapshot` 和 `retryDiscovery(): Promise<DiscoverySnapshot>`。重试命令无前端参数。验收入口为 `node apps/desktop/tests/discovery-sync.mjs <Core 测试程序> --retry`，默认入口继续执行 T04。

- [ ] **Step 1** 在 WebView2 夹具编写真实故障回归

  在 `discovery-sync.mjs` 给现有 `main` 增加 `--retry` 模式。复用 `launch`、`attach`、`launchPeer`、`recordAnnouncements`、`rendered`、`send`、`assertCadence` 和现有清理逻辑，每种故障用独立临时目录、UDP 端口、回环 CDP 端口和 A/B 进程。用 `assertDesktopAndLoopback` 核对原生窗口和 CDP 地址，页来源应为 `http://127.0.0.1:1420`。创建空文件作为标记，仅向 A 传入标记目录环境变量。B 用现有 `peer_child`、`GO`、`RUNNING`、`FOUND`、`SNAPSHOT`、`STOP`。让 `launchPeer` 返回的 `waitFor(kind, timeout = 5000)` 支持显式超时。CDP 在重载夹具的初始文档前安装探针，之后使用同一文档。扩展 `inspectUi` 读取空态提示、可见的 `button`“重试”和 `disabled`。扩展 `installProbe` 记录实际 `discovery_retry` 请求、响应和原回调交付，允许只暂扣下一次真实重试响应，正常转发生产事件。

  `network`、`bind` 先放标记再启动 A，并在第一次点击前让 B `GO`、就绪且捕获 B 公告。`send` 先验证正常空列表，再让两端发现对方，消费首个 B `FOUND`，随后创建 `send` 标记，让 A 的下一次周期发送失败。三种场景均在发出 `GO` 前消费 `WAITING`，发出后消费 B 的首个 `RUNNING`。持续故障时 A 再次启动会在首份公告上失败。按表精确核对页面 `role="alert"`、快照 `status.message` 和初次失败时的在线数。

  | 场景 | 精确 `status.message` | 首次失败快照 |
  | --- | --- | --- |
  | `network` | `无可用网络：T05 注入 network (NetworkUnreachable)` | `peers: []` |
  | `bind` | `无法绑定设备发现端口 ${port}：T05 注入 bind (AddrInUse)` | `peers: []` |
  | `send` | `无法发送设备公告：T05 注入 send (PermissionDenied)` | `peers: [peerB]` |

  `assertHealthyEmpty(page, snapshot)` 断言 `snapshot.status.kind === 'running'`、`snapshot.peers` 深度等于 `[]`、`page.status === '运行中'`、`page.count === '在线设备（0）'`、可见空态原文为 `请在同一局域网的另一台设备上打开 Local First`，且 `page.alertVisible` 与 `page.retryVisible` 均为 `false`。`assertFaultRetry` 在三种失败中断言 `page.status === '运行失败'`、`page.alertVisible === true`、`page.alert === expectedMessage`、`page.emptyHint === false`，在线数和可见行按表匹配，按钮可见且启用。

  标记保留时实际点击重试并扣住响应，等失败事件渲染后断言按钮禁用，释放响应后仍显示同一原因且按钮再次启用。收集这一轮的两个生产事件 `Starting` 和 `Failed`，检查事件序号为首次失败序号 `+ 1`、`+ 2`，二者 `peers` 均为 `[]`。`network` 和 `bind` 的实际命令响应等于末份事件，`send` 的异步失败允许响应等于其中任一份事件。`netstat.exe -ano -p udp` 按 PID 和本轮端口查得 A 为 `0`、B 为 `1`。`send` 场景等待 B 从已消费的 `FOUND` 进入下一次 `RUNNING`（最多 `16_000 ms`），读 B `SNAPSHOT` 核实 `peers: []`，记录 A 最后一份公告及 B 清表时刻。同一 B 进程在原端口继续发送。

- [ ] **Step 2** 补齐解除故障、连续点击与迟到响应断言

  `assertFaultRetry` 删除标记，扣住下一次真实重试响应，在同一次 CDP `Runtime.evaluate` 对同一个启用的按钮执行 8 次 `click()`。以命令请求记录断言这组点击只发出 1 次 `discovery_retry`。并行观察 A 页面真正看到 B 和 B 的新 `FOUND`，随后读取双方快照。`peerA`、`peerB` 均取自本轮实际 UDP 公告且 ID 不同，B 的 `instanceId` 与 `WAITING` 一致，`send` 的 A ID 与故障前一致。检查双方同一 PID、A 同一 `timeOrigin` 和本机名称。以 Node 的 `performance.now()` 记录 A 首份恢复公告的就绪时刻，断言到 A DOM 和 B `FOUND` 的观测分别在 `5_000 ms` 内，保留原始时刻。`Starting`、`Running`、B 加入依次使用上次失败序号 `+ 1`、`+ 2`、`+ 3`，前两份设备列表为空，最后一份只含 B。以实际 IPC 并发发送 8 次无参数 `discovery_retry`，核对全部结果与已恢复快照相等，且观察到的 `discovery-changed` 数量增量为 `0`。真实响应的门控仅作用于第一次按钮请求。

  ```javascript
  assert.equal(aPage.timeOrigin, timeOrigin);
  assert.equal(aPage.name, peerA.displayName);
  assert.equal(aPage.status, '运行中');
  assert.equal(aPage.alertVisible, false);
  assert.equal(aPage.retryVisible, false);
  assert.equal(aPage.count, '在线设备（1）');
  assert.deepEqual(aPage.rows, uiRows([peerB]));
  assert.deepEqual(aSnapshot.peers, [peerB]);
  assert.equal(bSnapshot.localName, peerB.displayName);
  assert.deepEqual(bSnapshot.status, { kind: 'running' });
  assert.deepEqual(bSnapshot.peers, [peerA]);
  ```

  在 `send` 场景用 `assertLateRetryResponse` 验证序号竞态。在恢复响应仍扣住时，通过既有 `send` 送入 `550e8400-e29b-41d4-a716-446655440002`、`T05 Peer`、`Windows` 的 v1 公告 P。等 A 的真实事件比扣住的响应序号更大且页面为 `uiRows([peerB, peerP])`、`在线设备（2）`，再交付原响应。等探针记录回调交付并等两个渲染帧，断言页面仍是同样两行和同一文档。发送 P 的 v1 下线通知并等 A 回到 `uiRows([peerB])`、`在线设备（1）`，B 的快照回到只含 A。另两种场景在双向恢复断言后直接交付响应。

  每种场景恢复后分别核对 A/B 各恰有一个进程 UDP 端点。从迟到响应测试结束后的新公告开始，用现有 `assertCadence` 核对两个 ID 各至少 4 个连续的 v1 公告，间隔 `2_500..=4_000 ms`。在此观测窗口内 A 始终一行，页面快照请求和事件增量均为 `0`，诊断用快照读取在窗口外进行。记录故障和恢复阶段的 PID、端点计数、公告与序号，夹具结束时沿用现有有界清理。

- [ ] **Step 3** 运行 WebView2 RED

  单独终端执行 `pnpm dev`，等 `http://127.0.0.1:1420` 就绪。从另一终端运行以下命令。

  ```powershell
  $ledger = '.superpowers/sdd/t05-implementation'
  cargo build -p local-first --locked
  if ($LASTEXITCODE -ne 0) { throw '桌面 Debug 构建失败' }
  $artifacts = cargo test -p local-first-core --locked --lib --no-run --message-format=json
  if ($LASTEXITCODE -ne 0) { throw 'Core 测试程序构建失败' }
  $peerExe = @($artifacts | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable
  } | Select-Object -ExpandProperty executable)
  if ($peerExe.Count -ne 1 -or -not (Test-Path -LiteralPath $peerExe[0] -PathType Leaf)) { throw '未找到唯一 Core 测试程序' }
  node --check apps/desktop/tests/discovery-sync.mjs
  if ($LASTEXITCODE -ne 0) { throw 'WebView2 夹具语法检查失败' }
  node apps/desktop/tests/discovery-sync.mjs $peerExe[0] --retry 2>&1 |
    Tee-Object -FilePath "$ledger/gui-acceptance-red.log"
  ```

  预期构建和语法检查退出 `0`，`network` 场景读到真实 `NetworkUnreachable` 注入生成的失败快照和精确提示，在断言“重试按钮可见”时退出 `1`。若先在网络、CDP 或提示上失败，定位夹具或 Core 故障路径后再取得这条 RED。

- [ ] **Step 4** 接通 Tauri 重试命令

  在 `discovery.rs` 的 `setup` 用 `DiscoveryState` 管理原服务与解析后的 `config`。让 `discovery_snapshot` 改为接收 `State<'_, DiscoveryState>`，`on_run_event` 也从同一状态锁停止服务。实现 `discovery_retry`，持有 `state.service` 的锁调用 `retry(state.config)` 后返回快照，在 `main.rs` 现有 `generate_handler!` 注册。复用原 `setup` 的 Core 回调与来源受限的 DOM 事件。当前锁定的 WebView2 派发从 Core 线程异步投递到窗口线程，旧线程可以在页面处理事件之前退出。

- [ ] **Step 5** 接通页面重试与快照序号保护

  `discovery.ts` 的 `retryDiscovery` 调用 `invoke<DiscoverySnapshot>("discovery_retry")`。`DeviceList` 提取 `acceptSnapshot(next: DiscoverySnapshot): void`，以稳定回调复用原函数式 `current.sequence >= next.sequence` 防护，供订阅和重试结果共用。`handleRetry(): Promise<void>` 在首次事件处理中同步置位 `useRef` 防止重入，更新禁用状态，接收结果后在 `finally` 释放二者。以 `status.kind === 'failed'` 渲染 `type="button"` 的“重试”，请求未完成时禁用。IPC 拒绝时保留故障原因，在失败状态下显示 `无法重试设备发现：{error}`，并允许再次点击。真实服务仍故障时命令正常返回 `Failed` 快照，错误内容由 Core 提供。保留当前文档订阅、初始快照和只在 `Running` 且无设备时显示的空态。

- [ ] **Step 6** 复跑真实窗口和交付检查

  保持 Vite 运行，重跑 Step 3 的构建和脚本，将日志改为 `$ledger/gui-acceptance.log`。预期退出 `0`，输出 `T05 WebView2 discovery retry passed`。再执行默认模式，预期退出 `0` 并输出 `T04 WebView2 discovery sync passed`。复跑结束关闭本轮 Vite。

  ```powershell
  node apps/desktop/tests/discovery-sync.mjs $peerExe[0] 2>&1 |
    Tee-Object -FilePath "$ledger/t04-regression.log"
  pnpm build
  pnpm format:check
  pnpm lint
  cargo fmt --all --check
  cargo test --workspace --locked 2>&1 | Tee-Object -FilePath "$ledger/workspace-tests.log"
  cargo clippy --workspace --all-targets --locked
  cargo check --workspace --release --locked
  cargo check --locked --manifest-path crates/core/Cargo.toml
  cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
  ```

  逐条核对退出 `0`。预期桌面 `1 passed`，Core `15 passed; 0 failed; 1 ignored`，唯一忽略项是被夹具启动的 `peer_child`。`cargo tree` 无 `tauri` 或 `tauri-*`。Release 编译检查覆盖故障注入的编译门控。

- [ ] **Step 7** 提交桌面实施

  ```powershell
  git add -- apps/desktop/src-tauri/src/discovery.rs apps/desktop/src-tauri/src/main.rs apps/desktop/src/discovery.ts apps/desktop/src/device-list.tsx apps/desktop/tests/discovery-sync.mjs
  git diff --cached --check
  git commit --only -m 'feat: 在设备列表重试发现服务' -- apps/desktop/src-tauri/src/discovery.rs apps/desktop/src-tauri/src/main.rs apps/desktop/src/discovery.ts apps/desktop/src/device-list.tsx apps/desktop/tests/discovery-sync.mjs
  git log -2 --oneline
  ```

- [ ] **Step 8** 记录 T07 证据

  在 `.superpowers/sdd/t05-implementation/progress.md` 记录两个实施提交、复跑命令、各注入的操作和错误种类、故障持续时的提示、移除标记与双向发现时间、A/B PID 与实例 ID、端点计数、快照序号、连续公告间隔和任务结论。引用 `core-red.log`、`core-green.log`、`gui-acceptance-red.log`、`gui-acceptance.log`、`t04-regression.log`、`workspace-tests.log`。记录范围为 Windows Debug 原生窗口、确定性故障注入和真实 UDP 回环；实机网络及 Release 端到端结果按对应任务记录。将提交和证据路径交给 Orca 协调者独立验收，由协调者更新 [T05 任务状态](tasks.md#t05-发现失败与重试)。
