# T02 准确识别设备实施计划

> **执行者** 由 Orca 协调者派给新 Codex 线程，使用 `superpowers:executing-plans` 按 Task 和 Step 实施，用 `- [ ]` 记录进度。

**Goal** Windows 本机可重复验证设备按实例 ID 归并，展示信息在原行更新，非法公告保留设备表和上次有效接收时间。

**Architecture** Rust Core 将收包后的解码和设备表更新收进一个私有入口，以可控的 `Instant` 验证实际接收路径。Windows 用同一回环接口上的两个源 IP 发送实际 UDP 公告，桌面通过 T01 的 Tauri 快照和 React 列表展示结果。

**Tech Stack** Rust 2024、`serde_json`、`socket2`、`uuid`、Tauri 2、React、Windows MSVC、Node.js 和 WebView2。

**Spec** [T02 验收](tasks.md#t02-准确识别设备)、[报文与设备标识](../specs/design.md#报文与设备标识)、[Windows 本机验收](../specs/design.md#windows-本机验收)。

## Global Constraints

- 版本范围为 v0.2.0。每次启动生成随机实例 ID，用于过滤本机公告和合并多网卡收到的重复公告。同名但 ID 不同的实例分别展示。
- 在线公告沿用 T01 的 `version: 1`、`type: "announce"`、`instanceId`、`displayName`、`platform`，最多 256 字节。有效公告的接收时间使用本机单调时钟。
- 沿用 IPv4 组播 `239.255.42.99`，监听就绪后立即发公告，此后每 3 秒一次，TTL 为 1。Windows 本机测试在接口 `127.0.0.1` 上启用组播回送并使用独立测试端口。
- 每行显示名称、平台和“在线”文字。在线数量与设备行数一致。Core 与 Tauri 解耦，沿用 Cargo 和 pnpm 锁定依赖。命令从仓库根目录用 PowerShell 执行，需要 Bash 时调用 `C:/Program Files/Git/bin/bash.exe`。
- T02 的交付范围为实例标识、公告校验和相应的页面验收。离线管理、刷新竞态、重试、网络恢复及 Release 全流程见 [T03 至 T07](tasks.md#任务索引)。

## Review Focus

- 一份完整 JSON 填充到 256 和 257 字节时，分别接受和丢弃。见 `invalid_datagrams_preserve_peer_and_last_seen`。
- JSON 截断或平台字段为数字时，已有行和 `last_seen` 保持原值。见 `invalid_datagrams_preserve_peer_and_last_seen`。
- v2 公告使用已在线实例的 ID 和不同元数据时，设备表保留原值，随后仍接受有效公告。见 `invalid_datagrams_preserve_peer_and_last_seen`。
- 同一发送地址和端口先重放 P，再发送与 P 同名同平台的 Q，最终保留两个 ID。见 `replayed_announcements_keep_instance_order_across_sources`。
- 仅改名和仅改平台各自更新 P 原行，Q 保持原位置。见 `replayed_announcements_keep_instance_order_across_sources` 和 GUI 场景 `assertDeviceIdentity`。

---

## 文件结构与基线

| 路径 | 职责 |
| --- | --- |
| `crates/core/src/discovery/mod.rs` | 从 UDP 收包分支提取私有报文入口，复用原有解码和快照更新 |
| `crates/core/src/discovery/peers.rs` | 在现有 `tests` 模块内验证设备表及 `PeerEntry.last_seen` |
| `crates/core/src/discovery/loopback_tests.rs` | 复用 `observer` 和 `PeerProcess`，验证实际源地址、完整快照和行序 |
| `apps/desktop/src/device-list.tsx`、`apps/desktop/src/discovery.ts` | 验收实际 UI，检查 `instanceId` 行 key、名称、平台和计数 |

T01 的 `announce_v1_wire_contract` 和 `announce_refreshes_only_last_seen` 已验证 v1 字段和普通重放刷新时刻。`oversized_datagram_keeps_receiving` 已验证 600 字节报文抵达 Winsock 后仍能发现有效设备。T02 在此基础上验证非法公告命中已有 ID 时的状态，以及多来源和同名实例同时出现时的结果。上游依据见本机 `.superpowers/sdd/t01-implementation/` 中的 `progress.md`、`workspace-tests.log`、`gui-acceptance.mjs`、`gui-acceptance.log`。[T01 实施计划](t01-implementation.md)

本机探测已确认绑定 `127.0.0.1` 和 `127.0.0.2` 的两个 UDP 套接字可通过 `127.0.0.1` 接口发送组播，观察端分别收到两个源 IP。

### Task 1: 准确归并实例并验证页面结果

**Files** 修改 `crates/core/src/discovery/mod.rs`，在 `crates/core/src/discovery/peers.rs` 和 `crates/core/src/discovery/loopback_tests.rs` 添加回归覆盖。Windows GUI 验收脚本和结果放在本机 `.superpowers/sdd/t02-implementation/`。

**Interfaces**

- 复用 `protocol::encode_announce(device: &DeviceInfo) -> io::Result<Vec<u8>>`、`protocol::decode_announce(packet: &[u8]) -> Option<DeviceInfo>`、`PeerTable::receive_announcement(&mut self, local_id: Uuid, device: DeviceInfo, now: Instant) -> bool` 和 `PeerTable::devices(&self) -> Vec<DeviceInfo>`。布尔值表示可见设备列表是否变化。
- 新增 `Shared::receive_datagram(&self, packet: &[u8], received: Instant) -> ()`，供 `run_discovery` 和确定性测试调用。快照继续使用 `DiscoverySnapshot { sequence: u64, local_name: String, status: DiscoveryStatus, peers: Vec<DeviceInfo> }`。
- GUI 消费 `discovery_snapshot` 和 `discovery-changed`。`DeviceList()` 根据快照中的 `peers` 渲染，以 `instanceId` 为行 key，名称和平台分别取 `displayName` 和 `platform`。

- [ ] **Step 1: 写报文解析与设备表测试**

  在 `peers.rs` 增加 `invalid_datagrams_preserve_peer_and_last_seen`。构造 `DiscoveryService::new(|_| {})`，从 `service.shared` 取 `shared`，调用 `shared.set_status(DiscoveryStatus::Running)` 并保存快照 `empty`，断言 `empty.peers.is_empty()`。用 `let last_seen = || shared.state.lock().unwrap().peers.entries[0].last_seen;` 读取已有行的时刻。取 `t0 = Instant::now()`，令 `t1`、`t2`、`t3` 分别为 `t0` 加 1、2、3 秒。

  `peer` 使用 ID `550e8400-e29b-41d4-a716-446655440002`、展示名 `Shared`、平台 `Windows`。`changed` 复用该 ID，展示名 `Zulu`，平台 `macOS`。用 `encode_announce(&changed)` 生成基础报文，分别去掉闭合 `}`、将 `platform` 改成数字 `7`、追加 JSON 空格至 257 字节、将 `version` 改成 `2`，每份独立构造。将基础报文另补到 256 字节作为 `boundary`。两份修改字段的报文各自断言长度小于 256，以单独验证字段和版本错误。

  对每个 `(label, bytes)`，断言 `decode_announce(bytes) == None`，在 `t0` 喂给空表并断言 `service.snapshot() == empty`。在 `t1` 喂 `encode_announce(&peer)`，断言 `original.peers == vec![peer]`、`original.sequence == empty.sequence + 1`、`last_seen() == t1`。对同一批非法报文逐份做以下断言。

  ```rust
  shared.receive_datagram(bytes, t2);
  assert_eq!(service.snapshot(), original, "{label}");
  assert_eq!(last_seen(), t1, "{label}");
  ```

  最后验证边界长度的有效公告能更新原行。

  ```rust
  assert_eq!(decode_announce(&boundary), Some(changed.clone()));
  shared.receive_datagram(&boundary, t3);
  let recovered = service.snapshot();
  assert_eq!(recovered.peers, vec![changed]);
  assert_eq!(recovered.sequence, original.sequence + 1);
  assert_eq!(last_seen(), t3);
  ```

- [ ] **Step 2: 运行新测试并确认 RED**

  ```powershell
  cargo test -p local-first-core --locked --lib discovery::peers::tests::invalid_datagrams_preserve_peer_and_last_seen -- --exact
  ```

  预期退出码 `101`，编译报 `E0599`，指出 `Shared::receive_datagram` 尚未定义。本步验证可控时间入口的缺口。T01 的现有设备识别行为已有回环验收结果。

- [ ] **Step 3: 提取正常收包路径的私有入口**

  在 `mod.rs` 的 `impl Shared` 实现 `fn receive_datagram(&self, packet: &[u8], received: Instant)`。在获取状态锁前调用 `decode_announce(packet)`，返回 `None` 时结束本次接收。解析成功时使用 `self.update` 调用 `state.peers.receive_announcement(self.local.instance_id, device, received)`。在 `run_discovery` 的 `socket.recv` 成功分支传 `&buffer[..length]` 和收包后立即取得的 `Instant::now()`。沿用完整的 65,535 字节接收缓冲区和现有错误处理。

- [ ] **Step 4: 重跑确定性测试并确认 GREEN**

  ```powershell
  cargo test -p local-first-core --locked --lib discovery::peers::tests::invalid_datagrams_preserve_peer_and_last_seen -- --exact
  ```

  预期 `1 passed; 0 failed`，四类非法输入逐份保留状态和接收时刻，随后恰好 256 字节的有效公告在原行更新。

- [ ] **Step 5: 在 Windows UDP 夹具中增加多来源回归**

  在 `loopback_tests.rs` 增加 `replayed_announcements_keep_instance_order_across_sources`。用 `observer()` 保持系统分配的组播端口，用 `PeerProcess::spawn(port)` 启动 A，发送 `GO` 并等待 `running()`。通过 `announcement()` 取 A 发出的 `DeviceInfo`，断言其 ID 等于 `a.instance_id`，用 `encode_announce` 生成重放字节。保存初始 `a.snapshot()`，断言 `Running` 且 `peers.is_empty()`。

  用 `socket2::Socket` 创建两个 IPv4 UDP 发送端，分别绑定 `127.0.0.1:0` 和 `127.0.0.2:0`，均设置出接口 `Ipv4Addr::LOCALHOST`、组播回送和 TTL 1，转换为 `UdpSocket`。目的地址为 `(MULTICAST_GROUP, port)`。让原 `receive_packet(socket: &UdpSocket, deadline: Instant)` 返回 `(Instant, SocketAddr, Vec<u8>)`。在原 `announcement` 和 `oversized_datagram_keeps_receiving` 调用处保留 `source.ip() == Ipv4Addr::LOCALHOST` 的断言。每次发送断言写入字节数等于报文长度，复用 `receive_packet` 观察实际 `(source, bytes)` 与 `(sender.local_addr().unwrap(), sent_bytes)` 相同，忽略观察到的 A 的周期公告。沿用 `FIRST_PACKET_TIMEOUT` 和 `DISCOVERY_TIMEOUT` 的有界等待。

  P 使用 Step 1 中 `peer` 的三个字段。Q 使用 `550e8400-e29b-41d4-a716-446655440001`，名称和平台也为 `Shared`、`Windows`。`renamed` 为 P 仅改名为 `Zulu`，`updated` 为 `renamed` 仅改平台为 `macOS`。下表的序号差值相对于初始空快照，方括号是完整 `DeviceInfo` 向量的顺序。

  | 阶段 | 按顺序发往同一组播端口的公告 | 期望 `peers` | 序号差值 |
  | --- | --- | --- | --- |
  | 初始 | A 的真实回环公告 | `[]` | `0` |
  | 首次出现 | `127.0.0.1` 发送 P | `[P]` | `1` |
  | 单行时重放 | 从 `127.0.0.1` 和 `127.0.0.2` 分别重放 P 的原始字节 | `[P]` | `1` |
  | 同名加行 | 复用刚重放 P 的 `127.0.0.2` 套接字，依次发送 A 的原公告和 Q | `[P, Q]` | `2` |
  | 双行时重放 | 从两个源 IP 再次重放 P 的原始字节 | `[P, Q]` | `2` |
  | 仅改名称 | `127.0.0.2` 发送 `renamed` | `[renamed, Q]` | `3` |
  | 仅改平台 | `127.0.0.1` 发送 `updated` | `[updated, Q]` | `4` |

  每次可见变更用 `a.found(deadline)` 取下一份快照，断言 `event.status == DiscoveryStatus::Running`、`event.peers == expected`、`event.sequence == initial.sequence + delta`、`a.snapshot() == event`。两轮重放各自断言 `a.snapshot()` 等于上阶段的快照。用随后 Q 加入和 P 改名时的完整快照及序号确认，接收进程处理各自前序公告后仍按表更新。打印观察到的两个源 IP 和同名阶段的两个 ID。最后调用 `a.stop()`，失败时由 `PeerProcess` 清理本轮子进程。

- [ ] **Step 6: 运行真实 UDP 回归**

  ```powershell
  cargo test -p local-first-core --locked --lib discovery::loopback_tests::replayed_announcements_keep_instance_order_across_sources -- --exact --nocapture
  ```

  预期 `1 passed; 0 failed`。日志记录两个实际源 IP 及同名阶段的两个 ID，设备行数依次为 `0 → 1 → 1 → 2 → 2 → 2 → 2`，最后 P 仍在首行。

- [ ] **Step 7: 在实际桌面窗口复验名称、平台和在线数量**

  在 `.superpowers/sdd/t02-implementation/gui-acceptance.mjs` 复用 T01 夹具的 `launch`、`attach`、`freePort`、`until`、`readUi`、`assertSolo` 和 `closeWindows`，入口执行新的 `assertDeviceIdentity`。用 `node:dgram` 的 `createSocket({ type: 'udp4', reuseAddr: true })` 绑定 `0.0.0.0:0`，调用 `addMembership('239.255.42.99', '127.0.0.1')` 并预先监听 `message`。将该 UDP 端口和 `freePort('tcp')` 分配的回环 CDP 端口传给 `launch`，启动使用独立 WebView2 配置的桌面 A，捕获其真实公告字节。发送端按 Step 5 分别绑定两个回环 IP，通过 `setMulticastInterface('127.0.0.1')`、`setMulticastLoopback(true)`、`setMulticastTTL(1)` 发同一张表中的报文。每次发送前准备观察端的有界等待，核对 `rinfo.address`、`rinfo.port` 和报文字节。

  初始用 `assertSolo` 断言 A 的本机名称匹配 `^Windows · [A-F0-9]{4}$` 且服务为“运行中”。每阶段用 `until` 在 5 秒内等到实际 `window.__TAURI_INTERNALS__.invoke('discovery_snapshot')` 和 React DOM 都达到预期。断言 `snapshot.peers` 深度等于表中本阶段的预期设备数组 `expected`，`snapshot.sequence == initial.sequence + delta`。`readUi` 已从 `#online-devices-heading` 和 `ul[aria-labelledby="online-devices-heading"] > li` 读取 DOM，对返回的 `page` 做以下断言。

  ```javascript
  assert.equal(page.status, '运行中');
  assert.equal(page.name, snapshot.localName);
  assert.equal(page.rows.length, expected.length);
  assert.equal(page.count, `在线设备（${expected.length}）`);
  assert.deepEqual(page.rows, expected.map(({ displayName, platform }) => ({
    visible: true, values: [displayName, platform, '在线'],
  })));
  ```

  在页面内保存 P 和 Q 各自首次出现时的 `li` 引用。单行重放后断言第一项与 P 的保存引用 `===`，双行重放及两次元数据更新后断言两项与保存引用逐一 `===`。各阶段断言 `timeOrigin` 和本机名称等于初始读数。最后记下每阶段的快照与 DOM 结果，在 `finally` 关闭验收套接字和 A。

  ```powershell
  pnpm tauri build --debug --no-bundle
  if ($LASTEXITCODE -ne 0) { throw 'Debug 构建失败' }
  node .superpowers/sdd/t02-implementation/gui-acceptance.mjs
  ```

  预期两条命令均退出 `0`。同名阶段两行均显示 `Shared / Windows / 在线`，计数为 `在线设备（2）`。随后首行依次显示 `Zulu / Windows / 在线` 和 `Zulu / macOS / 在线`，第二行保持原内容，计数持续为 2。

- [ ] **Step 8: 运行交付检查**

  ```powershell
  cargo fmt --all --check
  cargo test --workspace --locked
  cargo clippy --workspace --all-targets --locked
  cargo check --locked --manifest-path crates/core/Cargo.toml
  pnpm format:check
  pnpm lint
  ```

  预期均退出 `0`。以 T01 为基线，Core 为 `8 passed; 0 failed; 1 ignored`，忽略项 `peer_child` 由回环测试调用，桌面配置为 `1 passed; 0 failed`。Step 7 的 Debug 构建同时验证前端类型检查和构建。

- [ ] **Step 9: 单独提交 T02 实现**

  ```powershell
  git add -- crates/core/src/discovery/mod.rs crates/core/src/discovery/peers.rs crates/core/src/discovery/loopback_tests.rs
  git diff --cached --check
  git commit --only -m "test: 验证局域网设备的准确识别" -- crates/core/src/discovery/mod.rs crates/core/src/discovery/peers.rs crates/core/src/discovery/loopback_tests.rs
  git show --stat --oneline HEAD
  ```

  预期提交只包含上述三个 Core 文件。将提交、自动化结果和 GUI 记录交给协调者做独立验收，由协调者更新任务清单。
