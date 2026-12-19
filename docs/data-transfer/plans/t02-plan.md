# T02 升级发现公告与设备列表 Implementation Plan

> **For agentic workers** 等 T01 验收通过后，由协调者派独立 Codex 线程使用 `superpowers:executing-plans` 按 `- [ ]` 实施。协调者统一安排 Grok 评测并维护任务表。

**Goal** 用公告 v2 在同一局域网中按完整设备 ID 发现对端，重启替换时保留原行和选择，同名同 IP 的不同设备可分别选中。

**Architecture** Core 分开处理 UDP 公告与页面行。设备表保存当前实例和最后有效接收时间，仅在页面行或状态变化时推送快照。React 以设备 ID 同步侧栏和扫描图，按平台选择显示名与图标。

**Tech Stack** Rust 2024、Serde、data-encoding、uuid、IPv4 UDP 组播、Tauri 2、React、TypeScript、Node.js、Windows WebView2。

**Spec** [T02 验收](tasks.md#t02-升级发现公告与设备列表) · [公告 v2](../specs/communication-design.md#发现公告-v2) · [平台枚举](../specs/communication-design.md#平台枚举) · [验证方案](../specs/communication-design.md#验证方案) · [T01 接口](t01-plan.md) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- 调研基线为 `feature/data-transfer-v03`（`16dd7d0`）。执行前核对已验收的 T01 接口。命令在仓库根目录用 PowerShell 执行，逐条检查退出码。
- Windows、macOS、麒麟 V10 离线可用。沿用发现线程、IPv4 组播 `239.255.42.99:45678`、TTL 1、立即首发、每 3 秒心跳、每秒检查、满 12 秒过期。Core 不依赖 Tauri。
- 只收发 v2，每包 UTF-8 JSON 最多 512 字节。设备 ID 为 52 字符大写无填充 RFC 4648 Base32。展示名“平台显示名 · 设备 ID 前 4 位”只供展示。公告不验证身份。
- 只改下表文件。T03 负责来源地址和候选过期，T04 负责 TCP/TLS。保持身份模块、传输模块、清单、锁文件和 Tauri 启动代码不变。桌面不启动传输服务，不宣告端口。

## Review Focus

1. 同一身份的两个进程都在发包且能看到第三台设备，彼此仍不可见。见 `same_identity_is_filtered`、`assertSameIdentityFiltered`。
2. 名称、前四位、IP 都相同的两台设备分别占行，跨页移动后仍选中原设备。见 `replayed_announcements_keep_device_order_across_sources`、`assertDeviceControls`。
3. 同 ID 换实例后旧下线通知迟到或重复到达，当前行、顺序和选择不变。见 `restart_replaces_current_instance`、`assertFullSnapshotsForVisibleChanges`。
4. 含中文名称、整包恰好 512 字节时可用，超限、v1 或畸形报文不续期也不中断接收。见 `v2_limits`、`invalid_datagrams_preserve_peer_and_last_seen`、`oversized_datagram_keeps_receiving`。
5. 未识别平台字符串正常上线并显示未知图标，非字符串丢弃。见 `v2_platforms`、`assertFullSnapshotsForVisibleChanges`、`assertDeviceControls`。

---

## 文件结构

| 任务 | 文件与职责 |
| --- | --- |
| 1 | 修改 `crates/core/src/discovery/protocol.rs`，实现 v2 编解码与平台序列化 |
| 1 | 修改 `crates/core/src/discovery/mod.rs`、`crates/core/src/discovery/peers.rs`，分离公告、内部状态和页面行 |
| 1 | 修改 `crates/core/src/discovery/loopback_tests.rs`，迁移回环夹具并验证真实收发 |
| 2 | 修改 `apps/desktop/src/discovery.ts`、`apps/desktop/src/device-list.tsx`、`apps/desktop/src/index.css`，统一设备键和平台图标 |
| 2 | 修改 `apps/desktop/tests/discovery-sync.mjs`、`docs/device-discovery/README.md`，复验桌面行为并更新现有说明 |

### Task 1　Core 收发 v2，按设备维护在线行

**Files** 文件表第 1 组。单测随模块，Windows 回环在 `loopback_tests.rs`。

**Interfaces**

- 保持 T01 的 `DiscoveryService::new(identity: &DeviceIdentity, on_change: impl Fn(DiscoverySnapshot) + Send + Sync + 'static) -> Self`，读取 `device_id(&self) -> &str`、`display_name(&self) -> String`、`platform(&self) -> Platform`。沿用 `Platform::label(self) -> &'static str`。
- `mod.rs` 公开 `DeviceInfo { device_id: String, display_name: String, platform: Platform }`。给 `DiscoverySnapshot` 增加 `local_platform: Platform` 供中央图标使用，保留 `sequence`、`local_name`、`status`、`peers: Vec<DeviceInfo>`。序列化用 camelCase。
- `DiscoveryConfig` 增加 `pub transfer_port: Option<NonZeroU16>`，`default()` 与 `loopback(port)` 均设 `None`。`port: u16` 仍是 UDP 端口。规格未命名可选 TCP 字段，本计划统一用 `transferPort`，供 T08 传入实际端口。
- `protocol.rs` 内部 `Announcement { device: DeviceInfo, instance_id: Uuid, transfer_port: Option<NonZeroU16> }`。`Message::Announce(Announcement)` 和 `Message::Goodbye { device_id: String, instance_id: Uuid }` 经 `encode_announce(a: &Announcement) -> io::Result<Vec<u8>>`、`encode_goodbye(device_id: &str, instance_id: Uuid) -> io::Result<Vec<u8>>`、`decode_packet(packet: &[u8]) -> Option<Message>` 收发。

- [x] **Step 1** 在 `protocol.rs` 替换 v1 测试。`v2_wire_contract` 以 `id = format!("K7QD{}", "A".repeat(48))`、`uuid = Uuid::new_v4()` 构造无端口公告 `a`，将编码结果解析为 `serde_json::Value` 逐字段比较。

  ```rust
  assert_eq!(online, json!({"version":2,"type":"announce","deviceId":id,"instanceId":uuid,
      "displayName":"Windows · K7QD","platform":"windows"}));
  assert_eq!(offline, json!({"version":2,"type":"goodbye","deviceId":id,"instanceId":uuid}));
  assert_eq!(decode_packet(&encode_announce(&a).unwrap()), Some(Message::Announce(a.clone())));
  assert_eq!(decode_packet(&encode_goodbye(&id, uuid).unwrap()),
      Some(Message::Goodbye { device_id: id.clone(), instance_id: uuid }));
  ```

  另测 `1`、`45679`、`65535`，每次仅增加 `transferPort`，断言 `assert_eq!(online["transferPort"], port)` 并复验往返。`v2_limits` 用带“中”的展示名按实际编码字节数补 ASCII，`assert_eq!(bytes.len(), 512)` 且解码成功。多加一字节后 `assert_eq!(encode_announce(&a).unwrap_err().kind(), ErrorKind::InvalidData)`。两类合法报文补空格到 512 字节可读，513 字节均 `assert_eq!(decode_packet(&bytes), None)`。

- [x] **Step 2** 写 `v2_platforms`。依次用下表的枚举构造公告 `a`，检查 `assert_eq!(online["platform"], wire)`、`assert_eq!(a.device.platform.label(), label)` 和整包往返。将合法原包的平台改为 `"future-os"`，解码仍为公告，`assert_eq!(decoded.device.platform, Platform::Unknown)`，再编码为 `"unknown"`。

  | wire | Platform | label |
  | --- | --- | --- |
  | windows | Windows | Windows |
  | macos | MacOs | macOS |
  | linux | Linux | Linux |
  | android | Android | Android |
  | ios | Ios | iOS |
  | unknown | Unknown | 未知设备 |

- [x] **Step 3** 在 `peers.rs` 用已有 `running_service()`、`Instant` 和事件通道写状态断言。测试公告 P、Q 用仅末字节不同的 32 字节数组经 `BASE32_NOPAD.encode` 生成 ID，名称相同。每阶段先消费已预期的事件。

  - `restart_replaces_current_instance` 发本机 ID 加新 UUID，`assert!(service.snapshot().peers.is_empty())`。依次发 P、Q，记快照 `before`。P 只换 UUID，重放两次旧 P 下线，再发 Q 的 ID 加新 P 的 UUID 的下线，最后只改 P 端口。每步 `assert_eq!(service.snapshot(), before)`、`assert_eq!(events.try_iter().count(), 0)`。P 改名后 `assert_eq!(renamed.peers, vec![new_p.device.clone(), q.device.clone()])`，序号加一。匹配新 P 的下线发两次，`assert_eq!(service.snapshot().peers, vec![q.device])`、`assert_eq!(service.snapshot().sequence, before.sequence + 2)`。
  - `invalid_datagrams_preserve_peer_and_last_seen` 在空表和 P 上线后各注入截断 JSON、未知类型、缺必填字段、非法 UUID、短 ID、小写 ID、错误尾位、数字平台、端口 `null/0/-1/65536/"1"`、513 字节、真实 v1 和只改版本至 1 或 3 的两类包。逐包 `assert_eq!(decode_packet(bytes), None)`，快照和事件数不变。有效包在 `t0`，坏包在第 11 秒，`assert_eq!(last_seen(), t0)`，第 12 秒检查后 `assert!(service.snapshot().peers.is_empty())`。保留短暂丢包后续期和重入测试。

- [x] **Step 4** 在 `loopback_tests.rs` 让 `announcement(socket: &UdpSocket, deadline: Instant) -> (Instant, Announcement)` 返回实包，用公告的 `.device` 与快照行比较。保留重试、换网和退出释放端口测试。

  - `oversized_datagram_keeps_receiving` 先发 600 字节超长公告，再启动 B。`assert_eq!(received.len(), 600)`，首个发现事件中 `assert_single_peer(&found, &b_wire.device)`。
  - `discovers_in_all_start_orders` 三种顺序均 `assert_ne!(a_wire.device.device_id, b_wire.device.device_id)`，5 秒内双方各只看到对方。改名后的 `replayed_announcements_keep_device_order_across_sources` 从同一来源发 P、Q，另一来源重放 P，`assert_eq!(a.snapshot(), together)`，两行按首次发现排序。
  - `same_identity_is_filtered` 用同一临时目录两次加载身份并启动两个回环服务，观察到两端各两份公告后 `assert_eq!(a_wire.device, b_wire.device)`、`assert_ne!(a_wire.instance_id, b_wire.instance_id)`，两端空表。启动独立身份 C，双方均 `assert_single_peer(&snapshot, &c_wire.device)`。
  - `stop_sends_one_goodbye_and_releases_socket` 给 B 配置 `NonZeroU16::new(45679)`，`assert_eq!(b_announcement.transfer_port, NonZeroU16::new(45679))`，默认 A 无端口。按 Step 1 核对唯一下线实包。令 `b_row = &b_announcement.device`，`assert_eq!(serde_json::to_value(&joined.peers[0]).unwrap(), json!({"deviceId":b_row.device_id,"displayName":b_row.display_name,"platform":"windows"}))`。

- [x] **Step 5** 运行 `cargo test -p local-first-core --locked --lib discovery::`。**Expected** T01 尚无 `Announcement`、`device_id`、`transfer_port`，新测试因缺少接口失败。

- [x] **Step 6** 在 `protocol.rs` 实现编解码和 `Platform` 的 `Serialize`、`Deserialize<'de>`，供后续 `offer` 复用。先读字符串再按表匹配，其他字符串归 `Unknown`。保留 `Packet` 和 `type` 标签，展平 `device`，版本设为 2，编解码共用 512 字节上限，解析前先判长。两类报文均须能解析 `Uuid` 并用 `BASE32_NOPAD` 将设备 ID 严格解码成 32 字节。省略空端口，反序列化用 `default` 区分缺失，字段存在时直接解成 `NonZeroU16` 再包 `Some`。

- [x] **Step 7** 在 `peers.rs` 改为 `PeerEntry { announcement: Announcement, last_seen: Instant }`。`receive_announcement(&mut self, local_id: &str, a: Announcement, now: Instant) -> bool` 按完整设备 ID 排除本机、在原向量中查找。命中就更新当前公告和 `last_seen.max(now)`，仅新增或 `.device` 变化时返回 true。`remove(&mut self, device_id: &str, instance_id: Uuid) -> bool` 双字段匹配才删除。`devices(&self) -> Vec<DeviceInfo>` 只复制页面行。

- [x] **Step 8** 在 `mod.rs` 让 `Shared` 保存 `local: DeviceInfo` 和单独的 `instance_id: Uuid`。迁移 T01 的 `restart_keeps_name`。由 `spawn_worker` 将 `config.transfer_port` 作为末参传给 `run_discovery(shared: &Shared, socket: DiscoverySocket, signal: &AtomicU8, transfer_port: Option<NonZeroU16>) -> Result<(), String>`。每次启动编码一次公告，保留 65_535 字节接收缓冲。正常退出带双 ID 发下线，重建时不发。`Shared::receive_datagram` 解码成功才走设备表，`Shared::snapshot` 取 `local.platform` 和页面行。

- [x] **Step 9** 完成夹具迁移。测试专用 `PeerTable::last_seen(&self, device_id: &str) -> Option<Instant>` 和 `peer_child` 的 `LAST_SEEN <deviceId>` 同步换键，保留 `WAITING <uuid>`。更正旧测试中的 256/257 字节、版本号、平台字符串、显式快照构造和实例字段引用。

- [x] **Step 10** 在 Windows 运行 `cargo test -p local-first-core --locked --lib discovery::`、`cargo check --locked --manifest-path crates/core/Cargo.toml`。**Expected** 退出 0，单测及真实回环全过，`peer_child` 由父测试启动。

- [x] **Step 11** 核对第 1 组差异，按调度要求交付实现提交 `feat: 使用发现公告 v2 并按设备 ID 维护在线行`。

### Task 2　页面保留设备选择，桌面验收覆盖两种身份

**Files** 文件表第 2 组，测试复用 `discovery-sync.mjs`。

**Interfaces**

- 消费 Task 1 快照。`discovery.ts` 导出 `type Platform = "windows" | "macos" | "linux" | "android" | "ios" | "unknown"`、`type DeviceInfo = { deviceId: string; displayName: string; platform: Platform }`，给 `DiscoverySnapshot` 增加 `localPlatform: Platform`。保留 `discovery_snapshot`、`discovery_retry`、`discovery-changed` 及旧序号过滤。
- `device-list.tsx` 的 `updateView(current: DeviceView, snapshot: DiscoverySnapshot): DeviceView` 沿用 `selectedId?: string` 保存完整 ID。`DeviceIcon`、`PinMarker` 均接收 `{ platform: Platform }` 并返回 `React.JSX.Element`。

- [ ] **Step 1** 迁移脚本的 v2 断言。`recordAnnouncements` 校验来源、512 字节、版本 2、双 ID，保留原始 `wire`。在夹具验证阶段对每个桌面实包断言 `assert.equal(Object.hasOwn(JSON.parse(wire), "transferPort"), false)`。UUID 继续跟踪进程和心跳，`peerLastSeen(peer, deviceId)` 改传完整设备 ID。`send`、重试补包和下线消息均用 v2。以 `rowOf({deviceId, displayName, platform})` 提取三字段作为预期行，显式快照补 `localPlatform`。实际 IPC 负载完整比较。

  ```js
  // assertDiscoverySync 在 B 启动前检查本机图标
  assert.equal(await cdp.evaluate('document.querySelector(".local .device-icon")?.dataset.platform'), "windows");
  // assertOfflineLifecycle
  assert.notEqual(aDevice.deviceId, b0.bDevice.deviceId);
  assert.equal(b1.bDevice.deviceId, b0.bDevice.deviceId);
  assert.equal(b2.bDevice.deviceId, b0.bDevice.deviceId);
  assert.equal(new Set(ids).size, 4); // 进程 UUID
  ```

- [ ] **Step 2** 默认同步通过后另跑 `withDiscoveryFixture(peerExe, assertSameIdentityFiltered, { sameIdentity: true })`。仅该轮把 B 的 `LOCAL_FIRST_IDENTITY_DIR` 和密钥路径检查指向 A 的临时目录，沿用 T01 清理。向 B 发 `GO` 并等待 `RUNNING`，用 `until` 等两个 UUID 各发两包。`assert.equal(a.deviceId, b.deviceId)`、`assert.notEqual(a.instanceId, b.instanceId)`，A 页面计数 0，两端 `assert.deepEqual(snapshot.peers, [])`。用 sender 发独立 C 的公告，等待双方均 `assert.deepEqual(snapshot.peers, [rowOf(c)])`。

- [ ] **Step 3** 在脚本中增加页面断言。`inspectUi` 与 `uiRows` 同步检查两处按钮的名称、平台显示名加“，在线”和 SVG 的 `data-platform`。期望值独立使用 Task 1 平台表。

  - `assertFullSnapshotsForVisibleChanges` 经 UDP 加入 P 并选中，记录快照 `prior` 和探针 `before`。发同 ID 新 UUID 的 P，再重放旧下线两次。随后用新 UUID 把平台改成 `"future-os"`，等页面更新。`assert.equal(after.appCallbacks.length - before.appCallbacks.length, 1)`、`assert.equal(snapshot.sequence, prior.sequence + 1)`、`assert.equal(snapshot.peers[1].platform, "unknown")`。仍只有 B、P，P 两处均 `aria-pressed="true"`，名称保留，图标和描述回退。匹配新 P 的下线才移除。
  - `assertDeviceControls` 生成 10 行，ID 用 `"A".repeat(50) + "ABCDEFGHIJ"[i] + "A"`，前两行同名，前六行覆盖平台表。两处前六个图标均可见且路径非空，`assert.equal(new Set(paths).size, 6)`。初选 `await checkSelection(0)`，点击同名第二台后 `await checkSelection(1)`。点末行后 `await checkSelection(9, 1)`，移除前两行后 `await checkSelection(7)`，在页面内核对末行按钮与图钉仍是原 DOM 节点。保留取消、翻页、折叠、主题和 `assert.deepEqual(after.requests, before.requests)`。

- [ ] **Step 4** 在 Windows 为本轮构建夹具。缺依赖先执行 `pnpm install --frozen-lockfile`。确认 1420 空闲，专用终端运行 `pnpm dev`，另一个终端执行以下命令。

  ```powershell
  $scriptPath = 'apps/desktop/tests/discovery-sync.mjs'
  node --check $scriptPath
  cargo build -p local-first --locked
  $artifacts = cargo test -p local-first-core --locked --lib --no-run --message-format=json
  $peer = @($artifacts | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable
  } | Select-Object -ExpandProperty executable)
  if ($peer.Count -ne 1 -or -not (Test-Path -LiteralPath $peer[0] -PathType Leaf)) { throw '检查 Core 测试程序' }
  node $scriptPath $peer[0]
  ```

  **Expected** 构建与语法检查通过。旧页面中央图标缺少 `data-platform`，默认同步入口在 Step 1 的 `"windows"` 断言失败。

- [ ] **Step 5** 实现 `discovery.ts`、`device-list.tsx` 的上述类型和选择逻辑。初选、查找、翻页定位、两处 React key、`revealRow`、点击和高亮全用 `deviceId`。保留每页 8 台、空表转非空时默认选首台、已选行消失时清选和手动取消语义。

- [ ] **Step 6** 在 `device-list.tsx` 用 `Record<Platform, { label: string; path: string }>` 映射六种显示名与独立 SVG 路径。中央取 `snapshot?.localPlatform ?? "unknown"`，对端按 `peer.platform` 选图标和 `aria-description`，正文与标题直接用 `displayName`。`DeviceIcon` 渲染带 `data-platform`、`aria-hidden="true"` 的 `svg.device-icon`。在 `index.css` 移除显示器伪元素，沿用图标尺寸和 `currentColor`。

- [ ] **Step 7** 保持专用 Vite 运行，依次执行 `node $scriptPath $peer[0]`、`node $scriptPath $peer[0] --retry`、`node $scriptPath $peer[0] --recovery`、`node $scriptPath $peer[0] --acceptance debug-exe`。**Expected** 全部退出 0，分别打印 `discovery sync passed`、`discovery retry passed`、`discovery recovery passed`、`offline lifecycle passed (debug-exe)`。旧响应不回滚页面，稳定心跳无额外 IPC，换网清表后重新发现。

- [ ] **Step 8** 停止本轮专用 Vite，确认 1420 空闲。执行 `node $scriptPath $peer[0] --acceptance dev`，退出后执行 `pnpm tauri build --no-bundle` 和 `node $scriptPath $peer[0] --acceptance release`。**Expected** 两次均打印 `T07 Windows offline lifecycle passed` 及对应构建名。5 秒内双方可见，正常下线 1 秒内移除，异常退出距末次有效包 12–13 秒移除，夹具清理成功。

- [ ] **Step 9** 更新 `docs/device-discovery/README.md` 的操作、报文与标识、在线判定、快照及验证范围。写明 v2 与 v1 互不可见、512 字节、双 ID、可选端口及桌面省略、六平台与回退、同目录过滤、原位替换和下线匹配、按设备选择与事件条件。保留 T01 的名称和目录用法。仅记录本轮实测结论，旧验证数字不沿用，未测实机项保留。

- [ ] **Step 10** 运行 `pnpm build`、`pnpm format:check`、`pnpm lint`、`cargo fmt --all --check`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked`、`git diff --check`。**Expected** 逐条退出 0，类型、构建、测试、格式和静态检查通过。

- [ ] **Step 11** 核对第 2 组差异，按调度要求交付实现提交 `feat: 按设备 ID 同步扫描图与侧栏并验收发现 v2`。向协调者返回实测结果、失败或未验证项及 T03 所需的公告和设备表接口。
