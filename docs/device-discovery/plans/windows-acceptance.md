# Windows 本机设备发现验收

## 环境与范围

2026-12-17 在 `feature/device-discovery` 上执行。生产代码、配置和锁文件取自 `fe28266`，验收夹具为随本记录提交的版本。Windows 11 专业版 x64，系统 `10.0.26300`，Node.js `22.22.2`，pnpm `10.33.0`，Rust 和 Cargo `1.100.1`（`stable-x86_64-pc-windows-msvc`）。Visual Studio Community 2022 `17.8.7`，MSVC 工具集 `14.38.33130`，Windows SDK `10.0.22621.0`，WebView2 `159.0.4402.55`。Tauri 与 CLI 均为 `2.13.1`。

A 是原生 `Local First` 窗口。B0、B1、B2 依次使用本轮 Cargo `--no-run` 得到的 Core 测试可执行文件，PID 和实例 ID 均在实测记录中。两端在 `127.0.0.1` 上共享各轮临时 UDP 端口，通过 `239.255.42.99` 收发真实 v1 组播。夹具观察同一端口的回环实包，按来源、版本、消息类型、256 字节上限和实例 ID 匹配。桌面端使用隔离的 WebView2 profile，CDP 仅监听 `127.0.0.1`。

## 复跑与交付检查

在仓库根目录用 PowerShell 执行。以下命令应逐条检查 `$LASTEXITCODE`。

```powershell
git rev-parse HEAD
Get-CimInstance Win32_OperatingSystem | Select-Object Caption,Version,BuildNumber,OSArchitecture
node --version
pnpm --version
rustc -Vv
cargo -V
rustup show active-toolchain
pnpm tauri info
pnpm install --frozen-lockfile
cargo fetch --locked --target x86_64-pc-windows-msvc

$artifacts = cargo test -p local-first-core --locked --lib --no-run --message-format=json
$peer = @($artifacts | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
  $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable
} | Select-Object -ExpandProperty executable)
if ($peer.Count -ne 1 -or -not (Test-Path -LiteralPath $peer[0] -PathType Leaf)) { throw 'Core 测试程序路径不唯一或不存在' }

node --check apps/desktop/tests/discovery-sync.mjs
cargo test --workspace --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
pnpm format:check
pnpm lint
pnpm build
cargo check --locked --manifest-path crates/core/Cargo.toml
$coreTree = cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
if ($coreTree -match '(?:^|\s)tauri(?:-[\w-]+)? v\d') { throw 'Core 依赖树含 Tauri 包' }
git diff HEAD --exit-code -- Cargo.lock pnpm-lock.yaml

node apps/desktop/tests/discovery-sync.mjs $peer[0] --acceptance dev
```

兼容回归需在专用终端运行 `pnpm dev`。从另一终端执行以下检查。回归结束后，在专用终端用 `Ctrl+C` 停止 Vite，确认 TCP 1420 的监听记录为空，再构建 Release。

```powershell
(Invoke-WebRequest http://127.0.0.1:1420 -UseBasicParsing).StatusCode
cargo build -p local-first --locked
node apps/desktop/tests/discovery-sync.mjs $peer[0]
node apps/desktop/tests/discovery-sync.mjs $peer[0] --retry
node apps/desktop/tests/discovery-sync.mjs $peer[0] --recovery

Get-NetTCPConnection -LocalPort 1420 -State Listen -ErrorAction SilentlyContinue
pnpm tauri build --no-bundle
Get-Item -LiteralPath target/release/local-first.exe | Select-Object FullName,LastWriteTime
Get-FileHash -Algorithm SHA256 -LiteralPath target/release/local-first.exe
git diff HEAD --exit-code -- Cargo.lock pnpm-lock.yaml
node apps/desktop/tests/discovery-sync.mjs $peer[0] --acceptance release
Get-NetTCPConnection -LocalPort 1420 -State Listen -ErrorAction SilentlyContinue
```

锁定安装、获取依赖与 Core 对端构建均退出 `0`。本轮对端为 `target/debug/build/local-first-core/bc2daa4ba22ddf4a/out/local_first_core-bc2daa4ba22ddf4a.exe`。工作区测试通过桌面 `5` 项，Core `17` 项通过、`1` 项忽略，失败均为 `0`。忽略的 `peer_child` 由父测试和本机夹具运行。全工作区测试覆盖三种启动顺序、正常关闭仅发送一次下线并释放端口、每秒检查的 12 秒离线、短暂丢包后的续期、设备重新加入及非法报文对在线时间的影响。Node 语法、前后端格式、静态检查和前端构建均退出 `0`，TypeScript 检查通过并生成 `apps/desktop/dist/index.html`。Core 的独立 `check` 和全目标依赖树检查退出 `0`，依赖树没有 Tauri 或其插件。两份锁文件的差异检查退出 `0`。

