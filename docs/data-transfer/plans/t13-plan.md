# T13 本机综合验收 Implementation Plan

> **For agentic workers**　REQUIRED SUB-SKILL `superpowers:executing-plans`。按 `- [ ]` 执行。用户统一审阅调度，另开 Codex 线程实施 T13，再由 Grok 评测。

**Goal**　在一台 Windows 电脑上复验 v0.3.0 的通信、桌面发现和仓库检查，交付可复跑的结果及证据。

**Architecture**　复用 Core 回环、父子进程和隔离压测，补三笔并发中的独立取消。扩展 WebView2 夹具，验证两个桌面实例互见及重启。每轮记录实际程序、用例和结果。

**Tech Stack**　Windows x64、PowerShell、Rust MSVC、Tokio、rustls、Node.js、pnpm、Vite、Tauri 2、WebView2。

**Spec**　[T13](tasks.md#t13-本机综合验收) · [通信设计与验证方案](../specs/communication-design.md#验证方案) · [Windows 验收](../../init_design.md#windows-验收) · [仓库检查](../../../README.md#构建与检查) · [设备发现](../../device-discovery/README.md)

## Global Constraints

- 仅预规划。`feature/data-transfer-v03` 的 [T07](t07-plan.md)、[T08](t08-plan.md)、[T09](t09-plan.md)、[T10](t10-plan.md)、[T11](t11-plan.md)、[T12](t12-plan.md) **全部验收且用户调度后**才执行。按验收源码复核下文接口和用例名，记录名称映射，缺少前置能力则阻塞。
- 仅补测试与证据，不改生产行为、依赖或任务表，不自动提交。桌面只启动发现。Core 独立于 Tauri，离线 IPv4，每笔独占 TCP + TLS 1.3，ALPN `local-first/1`。
- 临时身份隔离，测试自建 Tokio 运行时，回环默认 `127.0.0.1:0`。逐笔确认，`offset = 0`，确认前及未选项零交付，异步内存流逐字节比对，收齐有效回执才成功。
- 无其他编译、测试或压测并行。保留工作区默认并发作对照。禁止放宽阈值、跳过用例或用复跑成功覆盖首败。

## Review Focus

1. 三笔同时在传，取消一笔不影响同向和反向的另两笔。见 Task 1 `cancel_one_of_three`。
2. 启动超时或换网报 `os error 997`，单跑成功也须追溯原组合和复现率。见 Task 2 Step 3–5。
3. 旧程序、空筛选或预传地址不能作为双进程通过的证据。见 Task 2 清单与 `discovered_roundtrip`。
4. 1 GiB 核对正确仍须排除逐块事件、旧进程峰值和无界缓冲。见 Task 3 `compare` 与背压测试。
5. Core 对端重启不能证明桌面重启，公告无端口仍要查动态监听。见 Task 4 `assertDesktopPair`。

---

## 执行入口与文件结构

| 任务 | 执行时文件边界 |
| --- | --- |
| 1 | 扩展 T11 的 `crates/core/src/transfer/single_tests/connections.rs`，复用 `single_tests.rs`、`request_tests.rs` |
| 2 | 复跑 `crates/core/src/{identity,discovery,transfer}/` 测试，仅在 `crates/core/src/discovery/loopback_tests/transfer_process.rs` 补父端结果日志 |
| 3 | 复用 `crates/core/src/transfer/load_tests.rs`、`crates/core/src/transfer/load_tests/{stream,windows}.rs` |
| 4 | 仅扩展 `apps/desktop/tests/discovery-sync.mjs`，核对 `apps/desktop/src-tauri/src/{main,discovery}.rs`、`apps/desktop/src/{discovery.ts,device-list.tsx}` |
| 5 | 执行后在本计划末尾追加实测摘要。原始输出留在本机 `target/t13/<批次>/`，不新增正式文档 |

仓库根目录用 PowerShell 执行。缺依赖先按 README 运行 `pnpm install --frozen-lockfile`、`cargo fetch --locked --target x86_64-pc-windows-msvc`。

```powershell
$run = (New-Item -ItemType Directory -Path "target/t13/$(Get-Date -Format yyyyMMdd-HHmmss)").FullName
$scriptPath = 'apps/desktop/tests/discovery-sync.mjs'
$env:RUST_BACKTRACE = '1'
git branch --show-current
git rev-parse HEAD
git status --short
Get-FileHash -Algorithm SHA256 -LiteralPath Cargo.lock,pnpm-lock.yaml
Get-CimInstance Win32_OperatingSystem | Select-Object Caption,Version,BuildNumber,OSArchitecture
Get-CimInstance Win32_Processor | Select-Object Name
node --version
pnpm --version
rustc -Vv
cargo -V
pnpm tauri info
```

**Expected**　核实分支、前置、既有差异、两份锁文件及工具版本。每轮另存完整命令、起止时间、stdout、stderr 和紧随原生命令读取的 `$LASTEXITCODE`。成功须退出 0，单例须 `1 passed`、`0 failed`。目标筛选为空、缺标记或清理失败均不得通过。日志不含私钥和配置目录内容。

### Task 1　双向并发中的独立取消

**Files**　文件表第 1 组。

**Interfaces**

- Consumes　`service(identity: &DeviceIdentity) -> (TransferService, Events)`。直接读 `Events` 的 `Incoming`、`State`、`Progress`，按本端和 UUID 分组。
- Consumes　`TransferService` 的异步 `send(&self, target_id: &str, addr: SocketAddrV4, items: Vec<OutgoingItem>) -> io::Result<Uuid>`、`cancel(&self, transfer_id: Uuid) -> bool`、`shutdown(self) -> io::Result<()>`，以及 `Incoming::accept(self, items: Vec<IncomingItem>) -> bool`。
- Produces　`#[tokio::test] async fn cancel_one_of_three()` 调用 `async fn cancel_round(by: TransferSide)`，发送方和接收方各一轮，每轮沿用 `within_limit` 的 5 秒上限。

- [x] **Step 1　确保三笔同时在传。** 复用 `three_way`，用 `tokio::join!` 提交 X、Y（A→B）和 Z（B→A），每笔一项文字。收齐三个不同 UUID 的请求，各验 `assert_eq!(req.peer_id, sender.device_id())`、`Waiting` 后唯一 `Incoming`，再逐笔 `assert!(req.accept(vec![item]))`。

  | 笔 | 源 | 序号 0 的 `sink` 挂起位置 |
  | --- | --- | --- |
  | X | `duplex(65_536)` 声明 `65_539`，只喂 `65_536` 字节，保留写端 | `Stage::Write` 短写 2 字节后 |
  | Y、Z | 分别为 `b"two"`、`b"rev"` | 各自的 `Stage::Shutdown` |

  等三个 `gate()` 的 `reached` 和 X 发送端进度 `(65_536,65_539)`，确保首个数据帧已刷新。保留放行端，断言各笔均未发布或终结。

- [x] **Step 2　取消 X。** 发起方分别为 A（`Sender`）、B（`Receiver`）。X 始终不放行。两端均验 `assert_eq!(first_terminal_id, x)`。取 X 收发状态 `tx`、`rx` 及落地记录 `w`，验以下断言。

  ```rust
  assert!(initiator.cancel(x).await);
  assert!(!initiator.cancel(x).await);
  // 两端均已结束 X
  assert!(matches!(tx.as_slice(), [Connecting, Waiting, Sending,
      Cancelled { by: side, reason: User }] if *side == by));
  assert!(matches!(rx.as_slice(), [Waiting, Receiving,
      Cancelled { by: side, reason: User }] if *side == by));
  assert!(feed.write_u8(1).await.is_err());
  assert_eq!((w.written, w.discarded, w.published.len()), (2, 1, 0));
  ```

- [x] **Step 3　分别验证回执。** 只放行 Z，等两端完成，验 Y 未发布且发送端仍为 `Sending`。再放行 Y。两笔各验 `assert_eq!(w.published.as_slice(), input)`、`assert_eq!(w.discarded, 0)`、`assert!(matches!(tx.as_slice(), [Connecting, Waiting, Sending, Completed]))` 和 `assert!(matches!(rx.as_slice(), [Waiting, Receiving, Completed]))`。按 T11 等两端空闲许可各回到 `(16,8)`，再 `shutdown().await.unwrap()`，读至通道关闭。每端每 ID 终态恰一次，未知 ID、终态后事件或 X 继续写入均失败。输出两轮角色、ID、状态和发布计数。
- [x] **Step 4　验证取消了错误的 ID 时测试会失败。** 首次仅在新测试中把两次 `cancel(x)` 临时改为 `cancel(y)`，运行下列命令。Expected 为首个终态 ID 断言失败。恢复 X 再跑，Expected 为两轮均满足 Step 2–3，单例通过。

  ```powershell
  $cancel = 'transfer::single_tests::connections::cancel_one_of_three'
  cargo test --locked -p local-first-core --lib $cancel -- --exact --nocapture --test-threads=1
  ```

### Task 2　核对产物并重复验证 Core

**Files**　文件表第 2 组。

**Interfaces**

- Consumes　`DiscoveryService::snapshot(&self) -> DiscoverySnapshot`、`transfer_candidates(&self, device_id: &str) -> Vec<SocketAddrV4>`、`TransferService::port(&self) -> NonZeroU16`、`async fn send_candidates(&self, target_id: &str, candidates: Vec<SocketAddrV4>, items: Vec<OutgoingItem>) -> io::Result<Uuid>`。
- Produces　`$core`、`$perf` 分别为本批 Debug、Release 的 Core 库测试程序绝对路径，供 Task 3–4 使用。

- [x] **Step 1　核对 T08 父子进程。** `discovered_roundtrip` 用 `current_exe()` 拉起 `receiver_child`，只传动态 UDP 端口和独立身份目录。两端从 `snapshot().peers` 唯一行取对端 ID，用 `transfer_candidates` 查地址。仅父进程调用 `send_candidates`。独立观察套接字只核对来源 IPv4 和公告端口。子端首选 TCP 45679 被占后回退，双方公告须带实际端口。父端在发起前保存 `child.0.id()`、`addrs[0]`。验证退出成功和 `assert_eq!(markers, [format!("T08_OK {id} 65539")])` 后，打印唯一实收标记、父子 PID、UDP 和两端实际 TCP 端口。
- [x] **Step 2　锁定本轮程序。** 先 `cargo test --workspace --locked --no-run`。再从 Cargo JSON 取路径，不按文件时间挑 exe。

  ```powershell
  function Get-T13CoreBinary([string]$Mode) {
    $opt = @()
    if ($Mode -eq 'release') { $opt = @('--release') }
    $json = cargo test --locked -p local-first-core --lib @opt --no-run --message-format=json
    $code = $LASTEXITCODE
    $json | Set-Content -Encoding UTF8 "$run/$Mode.jsonl"
    if ($code -ne 0) { throw "$Mode build failed" }
    $bin = @($json | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
      $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and
      $_.target.kind -contains 'lib' -and $_.profile.test -and $_.executable
    } | Select-Object -ExpandProperty executable)
    if ($bin.Count -ne 1 -or !(Test-Path -LiteralPath $bin[0] -PathType Leaf)) { throw $Mode }
    return $bin[0]
  }
  $core = Get-T13CoreBinary debug
  $perf = Get-T13CoreBinary release
  Get-FileHash -Algorithm SHA256 -LiteralPath $core,$perf
  foreach ($exe in @($core,$perf)) {
    $list = & $exe --list
    if ($LASTEXITCODE -ne 0 -or !$list) { throw $exe }
    $ignored = & $exe --ignored --list
    if ($LASTEXITCODE -ne 0 -or !$ignored) { throw $exe }
    $label = if ($exe -eq $core) { 'debug' } else { 'release' }
    $list | Set-Content "$run/$label-tests.txt"
    $ignored | Set-Content "$run/$label-ignored.txt"
    if ($list -cnotcontains "${cancel}: test" -or $ignored -ccontains "${cancel}: test") { throw $exe }
  }
  ```

  **Expected**　两个配置各有唯一产物。逐名对照验收源码和模块注册，确认两份清单含本次新增和下列各组最新用例。`discovery::loopback_tests::{peer_child,transfer_process::receiver_child}`、`transfer::load_tests::windows::{sample_child,compare}` 应为忽略项。前两者分别由发现夹具和 T08 父测试启动，`sample_child` 仅由 `compare` 启动。漏项、额外忽略或哈希变化先查构建与 `cfg`，重取程序并复跑受影响组。

- [x] **Step 3　比较默认并发与串行。** 每组前后记录 `Get-Process -Name cargo,rustc,cl,link -ErrorAction SilentlyContinue`，有其他编译重叠则保留日志并换批次重跑。顺序执行 `cargo test --workspace --locked` 三轮，再执行 `& $core --test-threads=1 --nocapture`。记录每轮 `Running` 的测试程序路径，若工作区因特性合并使用另一份 Core 程序，同样核对其哈希与两份清单。Expected 为工作区两包实际执行，常规项 `0 failed`。按清单核对以下代表用例。

  | 组别与用例 | Expected |
  | --- | --- |
  | `identity::tests`、`discovery::protocol::tests`、`discovery::peers::tests` | 同目录同 52 字符 ID 和名称，异目录不同，坏密钥保留。v2 端口可缺，512 字节有效，513 字节和 v1 不续期。重启一行，旧下线无效，各来源满 12 秒过期 |
  | `frame_bounds`、`offer_wire`、`offer_limits`、`invalid_offer`、`handshake_sender` | 帧体与文字各限 1 MiB，未知类型、截断失败。非法文件名整单 `invalid`。公告与请求六平台及未知值回退，身份取自 TLS |
  | `wrong_target_with_real_offer`、`fallback_once`、`error_priority`、`no_replay_after_connect` | 冒充报 `IdentityMismatch`，零读源、零请求。逐地址 10 秒，失败换址，身份错误优先，认证成功后不重发 |
  | `decline_roundtrip`、`early_frame_stays_early`、`wrong_index_or_overrun`、`mixed_roundtrip`、`bad_data`、`delayed_first`、`large_duplex` | 拒绝、空选与违规数据零交付。全选、部分、零长、双向背压和延迟回执通过，缺回执不成功 |
  | `isolated_ids`、`cancel_in_flight`、`shutdown_active`、`rebind_after_shutdown`、`first_frame`、`waiting_limits`、`receiver_gone` | 取消分角色，退出为 `shutdown`，监听可复绑。5 秒保活、10 秒首帧、60 秒拒绝、65 秒放弃，接收端消失后 15 秒内报中断 |
  | `three_way`、`sixteen_inbound`、`busy_wire`、`decision_reuse`、`timed_pair`、`measurement_guard` | 三笔独立。第 17 条连接直接关闭，第 9 个待决定请求 `reject(busy)`，名额可复用。同端同笔进度间隔 ≥250 毫秒，状态即时，错误样本被拒 |

- [x] **Step 4　固定 Debug 程序，串行重复回环。** 不设全局 `RUST_TEST_THREADS`，不直接运行全部忽略项。

  ```powershell
  $loop = 'discovery::loopback_tests::'
  & $core $loop --nocapture --test-threads=1
  $cases = @('discovers_in_all_start_orders','recover_network_replaces_socket_without_goodbye',
             'recover_network_keeps_failure_retriable','transfer_process::discovered_roundtrip')
  foreach ($i in 1..5) {
    foreach ($case in $cases) {
      $tag = ($case -replace '::','-') + "-$i"
      & $core ($loop + $case) --exact --nocapture --test-threads=1 2>&1 |
        Tee-Object -FilePath "$run/$tag.log"
      "$tag,$LASTEXITCODE" | Add-Content "$run/exits.csv"
    }
  }
  ```

  **Expected**　全组和 20 次精确运行逐次通过。保留同时、A 先、B 先两向毫秒数，首包限 2 秒，双方运行后各 ≤5 秒。换网清表，新网首包 ≤2 秒，旧网公告和下线均 0，失败后可重试。T08 核对来源 IPv4、回退端口、唯一请求、显式接受、65_539 字节一致、回执后双方 `Completed` 和唯一子标记。

- [x] **Step 5　记录复现率并定位故障。** 历史上启动顺序多次超时，换网一次 `os error 997`，单跑通过。逐场景记失败数/总数。异常时保留首败、错误码、堆栈行、PID、端口和负载，同一程序先精确单跑，再重复原失败组合。启动按首包、`RUNNING`、`FOUND` 分段，换网对照 `discovery/{mod,transport}.rs` 查旧套接字退出、绑定、入组、收发及重放。桌面 `--recovery` 同样按阶段排查。

  **Expected**　无并行编译仍能重复同一失败即阻塞验收，含仅默认并发下复现。交回最小复现、失败调用和证据，修复后重跑原组。偶发未复现保留首败和完整复跑结果，交用户裁定。历史问题本轮未见时标注“未复现”，不推断原因。

### Task 3　复跑 Release 压测并核对缓冲上界

**Files**　文件表第 3 组，另读 `crates/core/src/transfer/{item,frame,session}.rs`。

**Interfaces**　消费 [T12 复跑入口](t12-plan.md#t13-复跑入口) 的 `compare` 和 `Reading { pid: u32, sample: Sample, peak_working_set_bytes: u64 }`。产出九条 `T12_RESULT`、分档统计和趋势判定。

- [x] **Step 1　空闲实测。** 复核 `$perf` 哈希，运行 `& $perf transfer::load_tests::windows::compare --exact --ignored --nocapture --test-threads=1`。Expected 为一个父测试，按 MiB 轮换 `[64,256,1024]`、`[256,1024,64]`、`[1024,64,256]`，串行启动九个独立测量进程。
- [x] **Step 2　逐行核算。** 保留轮次、PID、`bytes`、`verified`、`blocks`、`elapsed_ns`、`mib_s`、`tx/rx.{count,min_gap_ns}` 和峰值字节。Expected 为 `verified == bytes`，三档分别为 `67_108_864 / 268_435_456 / 1_073_741_824` 字节和 `1_024 / 4_096 / 16_384` 块。生成与校验均流式。用接受前到较晚完成回调的时间复算 `verified * 1e9 / elapsed_ns / 1_048_576` MiB/s。两端各验 `1 <= count < blocks`、`count <= 1 + elapsed_ns / 250_000_000`，仅一次则 `min_gap_ns` 为空，否则 `min_gap_ns >= 250_000_000`。
- [x] **Step 3　复核内存结论。** 按档列吞吐中位数、峰值最小值/中位数/最大值，与 T12 同口径记录对照。按 T12 Task 4 的 `trend` 判读，`Growing` 失败，`Unclear` 空闲后整组再跑，仍不明确记未验证。`Stable` 还须通过 Step 4。峰值是单个子进程含双端、运行时和 TLS 的工作集高水位。设计估算的 1 MiB 和 125 MB/s 均非门槛。
- [x] **Step 4　查单笔在途量。** 运行 `& $core backpressure_and_reverse_cancel --test-threads=1` 和 `& $core one_frame_ahead --test-threads=1`。若前置保留 5 字节探测设计，第二条按源码改跑 `blocked_sink_does_not_prefetch_next_payload`。Expected 为短写只读 65_536 字节，落地挂起最多前读一帧且不读第三帧，或只探测 5 字节。列出源块、待写帧、接收帧、前读和 TLS 缓冲依据，确认条目数固定时，增大载荷不会积存整份数据。

### Task 4　桌面双实例和三种启动方式

**Files**　文件表第 4 组。

**Interfaces**

- Consumes　`node apps/desktop/tests/discovery-sync.mjs <Core 测试程序> [--retry|--recovery|--acceptance <debug-exe|dev|release>]`。复用 `launchDesktop(profile, debugPort, discoveryEnv, variant)`、`attach`、`readSnapshot`、`observeRendered` 和组播观察器。
- Produces　脚本内 `async function assertDesktopPair(fixture, variant, aDevice, timeOrigin)`、`async function assertNoTransferListener(pid)`，均返回 `Promise<void>`。保留 CLI 和既有成功标记。

- [x] **Step 1　检查原生进程全部 IPv4 TCP 监听。** 在 `assertOfflineLifecycle` 的 A 就绪及下步每次互见时，对各桌面 PID 执行 `assertNoTransferListener`。用 `netstat("tcp")` 按 `parts[3] === "LISTENING" && Number(parts[4]) === pid` 过滤，记端点并验 `assert.deepEqual(listeners, [])`。A 取 `fixture.desktopPid`，区分 dev 启动器、Vite 和 WebView2。用 CDP 监听 PID 验证能识别动态端口。实包保留 `assert.equal(Object.hasOwn(JSON.parse(wire), "transferPort"), false)`。
- [x] **Step 2　重启真实桌面。** 保留 B0/B1/B2 全部断言。用 `stopProcess(peer2, "B2", () => peer2.send("STOP"))` 正常停止 B2，等 A 清空后调用 `assertDesktopPair`。A 保持运行，C0、C1 先后直启桌面 exe。两次共用独立 `mkdtemp` profile，由 `launchDesktop` 将 `LOCAL_FIRST_IDENTITY_DIR` 指向其中的 `identity-a`。通过 `LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT` 共用 `fixture.port`，单独分配回环 CDP。dev 的 C 传 `debug-exe` 连接已有 Vite，另两种沿用原 `variant`。
- [x] **Step 3　核对双向发现。** 用 `assertDesktopAndLoopback` 和 `assertSingleEndpoint` 验 C。按启动时间与新 UUID 从 `fixture.packets` 取 C 公告。C 的页面显示“发现中”和首包均就绪后 5 秒内，A、C 侧栏及图钉各见唯一对端。分别用各窗 `timeOrigin` 核对 DOM。两端本机名、`localName`、公告名均为 `Windows · ` 加自身 ID 前四位。按完整 ID 比较两次快照和重启结果。

  ```js
  assert.notEqual(aDevice.deviceId, c.deviceId);
  assert.deepEqual(aSnapshot.peers, [rowOf(c)]);
  assert.deepEqual(cSnapshot.peers, [rowOf(aDevice)]);
  // 两次互见后
  assert.deepEqual(rowOf(c1), rowOf(c0));
  assert.notEqual(c1.instanceId, c0.instanceId);
  ```

- [x] **Step 4　核对清理。** 每轮 `finally` 关闭 C 的 CDP，用 `stopAcceptanceDesktop` 回收自有进程，核对 CDP、UDP 释放且 A 恢复空表后才重启。外层 `finally` 用 `removeProfile` 清理 C，A 沿用原流程。每种模式输出 `T13 desktop pair`，含 PID、路径、来源、公告、快照、耗时、监听和清理结果。运行 `node --check $scriptPath`，Expected 为退出 0。
- [x] **Step 5　Debug 直启。** 确认 1420 空闲，执行 `cargo build --locked -p local-first`，专用终端启动 `pnpm dev`。原终端复核 `$core` 哈希后串行运行。

  ```powershell
  (Invoke-WebRequest http://127.0.0.1:1420 -UseBasicParsing).StatusCode
  node $scriptPath $core
  node $scriptPath $core --retry
  foreach ($i in 1..3) {
    node $scriptPath $core --recovery 2>&1 | Tee-Object -FilePath "$run/recovery-$i.log"
    "recovery-$i,$LASTEXITCODE" | Add-Content "$run/exits.csv"
  }
  node $scriptPath $core --acceptance debug-exe
  ```

  **Expected**　HTTP 200，`target/debug/local-first.exe` 使用 `http://127.0.0.1:1420`。逐轮见 `T04 WebView2 discovery sync passed`、`T05 WebView2 discovery retry passed`、三次 `T06 WebView2 discovery recovery passed` 和下步的 debug-exe 标记。同身份过滤，同名按 ID 选择，刷新单订阅，旧响应不回滚，稳定心跳四项 IPC 计数为 0。network/bind/send 可重试，换网清表再互见，重连及唤醒无多余监听。

- [x] **Step 6　dev 与 Release。** 停止本轮 Vite。各次启动前后执行 `Get-NetTCPConnection -State Listen -LocalPort 1420 -ErrorAction SilentlyContinue`，应无监听。遇占用核对归属，不结束无关进程。

  | 顺序 | Run | Expected |
  | --- | --- | --- |
  | dev | `node $scriptPath $core --acceptance dev` | 夹具启动 `pnpm tauri dev`，Vite 属于该进程树，退出后释放 1420 |
  | Release 构建 | `pnpm tauri build --no-bundle` | 本轮生成 `target/release/local-first.exe`，留存构建输出、路径、时间和 SHA-256 |
  | Release 直启 | `node $scriptPath $core --acceptance release` | 路径匹配本轮产物，来源 `http://tauri.localhost`，1420 全程无监听 |

  **三种模式各自的 Expected**　`T13 desktop pair`、`T07 fixture cleanup` 和 `T07 Windows offline lifecycle passed (<variant>)` 均有证据。原生窗口、回环 CDP 和单 UDP 端点正常，dev 启动 ≤300 秒，直启 ≤30 秒。原 B0/B1/B2 各自双向发现 ≤5 秒，正常 goodbye 至移除 ≤1 秒，强退距末次有效公告 12–13 秒移除，退出无残留。

### Task 5　仓库检查与证据交接

**Files**　文件表第 5 组。

**Interfaces**　汇总 Task 1–4 的命令、Expected、实测值、轮次、结论及日志相对路径。

- [x] **Step 1　执行剩余仓库检查。** Task 2 覆盖 `cargo test --workspace --locked`。根目录与桌面包均无 `test` 脚本，前端测试见 Task 4。

  ```powershell
  pnpm build
  pnpm format:check
  pnpm lint
  cargo fmt --all --check
  cargo clippy --workspace --all-targets --locked
  cargo check --locked --manifest-path crates/core/Cargo.toml
  $tree = cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
  if ($LASTEXITCODE -ne 0 -or !$tree) { throw 'Core 依赖树不可用' }
  $tree | Set-Content -Encoding UTF8 "$run/core-tree.txt"
  if ($tree -match '(?:^|\s)tauri(?:-[\w-]+)? v\d') { throw 'Core 依赖树含 Tauri 包' }
  git diff --check
  git status --short
  ```

  **Expected**　TypeScript 通过且有 `apps/desktop/dist/index.html`，格式和静态检查通过。Core 独立编译，全目标直接及间接依赖无 Tauri 或插件。复核 HEAD、起止差异和锁文件哈希。若实测期间被测源码或对应程序变化，按 Task 2 Step 2 重新构建并复验受影响组。

- [x] **Step 2　交接。** 按 T13 三条验收项列通过、失败原因或阻塞、未验证。附版本及差异、产物清单、日志目录、首败与复跑、双进程和独立取消、九条压测记录及三模式结果。单列[实机待验证清单](tasks.md#实机待验证清单)的千兆双机吞吐、Windows 防火墙提示、麒麟 V10 aarch64 的 aws-lc-rs 构建和 AES 加速、macOS 本地网络权限，均不阻塞本机验收。交用户统一审阅和调度 Grok 评测。

## 执行记录

### 环境与证据

2026-12-19 在 `feature/data-transfer-v03` 原地执行。接手时为 `dd86d96`，已包含 `f64e6bc`，工作区只有本计划未跟踪。实施期间按用户调度提交测试和本计划。原始证据留在本机，`target/t13/20261219-154809/` 为初批目录。各命令的参数、起止时间、退出码和 stdout/stderr 路径见各批次的 `commands.jsonl`。测试程序从 Cargo JSON 的库测试产物取得。路径、SHA-256、用例名称映射见 `binaries.json`，工作区用到的另一份 Debug 程序见 `workspace-*-binaries.json` 及配套清单。

初批为 Windows 11 专业版 x64，系统构建 `10.0.26300`，Intel Core i9-13900K，32 个逻辑处理器。Node.js `22.22.2`，pnpm `10.33.0`，Rust/Cargo `1.100.1`，主机目标 `x86_64-pc-windows-msvc`，WebView2 `159.0.4402.55`，Tauri 与 CLI `2.13.1`。`pnpm install --frozen-lockfile` 和 `cargo fetch --locked --target x86_64-pc-windows-msvc` 均退出 0，见 `pnpm-install-locked.log`、`cargo-fetch-locked.log` 和 `tauri-info.log`。

| 锁文件 | 初始 SHA-256 |
| --- | --- |
| `Cargo.lock` | `fa707cc98c04c8cbf8af4df3c9fc20c6f51971c66c3ae48e4487da70cd35dbe5` |
| `pnpm-lock.yaml` | `fad6aec6de212adaac838881ba5f26914f41ae37c6af629904f8e10b6bd165ba` |

### 三笔并发与双进程证据

- `cancel_one_of_three` 的错误 ID 注入使用 Y，单例在首个终态 UUID 断言退出 101。恢复 X 后，分别由发送方和接收方取消，X 两端均为对应角色的用户取消，短写 2 字节、丢弃一次、发布 0 字节。反向 Z 先独立完成，同向 Y 后完成，均各发布 3 字节。两端额度恢复至 `(16, 8)`，关闭后收尽事件。见初批 `cancel-red-wrong-id.stderr.log`、`cancel-green.log`、`cancel-task-done.log`。
- T08 的证据校验先因缺父端标记退出 1，新增日志后通过。父子沿用当前测试程序和独立身份目录，仅从发现快照及候选取得目标。子端验证单一请求、显式接受、逐字节一致和接收端完成，父端验证发送端完成及子进程退出成功，然后输出唯一的 `T08_OK <UUID> 65539`、父子 PID、UDP 端口和两端 TCP 地址。回退地址为 `127.0.0.1`，父端占用 `45679`。见初批 `t08-evidence-red.stderr.log`、`t08-cargo-green.log` 和 `transfer_process-discovered_roundtrip-*.log`。

### 初批发现首败与复跑

计划的三次工作区默认并发执行中，第 2 次 `discovers_in_all_start_orders` 失败（1/3）；同一工作区 Core 程序精确单跑通过，原组合追加复跑再次失败（2/4）。固定 Debug 的串行全量与回环全组分别为 166 和 13 项通过，五轮精确复跑中的启动顺序用例仍失败 1 次。两类换网及双进程各 5/5，初批未复现历史上的换网 `os error 997`。四个心跳取消精确运行均通过（Debug 与 Release 分别执行发送方、接收方）。

每次 `FOUND` 超时都在同时启动场景通过后发生。四次原组合中，同时、A 先、B 先实际失败数依次为 0/4、2/4、0/2；五次串行精确复跑依次为 0/5、1/5、0/4，A 先失败的轮次尚未进入 B 先。由用例步骤可确认 A 先启动场景的双方首包、实例身份和双方 `RUNNING` 已核对，超时来自 `PeerProcess::wait_for` 的 `recv_timeout`（`loopback_tests.rs:163`），尚未取得缺失方向在该轮的 UDP 收包明细。首败子 PID 60848，原组合复跑 59992，串行精确复跑 57196。初始夹具在这一断言前只输出 PID，未记录该轮端口。编译进程前后快照均为空，时限沿用 2 秒首包、5 秒发现。该阻塞由用户调度原 T02 线程处理。

| 证据 | 初批文件 |
| --- | --- |
| 首败与原组合复跑 | `workspace-2.log`、`workspace-found-original-repeat.log`、`workspace-*-process-*.log` |
| 同一程序精确单跑 | `workspace-2-found-exact.log` |
| 串行全量、回环全组与精确复跑 | `core-serial.log`、`loopback-group.log`、`discovers_in_all_start_orders-*.log`、首轮 `.stderr.log` |
| 心跳中发送方与接收方取消 | `{debug,release}-{sender,receiver}_cancel_during_heartbeat.log` |
| 初批九进程压测 | `before-t02-release-compare.log` 与 `before-t02-release-compare-verified.json` |

初批压测九个独立子进程均校验全部字节，趋势为 `Stable`。64、256、1024 MiB 吞吐中位数依次为 390.202、599.976、764.625 MiB/s，峰值工作集中位依次为 8,744,960、8,785,920、8,765,440 字节。`backpressure_and_reverse_cancel` 与 `one_frame_ahead` 精确单跑均通过。初批结果保留供修复后对照。

### 单笔缓冲核对

| 缓冲 | 满块时的依据 |
| --- | --- |
| 发送读源 | `ItemSource` 固定 65,536 字节，按剩余长度裁切。短写阻塞并反向取消时只读 65,536 字节。 |
| 待写帧 | `PendingFrame::data` 为长度前缀 4 字节、类型 1 字节、条目索引 4 字节和负载，满块 65,545 字节。 |
| 接收当前帧 | `FrameReader` 的帧体满块 65,541 字节，长度另占 4 字节。会话持当前帧等待落地。 |
| 前读 | `drive_receiver` 至多保留一份后续帧（同样满块 65,541 字节帧体），有暂存帧就暂停读取。现有用例为 `one_frame_ahead`，两帧共消耗 22 个线上字节、当前只落地 2 字节，第三帧未读。 |
| TLS | 使用 rustls 0.23.49 默认限额，普通接收明文队列 16 KiB，待发 TLS 与待发明文队列各 64 KiB。密文分帧器普通记录上限 18,437 字节，拼接握手消息上限 65,535 字节。 |

协议允许的单帧体上限为 1 MiB。条目清单及回执队列受清单大小约束。条目数固定时，增加单条载荷只增加分块循环次数。压测使用逐块生成和逐字节校验，进程峰值取每个独立子进程的 `PeakWorkingSetSize`，包含双端、Tokio、TLS、夹具和分配器。

### T02 回修后的 Core 复验

原 T02 线程提交 `89ae101`。其诊断定位到 Windows 的 `recv_from` 在心跳到包与读取超时重叠时可能已取走报文却返回 10060。Windows 接收路径先以 `MSG_PEEK` 等待可读，再由该套接字的唯一读者取包。原时限维持。T13 以 `89ae101` 为本轮被测源码基线，在 `target/t13/20261219-160830/` 重新从 Cargo JSON 取产物并记录配置、用例清单及哈希。

| 程序 | SHA-256 |
| --- | --- |
| Debug Core | `91db127ee5797f1a723b780d08300229e5b8ead5e39a8299d034da82258c0009` |
| Release Core | `d5da5a5621b0e0cc43c31bad55712491eb6ceecc4b4651dd830f1f69bc70cd9d` |
| 工作区 Core | `a6572337940e0aa310904d0d4dea02c1b89810cc70a8dae50b82fcb3f4e235bb` |
| 工作区桌面 Rust 单测 | `970f8b0d5cb49b4aec351f8a85abf72fed548618606c34199e36971088b9362e` |

两种独立构建与工作区 Core 的清单均为 171 项，常规项 167，忽略项只有 `peer_child`、`receiver_child`、`sample_child` 和 `compare`。代表用例逐名映射见本批 `binaries.json`。工作区默认并发三轮均为桌面 7 通过、Core 167 通过、0 失败。固定 Debug 串行全量为 167 通过，回环全组为 14 通过、2 个受父进程启动的忽略项。见 `workspace-{1,2,3}.log`、`core-serial.log` 与 `loopback-group.log`。

完成台账的额外工作区默认并发复核同样为桌面 7 通过、Core 167 通过、0 失败，见 `task-2-done.log`。

五轮四组精确运行共 20 次全部通过。下表为双方 `RUNNING` 后观察到 `FOUND` 的毫秒数，列内顺序为 A←B / B←A。首包均满足用例内的 2 秒上限。单轮日志见 `discovers_in_all_start_orders-*.log`。

| 轮次 | 同时 | A 先 | B 先 |
| --- | ---: | ---: | ---: |
| 1 | 0 / 0 | 0 / 3,011 | 3,004 / 0 |
| 2 | 0 / 0 | 0 / 3,012 | 3,002 / 0 |
| 3 | 0 / 0 | 0 / 3,009 | 3,010 / 0 |
| 4 | 0 / 0 | 0 / 3,003 | 3,007 / 0 |
| 5 | 0 / 0 | 0 / 3,012 | 3,013 / 0 |

两种换网用例各 0/5 失败。重建新网首包 191.1924–203.1922 ms，旧网公告与下线均为 0；故障清除后可重试，首包 0.2803–0.3704 ms。未复现历史 `os error 997`。见 `recover_network_replaces_socket_without_goodbye-*.log` 和 `recover_network_keeps_failure_retriable-*.log`。

T08 五轮各有唯一同 UUID 的子进程实收标记，65,539 字节均一致。第一轮父 PID 52356、子 PID 60432、UDP 59654、父 TCP 45679、子 `127.0.0.1:52447`。见 `transfer_process-discovered_roundtrip-*.log`。T02 新增 `datagrams_survive_receive_timeout_boundary` 在 Debug 与 Release 单跑通过，见 `t02-datagrams-{debug,release}.log`。两方向心跳取消在两个配置各精确通过一次，见 `{debug,release}-{sender,receiver}_cancel_during_heartbeat.log`。独立取消双角色再跑通过，见 `cancel-after-t02.log`。

### 修复后 Release 压测

固定 Release 程序运行一个 `compare` 父测试，退出 0。九个不同 PID 依计划轮换档位。接受之前开始计时，到收发两端中较晚的完成回调为止。独立用 `verified × 10⁹ / elapsed_ns / 1,048,576` 复算吞吐，核对两端事件数与最小间隔。下表进度列为「次数 / 最小间隔 ns」，只有一次时对应原始 `null`。完整数字见 `release-compare.log` 和 `release-compare-verified.json`。

| 轮 | PID | 字节（发送 / 校验） | 块 | 耗时 ns | MiB/s | 发送进度 | 接收进度 | 峰值字节 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 59636 | 67,108,864 / 67,108,864 | 1,024 | 143,550,500 | 445.836 | 1 / — | 1 / — | 8,720,384 |
| 1 | 63776 | 268,435,456 / 268,435,456 | 4,096 | 413,295,000 | 619.412 | 2 / 250,014,900 | 2 / 250,012,900 | 8,826,880 |
| 1 | 64736 | 1,073,741,824 / 1,073,741,824 | 16,384 | 1,315,857,600 | 778.200 | 6 / 250,008,300 | 6 / 250,009,300 | 8,802,304 |
| 2 | 58592 | 268,435,456 / 268,435,456 | 4,096 | 394,719,500 | 648.562 | 2 / 250,191,600 | 2 / 250,269,500 | 8,802,304 |
| 2 | 65688 | 1,073,741,824 / 1,073,741,824 | 16,384 | 1,348,530,600 | 759.345 | 6 / 250,001,100 | 6 / 250,006,400 | 8,863,744 |
| 2 | 60536 | 67,108,864 / 67,108,864 | 1,024 | 147,445,000 | 434.060 | 1 / — | 1 / — | 8,814,592 |
| 3 | 61176 | 1,073,741,824 / 1,073,741,824 | 16,384 | 1,308,584,600 | 782.525 | 6 / 250,006,800 | 6 / 250,012,700 | 8,830,976 |
| 3 | 60028 | 67,108,864 / 67,108,864 | 1,024 | 139,013,800 | 460.386 | 1 / — | 1 / — | 8,818,688 |
| 3 | 15228 | 268,435,456 / 268,435,456 | 4,096 | 432,940,700 | 591.305 | 2 / 250,036,200 | 2 / 250,109,200 | 8,830,976 |

| 档位 | 吞吐中位数 MiB/s | 峰值最小 / 中位 / 最大（字节） | T12 吞吐中位数 MiB/s | T12 峰值最小 / 中位 / 最大（字节） |
| ---: | ---: | ---: | ---: | ---: |
| 64 MiB | 445.836 | 8,720,384 / 8,814,592 / 8,818,688 | 450.085 | 8,830,976 / 8,863,744 / 8,900,608 |
| 256 MiB | 619.412 | 8,802,304 / 8,826,880 / 8,830,976 | 647.163 | 8,867,840 / 8,908,800 / 8,912,896 |
| 1 GiB | 778.200 | 8,802,304 / 8,830,976 / 8,863,744 | 776.573 | 8,843,264 / 8,896,512 / 8,896,512 |

三档峰值极差为 98,304、28,672、61,440 字节，极差中位数为 61,440 字节。后两档峰值中位数的较大值 8,830,976 字节在首档中位数加波动估计值 8,876,032 字节以内。按 T12 规则判定为 `Stable`。两端进度均未逐块报告，相邻报告间隔均至少 250 ms。现有两项背压用例均单例通过，见 `backpressure_and_reverse_cancel.log`、`one_frame_ahead.log`。

### Windows 桌面验收

保留的旧夹具直启 Debug 后通过 T07，T13 证据检查因缺少双实例标记退出 1。新夹具的 Debug 精确复跑通过，C0、C1 均由真实桌面进程启动，两次共用 C 的临时身份目录。两次 C 主动退出后 A 清空，原生监听扫描均为空，同一规则在 WebView2 的 PID 上能检出对应回环 CDP 端口。见本批 `desktop-red.log`、`desktop-evidence-red.stderr.log`、`desktop-green-targeted-debug-exe.log`。

同步验收沿用同身份过滤、同名按完整 ID 选择、刷新单订阅及延迟响应保护。连续 12,002.981 ms 的稳定心跳窗口内，原生派发查找、窗口派发、应用回调与快照请求增量全部为 0。另在发现页注入一次快照读取 IPC 错误，页面显示可读错误，撤销注入并重载后恢复发现。v0.1.0 初版设计中的版本展示页已由发现页接替，现有三种启动方式直接从 WebView2 调用 `core_version`，并以 Cargo 工作区版本核对结果。见 `desktop-main-sync.log`。

`network`、`bind`、`send` 三种故障都经显式重试恢复，双向发现较慢方向依次为 2,878.2、2,905.9、2,976.1 ms，见 `desktop-main-retry.log`。三轮恢复入口均退出 0，验证了换网清表、重连、唤醒、手动重试和重复恢复时的线程及 UDP 端点数量。三轮换网首包分别为 1,129.6、1,123.2、916.9 ms（含 Windows 网络监视器的采样时间），较慢方向的重新发现分别耗时 2,933.2、2,932.8、2,947.5 ms。见 `desktop-main-recovery-{1,2,3}.log`，这三轮没有出现 `FOUND` 超时或 `os error 997`。

正式 Debug 组首轮在 B1 强退后以 13,012.6919 ms 观察到空表，原断言退出 1。Node 发出 CDP 查询时已过去 13,011.7199 ms，查询耗时 0.972 ms，轮询间隔为 35 ms。首败 PID 为 A 58148、B1 61464，共用 UDP 端口及最终公告在原始日志中，退出时无残留。用同一桌面和 Core 程序、保留旧断言精确单跑，WebView2 的 DOM 更新区间为 12,875.0137–12,875.8167 ms，Node 轮询实测 12,889.5950 ms，两者相隔 13.78–14.58 ms。首败缺少页面时钟，无法回算该次实际移除时刻。见 `desktop-main-debug-exe.log`、`desktop-main-debug-exe.stderr.log` 和 `b1-original-repeat-debug-exe.log`。

最终夹具保留轮询值与空表检查，用 WebView2 的 `MutationObserver` 记录两处设备项清空时刻。用 CDP 请求和响应的两端时刻换算出该事件在 Node 单调时钟中的区间，要求区间整体处于最后有效公告后的 12–13 秒。三种启动均用此规则复跑。

| 启动方式 | A PID | UDP / 回环 CDP 端口 | A 就绪 ms | B0 正常下线至空表 ms | B1 强退后空表区间 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Debug 直启 | 67876 | 53797 / 52183 | 1,563.9 | 30.6 | 12,787.1–12,787.9 |
| `pnpm tauri dev` | 10076 | 57208 / 33585 | 2,755.5 | 46.9 | 12,944.1–12,944.9 |
| Release 直启 | 69920 | 60789 / 37277 | 1,466.2 | 33.0 | 12,858.7–12,859.5 |

| 启动方式 | B0 双向 ms | B1 双向 ms | B2 双向 ms | C0 双向 ms | C1 双向 ms | C 重启前后名称 |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Debug 直启 | 37.4 / 83.6 | 46.3 / 802.7 | 47.6 / 2,900.8 | 0.6 / 1,342.2 | 0.7 / 370.6 | Windows · SIRH |
| `pnpm tauri dev` | 49.9 / 18.6 | 45.9 / 942.4 | 46.0 / 2,941.1 | 0.6 / 1,346.8 | 0.7 / 271.2 | Windows · QZVK |
| Release 直启 | 44.4 / 135.6 | 46.0 / 871.1 | 44.1 / 2,910.3 | 0.7 / 1,386.7 | 0.8 / 318.6 | Windows · V2V2 |

双向计时先列 A 发现对端，再列对端发现 A。每种方式的 A 与 C 均显示唯一侧栏行和图钉，快照中的完整对端 ID 与实包一致。C 首次和重启后保留完整设备 ID 与名称，新实例 UUID 已核对。六次 C 启动就绪耗时 713.9–772.1 ms。A/C 公告省略 `transferPort`，其原生 PID 扫描不到 IPv4 TCP 监听。WebView2 PID 上能查到对应动态回环 CDP 端口。三轮窗口实际调用 `core_version` 均为 `0.1.0`。各轮正常或强退按既有断言退出。C 退出后 CDP 和 UDP 端点归零，A 恢复空表再重启。最终所有自有进程、端点和临时 profile 均清理。完整实例身份、时钟、快照、进程树和端口见 `desktop-final-debug-debug-exe.log`、`desktop-final-dev.log` 与 `desktop-final-release.log` 的 `T13 desktop pair`、`T07 fixture cleanup` 和原有成功标记。

Debug 直启使用 `target/debug/local-first.exe`，两个开发方式均加载 `http://127.0.0.1:1420/`。直启的专用 Vite 返回 HTTP 200，测试结束后释放 1420；dev 的 Vite 归属启动器进程树，退出同样释放 1420。Release 从 `http://tauri.localhost/` 加载，启动前、就绪和退出后 1420 的监听计数均为 0。`pnpm tauri build --no-bundle` 于 16:23:00 开始，产物 `target/release/local-first.exe` 写入于 16:23:22.142（UTC+08:00），SHA-256 为 `596caf82adc9bc8de9d99c865fdf092b5a77f93016136543a43c485870f89cdb`，复跑前后相同。Debug 与 dev 产物 SHA-256 均为 `b9a3055cf52a9e80478077a925c1b0ef27ab6eb35bc6db9883e2e936cb2ed258`。见 `desktop-release-build.{log,stderr.log,json}`、`desktop-release-build-exe.json`、三模式的 `*-binary-{before,after}.json` 及 TCP 1420 检查日志。

桌面夹具提交后额外直启 Release 一次，生命周期及清理均通过，见 `task-4-done.log`。

### 仓库检查与交接结论

`pnpm build` 的 TypeScript 检查和 Vite 构建均通过，生成 `apps/desktop/dist/index.html`。根目录与桌面包均未定义独立的 `test` 命令，前端用例由桌面夹具运行。前端格式、前端静态检查、Rust 格式、Clippy、Core 独立检查及全目标依赖树命令均退出 0。依赖树无 Tauri 及其插件。Clippy 报告 `discovery/peers.rs:208`、`:262` 两条已有的 `cloned_ref_to_slice_refs` 提示。见本批 `repo-{frontend-build,frontend-format,frontend-lint,rustfmt,clippy,core-check,core-tree}.log`、`repo-clippy.stderr.log` 与 `repo-summary.json`。两份锁文件最终哈希与初始值相同，`git diff --check` 和任务表差异检查均退出 0。

| T13 验收项 | Windows 本机结果 |
| --- | --- |
| 身份、分帧、会话、双进程、并发独立取消与大流量 | 通过。含 Debug/Release 的心跳中双方取消精确回归，九次压测全量字节一致，内存趋势 `Stable`。 |
| Core 发现回环及桌面同步、重试、恢复、上下线 | 通过。初批 `FOUND` 阻塞由 T02 原线程回修，原组合和五轮精确用例复验通过。三种桌面启动均双向发现且身份重启后稳定，原生进程未监听 IPv4 TCP。Debug 轮询首败及复跑的 DOM 测时证据已保留。 |
| 构建、测试、格式、静态检查和 Core 独立性 | 通过。Clippy 有两条非阻塞既有提示。 |

本机范围外的四项验证见[实机待验证清单](tasks.md#实机待验证清单)。T13 本地提交覆盖并发取消测试、T08 父端证据、桌面夹具和本计划。台账和审阅包在 `.superpowers/sdd/t13-plan/`。

### Grok 独立复验

2026-12-19，Grok 4.7 在 Windows 11 x64 对 `87a0991` 完成独立复验，T13 三项均通过。原始日志位于验收机的 `%TEMP%\t13-grok-review\`。本轮未出现失败。两处阻塞均由各自的原 Codex 实现会话修复。

| 检查 | 独立复验结果 |
| --- | --- |
| 工作区和 Core | 默认并发三轮，每轮 Core 167 项、桌面 7 项通过。Core 串行 167 项通过。常规运行标记忽略的 4 个入口分别由父测试或专项压测调用 |
| T12 初审失败与回修 | `50c39a0` 进度和内存均通过，但 5 秒心跳边界取消可使对端误报 Windows 10053。`f64e6bc` 修复后，原实现会话用 Grok 的停钟及真实时钟探针复测 45 次全过。终审在 Debug 和 Release 各自执行了双向停钟回归 |
| 发现回修与跨进程 | `89ae101` 修复后，两个配置的超时收包及启动顺序回归均通过。启动顺序、换网重建、换网重试、跨进程传输各 5 轮全过。取消一笔不影响其余两笔 |
| 回环大流量 | 三档九轮均逐字节通过。1 GiB 吞吐中位数 761.612 MiB/s。64、256、1024 MiB 对应进程工作集峰值中位数 8,863,744、8,851,456、8,855,552 字节，趋势为 `Stable` |
| 桌面发现 | 同步、重试、三轮恢复均通过。Debug 直启、dev、Release 直启的双实例互见、重启与监听检查通过。强退后 DOM 移除区间依次为 12,909.43–12,910.21、12,755.65–12,756.46、12,894.64–12,895.41 ms，均在原 12–13 秒内 |
| 仓库检查 | 前端构建、格式、静态检查、Rust 格式及 Clippy 均退出 0。Core 独立编译通过，全目标依赖树无 Tauri。使用已安装依赖，未从全新克隆复验安装 |

### 各项评审的非阻塞问题

- **设备发现**　旧实例公告若在新实例上线后才到达，随后又收到对应旧下线，设备行可能短暂消失并丢失选中状态。下一次有效心跳可恢复设备行。单独迟到的旧下线已有保护。早期换网曾出现 Windows 997，后续未复现，无法确认与收包超时同源。
- **取消和断线**　慢写时最多前读一帧，队列里更靠后的取消或断线可能延后才被识别。多条目请求中，尚未辨明下一帧类型前，已写完的当前项可能先发布。首帧未刷完、对方停读卡在半帧、清理预算耗尽或直接丢弃服务时，对端可能只观察到断线。超时拒绝也可能因心跳仅写出半帧而无法送达。
- **代码与覆盖**　`discovery/peers.rs` 第 208、262 行测试保留两条 `cloned_ref_to_slice_refs` 提示。`Platform` 的 Serde 实现仍位于发现协议模块。限额饱和时新出站请求的排队时间未单测。`busy` 由真实报文测试覆盖，三笔并发通过终态与内容核对回执，另有独立用例直接检查回执帧。
- **文档和证据**　历史规格保留旧版协议和设计时状态。T02 计划中部分成功标记省略脚本前缀，发现说明的性能数字为当时样本。README 的限额数值由链接指向规格。T11 台账自动摘要取到了空的文档测试，原始日志为 Core 152 项通过。早期 Debug 的 13,012.69 ms 轮询结果缺少 DOM 时间戳，详见上方首败记录。
