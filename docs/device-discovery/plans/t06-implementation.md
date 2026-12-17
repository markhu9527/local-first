# T06 网络变化后自动恢复实施计划

> **执行者** 由 Orca 协调者交给新的 Codex 线程，使用 `superpowers:executing-plans` 按 Task 和 Step 实施，用 `- [ ]` 记录进度。

**Goal** Windows 桌面应用在切换网络、重新联网和系统唤醒后自动重新发现当前网络的设备，恢复失败时可在原页面重试。

**Architecture** 桌面进程用一个后台线程采样 Windows 的 IPv4 接口和最近唤醒时间。原生采样和回环注入共用变化判定与恢复入口，通过同一服务锁回收旧收发线程、清空设备表并重建监听。Core 和页面沿用 T03 的离线判定、T05 的重试和 T04 的快照订阅。

**Tech Stack** Rust 2024、Tauri 2、Windows IP Helper 和 Power API、React、Node.js 22、WebView2 CDP。

**Spec** [T06 验收](tasks.md#t06-网络变化后自动恢复) · [设备发现状态同步与在线判定](../specs/design.md) · [版本规划和 Windows 工具链](../../init_design.md)

## Global Constraints

- 在 `E:/workspace/voidxing/coding/local-first` 的 `feature/device-discovery` 分支实施。命令从仓库根目录用 PowerShell 执行，需要 Bash 时使用 `C:/Program Files/Git/bin/bash.exe`。
- 组播 `239.255.42.99`、默认端口 `45678`、TTL `1`。监听就绪后立即发公告，此后每 `3` 秒一次，双方就绪后 `5` 秒内各自显示对方。失联由接收端每 `1` 秒检查，距最后一次有效公告满 `12` 秒判定离线，移除目标为 `13` 秒内。正常退出尽力发一次下线通知。
- 每个进程只管理一个发现服务。沿用进程级 UUID、v1 报文及 `256` 字节上限、递增快照序号和 `discovery-changed` 文档级订阅。Core 保持独立于 Tauri，回环夹具使用 `127.0.0.1`、组播回送及独立的 A、B 进程。
- 本项原生监视覆盖 Windows。macOS、麒麟 V10 的原生触发接入随相应平台推进，物理换网、实际休眠和跨平台联测留在实机清单。开发版与 Release 的联合验收由 T07 完成。[实机待验证清单](tasks.md#实机待验证清单) · [T07 验收](tasks.md#t07-windows-本机验收)

## Review Focus

- 系统枚举顺序变化、无网关的局域网及稳定公告都应保留当前会话。由 `network_samples_rebuild_only_on_change` 和 WebView2 的静默窗口覆盖。
- 同一网卡 IP 未变而 Windows 网络 GUID 改变时仍清表，旧网的对端继续按最后公告计时。由 `network_samples_rebuild_only_on_change` 和换网场景覆盖。
- 接口不变时唤醒仍重建一次。唤醒查询暂时不可用时继续响应接口变化。由 `network_samples_keep_last_known_wake` 和唤醒场景覆盖。
- 单次枚举失败或夹具文件损坏时继续使用上一份有效样本。由 `network_samples_keep_last_known_wake` 和 `loopback_sample_rejects_invalid_input` 覆盖。
- 切换目标端口后的自动绑定失败应保留新配置，后续真实按钮重试使用新端口，多次恢复后线程、套接字和订阅计数稳定。由 `recover_network_keeps_failure_retriable` 和 WebView2 的故障、重复恢复场景覆盖。

## 文件与基线

| 路径 | 实施职责 |
| --- | --- |
| `crates/core/src/discovery/mod.rs`、`crates/core/src/discovery/peers.rs` | 回收旧收发线程，清空快照，重用启动和重试，保留正常退出下线通知 |
| `crates/core/src/discovery/loopback_tests.rs` | Core 恢复回归及独立对端 `peer_child` 的本机收包时间探针 |
| `apps/desktop/src-tauri/src/discovery.rs` | 同一把服务锁管理当前配置、自动恢复、命令和应用退出 |
| `apps/desktop/src-tauri/src/discovery/network_monitor.rs` | 新增 Windows 采样、变化判定、单线程生命周期及 Debug 回环采样入口 |
| `apps/desktop/src-tauri/Cargo.toml`、`Cargo.lock` | 桌面端在 Windows 直接使用锁文件中已有的 `windows-sys 0.61.2` |
| `apps/desktop/tests/discovery-sync.mjs` | 现有 WebView2 夹具增加 `--recovery` 验收入口 |

基线 `cf4188b` 已验收 T03、T04 和 T05。Core 当前 `stop()` 会等待 Worker 完成并尽力发出下线通知，`retry(config)` 从 `Failed` 重试。桌面 `DiscoveryState` 保存启动时的固定配置。T03 实测异常失联后 `12052.358 ms` 移除，T04 独立复验稳定心跳期间窗口派发和应用回调增量为 `0`，T05 已通过原生错误、按钮和真实回环重试。执行证据见 `.superpowers/sdd/` 下 `t03-implementation/progress.md`、`t04-implementation/race-postcommit.log` 和 `t05-implementation/progress.md`，对应实现见 [T03](t03-implementation.md)、[T04](t04-implementation.md)、[T05](t05-implementation.md)。

### Task 1 Core 网络恢复与旧会话回收

**Files**

- 修改 `crates/core/src/discovery/mod.rs`、`crates/core/src/discovery/peers.rs`。
- 测试 `crates/core/src/discovery/loopback_tests.rs`。

**Interfaces**

- 沿用 `DiscoveryService::start(&mut self, config: DiscoveryConfig) -> io::Result<()>`、`retry(&mut self, config: DiscoveryConfig) -> DiscoverySnapshot`、`stop(&mut self)` 和原快照回调。
- 新增 `DiscoveryService::recover_network(&mut self, config: Option<DiscoveryConfig>) -> DiscoverySnapshot`。`Some(config)` 重新打开监听，`None` 进入 `Failed { message: "无可用网络".into() }`，两者都回收旧 Worker 并清表。同一服务的 UUID、本机名和快照序号连续。

- [ ] **Step 1** 写真实回环与可重试回归

  在现有 Windows 回环模块新增 `recover_network_replaces_socket_without_goodbye`。用两个 `observer()` 取得不同端口 `old_port`、`new_port`，用现有 `loopback_sender` 和两个不同 `instance_id` 的 v1 公告定义 `old_peer`、`new_peer`。A 在旧端口见到 `old_peer` 后，记录 `before = service.snapshot()`，清空旧旁听积压，然后调用 `recover_network(Some(DiscoveryConfig::loopback(new_port)))`。通过现有回调通道按序观察下列快照，在确认空表后才发送 `new_peer` 首包。

  ```rust
  assert_eq!(starting.sequence, before.sequence + 1);
  assert_eq!(starting.status, DiscoveryStatus::Starting);
  assert!(starting.peers.is_empty());
  assert_eq!(running_empty.sequence, starting.sequence + 1);
  assert_eq!(running_empty.status, DiscoveryStatus::Running);
  assert!(running_empty.peers.is_empty());
  assert_eq!(new_announcement.instance_id, old_announcement.instance_id);
  assert_eq!(new_announcement.display_name, old_announcement.display_name);
  assert!(first_on_new_port.duration_since(switch_requested) <= Duration::from_secs(2));
  assert_single_peer(&service.snapshot(), &new_peer);
  ```

  持续 `4` 秒经旧端口重放 `old_peer`，解码旧端口旁听包并断言 A 的 `Goodbye`、后续 `Announce` 均为 `0`，确认新快照的 `peers == vec![new_peer]` 和序号稳定。收到同一 `new_peer` 的有效公告可续期，沿用 T03 测试对正常退出 `Goodbye` 的断言。

  新增 `recover_network_keeps_failure_retriable`。从旧网络有一行的 `Running` 状态调用 `recover_network(None)`，断言 `service.worker.is_none()`、`peers.is_empty()`、`sequence == before.sequence + 1`、错误为 `无可用网络`。再次调用 `None` 的快照与上次相等、事件增量 `0`。设 `invalid = DiscoveryConfig::loopback(0)`，`recover_network(Some(invalid))` 和 `retry(invalid)` 都返回空表及 `Failed { message: "设备发现端口必须大于 0".into() }`，两次各发布 `Starting` 和 `Failed`。用有效的新端口 `retry(config)`，在 `2` 秒内收到同一 A UUID 首包，等 `Running` 后断言空表、`service.worker.is_some()`，再次 `retry(config)` 返回同一快照且无新增事件。

- [ ] **Step 2** 运行 Core RED

  ```powershell
  $t06Logs = '.superpowers/sdd/t06-implementation'
  New-Item -ItemType Directory -Path $t06Logs -Force | Out-Null
  cargo test -p local-first-core --locked --lib discovery::loopback_tests::recover_network -- --nocapture 2>&1 |
    Tee-Object -FilePath "$t06Logs/core-red.log"
  ```

  预期退出 `101`，编译错误 `E0599` 指向尚缺少的 `DiscoveryService::recover_network`。

- [ ] **Step 3** 实现有停止原因的共用生命周期

  在 `mod.rs` 引入 `#[repr(u8)] enum WorkerSignal { Run = 0, Exit = 1, Rebuild = 2 }`，用 `Arc<AtomicU8>` 替代停止布尔值。`stop_worker(&mut self, signal: WorkerSignal)` 取出 Worker、以 `Release` 写入信号并 `join()`。`run_discovery(shared: &Shared, socket: UdpSocket, config: DiscoveryConfig, signal: &AtomicU8) -> Result<(), String>` 在收发循环和阻塞 `recv` 返回后以 `Acquire` 检查信号。Worker 在仍为 `Run` 时发布收发错误，在 `Exit` 时走 T03 的单次下线通知。`stop()` 和 `Drop` 走 `Exit`，所有在途回调和旧套接字随 `join` 完成，重建后的设备只来自新监听收到的公告。

  `Shared::reset(&self, status: DiscoveryStatus)` 在一次 `update` 中清表和更新状态，`PeerTable::clear(&mut self) -> bool` 返回有无删除。`start()` 调用 `reset(Starting)` 后沿用打开套接字和首包发送。`recover_network` 先 `stop_worker(Rebuild)`，有配置时走 `start(config)`，无配置时 `reset(Failed { message: "无可用网络".into() })`，最后返回当前快照。`retry` 的 `Failed` 分支改用 `recover_network(Some(config))`，运行和启动中的快照直接返回。自动重建的打开、加入、发送错误沿用 T05 的错误消息。

- [ ] **Step 4** 运行 Core GREEN 与 T03、T05 回归

  ```powershell
  cargo test -p local-first-core --locked --lib -- --nocapture 2>&1 |
    Tee-Object -FilePath "$t06Logs/core-green.log"
  cargo fmt --all --check
  ```

  预期均退出 `0`，Core `17 passed`、`0 failed`、`1 ignored`。被忽略的 `peer_child` 由父测试和桌面夹具启动。核对 `stop_sends_one_goodbye_and_releases_socket`、`expiry_`、两条 `retry_` 和两条 `recover_network_` 均通过。

- [ ] **Step 5** 提交 Core 实施

  ```powershell
  $t06Core = @('crates/core/src/discovery/mod.rs', 'crates/core/src/discovery/peers.rs', 'crates/core/src/discovery/loopback_tests.rs')
  git add -- $t06Core
  git diff --cached --check -- $t06Core
  git commit --only -m 'feat: 网络变化时重建设备发现会话' -- $t06Core
  git show --stat --oneline HEAD
  ```

### Task 2 Windows 原生采样与同进程回环验收

**Files**

- 新增 `apps/desktop/src-tauri/src/discovery/network_monitor.rs`。
- 修改 `apps/desktop/src-tauri/src/discovery.rs`、`apps/desktop/src-tauri/Cargo.toml`、`Cargo.lock`。
- 测试 `apps/desktop/tests/discovery-sync.mjs`、`crates/core/src/discovery/loopback_tests.rs`、`crates/core/src/discovery/peers.rs` 及新模块的 `tests`。

**Interfaces**

- 使用 Task 1 的 `DiscoveryService::recover_network(&mut self, Option<DiscoveryConfig>) -> DiscoverySnapshot`。`DiscoveryRuntime::apply_network_change(&mut self, config: Option<DiscoveryConfig>)` 保存当前目标并调用它。桌面快照、重试命令及事件的参数与返回值沿用现有约定。
- `NetworkSource::for_config(config: DiscoveryConfig) -> Option<Self>`、`NetworkSource::sample(&mut self) -> io::Result<NetworkSample>`、`record_sample(previous: &mut Option<NetworkSample>, sample: io::Result<NetworkSample>) -> bool`。`NetworkSample` 含 `config: Option<DiscoveryConfig>`、`adapters: Vec<AdapterFingerprint>`、`last_wake: Option<u64>`。`AdapterFingerprint` 使用 `index: u32`、`network_guid: [u8; 16]`、`metric: u32`、`addresses: Vec<(Ipv4Addr, u8)>` 和 `gateways: Vec<Ipv4Addr>`。
- `NetworkMonitor::start(source: NetworkSource, initial: DiscoveryConfig, runtime: Arc<Mutex<DiscoveryRuntime>>) -> io::Result<Self>`，`NetworkMonitor::stop(self)` 负责唤醒并等待监视线程。桌面退出先停止监视，再停止 Core。
- Debug 回环使用 `LOCAL_FIRST_DISCOVERY_NETWORK_STATE_FILE`，文件仅含 `online <port> <wake>` 或 `offline <wake>` 一行，端口为 `1..=65535`，`wake` 为 `u64`。`parse_loopback_sample(input: &str) -> io::Result<NetworkSample>` 产出与原生采样同类型的样本。同一端口下增加 `wake` 表示唤醒，旧、新测试端口模拟隔离的两个网段。

- [ ] **Step 1** 在现有 WebView2 夹具编写 `--recovery` 回归

  复用 `withDiscoveryFixture` 的 Debug A、CDP、监听探针、组播旁听及清理。`--recovery` 模式额外打开一个不同的测试端口，创建 B0、B1 两个独立 `peer_child`，由 `WAITING` 核对 PID 与 UUID。两个端口都记录合法 v1 公告和下线通知，B 的 stdout 接收回调记录 Node 单调时刻。同一临时目录先写临时文件，再经 `rename` 原子替换为样本文件，初始为 `online <旧端口> 0`。沿用 T05 `LOCAL_FIRST_DISCOVERY_FAULT_DIR` 的 `bind` 标记，使用真实快照、按钮和报文作为断言来源。

  在 `peer_child` 现有 stdin 入口加入 `LAST_SEEN <uuid>`，输出 `DISCOVERY_TEST SEEN {"lastSeenUs": …}`，值为该实例最后有效公告距 B 启动基准 `Instant` 的微秒数，未知或已移除为 `null`。读取测试限定的 `PeerTable::last_seen(&self, instance_id: Uuid) -> Option<Instant>`。在 `WATCH` 模式的空 `Running` 回调中补充 `DISCOVERY_TEST EMPTY_AT <微秒数>`，用同一 `Instant` 基准计时。现有 `RUNNING`、`FOUND` 与 `EVENT` 格式照旧。用两个 B 内部时刻量出离线耗时，用 `lastSeenUs` 增加证明唤醒后仍在线的 B 收到了 A 的新包。

  `assertNetworkRecovery(fixture)` 先按 T05 的 `installProbe(false)` 安装探针并刷新一次，再在同一 A PID 和文档依次执行下表。每轮对增量快照与监听计数使用以下断言，`events` 从 `windowDispatches` 取本轮增量，`callbacks` 从 `appCallbacks` 取本轮增量。

  ```js
  assert.equal(page.timeOrigin, initialTimeOrigin);
  assert.equal(snapshot.localName, originalA.displayName);
  assert.deepEqual(callbacks.map(({ payload }) => payload), events);
  assert.ok(events.every((event, index) => event.sequence === before.sequence + index + 1));
  assert.deepEqual(probe.activeIds, [listenerId]);
  assert.deepEqual(requestsFor(probe, "listen"), []);
  assert.deepEqual(requestsFor(probe, "unlisten"), []);
  assert.deepEqual(probe.dispatchIds, []);
  ```

  | 场景 | 必须通过的断言 |
  | --- | --- |
  | 换网 | B0 与 A 先在旧端口双向可见，再开启 B0 的 `WATCH`。写 `online <新端口> 0`，B1 暂停在 `WAITING`。A 依次收到序号 `n+1` 的 `Starting` 空表与 `n+2` 的 `Running` 空表，DOM 为 `在线设备（0）` 且无错误，然后允许 B1 `GO`。A 新端口首包仍用原 UUID，A 只显示 B1，B1 只显示 A。旧端口 B0 持续公告，收到 A 的 `Goodbye` 为 `0`。收到 A 新端口首包后取 B0 的 `LAST_SEEN <A UUID>`，待 `EMPTY_AT` 后确认 B0 快照为空。按 B0 的微秒差除以 `1_000` 计算 `elapsedMs`，断言 `elapsedMs >= 12_000 && elapsedMs <= 13_000`。B0 清表后的旧端口 A 公告数为 `0`。 |
  | 断网、原配置重连 | 写 `offline 0`，A 状态为 `failed`、原因为 `无可用网络`、设备与 A 的 UDP 端点都为 `0`，重试按钮可用。B1 按 T03 清表后写 `online <新端口> 0`，A 自动发布 `Starting`、`Running` 空表并发首包，A 与仍在运行的 B1 重新各见对方一次。两阶段 `discovery_retry` 增量为 `0`。 |
  | 同网络唤醒 | 在一次 A 周期公告及 B1 对应收包后立即写同一端口的 `online <新端口> 1`。A 发布空表并重新显示 B1，恢复首包距上一份 A 公告最多 `2_800 ms`。B1 的 `lastSeenUs` 大于注入前取样值且快照精确为 `[A]`。等待至少两个采样周期，A 的 `Starting` 事件增量为 `1`，`discovery_retry` 增量为 `0`。 |
  | 自动恢复失败与手动重试 | 进入 `offline 1` 后放置 T05 的 `bind` 标记，再写 `online <新端口> 1`。A 只发布一次 `Starting` 和一次空表 `Failed`，提示精确等于 `无法绑定设备发现端口 <新端口>：T05 注入 bind (AddrInUse)`。按 T05 `holdRetry` 检验故障持续时按钮恢复可点。清除标记并保留同一份样本，至少两个采样周期内仍为原失败快照。B1 清表后连续点击重试 `8` 次，原生命令只增加 `1`，A 在新端口恢复并与 B1 双向可见，错误和按钮消失。 |
  | 资源与静默 | 再做 `3` 轮 `offline 1` → `online <新端口> 1`。每次等到状态稳定再取样，A 的命名监视线程始终为 `1` 且 TID 相同，收发线程与新端口 UDP 端点在失败时为 `0/0`，正常时为 `1/1`，A 旧端口端点为 `0`。最后用现有 `assertRetryCadence` 从稳定后开始取样，检查 A、B1 各 `4` 份连续公告，间隔 `2_500..=4_000 ms`，其间两端各一行，A 窗口派发、回调和快照请求的增量均为 `0`。 |

  对每次自动进入在线状态，记录样本替换开始的 Node 单调时刻、首份 A 新 UDP 公告、两端就绪和发现观测时刻。断言 `firstAnnounceAt >= changeAt && firstAnnounceAt - changeAt <= 2_800`，该窗口含 `2` 秒采样周期及旧线程退出，Core 用例另验证从重建请求起的首包。以 `readyAt = max(A 首包, B 当轮首包或已就绪时刻)` 为起点，断言 `max(0, aFoundAt - readyAt) <= 5_000` 和 `max(0, bFoundAt - readyAt) <= 5_000`。A 用实际单行 DOM，B 用新 `FOUND` 或已在线时下一次 `LAST_SEEN` 增量，记录原始时刻与观测开销。用 `assert.deepEqual(aSnapshot.peers, [peerB])`、`assert.deepEqual(bSnapshot.peers, [originalA])`、`assert.deepEqual(page.rows, uiRows([peerB]))` 和 `assert.equal(page.count, "在线设备（1）")` 核对双方列表。原网离线同时保留 B 的原始计时和 Node 线上观测，精确超时规则沿用 T03 的 Core 时钟回归。

  在既有 `netstat` 端点检查外，用 PowerShell 读取 A 的线程列表，按 `GetThreadDescription` 核对 `local-first-network-monitor` 和 `local-first-discovery`，使用 `OpenThread(0x0800, …)` 并释放读取用句柄和描述缓冲。最后用同一启动器额外启动一个常规 A，设置独立的 WebView2 profile 和 CDP 配置，从子进程环境移除回环端口、故障目录和样本文件变量。等待实际窗口快照离开 `Starting`，断言命名监视线程数为 `1`。若为 `Running`，用 `netstat` 断言默认 `45678` 端点恰好 `1`。该用例验证常规启动装配，原生 API 调用由下方 Rust 用例验证。所有 A、B、UDP 观察器、CDP 和临时 profile 沿用有界清理。[Windows 线程描述 API](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getthreaddescription)

- [ ] **Step 2** 运行 WebView2 RED

  专用终端执行 `pnpm dev`，等待 `http://127.0.0.1:1420` 就绪。另一终端执行下列命令。

  ```powershell
  $t06Logs = '.superpowers/sdd/t06-implementation'
  cargo build -p local-first --locked
  if ($LASTEXITCODE -ne 0) { throw '桌面 Debug 构建失败' }
  $t06Artifacts = cargo test -p local-first-core --locked --lib --no-run --message-format=json
  if ($LASTEXITCODE -ne 0) { throw 'Core 测试程序构建失败' }
  $t06Peer = @($t06Artifacts | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable
  } | Select-Object -ExpandProperty executable)
  if ($t06Peer.Count -ne 1 -or -not (Test-Path -LiteralPath $t06Peer[0] -PathType Leaf)) { throw '未找到唯一 Core 测试程序' }
  node --check apps/desktop/tests/discovery-sync.mjs
  if ($LASTEXITCODE -ne 0) { throw 'WebView2 夹具语法检查失败' }
  node apps/desktop/tests/discovery-sync.mjs $t06Peer[0] --recovery 2>&1 |
    Tee-Object -FilePath "$t06Logs/gui-red.log"
  ```

  预期构建和语法检查退出 `0`，A 与 B0 在旧端口双向发现。写入新端口样本后，在 `4_000 ms` 内等不到 `Starting` 空表事件，夹具退出 `1` 并打印旧端口、序号和 `waiting for recovery clearing snapshot`。基线的窗口、初次发现或设备数量断言若先失败，先修正夹具并重跑。

- [ ] **Step 3** 写采样判定和 Windows 原生采样测试

  声明 `#[cfg(windows)] mod network_monitor;` 并在模块内写下列测试。组装测试样本时通过 `NetworkSample::windows(config: DiscoveryConfig, adapters: Vec<AdapterFingerprint>, last_wake: Option<u64>) -> Self` 规范化。两个模拟网卡的索引为 `3`、`7`，IPv4 地址分别为 `192.168.1.2/24`、`10.0.0.2/24`，度量为 `25`、`35`，网关为空。

  - `network_samples_rebuild_only_on_change` 对 `[7, 3]`、`[3, 7]`、`[3（同 IP、NetworkGuid 从 [1; 16] 变为 [2; 16]）, 7]`、`[]`、`[]`、`[7]` 依次调用 `record_sample`，唤醒值均为 `Some(41)`，断言依次等于 `[true, false, true, true, false, true]`。非空样本的 `config == Some(DiscoveryConfig::default())`，空样本为 `None`。
  - `network_samples_keep_last_known_wake` 保持 `[3]`，按 `Some(41)`、`Err(io::Error::other("probe"))`、`None`、`Some(41)`、`Some(42)`、`Some(42)` 输入，断言 `[true, false, false, false, true, false]`。再以 `[7]` 与 `last_wake = None` 断言 `true`，保存的唤醒值为 `Some(42)`。连续两次输入 `[3]` 与 `Some(43)`，断言 `[true, false]`，覆盖同轮接口和唤醒都变化。
  - `loopback_sample_rejects_invalid_input` 断言 `online 45173 7\n` 得到 `Some(DiscoveryConfig::loopback(45173))` 和 `Some(7)`，`offline 8\n` 得到 `None` 和 `Some(8)`。`""`、`"online 0 0"`、`"online 65536 0"`、`"offline -1"`、`"offline 0 extra"` 都返回 `InvalidData`，`record_sample` 收到任一失败时返回 `false` 且仍保留之前的在线配置和唤醒值。
  - `windows_sampler_reads_native_state` 从 `NetworkSource::for_config(DiscoveryConfig::default())` 取得 `Windows` 样本源并实际调用 `sample()`，断言成功、`last_wake.is_some()`、接口排序稳定，配置与是否存在可用 IPv4 接口一致。此测试读取系统状态。

- [ ] **Step 4** 运行采样单测 RED

  ```powershell
  cargo test -p local-first --locked --bin local-first discovery::network_monitor::tests:: -- --nocapture 2>&1 |
    Tee-Object -FilePath "$t06Logs/monitor-red.log"
  ```

  预期退出 `101`，编译诊断指向尚缺少的采样类型或函数。

- [ ] **Step 5** 实现一个 Windows 周期采样源

  在 Windows 目标依赖添加 `windows-sys = { version = "0.61.2", features = ["Win32_Foundation", "Win32_NetworkManagement_IpHelper", "Win32_NetworkManagement_Ndis", "Win32_Networking_WinSock", "Win32_System_Power"] }`。执行 `cargo check -p local-first --offline` 更新锁文件的桌面依赖边，确认已锁包版本未变化。

  `NetworkSource::Windows` 用 `GetAdaptersAddresses(AF_INET, …)` 读取接口，包含网关，跳过 anycast、multicast、DNS 和 friendly name。只保留运行中、支持组播、非软件回环且有可用 IPv4 单播地址的网卡，地址接受 DAD `Preferred` 或 `Deprecated`，包括无网关的链路。`AdapterFingerprint` 取接口索引、Windows `NetworkGuid`（原样保留零值）、IPv4 度量、排序去重后的 `(Ipv4Addr, 前缀长度)` 和 IPv4 网关。按指纹排序去重后比较，空接口表与 `ERROR_NO_DATA` 都是有效的离线样本。保持常规 `DiscoveryConfig::default()`，由 OS 为组播选择接口。使用对齐的 `15 KiB` 可复用缓冲区，`ERROR_BUFFER_OVERFLOW` 时按返回的所需长度扩容，最多重试两次。FFI 读取限定在成功调用的缓冲生命周期内，校验地址结构类型和长度后复制所需字段。[IP Helper 枚举](https://learn.microsoft.com/en-us/windows/win32/api/iphlpapi/nf-iphlpapi-getadaptersaddresses) · [接口字段](https://learn.microsoft.com/en-us/windows/win32/api/iptypes/ns-iptypes-ip_adapter_addresses_lh)

  同一次采样用 `CallNtPowerInformation(LastWakeTime, …)` 读取系统上次唤醒的 `u64`，接口相同时值变化也触发重建。首次有效值建立基线。该 API 单次失败保留已知的唤醒值，继续比较接口，枚举错误则保留完整上一份样本。若接口和唤醒同轮变化，`record_sample` 合并为一次。每份成功样本均保存归一化结果。回环解析源在 `debug_assertions` 且显式配置 `127.0.0.1`、样本文件环境变量存在时启用，普通回环沿用原启动路径。原生源和回环源共用 `record_sample`。[Windows 最近唤醒时间](https://learn.microsoft.com/en-us/windows/win32/api/powerbase/nf-powerbase-callntpowerinformation)

  监视线程命名 `local-first-network-monitor`，立即采样一次，此后用 `recv_timeout(Duration::from_secs(2))` 等待下一轮或停止信号。在后台完成采样，只有首次有效样本或状态变化时获取服务锁并应用目标。首轮采样失败时按原配置启动一次，继续等待有效变化。退出通过发送停止信号并 `join()` 收尾，采样结束后再检查待处理的停止信号再应用样本。稳定时每 `2` 秒两次本地 API 查询，零探测报文、零 IPC、零新建发现线程。本机只读探测 `100` 次的中位 `5.27 ms`、P95 `8.37 ms`，约为采样间隔的 `0.26%`、`0.42%`（墙钟占比，包含 PowerShell 调用开销）。短于一个采样周期的链路中断可能被跨过，同一接口指纹下的唤醒依靠系统更新最近唤醒时间触发。组播被网络隔离时可能显示正常空表。

- [ ] **Step 6** 接入桌面进程的启动、重试与退出

  在 `discovery.rs` 将 `DiscoveryState` 的配置和服务放进同一个 `Arc<Mutex<DiscoveryRuntime>>`。`setup` 注册状态后，Windows 常规默认配置启用 `NetworkMonitor`，由首个样本启动服务。保留已有来源校验与完整快照回调。普通回环、其他平台和监视线程创建失败时沿用原 `start(config)` 路径，创建失败记录原因。监视线程在每次变化时调用 `apply_network_change`，先保存目标配置再尝试恢复。`discovery_retry` 在同一锁内按当前 `Some(config)` 调用 T05 `retry`。如果最近的有效样本确认无可用接口，返回现有空表失败快照，下一次有效在线样本负责重建。应用 `Exit` 先从监视器槽中取走句柄并停止、等待，随后才获取服务锁执行 `stop()`，保证 Core 的最终停止发生在监视线程退出之后。

- [ ] **Step 7** 复跑 WebView2 GREEN 和交付检查

  保持 Vite 就绪，重做 Step 2 的构建、夹具定位与语法检查，将末行日志改为 `gui-acceptance.log`。预期全部退出 `0`，输出 `T06 WebView2 discovery recovery passed`。逐条运行以下命令，预期退出 `0`。

  ```powershell
  node apps/desktop/tests/discovery-sync.mjs $t06Peer[0] 2>&1 | Tee-Object -FilePath "$t06Logs/t04-regression.log"
  node apps/desktop/tests/discovery-sync.mjs $t06Peer[0] --retry 2>&1 | Tee-Object -FilePath "$t06Logs/t05-regression.log"
  cargo test -p local-first --locked --bin local-first discovery::network_monitor::tests:: -- --nocapture
  cargo test --workspace --locked 2>&1 | Tee-Object -FilePath "$t06Logs/workspace-tests.log"
  cargo fmt --all --check
  cargo clippy --workspace --all-targets --locked
  cargo check --workspace --release --locked
  cargo check --locked --manifest-path crates/core/Cargo.toml
  cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
  pnpm build
  pnpm format:check
  pnpm lint
  ```

  T04、T05 输出各自的 `passed`。Windows 采样测试 `4 passed`，工作区桌面 `5 passed`、Core `17 passed` 和 `1 ignored`、全部 `0 failed`，Core 依赖树无 `tauri` 或 `tauri-*`。Release 编译覆盖仅 Debug 可用的样本文件入口。结束本轮 Vite，确认所有夹具进程退出。

- [ ] **Step 8** 提交桌面恢复和验收夹具

  ```powershell
  $t06Desktop = @(
    'apps/desktop/src-tauri/src/discovery.rs', 'apps/desktop/src-tauri/src/discovery/network_monitor.rs',
    'apps/desktop/src-tauri/Cargo.toml', 'Cargo.lock', 'apps/desktop/tests/discovery-sync.mjs',
    'crates/core/src/discovery/loopback_tests.rs', 'crates/core/src/discovery/peers.rs'
  )
  git add -- $t06Desktop
  git diff --cached --check -- $t06Desktop
  git commit --only -m 'feat: Windows 网络变化后自动恢复设备发现' -- $t06Desktop
  git log -2 --oneline
  ```

- [ ] **Step 9** 留存 T07 证据

  在 `.superpowers/sdd/t06-implementation/progress.md` 记录两个提交、复跑命令、各阶段 PID 与 UUID、旧新端口、快照序号与空表截图或 DOM 读数、原网最后公告及移除耗时、每轮新首包及 A/B 双向耗时、失败提示和按钮重试结果、线程 TID/数量、UDP 端点及订阅/事件计数。引用 `core-red.log`、`core-green.log`、`gui-red.log`、`gui-acceptance.log`、`monitor-red.log`、`t04-regression.log`、`t05-regression.log` 和 `workspace-tests.log`。记录 Windows 常规入口探针、Debug 注入和真实回环界限，将实际换网、休眠与跨平台结果留在实机清单。将代码范围和证据交给协调者验收并更新 `tasks.md`，供 T07 引用。
