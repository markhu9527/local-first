# T03 维护多网卡候选地址 Implementation Plan

> **For agentic workers** T02 已验收。本项在当前专用分支用 `superpowers:executing-plans` 单线程实施。协调者另开 Grok 线程统一终审、测试和验收，并维护任务表。

**Goal** 同一设备在页面只占一行，Core 按完整设备 ID 返回从新到旧、尚未过期的 IPv4 连接候选。

**Architecture** 发现线程把来源 IPv4 和接收时刻交给 `PeerTable`，按当前实例的各个来源独立续期。页面沿用 T02 的 `DeviceInfo`，T08 按需查询地址。

**Tech Stack** Rust 2024、`std::net`、`Instant`、现有 socket2、Serde 和 Windows UDP 回环夹具。

**Spec** [T03 验收](tasks.md#t03-维护多网卡候选地址) · [发现公告 v2](../specs/communication-design.md#发现公告-v2) · [在线判定](../../device-discovery/specs/design.md#在线判定) · [T02 接口](t02-plan.md) · [T08 集成](tasks.md#t08-从发现结果发起跨进程传输)

## Global Constraints

- 基线 `feature/data-transfer-v03`。执行前核对已验收的 T02 Task 1 接口。命令在仓库根目录用 PowerShell 逐条运行。
- Windows、macOS、麒麟 V10 离线可用。保留发现线程、IPv4 组播、v2 的 512 字节上限、每 3 秒公告、每秒检查、满 12 秒过期。Core 不依赖 Tauri，不新增依赖。
- 不改报文、页面、IPC 或桌面启动逻辑。公告不验证身份。T08 负责发布实际监听端口、逐地址尝试和失败回退。

## Review Focus

1. 多个来源交错续期，坏包不能延长寿命，清扫前已满 12 秒的地址也不能返回。见 Step 1。
2. 同 IP 改端口或撤回端口不影响其他 IP，仅剩无端口地址时设备仍在线。见 Step 2。
3. 换实例不继承旧地址，迟到的旧下线无效，当前实例下线清除整组地址。见 Step 3。
4. 真实组播取发送方 IP 和公告 TCP 端口，换网后旧包不能恢复候选。见 Step 4。
5. 新增来源、重排、局部过期均不泄露地址、不改变序号、不派发额外事件。见 Step 1、4、10。

---

### Task 1　接入来源 IPv4 并维护当前实例的候选

**Files** 仅修改以下文件。

- `crates/core/src/discovery/peers.rs` 维护地址、查询、过期及可控时间单测。
- `crates/core/src/discovery/mod.rs` 接收来源、传递时间并公开 Core 查询。
- `crates/core/src/discovery/loopback_tests.rs` 复验双来源、换网和现有测试夹具。
- `docs/device-discovery/README.md` 对齐「发现与离线判定」。

**Interfaces**

- 沿用 T02 的 `decode_packet(packet: &[u8]) -> Option<Message>`。在线消息携带 `Announcement { device: DeviceInfo, instance_id: Uuid, transfer_port: Option<NonZeroU16> }`，下线为 `Message::Goodbye { device_id: String, instance_id: Uuid }`。
- `DiscoveryService` 新增 `pub fn transfer_candidates(&self, device_id: &str) -> Vec<SocketAddrV4>`。T08 从 `snapshot().peers` 取得目标 ID，发起前查询，将同一 ID 和结果交给传输服务，不持有发现锁。本机、未知或无有效端口时返回空向量。
- 规格未规定同实例各 IP 端口不一致时的行为。本计划按来源保留其最近有效公告的 `transferPort`，省略即撤回该 IP 的端口。接收时刻相同时后处理的包排前。

**测试约定** 设备 P 的完整 ID 为 `id`，来源 A、B 对应 `SocketAddrV4` 候选 `a = 127.0.0.1:45679`、`b = 127.0.0.2:45680`。前三项单测在 `peers.rs` 复用 `running_service()`，经 `Shared::receive_datagram` 注入 v2 包。以 `Instant::now()` 为零点，`at(ms)` 加指定毫秒数，`c(ms)` 在状态锁内调用 `peers.transfer_candidates(&id, at(ms))`。

- [x] **Step 1** 写 `candidates_expire_independently`，逐次注入并断言。

  | 注入或检查（毫秒） | 断言 |
  | --- | --- |
  | 0 收 A，取走唯一上线事件 `online` | `assert_eq!(online.peers, [p.device.clone()]); assert_eq!(c(0), [a]);` |
  | 3000 收 B，6000 再收 A，逐次查询 | `assert_eq!(c(3000), [b, a]);` 随后 `assert_eq!(c(6000), [a, b]);` |
  | 14000 从 B 发仅把 `transferPort` 改为 `0` 的包，清扫前查询 | `assert_eq!(c(14999), [a, b]); assert_eq!(c(15000), [a]);` |
  | 调 `shared.check_expiry(at(15000), &mut next)`，初始 `next = at(1000)` | `assert_eq!(shared.state.lock().unwrap().peers.entries[0].addresses.len(), 1); assert_eq!(service.snapshot(), online); assert_eq!(events.try_iter().count(), 0); assert_eq!(c(17999), [a]);` |
  | 18000 再检查，记快照 `gone` | `assert!(c(18000).is_empty()); assert!(gone.peers.is_empty()); assert_eq!(gone.sequence, online.sequence + 1); assert_eq!(events.try_iter().collect::<Vec<_>>(), [gone]);` |

  6000 时比较完整 JSON，锁定快照顶层和设备行的全部字段。

  ```rust
  assert_eq!(serde_json::to_value(service.snapshot()).unwrap(), json!({
      "sequence": online.sequence, "localName": online.local_name, "localPlatform": online.local_platform,
      "status": {"kind":"running"}, "peers": [{"deviceId":id,
          "displayName":p.device.display_name, "platform":p.device.platform}]
  }));
  ```

- [x] **Step 2** 写 `ports_follow_each_source`。0 时从 A 收无端口公告，取走上线事件 `online`，`assert!(c(0).is_empty())`。同一时刻依次收 A、B、A 改为 `45681`，`assert_eq!(c(0), [SocketAddrV4::new(*a.ip(), 45681), b])`。1000 时 A 撤回端口，`assert_eq!(c(1000), [b])`。12000 时清扫，`assert!(c(12000).is_empty()); assert_eq!(service.snapshot(), online); assert_eq!(events.try_iter().count(), 0);`。

- [x] **Step 3** 写 `restart_discards_old_sources`。0 时 P 经 A、B 上线，取走事件 `online`。1000 时只换 UUID，从 B 发包后重放旧实例下线，`assert_eq!(c(1000), [b]); assert_eq!(service.snapshot(), online);`。2000 时新实例补发 A，`assert_eq!(c(2000), [a, b]); assert_eq!(events.try_iter().count(), 0);`。3000 时从 B 连发两次匹配下线，`assert!(c(3000).is_empty()); assert!(service.snapshot().peers.is_empty()); assert_eq!(events.try_iter().count(), 1);`。

- [x] **Step 4** 扩展 Windows 的 `recover_network_replaces_socket_without_goodbye`。旧网从 A 发 P，取到 `before` 后验 `assert_eq!(service.transfer_candidates(&id), [a])`。用 `loopback_sender` 从 B 发同实例公告，最多等 `DISCOVERY_TIMEOUT` 直至查询有两项，再验 `assert_eq!(service.transfer_candidates(&id), [b, a]); assert_eq!(service.snapshot(), before); assert_eq!(events.try_iter().count(), 0);`。新网从 A 发另一设备，`assert_eq!(service.transfer_candidates(&new_id), [a])`。清表后及旧网重放后均验 `assert!(service.transfer_candidates(&id).is_empty())`，保留重建不发下线断言。

- [x] **Step 5** 运行 `cargo test -p local-first-core --locked --lib discovery::`。**Expected** 新测试编译失败，T02 尚无来源参数和 `transfer_candidates`。

- [x] **Step 6** 在 `peers.rs` 实现 `PeerTable::receive_announcement(&mut self, local_id: &str, a: Announcement, source: Ipv4Addr, now: Instant) -> bool`。改用 `PeerEntry { device: DeviceInfo, instance_id: Uuid, addresses: Vec<SeenAddress> }`，`SeenAddress { ip: Ipv4Addr, last_seen: Instant, transfer_port: Option<NonZeroU16> }`。按完整 ID 过滤本机、原位更新。换实例先清空地址，同 IP 仅更新一条，时间不回退，按接收时间降序排列。仅新增行或 `device` 改变返回 true。保留双 ID 删除和整表清空。

- [x] **Step 7** 在 `peers.rs` 让 `PeerTable::expire(&mut self, now: Instant) -> bool` 和 `PeerTable::transfer_candidates(&self, device_id: &str, now: Instant) -> Vec<SocketAddrV4>` 共用 `now.saturating_duration_since(last_seen) < PEER_TIMEOUT`。清扫删除过期来源，仅删除空行时报告变化。查询只读，跳过无端口来源。测试用 `last_seen(&self, device_id: &str) -> Option<Instant>` 返回该行最新接收时间，保留 `LAST_SEEN` 语义。

- [x] **Step 8** 在 `mod.rs` 的 `run_discovery` 改用 `socket.socket.recv_from`，仅将 `SocketAddr::V4` 的 IP 传入 `Shared::receive_datagram(&self, packet: &[u8], source: Ipv4Addr, received: Instant)`。保留接收缓冲、错误处理和退出检查。解码通过后仅公告使用来源。按 Interfaces 实现公开查询，在状态锁内取 `Instant::now()` 并委托给设备表。同步补齐旧测试调用的来源参数和时间断言。

- [x] **Step 9** 重跑 Step 5，再运行 `cargo fmt --all --check`、`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked`。**Expected** 逐条退出 0，发现单测及 Windows 回环通过，`peer_child` 仍由父测试启动。

- [x] **Step 10** 在 Windows 按 [T02 Task 2 Step 4](t02-plan.md) 启动专用 `pnpm dev`，重新构建桌面与 Core 测试程序并取得 `$peer`，运行 `node apps/desktop/tests/discovery-sync.mjs $peer[0]`。**Expected** 退出 0，打印 `discovery sync passed`，`quiet heartbeats` 四项计数全为 0。结束本轮 Vite。

- [x] **Step 11** 更新 `docs/device-discovery/README.md` 的在线判定，说明来源与端口、无端口可见、独立过期、整行清除及快照事件边界。区分回环验证与物理多网卡实测。

- [x] **Step 12** 运行 `git diff --check`。**Expected** 退出 0。仅核对上述四个文件的实现差异，按协调者安排交付 `feat: 按来源 IPv4 维护设备传输候选`，回传 T08 接口、实测结果及未验证项。
