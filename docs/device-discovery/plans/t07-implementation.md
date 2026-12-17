# T07 Windows 本机验收实施计划

> **执行者** 由 Orca 协调者交给新的 Codex 线程，使用 `superpowers:executing-plans` 逐步执行，并以 `- [ ]` 跟踪结果。

**Goal** 在同一台 Windows 电脑上，用开发版和独立 Release 桌面窗口分别与 Core 对端完成真实组播发现、刷新、离线和重新上线验收，记录交付检查与实测结果。

**Architecture** 将 T03 的退出和重启流程接入 T04–T06 已有的 WebView2 夹具。A 运行桌面应用，B 运行现有 Core 测试程序，Node 在同一进程内记录真实 UDP 报文、A 页面与 B 输出的观察时刻。执行结束后将两轮实测结果与上游验收证据写入过程记录。

**Tech Stack** Windows x64、MSVC、Rust 2024、Tauri 2、React、Vite、WebView2 CDP、Node.js 22、pnpm 10.33.0。

**Spec** [T07 清单](tasks.md#t07-windows-本机验收) · [在线判定](../specs/design.md#在线判定) · [Windows 本机验收](../specs/design.md#windows-本机验收) · [初版范围与 Windows 工具链](../../init_design.md#windows-验收)

## Global Constraints

- 在 `E:/workspace/voidxing/coding/local-first` 的 `feature/device-discovery` 分支执行。命令从仓库根目录用 PowerShell 运行，需要 Bash 时用 `C:/Program Files/Git/bin/bash.exe`。由协调者维护 `tasks.md` 的验收状态。
- 两个独立 PID 共享本轮临时 UDP 端口，经 `127.0.0.1`、组播组 `239.255.42.99` 和启用回送的 IPv4 套接字收发，TTL 为 `1`。公告和下线通知沿用 v1 格式与 `256` 字节上限。监听就绪后立即发公告，此后每 `3` 秒一次。
- 从两端都就绪起分别记录 A、B 发现对端的时间，目标各 `≤ 5_000 ms`。正常退出尽力发送一次 `goodbye`，收到后立即移除。失联每 `1` 秒检查，从最后有效公告满 `12` 秒判定，移除目标 `≤ 13` 秒。
- 验收使用现有生产入口和配置，改动限于测试夹具与文档。Core 的所有目标依赖树须独立于 Tauri。真实局域网、真实网络变化、Windows 与 macOS、Windows 与麒麟 V10 四项按原清单跟踪。[实机待验证清单](tasks.md#实机待验证清单)

## Review Focus

- 磁盘存在旧 Release 文件时仍执行本轮 Tauri 构建。以构建报告、启动进程路径、WebView 来源及 1420 监听检查共同确认 Release 来源，见 Step 7–8。
- CDP 初连可能看到 `about:blank`。等待真实来源的健康页面，并区分开发版 StrictMode 与 Release 的订阅次数，见 Step 3–4。
- 两端共用地址和端口，重复公告不能冒充新对端。每轮以 B 的 `WAITING` UUID 匹配实包，并以原 PID、同一文档和精确快照核对退出后的两次发现，见 Step 4。
- Windows 强制终止跳过进程内清理。等待新公告后再终止，核对 `goodbye` 计数为零，并以实际最后一包计算移除耗时，见 Step 4。
- 端口被占用、启动超时或中途断言失败时，按启动句柄、PID、路径和创建时间确认进程归属，回收本轮资源并保存失败证据，见 Step 3、6、8。

---

## 文件与基线

| 路径 | 职责 |
| --- | --- |
| `apps/desktop/tests/discovery-sync.mjs` | 修改现有夹具，接入开发版、Release 的同一生命周期用例，沿用默认、`--retry` 和 `--recovery` 入口。 |
| `crates/core/src/discovery/loopback_tests.rs` | 复用现有 `peer_child`、`discovers_in_all_start_orders` 和 `stop_sends_one_goodbye_and_releases_socket`。 |
| `apps/desktop/src-tauri/src/discovery.rs`、`apps/desktop/src-tauri/tauri.conf.json`、`apps/desktop/src/discovery.ts`、`apps/desktop/src/device-list.tsx` | 核对回环配置、真实窗口来源、IPC、DOM 事件和设备行。 |
| `docs/device-discovery/plans/windows-acceptance.md` | 创建本次 Windows 过程记录，集中保存命令、环境、计时和证据。 |
| `README.md`、`docs/device-discovery/specs/design.md` | 更新已有 Windows 验收入口与实现状态，链接本地实测结论和实机清单。 |

实现基线 `f3dc68e` 已记录 T06 验收。T03 的 `.superpowers/sdd/t03-implementation/gui-acceptance.mjs` 与 `gui-acceptance.log` 提供正常关闭、强制终止及随后重启的流程。其旧窗口事件监听使用原生事件插件，本项沿用现行 `discovery-changed` DOM 事件探针。T04–T06 的原始日志在 `.superpowers/sdd/` 同名任务目录。[T03](t03-implementation.md) · [T04](t04-implementation.md) · [T05](t05-implementation.md) · [T06](t06-implementation.md)

### Task 1 交付检查与两种 Windows 构建的设备生命周期验收

**Files**

- 修改及测试 `apps/desktop/tests/discovery-sync.mjs`，继续运行 Core 和桌面现有测试。
- 创建 `docs/device-discovery/plans/windows-acceptance.md`，更新 `README.md` 和 `docs/device-discovery/specs/design.md`。

**Interfaces**

- 复用 `DiscoveryConfig::loopback(port: u16) -> DiscoveryConfig`、`DiscoveryService::snapshot(&self) -> DiscoverySnapshot`、`DiscoveryService::stop(&mut self)`。A 和 B 设置 `LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT`，清除 `LOCAL_FIRST_DISCOVERY_FAULT_DIR`、`LOCAL_FIRST_DISCOVERY_NETWORK_STATE_FILE`。
- 复用 `discovery_snapshot` 的 `{ sequence, localName, status, peers }` 与 `discovery-changed` 的完整 `detail`。设备为 `{ instanceId, displayName, platform }`，健康状态为 `{ kind: "running" }`。B 以 `--exact discovery::loopback_tests::peer_child --ignored --nocapture` 启动，标准输出前缀为 `DISCOVERY_TEST `，沿用 `WAITING <UUID>`、`GO`、`RUNNING <unix_ms>`、`FOUND <unix_ms> <snapshot-json>`、`SNAPSHOT` 和 `STOP`。
- 新入口为 `node apps/desktop/tests/discovery-sync.mjs <Core 测试程序> --acceptance <dev|release|debug-exe>`。`dev` 启动 `pnpm tauri dev`，`release` 直接运行 `target/release/local-first.exe`，`debug-exe` 供正常 CLI 遇到启动环境限制时使用既有 Vite 和 Debug 直启。生命周期函数为 `async function assertOfflineLifecycle(fixture, variant) -> Promise<void>`，夹具沿用 `{ app, peer, cdp, port, debugPort, packets, goodbyes, instanceId }`，增加原生窗口 `desktopPid: number` 和用于同端口启动替换对端的 `startPeer: () => ReturnType<typeof launchPeer>`。

- [ ] **Step 1** 准备锁定工具链、独立对端和验收日志目录

  记录 `git rev-parse HEAD`、`Get-CimInstance Win32_OperatingSystem | Select-Object Caption,Version,BuildNumber,OSArchitecture`、`node --version`、`pnpm --version`、`rustc -Vv`、`cargo -V`、`rustup show active-toolchain` 和 `pnpm tauri info`。补记本机实际的 MSVC、Windows SDK 与 WebView2 版本。安装和对端构建命令预期退出 `0`，取本次唯一的测试产物。

  ```powershell
  $t07Logs = '.superpowers/sdd/t07-implementation'
  New-Item -ItemType Directory -Path $t07Logs -Force | Out-Null
  pnpm install --frozen-lockfile
  if ($LASTEXITCODE -ne 0) { throw '安装锁定前端依赖失败' }
  cargo fetch --locked --target x86_64-pc-windows-msvc
  if ($LASTEXITCODE -ne 0) { throw '获取锁定 Rust 依赖失败' }
  $t07Artifacts = cargo test -p local-first-core --locked --lib --no-run --message-format=json
  if ($LASTEXITCODE -ne 0) { throw 'Core 测试程序构建失败' }
  $t07Peer = @($t07Artifacts | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable
  } | Select-Object -ExpandProperty executable)
  if ($t07Peer.Count -ne 1 -or -not (Test-Path -LiteralPath $t07Peer[0] -PathType Leaf)) { throw 'Core 测试程序路径不唯一或不存在' }
  $t07Peer[0] | Set-Content -LiteralPath "$t07Logs/peer-exe.txt" -Encoding UTF8
  ```

- [ ] **Step 2** 运行失败验收用例，确认现有夹具缺少 T07 入口

  用两个命令检查进程退出 `0` 且分别打印 `T07 Windows offline lifecycle passed (dev)`、`T07 Windows offline lifecycle passed (release)`。在基线执行会在参数校验处退出 `1`，输出当前只接受 `[--retry|--recovery]` 的 usage，两个成功标记都缺失。保存 RED 日志和各自的原始退出码，随后用同一命令执行 GREEN。

  ```powershell
  node apps/desktop/tests/discovery-sync.mjs $t07Peer[0] --acceptance dev 2>&1 |
    Tee-Object -FilePath "$t07Logs/acceptance-dev-red.log"
  $t07DevRed = $LASTEXITCODE
  node apps/desktop/tests/discovery-sync.mjs $t07Peer[0] --acceptance release 2>&1 |
    Tee-Object -FilePath "$t07Logs/acceptance-release-red.log"
  $t07ReleaseRed = $LASTEXITCODE
  if ($t07DevRed -ne 1 -or $t07ReleaseRed -ne 1) { throw '基线未在约定的入口断言失败' }
  foreach ($t07RedLog in @('acceptance-dev-red.log', 'acceptance-release-red.log')) {
    if (-not (Select-String -LiteralPath "$t07Logs/$t07RedLog" -SimpleMatch '[--retry|--recovery]' -Quiet)) {
      throw "缺少基线参数断言 $t07RedLog"
    }
  }
  ```

- [ ] **Step 3** 接入两种真实 Windows 启动方式

  在 `main()` 校验参数与所需可执行文件后调用 `withDiscoveryFixture(peerExe, verify, { acceptance: variant })`，成功退出前打印对应标记。给 `launchDesktop(profile, debugPort, discoveryEnv = {}, variant = "debug-exe")` 增加启动分支。`dev` 通过本轮持有的 `cmd.exe /d /s /c "pnpm tauri dev"` 启动，传入原有回环及 WebView2 环境，在本轮子进程树中按 `target/debug/local-first.exe` 的实际路径找到 A。编译和启动 A 的等待上限为 `300_000 ms`，超时或进程退出时保留启动日志。`release` 直接启动本轮生成的 `target/release/local-first.exe`。默认、`--retry`、`--recovery` 通过既有命令运行。

  A 使用独立的 WebView2 profile 和临时 CDP 端口。沿用 `attach`、`readUi`、`assertDesktopAndLoopback`，等待健康 DOM 和正确 `location.origin`。开发版应为 `http://127.0.0.1:1420`，Release 应为 `http://tauri.localhost`。窗口标题为 `Local First`，CDP 只监听 `127.0.0.1`。在 `dev` 和 `release` 启动前检查 TCP 1420 的监听数为 `0`。开发版就绪时确认 Vite 监听归属本轮进程树，Release 就绪时复查监听数仍为 `0`。启动和退出日志保存实际路径、PID、WebView 地址与监听情况。

  `withDiscoveryFixture` 通过一个集合持有本轮创建的全部 B，备用 B 继续使用同一 UDP 端口。沿用 `stopProcess`、`closeSocket`、`removeProfile` 的有界回收。先关闭本轮 A 的窗口，对 `pnpm tauri dev` 核对并回收仍存活的本轮 Vite 和命令子进程。按 PID、路径、启动时间或持有的子进程句柄确认归属，再执行针对该进程的终止。日志记录回收结果。端口被外部进程占用时报告其监听 PID，本轮只回收自己创建的进程和临时目录。

- [ ] **Step 4** 实现 `assertOfflineLifecycle` 的真实报文、页面与计时断言

  将 UDP 观察套接字在启动 A 前绑定并加入组播。复用 `recordAnnouncements`、`peerFound`、`peerSnapshot`、`rendered` 和 `installProbe(false)`。按来源 `127.0.0.1:<本轮端口>`、v1 类型、长度和 UUID 匹配报文。UDP 接收回调、B 标准输出读到完整行的回调和 A 首次符合条件的 CDP DOM 响应均取同一 Node 进程的 `performance.now()`。两轮分别保留原始时刻、CDP 轮询间隔与命中样本的请求耗时。B 输出的墙钟与 WebView 的 `timeOrigin` 分别用于诊断及区分文档。

  **初始与双向发现。** A 就绪先用 `assertHealthyEmpty` 核对健康空表，断言本机 UDP 公告、快照本机名和页面本机名一致，平台为 `Windows`。对 B0、B1、B2，在 `WAITING` 后启动 A 的单行 DOM 观察，再发 `GO`，独立取 B 的 `FOUND` 与该 UUID 的实际公告。A 从首包和健康页面均已观察到起算就绪，B 以首个 `RUNNING` 的观察点为准。两端就绪时刻的较大值为 `readyAt`，每个方向计 `Math.max(0, foundAt - readyAt)` 并保留原始差值。按各自 PID 和本轮 UDP 端口核对 A 与 B 的端点数各为 `1`。每轮使用有效实包中的 `aDevice`、`bDevice` 记录并断言以下结果。

  ```javascript
  assert.notEqual(bPid, aPid);
  assert.notEqual(bDevice.instanceId, aDevice.instanceId);
  assert.deepEqual(aSnapshot.status, { kind: "running" });
  assert.deepEqual(bSnapshot.status, { kind: "running" });
  assert.deepEqual(aSnapshot.peers, [bDevice]);
  assert.deepEqual(bFound.snapshot, bSnapshot);
  assert.deepEqual(bSnapshot.peers, [aDevice]);
  assert.equal(aPage.name, aDevice.displayName);
  assert.equal(bSnapshot.localName, bDevice.displayName);
  assert.equal(aDevice.platform, "Windows");
  assert.equal(bDevice.platform, "Windows");
  assert.equal(aPage.status, "运行中");
  assert.equal(aPage.alertVisible, false);
  assert.deepEqual(aPage.rows, uiRows([bDevice]));
  assert.equal(aPage.count, "在线设备（1）");
  assert.ok(aMs >= 0 && aMs <= 5000);
  assert.ok(bMs >= 0 && bMs <= 5000);
  ```

  **刷新。** B0 在线时通过 `Page.addScriptToEvaluateOnNewDocument` 和 `reload(cdp, oldTimeOrigin)` 安装探针并刷新。断言 A 的 PID、UDP 端点、本机名和 B0 快照保持一致，`timeOrigin` 改变，页面设备行、名称、平台、在线文字和计数仍与刷新前相同。通过 `requestsFor(probe, "snapshot")` 验证启动读取恰为 `1` 且结果等于刷新前快照，`listen`、`unlisten`、当前文档的 `appCallbacks` 初始各 `0`，活跃 DOM 监听恰为 `1`。开发版记录 `add/remove/add`，Release 记录 `add`，订阅建立时刻在快照读取之前。

  **正常退出及 B1 重新加入。** 确认刷新后 B0 在线，启动清表观察并向该子进程发 `STOP`，要求退出码 `0`、终止信号为 `null`。取该 UUID 的唯一有效 `goodbye`，以 `aEmptyAt - goodbyeAt` 得出原始耗时，沿用 T03 的 `≤ 1_000 ms` 观察上界。两个回调若逆序到达，计 `0 ms` 并保留有符号的原始差值。继续观察 `4_000 ms`，B0 的 `goodbye` 总数为 `1`、随后同 UUID 报文为 `0`。A 保持健康空表、零行和 `在线设备（0）`，再启动独立的 B1，重做双向发现断言。

  **异常终止及 B2 重新加入。** B1 双向发现后捕获新心跳，约 `1_500 ms` 后对持有的 B1 子进程调用 `child.kill()`，确认返回 `true`，退出结果为 `{ code: null, signal: "SIGTERM" }`。记录终止请求与退出时刻。以 B1 的实际最后一份有效公告作为起点，确认终止与该公告相隔 `1_000–2_500 ms`，B1 的有效 `goodbye` 为 `0`，A 的空表 DOM 耗时满足 `12_000 <= removalMs && removalMs <= 13_000`。再启动独立 B2，重做双向发现断言，进入一行和 `在线设备（1）`。

  **离线与恢复通用断言。** 刷新后在同一 A PID 和页面 `timeOrigin` 完成四次可见变更，顺序为 `[] → [B1] → [] → [B2]`。每次 `sequence === previous.sequence + 1`，新增的 `windowDispatches` 和 `appCallbacks` 各 `1`，该回调的 `payload` 与 `discovery_snapshot` 完全一致。空表阶段用 `assertHealthyEmpty` 核对状态、数量、空列表提示和错误状态。B2 加入后断言 `new Set([aDevice.instanceId, b0Id, b1Id, b2Id]).size === 4`。最终日志包含三个 B PID、四个 UUID、端点、两次清表的起点和终点、每次双向耗时、页面计数及事件序号。

- [ ] **Step 5** 运行锁定交付检查

  逐条执行并记录真实退出码与日志，预期均为 `0`。当前基线工作区应为桌面 `5 passed`、Core `17 passed; 1 ignored` 与全部 `0 failed`，其中 `peer_child` 在父测试和本机夹具执行。确认 `discovers_in_all_start_orders` 覆盖同时启动、A 先启动、B 先启动，`stop_sends_one_goodbye_and_releases_socket` 覆盖单次下线和套接字释放。核对 `expiry_checks_each_second_at_twelve_seconds`、`expiry_refreshes_after_short_packet_loss_and_readmits_peer`、`invalid_datagrams_preserve_peer_and_last_seen` 均通过。前端构建通过 TypeScript 检查并生成 `apps/desktop/dist/index.html`。

  ```powershell
  node --check apps/desktop/tests/discovery-sync.mjs
  cargo test --workspace --locked
  cargo fmt --all --check
  cargo clippy --workspace --all-targets --locked
  pnpm format:check
  pnpm lint
  pnpm build
  cargo check --locked --manifest-path crates/core/Cargo.toml
  $t07Tree = cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
  if ($LASTEXITCODE -ne 0) { throw 'Core 依赖树检查失败' }
  $t07Tree | Tee-Object -FilePath "$t07Logs/core-tree.log"
  if ($t07Tree -match '(?:^|\s)tauri(?:-[\w-]+)? v\d') { throw 'Core 依赖树含 Tauri 包' }
  git diff HEAD --exit-code -- Cargo.lock pnpm-lock.yaml
  ```

- [ ] **Step 6** 运行开发版 GREEN 与夹具兼容回归

  运行 `node apps/desktop/tests/discovery-sync.mjs $t07Peer[0] --acceptance dev` 并保存 `acceptance-dev.log`。预期退出 `0`、输出 `T07 Windows offline lifecycle passed (dev)`，且 Step 4 的全部断言通过。若正常 CLI 遇到已确认的启动环境限制，保留诊断，使用下述专用 Vite 和 Debug 直启，执行 `node apps/desktop/tests/discovery-sync.mjs $t07Peer[0] --acceptance debug-exe`，预期退出 `0` 并打印 `T07 Windows offline lifecycle passed (debug-exe)`。记录实际启动命令和原因。

  以专用终端运行 `pnpm dev` 并确认 `http://127.0.0.1:1420` 返回 HTTP 200。另一个终端逐条运行以下命令，预期退出 `0`，三次 Node 分别打印 T04、T05、T06 的既有 `passed` 行。保留各自日志。关闭这个专用终端的 Vite，核对本轮进程已退出，再执行 Step 7。

  ```powershell
  cargo build -p local-first --locked
  node apps/desktop/tests/discovery-sync.mjs $t07Peer[0]
  node apps/desktop/tests/discovery-sync.mjs $t07Peer[0] --retry
  node apps/desktop/tests/discovery-sync.mjs $t07Peer[0] --recovery
  ```

- [ ] **Step 7** 构建独立 Release

  `Get-NetTCPConnection -LocalPort 1420 -State Listen -ErrorAction SilentlyContinue` 应无输出。运行 `pnpm tauri build --no-bundle`，预期退出 `0`，构建日志指向 `target/release/local-first.exe`。记录 `Get-Item -LiteralPath 'target/release/local-first.exe'` 的绝对路径和时间以及 `Get-FileHash -Algorithm SHA256 -LiteralPath 'target/release/local-first.exe'` 的值。复核两份锁文件的差异为空。

- [ ] **Step 8** 在 Vite 关闭后运行 Release GREEN

  运行 `node apps/desktop/tests/discovery-sync.mjs $t07Peer[0] --acceptance release` 并保存 `acceptance-release.log`。预期退出 `0`，打印 `T07 Windows offline lifecycle passed (release)`，直接启动 Step 7 的文件，窗口来源为 `http://tauri.localhost`。从运行前、页面就绪及退出后分别记录 1420 无监听，并执行与开发版相同的 Step 4 断言。保留两轮独立的 UDP、B 输出及 DOM 证据。核对本轮所记录的 PID、CDP、UDP 观察套接字、Vite 与临时 profile 均已回收。

- [ ] **Step 9** 写入并核对本机实测记录

  在 `windows-acceptance.md` 写入环境与版本、测试提交、完整复跑命令和退出码、原始日志位置及清理结果。按开发版和 Release 各列 B0、B1、B2 的 A/B 就绪与观察时刻、双向毫秒、较慢方向、PID/UUID、页面与快照结果、刷新时的读取次数和在线数。另列两次离线的报文起点、A 首次空表时刻与差值、退出方式和是否达标。对超时、未执行或观察限制注明具体情况。四项实机待测沿用清单。

  汇总上游两次独立验收，注明属于既有证据并补充 Step 6 的当次回归结果。T05 读取 `.superpowers/sdd/t05-implementation/{progress.md,gui-acceptance.log}` 与 `%TEMP%/t05-review/worker-done.md`（Orca `orca orchestration worker-read --dispatch ctx_112a8b9720a1`），覆盖三类故障、持续故障与解除、8 次点击只发 1 次重试、独占端口的实测。Grok 在 `df2cda7..09d8b41` 观察到最慢重发现 `2934.197 ms`。T06 读取 `.superpowers/sdd/t06-implementation/{progress.md,gui-acceptance.log}` 与 `%TEMP%/t06-review/worker-done.md`（Orca `ctx_c209eb01abe3`），覆盖模拟换网、重连、唤醒、自动失败转手动及资源回收。Grok 在 `f1777f5..d2d65d1` 记录样本变更后首包最长 `1994.212 ms`、双端就绪后最慢发现 `2922.348 ms`、旧网 B0 从最后有效公告起 `12527.359 ms` 清表。注明不同起点及物理网络验证范围。

  从 `README.md` 的 Windows 开发章节和 `docs/device-discovery/specs/design.md` 的 Windows 本机验收章节链接该过程记录。将设计开头的过时实现状态校正为分支的实际状态，并保留版本边界。逐个打开两个链接，核对过程记录覆盖 T07 四条验收条件、实机待测清单可访问且状态由协调者维护。

- [ ] **Step 10** 提交验收夹具和记录

  ```powershell
  $t07Files = @(
    'apps/desktop/tests/discovery-sync.mjs',
    'docs/device-discovery/plans/windows-acceptance.md',
    'README.md',
    'docs/device-discovery/specs/design.md'
  )
  git add -- $t07Files
  git diff --cached --check -- $t07Files
  if ($LASTEXITCODE -ne 0) { throw 'T07 暂存检查失败' }
  git commit --only -m 'test: 验收 Windows 开发版与 Release 设备发现' -- $t07Files
  git show --stat -1
  git status --short --branch
  ```

  将提交、验收矩阵、原始日志位置和未验证项交给协调者，由协调者更新任务表。