专用 Vite 返回 HTTP `200`。Debug 构建及默认、`--retry`、`--recovery` 三个入口均退出 `0`，分别打印 T04、T05、T06 的成功标记。停止专用终端后，对照启动时记录的 PID、路径和创建时间核对进程退出，TCP 1420 的监听归零。

`pnpm tauri build --no-bundle` 退出 `0`，输出 `E:/workspace/voidxing/coding/local-first/target/release/local-first.exe`。构建于 `2026-12-17 13:46:47 +08:00` 开始，产物写入时间为 `13:47:28.607 +08:00`，晚于构建前观察到的 `11:33:29 +08:00`。产物大小为 `8,590,848` 字节，SHA-256 为 `75FAC21E321CAB7F6EE047AE5F7FCFD0F443720B2FE83C9AB0F777A02B18CC0A`，与构建前不同。启动路径指向该文件，运行前后哈希一致。

## 计时与页面验收

各轮以同一个 Node 进程的 `performance.now()` 记录 UDP 收包、B 输出完整行、A 的 CDP DOM 响应，单位为毫秒。A 就绪取首份公告与健康空页两个观察时刻中的较晚者。B 就绪取首个 `RUNNING` 行，两端就绪取 A、B 中的较晚者。A 发现的终点为首次符合条件的整行 DOM，B 为首个 `FOUND` 行。两个方向各以 `5_000 ms` 为上限。CDP 未命中时在下一次请求前等待 `35 ms`，日志保存每个命中样本的请求开始时刻与耗时，以及 B 输出的墙钟。指标含 DOM 取样与标准输出交付的延迟。

正常退出从唯一有效 `goodbye` 收包起算，夹具的页面观察上限为 `1_000 ms`。两个观察回调若逆序交付，判定取 `0 ms`，保留有符号的原始差值。异常终止从最后一份有效公告收包起算，目标区间为 `12_000–13_000 ms`。约在最后一份公告后 `1_500 ms` 终止 B1，核对该实例的下线通知总数为 `0`。

### 启动与设备标识

两轮均退出 `0`，分别输出 `T07 Windows offline lifecycle passed (dev)` 和 `T07 Windows offline lifecycle passed (release)`。

| 构建 | 启动与原生进程 | WebView 页面 | TCP 1420 启动前、就绪、退出后 | UDP / CDP 端口 |
| --- | --- | --- | --- | ---: |
| 开发版 | `cmd.exe /d /s /c "pnpm tauri dev"`，启动 PID `19292`，`target/debug/local-first.exe` PID `53436` | `http://127.0.0.1:1420/`，初次附加时为 `about:blank` | `0 → 1 → 0`，监听 PID `45544` 属于本轮启动树 | `61412 / 18729` |
| Release | 直接运行 `target/release/local-first.exe`，PID `52372` | `http://tauri.localhost/` | `0 → 0 → 0` | `55412 / 13502` |

| 构建 | 进程 | PID | 实例 ID | 展示名 |
| --- | --- | ---: | --- | --- |
| 开发版 | A | `53436` | `59010e32-51d3-4612-b6e6-6fc84c88924f` | Windows · 5901 |
| 开发版 | B0 | `40352` | `3eac462e-5f77-4615-9777-f980b88593ea` | Windows · 3EAC |
| 开发版 | B1 | `54948` | `4dbba439-fa28-4f46-b1c1-6666f2d04051` | Windows · 4DBB |
| 开发版 | B2 | `55300` | `c6d3b8b6-602d-4b29-ae20-2608226173e2` | Windows · C6D3 |
| Release | A | `52372` | `37e604f4-3b9f-412a-afff-4de39146c457` | Windows · 37E6 |
| Release | B0 | `47540` | `aedd4069-f5ac-4b6c-b507-0afa0e6bc091` | Windows · AEDD |
| Release | B1 | `50672` | `df86f925-05ea-4f08-b5a1-9710a8718bcf` | Windows · DF86 |
| Release | B2 | `53436` | `49fb3a28-f4cd-4910-9f3a-eecc9813ef12` | Windows · 49FB |

