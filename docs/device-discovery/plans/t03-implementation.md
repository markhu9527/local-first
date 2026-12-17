# T03 离线移除与重新上线实施计划

> **执行者** 由 Orca 协调者派给新 Codex 线程，使用 `superpowers:executing-plans` 按 Task 和 Step 实施，用 `- [ ]` 记录进度。

**Goal** 对端正常退出或停止发送公告后从设备列表消失，恢复公告或重启后自动出现，页面同步更新在线数量。

**Architecture** Rust Core 的收发线程用本机 `Instant` 调度心跳和设备过期检查。收到有效下线通知或检测到过期设备时，沿用带序号的完整快照发布变化。Tauri 已在退出时停止服务，React 已订阅快照事件，两条入口用于 Windows 实测。

**Tech Stack** Rust 2024、`std::time::Instant`、`serde_json`、`socket2`、`uuid`、Tauri 2、React、Windows MSVC、Node.js 和 WebView2。

**Spec** [T03 验收](tasks.md#t03-离线移除与重新上线) · [报文与设备标识](../specs/design.md#报文与设备标识) · [在线判定](../specs/design.md#在线判定) · [Windows 本机验收](../specs/design.md#windows-本机验收)

## Global Constraints

- 组播 `239.255.42.99`、默认端口 `45678`、TTL 为 `1`。监听就绪后立即发公告，此后每 `3` 秒一次。Windows 验收使用 `127.0.0.1`、独立测试端口、组播回送及不同的 A、B 进程。
- 接收端每 `1` 秒检查一次，距最后一次有效公告满 `12` 秒判定离线，目标从该公告起 `13` 秒内从页面移除。正常退出时尽力发送一次下线通知，接收方立即移除，通知丢失时走同一超时规则。
- 报文沿用版本 `1` 和 `256` 字节上限。实例 ID 为进程启动时生成的 UUID。设备行显示名称、平台和“在线”，设备数等于在线行数。Core 独立于 Tauri，沿用现有依赖和锁文件。
- 刷新竞态、失败重试、网络恢复和开发版与 Release 的组合验收分别归 T04 至 T07。命令从当前工作区 `feature/device-discovery` 分支的仓库根目录运行。需要 Bash 时用 `C:/Program Files/Git/bin/bash.exe`。

## Review Focus

- 两个实例同一秒到期时只发布一次快照，晚 `1 ms` 到期的实例留到下次检查。见 `expiry_checks_each_second_at_twelve_seconds`。
- 漏掉第 `3` 和 `6` 秒的公告后，第 `9` 秒的有效原样公告续期，随后收到非法公告仍按第 `9` 秒计时。见 `expiry_refreshes_after_short_packet_loss_and_readmits_peer`。
- 同名实例收到未知、本机、重复或无效的下线报文时，其他实例持续在线。见 `goodbye_removes_only_matching_instance_once`。
- 重复停止服务时只发送一次通知，停止之后同一进程能重新绑定端口。见 `stop_sends_one_goodbye_and_releases_socket`。
- 强制终止后从最后一份有效公告计时，重启后只出现新实例。见 `assertOfflineLifecycle`。

## 文件与基线

| 文件 | 职责 |
| --- | --- |
| `crates/core/src/discovery/peers.rs` | 按接收时间淘汰或按 ID 移除设备，编写可控时间和报文分派测试 |
| `crates/core/src/discovery/mod.rs` | 调度周期检查，分派报文，在收发线程的正常停止路径发送下线通知 |
| `crates/core/src/discovery/transport.rs` | 向收发线程复用现有 `200 ms` 套接字超时上限 |
| `crates/core/src/discovery/protocol.rs` | 保持 v1 公告编码并接收 `goodbye`，共用报文版本与长度校验 |
| `crates/core/src/discovery/loopback_tests.rs` | 复用 `PeerProcess`、`WATCH`、`observer()` 验证真实 UDP 下线和释放套接字 |
| `.superpowers/sdd/t03-implementation/gui-acceptance.mjs` | 本机验收脚本和同目录日志供 T07 复用 |

基线为 `150a22d`，T01 的 `4fa581c` 与 T02 的 `150a22d` 已记录验收通过。`Shared::receive_datagram` 已集中处理公告，`PeerTable` 保存 `last_seen`，`DiscoveryService::stop` 发出停止信号并等待线程。桌面 `apps/desktop/src-tauri/src/discovery.rs` 的 `on_run_event` 在 `RunEvent::Exit` 调用 `stop()`。T01/T02 的 `.superpowers/sdd/t01-implementation/` 与 `.superpowers/sdd/t02-implementation/` 留有 `gui-acceptance.mjs` 和验收日志。T02 的工作区结果为 Core `8 passed; 0 failed; 1 ignored`，桌面 `1 passed; 0 failed`。[T01 实施计划](t01-implementation.md) · [T02 实施计划](t02-implementation.md)

本次计划编写时 `solo_announcement_cadence` 在 Core 串行运行中超时一次。单项复跑通过，观察到 `1 ms` 首包、`3073 ms` 周期，随后 `cargo test --workspace --locked` 通过，数量与 T02 基线一致。

---

### Task 1 单调时间超时与续期

**Files** 修改 `crates/core/src/discovery/{mod,peers,transport}.rs`，测试位于 `peers.rs` 的 `tests` 模块。

**Interfaces** 复用 `Shared::receive_datagram(&self, packet: &[u8], received: Instant)`、`Shared::update(&self, change: impl FnOnce(&mut State) -> bool)` 和 `DiscoveryService::snapshot(&self) -> DiscoverySnapshot`。新增 `PeerTable::expire(&mut self, now: Instant) -> bool` 与 `Shared::check_expiry(&self, now: Instant, next_check: &mut Instant)`。

- [ ] **Step 1** 写可控时间测试

  `expiry_checks_each_second_at_twelve_seconds` 与 `expiry_refreshes_after_short_packet_loss_and_readmits_peer` 均用 `DiscoveryService::new` 将回调送入 `mpsc::channel`，设为 `Running` 后清空初始事件。使用一个 `t0 = Instant::now()`，初始化 `next_check = t0 + Duration::from_secs(1)`。P、Q、R 取不同 UUID，同一测试内用 `encode_announce` 生成公告并交给 `shared.receive_datagram`。`ms`、`sec` 分别表示 `Duration::from_millis`、`Duration::from_secs`。

  - `expiry_checks_each_second_at_twelve_seconds` 依次接收 P、Q、R，接收时刻为 `t0`、`t0 + ms(1)`、`t0`。保存 `online` 并清空加入事件。逐个推进 `i = 1..=11`，在 `t0 + sec(i)` 调用检查后断言 `next_check == t0 + sec(i + 1)`、`service.snapshot() == online`、`events.try_iter().count() == 0`。继续逐行调用检查并按下表断言。每行都核对 `snapshot.status == DiscoveryStatus::Running`，序号为 `online.sequence + delta`。当有事件时，断言 `events.try_iter().collect::<Vec<_>>() == vec![snapshot.clone()]`。

    | 时刻 | `snapshot.peers` | `delta` | 本次事件数 |
    | --- | --- | --- | --- |
    | `t0 + ms(11_999)` | `vec![p, q, r]` | 0 | 0 |
    | `t0 + sec(12)` | `vec![q]` | 1 | 1 |
    | `t0 + ms(12_001)` | `vec![q]` | 1 | 0 |
    | `t0 + sec(13)` | `vec![]` | 2 | 1 |

  - `expiry_refreshes_after_short_packet_loss_and_readmits_peer` 在 `t0` 收到 P 后保存 `online` 并清空该加入事件。逐秒检查第 `1..=20` 秒，仅在第 `9` 秒检查前重放相同有效公告，并在第 `20` 秒检查前发送同一公告的 `version: 2` 副本。每次断言 `snapshot == online`、`events.try_iter().count() == 0`。第 `21` 秒检查后断言 `snapshot.peers.is_empty()`、`snapshot.sequence == online.sequence + 1`。在 `t0 + ms(21_001)` 再收到 P 后断言 `snapshot.peers == vec![p]`、`snapshot.sequence == online.sequence + 2`。这两个变化各发布一次等于当时快照的事件。两次有效公告之间跳过的心跳模拟短暂丢包，随后只有无效公告的间隔模拟断网或漏收下线通知。

- [ ] **Step 2** 确认超时入口的缺口

  ```powershell
  cargo test -p local-first-core --locked --lib discovery::peers::tests::expiry_
  ```

  预期退出 `101`，`E0599` 指出 `Shared::check_expiry` 尚未定义。

- [ ] **Step 3** 接入过期检查和收发调度

  `PeerTable::expire` 用 `now.saturating_duration_since(entry.last_seen) >= Duration::from_secs(12)` 移除过期条目，保持存留条目的顺序，仅在有删除时返回 `true`。`Shared::check_expiry` 到点后调用 `Shared::update` 一次，按 `Duration::from_secs(1)` 推进截止点。若推进后仍已到期，直接设为 `now + Duration::from_secs(1)`。

  在 `run_discovery` 首份公告成功后初始化第一个检查点。每轮在 `recv` 前检查过期，继续按 `ANNOUNCE_INTERVAL` 调度发送。将 `transport::SOCKET_TIMEOUT` 改为 `pub(super)`，取它和距下次检查、公告的剩余时间的最小值，并为正的等待值保留 `1 ms` 下限。计算前刷新 `Instant`，截止点已到则进入下一轮。只在读超时值变化时调用 `set_read_timeout`，设置错误沿用 `run_discovery` 的失败状态路径。这样空闲时收包等待也受下一个检查点约束。

- [ ] **Step 4** 复验精确阈值和心跳

  ```powershell
  cargo test -p local-first-core --locked --lib discovery::peers::tests::expiry_
  cargo test -p local-first-core --locked --lib discovery::loopback_tests::solo_announcement_cadence -- --exact --nocapture
  cargo fmt --all --check
  ```

  预期分别 `2 passed; 0 failed`、`1 passed; 0 failed` 和退出 `0`。原有回环测试仍要求首包在 `2 s` 内、第二包和首包相差 `2.5–4 s`。

- [ ] **Step 5** 提交超时和续期实现

  ```powershell
  git add -- crates/core/src/discovery/mod.rs crates/core/src/discovery/peers.rs crates/core/src/discovery/transport.rs
  git diff --cached --check
  git commit --only -m "feat: 按最后有效公告移除失联设备" -- crates/core/src/discovery/mod.rs crates/core/src/discovery/peers.rs crates/core/src/discovery/transport.rs
  ```

### Task 2 正常下线与 Windows 退出、重启验收

**Files** 修改 `crates/core/src/discovery/{mod,protocol,peers,loopback_tests}.rs`。实际桌面验收复用本地夹具，新入口放在 `.superpowers/sdd/t03-implementation/gui-acceptance.mjs`。

**Interfaces** 新增 `encode_goodbye(instance_id: Uuid) -> io::Result<Vec<u8>>`、`decode_packet(packet: &[u8]) -> Option<Message>`。`Message` 包含 `Announce(DeviceInfo)` 和 `Goodbye { instance_id: Uuid }`。保留 `encode_announce(device: &DeviceInfo) -> io::Result<Vec<u8>>`。新增 `PeerTable::remove(&mut self, instance_id: Uuid) -> bool`，沿用 `DiscoveryService::stop(&mut self)`、`discovery_snapshot` 和 `discovery-changed`。

- [ ] **Step 1** 写下线报文和真实停止回归

  `discovery::peers::tests::goodbye_removes_only_matching_instance_once` 用和 Task 1 相同的回调夹具。P、Q 取相同展示信息和不同 ID，依次在 `t0` 上线，保存 `online` 后清空加入事件。直接构造 `json!({"version": 1, "type": "goodbye", "instanceId": id})` 的字节，分别发送未知 ID、本机 ID、P 的版本 `2`、P 的非法 UUID 及将 P 的合法报文用空格补到 `257` 字节。每次断言 `snapshot == online`、`events.try_iter().count() == 0`。发送合法 P 下线后立即断言 `snapshot.peers == vec![q.clone()]`、`snapshot.sequence == online.sequence + 1`、回调仅一次且等于 `snapshot`。重放该通知后断言快照仍等于移除后的快照，事件数为 `0`。再投递 P 的有效公告，断言 `peers == vec![q, p]`、序号为 `online.sequence + 2`，收到一次对应快照。

  `discovery::loopback_tests::stop_sends_one_goodbye_and_releases_socket` 复用 `observer()` 预留测试端口和 `PeerProcess` 启动独立 A。保留 `peer_child` 的 `RUNNING` 和 `FOUND` 输出，`WATCH` 确认后对所有 `Running` 快照输出 `EVENT`，包括空列表。A 运行且开始监听事件后，用测试父进程内的 `DiscoveryService` 启动 B，旁听公告并核对真实 `instanceId`、A 的 `EVENT` 及 `SNAPSHOT` 均只含 B。向 `0.0.0.0:port` 发起普通 `UdpSocket::bind`，断言 `ErrorKind::AddrInUse`。

  连续调用两次 `b.stop()`。在第一次调用起 `1 s` 内捕获来自 `127.0.0.1:port`、ID 为 B 的通知，断言 `bytes.len() <= 256`，解析出的 JSON 等于 `json!({"version": 1, "type": "goodbye", "instanceId": b_id})`。在观察到通知后 `1 s` 内断言 A 的空 `EVENT` 仍为 `Running`，`sequence == joined.sequence + 1`，且 A 的 `SNAPSHOT` 等于该事件。记录一次通知，在之后 `4 s` 内断言该 B ID 的公告和下线包合计 `0`。增加测试辅助 `try_receive_packet(socket: &UdpSocket, deadline: Instant) -> Option<(Instant, SocketAddr, Vec<u8>)>` 以在期限结束时返回 `None`，原 `receive_packet` 仍要求实际收到报文。最后停止 A、关闭观察套接字，在 `b` 服务值存活时断言 `UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok()`。

- [ ] **Step 2** 运行失败用例

  ```powershell
  cargo test -p local-first-core --locked --lib discovery::peers::tests::goodbye_removes_only_matching_instance_once -- --exact
  cargo test -p local-first-core --locked --lib discovery::loopback_tests::stop_sends_one_goodbye_and_releases_socket -- --exact --nocapture
  ```

  预期各有 `1 failed`。单测在合法通知后仍看到 P，回环测试在期限内收不到 B 的下线报文。

- [ ] **Step 3** 实现 v1 下线和正常退出

  `protocol.rs` 用带 `type` 标签的 `Message` 和共用的 `version` 字段编码、解码两种报文。`announce` 维持 `instanceId`、`displayName`、`platform`，`goodbye` 只有 `version`、`type`、`instanceId`。在 `decode_packet` 进行长度、版本和字段校验。在 `protocol.rs`、`peers.rs` 和 `loopback_tests.rs` 中将原 `decode_announce` 调用迁至 `decode_packet` 的 `Message::Announce` 分支，保留现有公告断言。

  `Shared::receive_datagram` 通过 `Shared::update` 分派公告与下线。`PeerTable::remove` 仅删除给定 ID 并返回实际是否删除，现有自过滤保证本机 ID 不入表。收发线程在首份公告前先检查停止信号，已收到信号就直接返回。正常运行后的停止信号结束循环，在同一套接字上向组播地址尝试发送一次 `encode_goodbye(shared.local.instance_id)` 的结果。编码和发送均按最佳努力处理，随后线程返回并释放套接字。周期公告在收发循环内完成，正常退出通知在循环结束后发出。`stop()` 的 `take()` 和 `join()` 保证一次停止和返回前的资源回收。

- [ ] **Step 4** 运行下线自动化回归

  重跑 Step 2 的两条命令。预期各 `1 passed; 0 failed`，回环断言完成一次真实通知、立即空快照、无后续 B 报文以及端口可重绑。

- [ ] **Step 5** 复用 WebView2 夹具编写实际窗口验收

  在 `gui-acceptance.mjs` 添加 `async function assertOfflineLifecycle()`。沿用 T01/T02 的 `launch`、`attach`、`readUi`、`assertSolo`、`watchEvent`、`closeWindows` 和回环调试端口核对。用 T02 的 `createSocket({ type: 'udp4', reuseAddr: true })` 绑定 `0.0.0.0:0`，在 `127.0.0.1` 加入组播。启动前持续记录该测试端口来源的有效 v1 `announce`、`goodbye`，每次接收时取 Node `performance.now()`，按实例 ID 区分同一 IP 的发送者。独立记录 UDP 时间、B 进程操作时间、A DOM 观测时间，以便 T07 复用 B 的退出和计时步骤。

  A 先启动，注册一次事件记录，之后保留同一 PID 和页面 `timeOrigin`。启动桌面 B0，确认双方 `Running`，从启动 B0 起 `5 s` 内各自通过原生窗口显示对端一行。用 `discovery_snapshot` 中的对端 ID 关联两侧实际公告和 DOM 中的名称、平台、可见“在线”。按以下顺序继续，B1、B2 同样在启动后 `5 s` 内验证双向发现。断言 A、B0、B1、B2 的实例 ID 互不相同。

  | 操作 | A 的断言 |
  | --- | --- |
  | `CloseMainWindow()` 正常关闭 B0，确认返回 `true`、B0 退出码 `0` | 旁听 B0 的一次 `goodbye`，设备行立即移除，夹具观测上限为 `1000 ms`。持续观察至少 `4 s`，确认 B0 再无报文 |
  | 启动 B1 | 仅有 B1 的一行，B0 的 ID 已移除 |
  | B1 双向发现后等待下一份实际公告，在接收后 `1500 ms` 左右调用该子进程的 `child.kill()` 并等待强制退出 | B1 的 `goodbye` 数为 `0`。取 A 移除前旁听到的最后一份有效 B1 公告，断言 `1000 <= killRequestedAt - lastValidAnnounceAt && killRequestedAt - lastValidAnnounceAt <= 2500`，并断言 `12_000 <= visibleAt - lastValidAnnounceAt && visibleAt - lastValidAnnounceAt <= 13_000` |
  | 启动 B2 | 仅有 B2 的一行，B0、B1 的 ID 均已移除 |

  每阶段以 `expected` 表示预计的设备数组，`delta` 从 `1` 增至 `5`。沿用 `until` 读取 DOM，在首次达到该阶段预期时记录 `visibleAt`。对当时的快照与事件做下列断言，在线数量依次为 `1, 0, 1, 0, 1`。

  ```javascript
  assert.equal(snapshot.sequence, initialSnapshot.sequence + delta);
  assert.equal(snapshot.status.kind, 'running');
  assert.deepEqual(snapshot.peers, expected);
  assert.equal(events.length, delta);
  assert.deepEqual(events[delta - 1], snapshot);
  assert.equal(page.timeOrigin, initialPage.timeOrigin);
  assert.equal(page.status, '运行中');
  assert.equal(page.count, `在线设备（${expected.length}）`);
  assert.equal(page.emptyHint, expected.length === 0);
  assert.deepEqual(page.rows, expected.map(({ displayName, platform }) => ({
    visible: true, values: [displayName, platform, '在线'],
  })));
  ```

  正常下线用 `Math.max(0, visibleAt - goodbyeReceivedAt) <= 1000` 核对 DOM 观测，取零覆盖旁听回调稍晚于 DOM 观测的情况。记录各次 PID、实例 ID、快照序号、原始单调时间和两次移除耗时。旁听时间是回环验收的测量点，精确接收阈值由 Task 1 的 Core 单测验证。`finally` 关闭观察 socket、CDP 和本次启动的窗口，清理时跳过已正常或强制退出的子进程。

- [ ] **Step 6** 运行实际窗口验收

  ```powershell
  pnpm tauri build --debug --no-bundle
  if ($LASTEXITCODE -ne 0) { throw 'Debug 构建失败' }
  node .superpowers/sdd/t03-implementation/gui-acceptance.mjs | Tee-Object -FilePath .superpowers/sdd/t03-implementation/gui-acceptance.log
  ```

  预期使用 `target/debug/local-first.exe`，两条命令均退出 `0`。日志包含 A 同页中的 `0 → 1 → 0 → 1 → 0 → 1`、一次正常下线和一次按最后公告计时的异常下线，及两次自动重新上线。

- [ ] **Step 7** 运行交付检查

  ```powershell
  cargo fmt --all --check
  cargo test --workspace --locked
  cargo clippy --workspace --all-targets --locked
  cargo check --locked --manifest-path crates/core/Cargo.toml
  pnpm format:check
  pnpm lint
  ```

  逐条运行，预期均退出 `0`。Windows Core `12 passed; 0 failed; 1 ignored`，唯一忽略项 `peer_child` 由父测试启动。桌面 `1 passed; 0 failed`。Step 6 的构建同时检查前端类型和打包。

- [ ] **Step 8** 提交正常下线实现

  ```powershell
  git add -- crates/core/src/discovery/mod.rs crates/core/src/discovery/protocol.rs crates/core/src/discovery/peers.rs crates/core/src/discovery/loopback_tests.rs
  git diff --cached --check
  git commit --only -m "feat: 正常退出时通知对端立即下线" -- crates/core/src/discovery/mod.rs crates/core/src/discovery/protocol.rs crates/core/src/discovery/peers.rs crates/core/src/discovery/loopback_tests.rs
  git show --stat --oneline HEAD
  ```

  将两个实现提交、自动化测试及 GUI 脚本和日志路径交给协调者。协调者负责更新任务状态。T07 复用真实退出、强制终止及最后公告计时的场景，在开发版和 Release 版 A 上分别记录结果。[T07 验收](tasks.md#t07-windows-本机验收)
