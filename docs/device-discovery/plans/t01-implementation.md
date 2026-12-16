# T01 双机自动发现实施计划

> **执行者** 按 Task 和 Step 顺序实施，用复选框记录结果。Orca 协调者负责派工和独立 Grok 验收。

**Goal** 两个 Local First 实例启动后通过真实 IPv4 UDP 组播自动发现对方，桌面从首次快照和后续事件显示其他在线设备。

**Architecture** Rust Core 每进程运行一个收发线程，按实例 ID 更新设备表并在可见状态变化时发布带序号的完整快照。Tauri 在应用启动时持有该服务，React 先订阅事件再读取快照，从同一份快照渲染设备行和在线数量。

**Tech Stack** Rust 2024、`socket2`、`serde`、`serde_json`、`uuid`、Tauri 2、React、TypeScript、Vite、Windows MSVC 与 WebView2。

**Spec** [T01 验收](tasks.md#t01-双机自动发现)、[设备发现设计](../specs/design.md)、[初版设计与 Windows 工具链](../../init_design.md#windows-验收)。

## Global Constraints

- 监听就绪后立即发公告，此后每 3 秒一次。组播 TTL 为 1，公告上限为 256 字节。从双方都就绪起，5 秒内各自显示对方。
- 常规启动使用默认局域网 IPv4 接口。Windows 本机验收显式使用 `127.0.0.1`、同一测试端口和组播回送，A、B 为两个独立进程。
- 每次应用启动生成随机实例 ID。自身按 ID 过滤，来自同一 IP 的其他实例可见。每行显示对端名称、平台和“在线”，在线数量取设备行数。
- 沿用 Cargo 与 pnpm 工作区和已锁定依赖版本。Core 可独立构建，依赖树中无 Tauri 或其插件。所有命令在仓库根目录执行，默认使用 PowerShell。
- 需要 Bash 时调用 Git for Windows 的 Bash。使用 `& (Join-Path (git --exec-path) '../../../bin/bash.exe') --version` 核对路径与版本。本机输出 `x86_64-pc-msys`，`C:\Windows\System32\bash.exe` 是 WSL 启动器。

## Review Focus

- UDP 空闲读超时是正常等待，单机仍发出第二份公告。由 `solo_announcement_cadence` 覆盖。
- 大于 256 字节的 UDP 数据报抵达 Windows 后，收发服务继续处理有效公告。由 `oversized_datagram_keeps_receiving` 覆盖。
- 两端数据报均来自 `127.0.0.1` 时，按 ID 过滤自身并保留对端。由 `discovers_in_all_start_orders` 覆盖。
- 同一份公告再次抵达只刷新接收时刻，设备表行数和可见状态保持一致。由 `announce_refreshes_only_last_seen` 覆盖。
- 显式配置的测试端口无效时给出配置错误，缺少测试配置时才使用局域网默认配置。由 `discovery_config_respects_explicit_loopback` 覆盖。

---

## 文件结构

| 路径 | 职责 |
| --- | --- |
| `crates/core/src/lib.rs`、`crates/core/src/discovery/mod.rs` | 导出发现模块、公共数据类型、服务生命周期和收发线程 |
| `crates/core/src/discovery/protocol.rs`、`crates/core/src/discovery/transport.rs` | 公告编解码、组播地址和套接字配置 |
| `crates/core/src/discovery/peers.rs` | 实例 ID 去重、有序设备表、本机单调接收时刻 |
| `crates/core/src/discovery/loopback_tests.rs` | Windows 原生回环测试及同一测试程序的子进程入口 |
| `crates/core/Cargo.toml`、`Cargo.lock` | 声明 Core 直接依赖并锁定 |
| `apps/desktop/src-tauri/src/main.rs`、`apps/desktop/src-tauri/src/discovery.rs`、`apps/desktop/src-tauri/capabilities/discovery.json` | 注册应用生命周期与 IPC、显式测试配置、主窗口事件权限 |
| `apps/desktop/src/main.tsx`、`apps/desktop/src/discovery.ts`、`apps/desktop/src/device-list.tsx` | 挂载设备列表、定义 IPC 类型与订阅、渲染状态和设备行 |

### Task 1: Core 收发实际公告并维护设备快照

**Files** 修改 `crates/core/Cargo.toml`、`Cargo.lock`、`crates/core/src/lib.rs`，新建 `crates/core/src/discovery/{mod,protocol,transport,peers,loopback_tests}.rs`。报文和设备表用同文件单测，真实网络用 `loopback_tests.rs`。

**Interfaces**

- 消费仓库的 `local-first-core` 库和既有锁定版本。Cargo 声明 `socket2 = "0.6"`、`serde = { version = "1", features = ["derive"] }`、`serde_json = "1"`、`uuid = { version = "1", features = ["v4", "serde"] }`。
- 输出 `local_first_core::discovery::DiscoveryConfig { interface: Ipv4Addr, port: u16 }`，公开字段。`DiscoveryConfig::default() -> Self` 使用 `0.0.0.0:45678`，`DiscoveryConfig::loopback(port: u16) -> Self` 选择 `127.0.0.1`。两者均使用组播组 `239.255.42.99`。
- 输出 `pub struct DeviceInfo { pub instance_id: Uuid, pub display_name: String, pub platform: String }`、`pub enum DiscoveryStatus { Starting, Running, Failed { message: String } }` 和 `pub struct DiscoverySnapshot { pub sequence: u64, pub local_name: String, pub status: DiscoveryStatus, pub peers: Vec<DeviceInfo> }`。三者支持克隆、比较及 Serde 双向转换。快照和设备使用 camelCase 字段，状态用 `kind` 标签，值为 `starting`、`running` 或 `failed`。
- 输出 `DiscoveryService::new(on_change: impl Fn(DiscoverySnapshot) + Send + Sync + 'static) -> Self`、`start(&mut self, config: DiscoveryConfig) -> io::Result<()>`、`snapshot(&self) -> DiscoverySnapshot`、`stop(&mut self)`。`new` 生成一次本机 UUID v4，`start` 返回成功表示收发线程已创建，以 `Running` 快照判定可用。重新启动收发时复用此服务以保留实例 ID 和序号。
- 模块内输出 `protocol::encode_announce(device: &DeviceInfo) -> io::Result<Vec<u8>>`、`protocol::decode_announce(packet: &[u8]) -> Option<DeviceInfo>`、`transport::open_socket(config: DiscoveryConfig) -> io::Result<UdpSocket>`、`PeerTable::receive_announcement(&mut self, local_id: Uuid, device: DeviceInfo, now: Instant) -> bool` 及 `PeerTable::devices(&self) -> Vec<DeviceInfo>`。布尔值表示可见列表是否变化。

- [ ] **Step 1: 写报文和设备表单测**

  在 `protocol.rs` 写 `announce_v1_wire_contract`。用 UUID `550e8400-e29b-41d4-a716-446655440000`、展示名 `Windows · 7A3F` 和平台 `Windows` 构造 `device`，对编码结果做以下断言。`peers.rs` 的 `announce_refreshes_only_last_seen` 则用同一设备及可控 `Instant` 验证首次返回 `true`，3 秒后重放返回 `false`，`last_seen` 变为新时刻，`devices()` 仍只有原来一行。

  ```rust
  assert!(packet.len() <= 256);
  assert_eq!(serde_json::from_slice::<serde_json::Value>(&packet).unwrap(), serde_json::json!({
      "version": 1, "type": "announce", "instanceId": "550e8400-e29b-41d4-a716-446655440000",
      "displayName": "Windows · 7A3F", "platform": "Windows"
  }));
  assert_eq!(decode_announce(&packet), Some(device));
  ```

- [ ] **Step 2: 写 Windows 真实 UDP 测试**

  将 `loopback_tests.rs` 挂为 `#[cfg(all(test, windows))]` 单测模块。每轮先用 `open_socket(DiscoveryConfig::loopback(0))` 留住一个组播观察套接字。用 `current_exe()` 以 `--exact discovery::loopback_tests::peer_child --ignored --nocapture` 启动子进程，并通过 `LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT` 传入系统分配的共享端口。子进程写出 `WAITING` 后等待 `GO` 才调用 `start`，收到 `SNAPSHOT` 调用真实 `snapshot()` 并输出 `SNAPSHOT <json>`。用 Core 回调记录 `RUNNING <unix_ms>` 和 `FOUND <unix_ms> <json>`，收到 `WATCH` 后才另外输出 `EVENT <json>` 完整快照。父进程异步收集两边输出并有界等待，`STOP` 后等待退出，超时时只清理本用例创建的子进程。

  | 测试 | 真实输入与断言 |
  | --- | --- |
  | `solo_announcement_cadence` | 观察套接字断言 `multicast_loop_v4() == true`、`multicast_ttl_v4() == 1`。A 收到 `GO` 后 2 秒内捕获首个实际公告，第二份在首包后 2.5 至 4 秒到达，用这个窗口容纳调度抖动并区分立即发送和周期发送。两份公告均来自 `127.0.0.1`，ID、名称、平台一致。首包含 v4 UUID 和 Windows 平台，名称等于 A 快照中的本机名称。在第二份公告后断言 `Running` 且 `peers.is_empty()`。 |
  | `oversized_datagram_keeps_receiving` | A 运行后由观察套接字组播一份用空格填充至 600 字节的对端 JSON，并在同组观察到这份报文。再启动 B 发送真实有效公告，断言 A 仍为 `Running` 且 `peers` 恰为 B，填充报文中的实例 ID 未出现。 |
  | `discovers_in_all_start_orders` | 三轮分别给 A/B 连续发送 `GO`、看到 A 首包再给 B `GO`、看到 B 首包再给 A `GO`。每轮断言两个公告的 UUID 不同，且 `snapshot_a.peers == vec![announcement_b]`、`snapshot_b.peers == vec![announcement_a]`。分别记录 A 发现 B、B 发现 A 的时间，两方向相对较晚的 `Running` 时刻均在 `5s` 内。已提前发现的方向按 `0ms` 计。子进程时间戳用于同机对照，有界等待使用父进程的 `Instant`。 |
  | `snapshot_and_event_use_real_announcements` | 分两轮使用新端口和新进程。第一轮在 A 启用 `WATCH` 前让真实 B 公告进入 A 的表，再 `WATCH`、`SNAPSHOT`，断言观察者的第一份快照有且只有 B。第二轮让 A 先 `WATCH` 再 `SNAPSHOT`，断言设备数为 0，再启动 B。断言下一份设备变更 `EVENT` 有且只有 B，`event.sequence > initial.sequence`，期间无需再次请求 `SNAPSHOT`。 |

- [ ] **Step 3: 运行测试并确认失败**

  加入测试模块声明和上面的依赖后运行。首次维护锁文件时使用 `--offline`，随后使用 `--locked`。

  ```powershell
  cargo test -p local-first-core --offline --lib discovery:: -- --test-threads=1 --nocapture
  ```

  预期报文接口、设备表或 `DiscoveryService` 尚缺而产生编译错误。先区分工具链或依赖下载错误。若本机缓存缺包，联网重跑同一命令并去掉 `--offline`。锁文件仅保留本次依赖变化。

- [ ] **Step 4: 实现公告与设备表**

  在 `mod.rs` 定义公共数据类型。在 `protocol.rs` 实现 Step 1 的 UTF-8 JSON v1 报文，接收时先查字节上限，再解析版本、类型和字段，解析失败即丢弃。在 `peers.rs` 用 `Vec<PeerEntry>` 保持加入顺序，每项存 `DeviceInfo` 与 `last_seen: Instant`，按 `instance_id` 查找。过滤自身后记录单调时间，名称或平台变化时更新原位置。按约 20 台设备和 7 条公告每秒估算，线性表每秒约 140 次 ID 比较。

- [ ] **Step 5: 实现 IPv4 组播套接字**

  在 `transport.rs` 用 `socket2` 创建 IPv4 UDP 套接字，先设置 `SO_REUSEADDR`，再绑定 `0.0.0.0:<port>`。在配置的接口上加入 `239.255.42.99` 并设置出站组播接口。配置默认值 `0.0.0.0` 交给系统选择接口。开启 `IP_MULTICAST_LOOP` 并设 TTL `1`。转换成 `UdpSocket` 后给收发设置 `200ms` 超时。观察套接字使用端口 `0` 申请本轮的独立测试端口，服务 `start` 只接受实际分配的非零端口。

- [ ] **Step 6: 实现收发线程与快照**

  在 `mod.rs` 通过 `Uuid::new_v4()` 生成 ID，以平台名和 UUID 简式的前四个大写十六进制字符生成本机名，例如 `Windows · 7A3F`。映射 `windows`、`macos`、`linux` 为 `Windows`、`macOS`、`Linux`。监听配置完成后在收发线程立即发公告，成功后发布 `Running`，用 `Instant` 每 3 秒发送，唤醒晚于多个周期时跳过漏掉的发送。接收缓冲区一次分配 `65_535` 字节，交给报文层检查尺寸，避免因 Winsock 截断将超长报文当作服务故障。将 `TimedOut`、`WouldBlock` 和 `Interrupted` 作为继续循环的条件，其余收发错误以 `Failed { message }` 发布。

  用一把互斥锁保护序号、状态和设备表。初始为序号 `0`、`Starting`、设备表为空。仅服务状态、设备成员或展示信息改变时递增序号并构造完整快照，释放锁后调用 `on_change`。配置校验、打开套接字或创建线程出错时，`start` 记录 `Failed` 并返回错误。已有收发线程句柄时返回 `AlreadyExists`。`stop` 通知线程退出并回收句柄，线程持有的套接字随之释放，重复 `stop` 安全。`Drop` 复用 `stop`。

- [ ] **Step 7: 运行测试并确认通过**

  ```powershell
  cargo fmt --all
  cargo test -p local-first-core --lib --locked discovery:: -- --test-threads=1 --nocapture
  cargo check --locked --manifest-path crates/core/Cargo.toml
  ```

  预期 `6 passed; 0 failed; 1 ignored`，`peer_child` 由真实回环用例启动。输出分别标明三种启动顺序和 `A<-B`、`B<-A` 的毫秒耗时，首次快照和后续事件各报告 `peers=1`。Core 独立检查通过。

- [ ] **Step 8: 提交 Core 实现**

  ```powershell
  git add -- Cargo.lock crates/core/Cargo.toml crates/core/src/lib.rs crates/core/src/discovery
  git diff --cached --check
  git commit -m "feat: 实现 Core 局域网设备发现"
  ```

  预期提交成功且暂存区清空。

### Task 2: 桌面自动接入发现服务并显示设备

**Files** 修改 `apps/desktop/src-tauri/src/main.rs`、`apps/desktop/src/main.tsx`，新建 `apps/desktop/src-tauri/src/discovery.rs`、`apps/desktop/src-tauri/capabilities/discovery.json`、`apps/desktop/src/discovery.ts` 和 `apps/desktop/src/device-list.tsx`。测试配置的单测就近放在 Tauri 的 `discovery.rs`。

**Interfaces**

- 消费 Task 1 的 `DiscoveryService`、`DiscoveryConfig` 和快照类型。Tauri 在 `setup` 管理一个 `Mutex<DiscoveryService>`，应用退出时停止收发。保留已注册的 `core_version`。
- 输出 `#[tauri::command] fn discovery_snapshot(state: tauri::State<'_, Mutex<DiscoveryService>>) -> DiscoverySnapshot`，以及 `discovery-changed` 事件，命令和事件均使用 `{ sequence, localName, status, peers }` 全量结构。`peers` 元素为 `{ instanceId, displayName, platform }`。`LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT` 接收 `1..=65535` 的测试端口，启用显式回环配置。
- 输出前端 `type DiscoverySnapshot` 与 `subscribeDiscovery(onSnapshot: (next: DiscoverySnapshot) => void, onError: (error: unknown) => void): () => void`，放在 `apps/desktop/src/discovery.ts`。视图入口为 `DeviceList(): React.JSX.Element`。

- [ ] **Step 1: 写桌面配置测试与 GUI 验收步骤**

  在 `apps/desktop/src-tauri/src/discovery.rs` 写 `discovery_config_respects_explicit_loopback`。让 `parse_discovery_config(value: Option<&OsStr>) -> Result<DiscoveryConfig, String>` 接收测试字面值，无需改动测试进程环境。核对下列断言，并准备运行本节末尾的 Windows GUI 场景。

  ```rust
  let default = parse_discovery_config(None).unwrap();
  assert_eq!(default.interface, Ipv4Addr::UNSPECIFIED);
  assert_eq!(default.port, 45678);
  let config = parse_discovery_config(Some(OsStr::new("45173"))).unwrap();
  assert_eq!(config.interface, Ipv4Addr::LOCALHOST);
  assert_eq!(config.port, 45173);
  for invalid in ["", "0", "65536", "invalid"] {
      assert!(parse_discovery_config(Some(OsStr::new(invalid))).is_err());
  }
  ```

- [ ] **Step 2: 运行测试并确认失败**

  在 `main.rs` 声明 `mod discovery` 并运行单测，预期编译时找不到 `parse_discovery_config`。如要先在当前桌面入口观察基线，用 GUI 小节的构建和单实例启动命令，预期只显示“桌面预览版”，缺少本机名称、服务状态和在线数量。GUI 基线可在加入失败单测前构建。

  ```powershell
  cargo test -p local-first --locked discovery_config_respects_explicit_loopback
  ```

- [ ] **Step 3: 接通 Tauri 生命周期与事件**

  在桌面 `discovery.rs` 实现 `parse_discovery_config`，接受缺省配置或显式 `1..=65535` 的回环端口，错误提示包含变量名。在 `setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>>` 读取配置、创建唯一服务并用 `app.manage` 保存。用 `AppHandle::emit("discovery-changed", snapshot)` 转交 Core 回调。实际组播启动失败由 `Failed` 快照展示，窗口仍可打开。注册 `discovery_snapshot`，在 `on_run_event(app: &tauri::AppHandle, event: tauri::RunEvent)` 收到 `RunEvent::Exit` 后调用 `stop()`。`main.rs` 用 `.build(...).expect(...).run(discovery::on_run_event)` 接入退出回调。能力文件用 `identifier: "discovery"`、`windows: ["main"]`，授权 `core:event:allow-listen`、`core:event:allow-unlisten`。

- [ ] **Step 4: 接通 React 快照流**

  在 `discovery.ts` 对齐 IPC 字段与 `status.kind`，实现 `subscribeDiscovery`。等待 `listen<DiscoverySnapshot>("discovery-changed", ...)` 完成后才调用 `invoke<DiscoverySnapshot>("discovery_snapshot")`。清理时标记订阅已结束并取消监听。若异步注册晚于清理，拿到 `unlisten` 后立即调用并跳过读取，已结束的订阅也忽略后续响应和错误。页面用函数式状态更新保留序号更大的快照，初次接受任意有效序号。

- [ ] **Step 5: 渲染设备列表**

  在 `device-list.tsx` 实现 `DeviceList()` 并在 `main.tsx` 的 `StrictMode` 中挂载。显示“本机名称”“发现服务”及“在线设备（N）”，`N` 取 `peers.length`。状态正常显示“运行中”，启动和故障状态显示各自反馈。每行以 `instanceId` 为 key，显示 `displayName`、`platform` 和“在线”。服务正常且设备表为空时显示“请在同一局域网的另一台设备上打开 Local First”。

- [ ] **Step 6: 运行自动化检查**

  ```powershell
  pnpm install --frozen-lockfile
  cargo test --workspace --locked
  pnpm build
  pnpm format:check
  pnpm lint
  cargo fmt --all --check
  cargo clippy --workspace --all-targets --locked
  cargo check --locked --manifest-path crates/core/Cargo.toml
  cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
  ```

  预期桌面配置测试、Core 回环测试及质量检查通过。核对 Core 依赖树中没有 `tauri` 或 `tauri-*`。

- [ ] **Step 7: 在 Windows 运行真实 GUI 验收**

  构建一次嵌入前端的 Debug 可执行文件。它支持 WebView2 DevTools，两个窗口可共用一次构建，避开 `pnpm tauri dev` 的 Vite `1420` 端口冲突。

  ```powershell
  pnpm tauri build --debug --no-bundle
  if ($LASTEXITCODE -ne 0) { throw 'Debug 构建失败' }
  $discoveryExe = (Resolve-Path -LiteralPath '.\target\debug\local-first.exe').Path

  function New-DiscoveryTestPort {
      $reservation = [Net.Sockets.UdpClient]::new(0)
      try { $reservation.Client.LocalEndPoint.Port } finally { $reservation.Dispose() }
  }

  function Start-DiscoveryWindow([int]$Port) {
      $previousDiscoveryPort = $env:LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT
      try {
          $env:LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT = "$Port"
          Start-Process -FilePath $discoveryExe -PassThru
      } finally { $env:LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT = $previousDiscoveryPort }
  }
  ```

  每轮结束关闭本轮两个窗口，下一轮重新申请一个测试端口。先验证同时启动。

  ```powershell
  $testPort = New-DiscoveryTestPort
  $appA = Start-DiscoveryWindow $testPort
  $appB = Start-DiscoveryWindow $testPort
  Get-Process -Id $appA.Id, $appB.Id | Select-Object Id, MainWindowTitle
  ```

  A 先启动时，先核对 A 的本机名称、“运行中”、“在线设备（0）”和空态提示，设备行数为 0。待 A 页面就绪，再执行启动 B 的命令，同时验证打开后加入的事件路径。

  ```powershell
  $testPort = New-DiscoveryTestPort
  $appA = Start-DiscoveryWindow $testPort
  # A 显示运行中与在线设备（0）后执行下一行。
  $appB = Start-DiscoveryWindow $testPort
  ```

  交换先后顺序，先核对 B 的空态，再启动 A。

  ```powershell
  $testPort = New-DiscoveryTestPort
  $appB = Start-DiscoveryWindow $testPort
  # B 显示运行中与在线设备（0）后执行下一行。
  $appA = Start-DiscoveryWindow $testPort
  ```

  三轮均预期出现两个独立 PID。从两端均进入“运行中”起 5 秒内，A 仅有 B 的一行，B 仅有 A 的一行。每边在线数量为 `1`，行名称等于对端“本机名称”，平台为 `Windows` 且可见“在线”。记录两方向的 GUI 观察结果，另用 Task 1 的输出核对从 Core 就绪起算的精确耗时。

  用 Debug 窗口的 DevTools（`Ctrl+Shift+I`）核对两条路径。事件路径在 A 先启动一轮中，于启动 B 前在 A 的 Console 用实际 Tauri IPC 订阅并记录初始快照。预期初始快照的 `peers` 为 `[]`。

  ```javascript
  const initialPage = performance.timeOrigin;
  const ipc = window.__TAURI_INTERNALS__;
  const eventId = await ipc.invoke("plugin:event|listen", {
      event: "discovery-changed", target: { kind: "Any" },
      handler: ipc.transformCallback(({ payload }) => console.log("discovery-changed", payload)),
  });
  const initialSnapshot = await ipc.invoke("discovery_snapshot");
  initialSnapshot;
  ```

  启动 B 后观察 Console 的 `discovery-changed` 输出。预期事件的 `sequence > initialSnapshot.sequence`，`peers` 只含 B，页面自动增加至 `1` 行。检查仍在同一页面并取消观察订阅。

  ```javascript
  performance.timeOrigin === initialPage;
  window.__TAURI_EVENT_PLUGIN_INTERNALS__.unregisterListener("discovery-changed", eventId);
  await ipc.invoke("plugin:event|unlisten", { event: "discovery-changed", eventId });
  ```

  首次快照路径让 A、B 保持运行。在 A 的 Console 执行下面两行，记录已经包含 B 的快照，再重开页面。

  ```javascript
  await window.__TAURI_INTERNALS__.invoke("discovery_snapshot");
  location.reload();
  ```

  从 A 打开后的第一份设备列表核对 B 行和数量 `1`，再执行一次 `invoke("discovery_snapshot")`，预期 B 和刷新前的 `sequence` 一致。稳定公告只更新时间，重新打开的页面从已有设备表取得 B。T04 覆盖刷新与乱序竞态的专项场景。

- [ ] **Step 8: 提交桌面实现**

  ```powershell
  git add -- apps/desktop/src-tauri/src/main.rs apps/desktop/src-tauri/src/discovery.rs apps/desktop/src-tauri/capabilities/discovery.json apps/desktop/src/main.tsx apps/desktop/src/discovery.ts apps/desktop/src/device-list.tsx
  git diff --cached --check
  git commit -m "feat: 自动显示在线局域网设备"
  git status --short
  ```

  预期提交成功，工作树干净。

## 验收对应与后续接口

| T01 验收 | 验证位置 |
| --- | --- |
| 单机名称、服务状态、在线数为 0、过滤自身、空态提示 | Task 1 `solo_announcement_cadence` 与 Task 2 GUI 先启动窗口 |
| 同组同端口、先监听后首发、3 秒公告、TTL 1、随机 ID、正确在线报文 | Task 1 套接字入组与启动顺序、`announce_v1_wire_contract`、`solo_announcement_cadence` 和双进程日志 |
| 同时启动与两种先后启动，5 秒双向发现，名称平台在线和单行计数 | Task 1 `discovers_in_all_start_orders` 与 Task 2 GUI 三轮持续运行 |
| 真实公告进入首次快照与页面打开后的事件 | Task 1 `snapshot_and_event_use_real_announcements` 与 Task 2 GUI 实际 IPC 和页面观察 |

| 后续任务 | T01 提供的接入点 |
| --- | --- |
| T02 准确识别设备 | 复用 v1 `decode_announce`、`PeerTable::receive_announcement`、稳定的 `instanceId` 行 key。扩充同名、多网卡、异常报文与最后接收时刻测试。 |
| T03 离线移除与重新上线 | 在同一报文模块扩展 v1 `type: "offline"`，字段为 `version`、`type`、`instanceId`。利用 `PeerEntry.last_seen: Instant` 和收发循环加入每秒扫描、12 秒到期、13 秒移除目标，在 `stop` 流程中增加尽力发送下线通知。 |
| T04 刷新后保持列表一致 | 复用 `discovery_snapshot`、`discovery-changed`、`sequence` 及 `subscribeDiscovery` 清理函数。集中验证乱序响应、重复加载、单组任务和多个心跳周期的 IPC 事件数。 |
| T05 发现失败与重试 | 复用 `DiscoveryStatus::Failed { message }` 和 `start` / `stop`，在同一服务上串行管理重试并对具体故障给出交互反馈。 |
| T06 网络变化后自动恢复 | 在同一服务内用 `stop` / `start(config)` 绑定新接口，以现有快照通知刷新旧表后的状态，同时保留实例 ID 和序号。 |
| T07 Windows 本机验收 | 复用 `LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT`、真实组播测试和两窗口手法，正式验证开发版与 Release、离线与重新上线。按任务清单另记真实局域网和跨平台实测。 |