### 双向发现与刷新

开发版 A 的首包和健康空页观察时刻为 `4940.0443`、`5505.7790 ms`。Release 分别为 `410.4344`、`1466.6412 ms`。下表每行的 B 就绪观察时刻均晚于 A，作为两个方向的共同起点。两轮时间各自相对其 Node 进程开始计时。

| 构建 | 对端 | A 就绪 | B 就绪 | A DOM | B `FOUND` | A ← B | B ← A | 较慢方向 | A 命中请求耗时 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 开发版 | B0 | 5505.7790 | 6326.4276 | 6363.1201 | 7950.9009 | 36.6925 | 1624.4733 | 1624.4733 | 1.1471 |
| 开发版 | B1 | 5505.7790 | 12802.6998 | 12857.1317 | 13951.8633 | 54.4319 | 1149.1635 | 1149.1635 | 9.4683 |
| 开发版 | B2 | 5505.7790 | 28027.9478 | 28072.6158 | 28950.3151 | 44.6680 | 922.3673 | 922.3673 | 1.5249 |
| Release | B0 | 1466.6412 | 2265.2840 | 2301.0219 | 3411.1153 | 35.7379 | 1145.8313 | 1145.8313 | 1.2174 |
| Release | B1 | 1466.6412 | 8284.6768 | 8330.3553 | 9415.0175 | 45.6785 | 1130.3407 | 1130.3407 | 3.2690 |
| Release | B2 | 1466.6412 | 23517.5976 | 23563.5727 | 24423.2141 | 45.9751 | 905.6165 | 905.6165 | 0.7999 |

两个方向均在 `5_000 ms` 内。A、B 各有 1 个测试 UDP 端点，快照各包含唯一对端，展示名和平台与实包一致。A 页面状态为“运行中”，单行显示对端名称、`Windows` 和“在线”，计数为 `在线设备（1）`。全流程中的空态为 `在线设备（0）`，显示引导文字和零行。

| 构建 | 刷新前后 `timeOrigin` | 文档监听变化 | 注册到发起快照读取的时刻 | 初始快照、原生订阅、变更回调 |
| --- | --- | --- | --- | --- |
| 开发版 | `1797486619681.3 → 1797486622790.1` | `add/remove/add`，保留 `window:3` | `30.000 → 30.200 ms` | 快照 `1` 次，`listen/unlisten` 各 `0`，回调 `0` |
| Release | `1797486649165.4 → 1797486652282.2` | `add`，保留 `window:1` | `18.100 → 18.300 ms` | 快照 `1` 次，`listen/unlisten` 各 `0`，回调 `0` |

两轮的初始读取均返回刷新前完整快照（序号 `2`），本机名、窗口 PID、UDP 端点、B0 快照及 A 页面那一行和计数均保持一致。注册与请求的时刻相对于各自的 WebView 文档。

### 离线移除与重新发现

| 构建 | B 退出方式 | 发起退出 | 退出观察 | 计时起点 | A 空表 DOM | CDP 命中请求耗时 | 耗时与判定 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| 开发版 | B0 `STOP`，退出码 `0` | 8739.8389 | 8746.5643 | `goodbye` 8740.3540 | 8788.9024 | 0.8713 | `48.5484 ms`，通过 |
| 开发版 | B1 `kill()`，`SIGTERM` | 17318.6684 | 17320.2997 | 末份公告 15806.1197 | 27963.2221 | 3.5683 | `12157.1024 ms`，通过 |
| Release | B0 `STOP`，退出码 `0` | 4202.1379 | 4234.8648 | `goodbye` 4231.5099 | 4248.7763 | 1.7828 | `17.2664 ms`，通过 |
| Release | B1 `kill()`，`SIGTERM` | 12807.2900 | 12809.5741 | 末份公告 11286.3054 | 23457.0291 | 4.2771 | `12170.7237 ms`，通过 |

开发版和 Release 分别在 B0 下线后继续观察 `4019.9277 ms`、`4004.1190 ms`，下线通知总数均为 `1`，后续公告为 `0`。B1 的终止请求分别在末份公告之后 `1512.5487 ms`、`1520.9846 ms`，退出码为 `null`，有效下线通知均为 `0`。

刷新后两轮均在同一 A PID、同一文档内顺序显示空表、B1、空表、B2。快照序号依次为 `3 → 4 → 5 → 6`，每次恰有一次 DOM 派发和一次应用回调，回调负载等于该阶段的完整快照。关闭 A 后，两轮都确认本轮进程退出，TCP 1420、CDP 和测试 UDP 端点均无残留，UDP 观察套接字已关闭，WebView2 临时 profile 已移除。

## T05 与 T06 证据

T05 的 `df2cda7..09d8b41` 实现日志与 Grok 独立验收覆盖无可用网络、绑定失败和发送失败。故障持续时仍可重试，解除后原 A、B 进程恢复真实组播。连续点击 8 次均只发 1 次 `discovery_retry`，恢复后两端各有 1 个收发端点。Grok 另以 `SO_EXCLUSIVEADDRUSE` 占用 UDP `50774` 验证真实绑定调用失败，Windows 返回错误 `10013`，页面显示无法绑定和重试入口。从恢复公告的观察时刻起算，Grok 测得最慢重发现 `2934.197 ms`（发送故障后的 A 页面）。本轮回归三类故障均通过，最慢 `2919.974 ms`（绑定故障后的 A 页面）。[T05 实施计划](t05-implementation.md)

T06 的 `f1777f5..d2d65d1` 实现日志与 Grok 独立验收覆盖模拟换网、断网重连、同网唤醒、自动恢复失败后手动重试和资源回收。换网清除旧行并加入新对端。自动恢复时重试 IPC 增量为 0，自动失败后 8 次连续点击产生 1 条手动重试。多轮切换后保持 1 个网络监视线程、恢复后 1 个收发线程和 1 个页面监听。Windows 常规入口已读取原生网卡与唤醒状态。物理换网和休眠唤醒留待实机验证。[T06 实施计划](t06-implementation.md)

| T06 观察指标 | Grok 独立验收 | T07 当次回归 |
| --- | ---: | ---: |
| 样本变更到首份恢复公告的最长时间，含采样等待 | `1994.212 ms` | `2008.260 ms` |
| 双端就绪到对端显示的最长时间 | `2922.348 ms` | `2946.896 ms` |
| 旧网络 B0 从最后有效公告到本地 Core 清表 | `12527.359 ms` | `12431.832 ms` |

上游实施日志与台账分别位于 `.superpowers/sdd/t05-implementation/`、`.superpowers/sdd/t06-implementation/` 的 `gui-acceptance.log` 和 `progress.md`。独立证据可读 `%TEMP%/t05-review/worker-done.md`、`%TEMP%/t06-review/worker-done.md`，或执行 `orca orchestration worker-read --dispatch ctx_112a8b9720a1` 和 `orca orchestration worker-read --dispatch ctx_c209eb01abe3`。

## 原始证据

本机 `.superpowers/sdd/t07-implementation/` 保存完整日志与执行台账。

| 范围 | 文件 |
| --- | --- |
| 环境、锁定安装、唯一对端与交付检查 | `environment.log`、`msvc-sdk.log`、`setup-exits.log`、`peer-build.jsonl`、`peer-exe.txt`、`quality-exits.log`、`cargo-test.log`、`core-tree.log` |
| 基线两个入口的失败 | `acceptance-dev-red.log`、`acceptance-release-red.log`、`red-exits.log`，均为未识别 `--acceptance` 的预期退出 `1` |
| 两轮 T07 | `acceptance-dev.log`、`acceptance-release.log`、`final-js-exits.log`、`release-before.log`、`release-build.log`、`release-artifact.json`、`release-exits.log` |
| 兼容回归与专用 Vite | `t04-regression.log`、`t05-regression.log`、`t06-regression.log`、`regression-exits.log`、`regression-vite-owned-exits.json` |
| 清理失败路径 | `occupied-port.log`、`midrun-cleanup.log`、`bounded-process-cleanup-red.log`、`bounded-process-cleanup-green.log` |

占用 1420 时，夹具以退出 `1` 报告专用 Vite 的 PID，原服务继续返回 HTTP `200`。让 B 在刷新后提前退出，夹具保留 `B exited`，回收本轮 A、B、Vite、监听和临时 profile。用 100 条过期进程记录验证清理命令的长度上限，初次重现 Windows `ENAMETOOLONG`，改为筛选仍存活的进程并分批核对身份后通过。这些失败路径使用专用回归资源。

## 实机待验证

待测四项为真实局域网双机、物理多网卡及换网或休眠唤醒、Windows 与 macOS、Windows 与麒麟 V10。原生网络恢复当前由 Windows 桌面端接入。验收状态见任务表。[实机待验证清单](tasks.md#实机待验证清单)
