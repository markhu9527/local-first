# T01 固定设备身份与展示名 Implementation Plan

> **For agentic workers** 由协调者派给独立 Codex 线程，使用 `superpowers:executing-plans` 按 `- [ ]` 实施。协调者统一安排 Grok 评测并维护任务表。

**Goal** 同目录重启后设备 ID 和两端看到的名称不变，实例 ID 更新。换目录可模拟另一台设备。

**Architecture** Core 在指定目录加载或创建 Ed25519 身份，派生 ID 和展示名。Tauri 启动时选目录并加载一次，发现服务只复制公开信息，沿用现有线程、公告和快照。

**Tech Stack** Rust 2024、aws-lc-rs、data-encoding、tempfile、rcgen（互操作测试）、Tauri 2、Node.js、Windows WebView2。

**Spec** [T01 验收](tasks.md#t01-固定设备身份与展示名) · [设备身份](../specs/communication-design.md#设备身份) · [平台枚举](../specs/communication-design.md#平台枚举) · [核心库接口](../specs/communication-design.md#核心库接口) · [Windows 验收](../../init_design.md#windows-验收)

## Global Constraints

- 基线 `feature/data-transfer-v03`（`16dd7d0`），命令在仓库根目录用 PowerShell 执行。Windows、macOS、麒麟 V10 均须离线可用。Core 依赖树不含 Tauri 或插件。
- 对完整公钥 SubjectPublicKeyInfo DER 做 SHA-256，再用 RFC 4648 Base32 大写无填充编码，得到 52 字符设备 ID。名称为“平台显示名 · 设备 ID 前 4 位”。前缀可以重复。
- 私钥仅受系统用户权限保护，不进入公共 API、日志、断言输出、公告或 IPC。每个模拟设备使用独立临时目录。
- 保持 v1、256 字节、按 `instanceId` 过滤去重和现有平台显示字符串。v2、平台协议编解码和页面键归 T02，证书与 TLS 归 T04。桌面不启动传输服务。

## Review Focus

1. 空文件、截断、尾随垃圾或公私钥不匹配时保留原件并报错。见 `invalid_key_is_preserved`。
2. 已有密钥只需读权限，读取失败不能触发创建。见 `read_failure_is_not_absence`。
3. 同目录并发首次启动只能得到一份完整身份。见 `concurrent_first_open`、`publish_conflict_reloads_winner`。
4. 持久密钥经 rcgen 重新导入后，完整 SPKI 仍派生同一 ID。见 `spki_vector`、`reload_and_import`。
5. 开发版和 Release 都尊重覆盖目录，进程重启仅更换 UUID。见 `identity_dir_precedence`、`restart_keeps_name`、`assertOfflineLifecycle`。

---

## 文件结构

| 任务组 | 文件与职责 |
| --- | --- |
| 1 | 修改 `crates/core/Cargo.toml`、`Cargo.lock`、`crates/core/src/lib.rs`，声明依赖并导出模块 |
| 1 | 新建 `crates/core/src/identity.rs`、`crates/core/src/identity/tests.rs`，集中处理密钥、ID 和平台名称 |
| 2 | 修改 `crates/core/src/discovery/mod.rs`、`crates/core/src/discovery/peers.rs`、`crates/core/src/discovery/protocol.rs`、`crates/core/src/discovery/loopback_tests.rs`，注入身份并迁移 v1 测试 |
| 2 | 修改 `apps/desktop/src-tauri/src/discovery.rs`、`apps/desktop/tests/discovery-sync.mjs`，选择目录并隔离进程 |
| 2 | 修改 `docs/device-discovery/README.md`，说明名称、目录和多实例操作 |

### Task 1　持久化 Core 身份

**Files** 文件表第 1 组，测试放在 `identity/tests.rs`。

**Interfaces**

- `local_first_core::identity::DeviceIdentity` 消费调用方给定的目录。公开 `load_or_create(dir: &Path) -> io::Result<Self>`、`device_id(&self) -> &str`、`platform(&self) -> Platform`、`display_name(&self) -> String`。
- 同模块导出 `pub enum Platform { Windows, MacOs, Linux, Android, Ios, Unknown }`（`Copy + Clone + Debug + Eq + PartialEq`）和 `Platform::label(self) -> &'static str`。
- `DeviceIdentity::pkcs8_der(&self) -> &[u8]` 和 `device_id_from_spki(spki: &[u8]) -> String` 限 `pub(crate)`，供 T04 导入 rcgen 和派生对端 ID。

- [x] **Step 1** 在 Core 清单追加 `aws-lc-rs = { version = "1", features = ["prebuilt-nasm"] }`、`data-encoding = "2"`、`tempfile = "3"`，仅在 `[dev-dependencies]` 加 `rcgen = { version = "0.14", default-features = false, features = ["aws_lc_rs"] }`。共用后端并支持[无 NASM 的 Windows x64 构建](https://aws.github.io/aws-lc-rs/requirements/windows.html#prebuilt-nasm-objects)。`lib.rs` 声明 `pub mod identity;`，`identity.rs` 先只挂 `#[cfg(test)] mod tests;`。

- [x] **Step 2** 写 `spki_vector` 和 `platform_names`。固定值由 [RFC 8032 测试 1](https://www.rfc-editor.org/rfc/rfc8032.html#section-7.1) 的公钥封装成 44 字节 SPKI 后独立计算。平台测试引入 `Platform::*`。

  ```rust
  // spki_vector
  let spki = data_encoding::HEXLOWER.decode(b"302a300506032b6570032100d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a").unwrap();
  assert_eq!(device_id_from_spki(&spki), "A3R73D62FG5WBK2ZKV66MHW3BLWNWIYRGS7DBZ23IVPY4G3ZF6UQ");
  // platform_names
  for (os, p, label) in [
      ("windows", Windows, "Windows"), ("macos", MacOs, "macOS"), ("linux", Linux, "Linux"),
      ("android", Android, "Android"), ("ios", Ios, "iOS"), ("unknown", Unknown, "未知设备"),
      ("other-os", Unknown, "未知设备"),
  ] {
      assert_eq!(Platform::from_os(os), p);
      assert_eq!(p.label(), label);
      assert_eq!(format_name(p, &format!("K7QD{}", "A".repeat(48))), format!("{label} · K7QD"));
  }
  ```

- [x] **Step 3** 写 `reload_and_import`。在 `tempfile::tempdir()` 下首次加载 `dir = root.join("甲/identity")` 得 `first`。保存 `path = dir.join("ed25519.pk8")` 的字节为 `before`，重载甲得 `again`，加载 `乙/identity` 得 `other`。导入 `rcgen::PublicKeyData`。

  ```rust
  assert_eq!(first.device_id(), again.device_id());
  assert_ne!(first.device_id(), other.device_id());
  assert_eq!(again.device_id().len(), 52);
  assert!(again.device_id().bytes().all(|b| matches!(b, b'A'..=b'Z' | b'2'..=b'7')));
  assert_eq!(first.display_name(), again.display_name());
  assert!(before == again.pkcs8_der() && before == std::fs::read(&path).unwrap());
  let pair = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&again.pkcs8_der().into(), &rcgen::PKCS_ED25519).unwrap();
  assert_eq!(device_id_from_spki(&pair.subject_public_key_info()), again.device_id());
  ```

- [x] **Step 4** 写以下文件测试。各用新临时目录 `dir`，`path` 同上，局部闭包 `load()` 调用 `DeviceIdentity::load_or_create(dir)`。用 `assert!` 比较密钥，避免失败时打印字节。

  - `invalid_key_is_preserved` 逐一写入空文件、截断 DER、翻转末字节、追加字节、4097 字节及 rcgen 生成的 P-256 PKCS#8。每组 `assert_eq!(load().err().unwrap().kind(), ErrorKind::InvalidData)`，`assert!(std::fs::read(&path).unwrap() == bad)`。
  - `read_failure_is_not_absence` 用目录占据文件名，`assert!(load().is_err() && path.is_dir())`。另在 Windows 对正常密钥用只读 `OpenOptionsExt::share_mode(1)` 限制其他句柄只读，`assert_eq!(load().unwrap().device_id(), original.device_id())`。改用 `share_mode(0)` 独占，`assert!(load().is_err())`，释放后重验原 ID。Unix 新文件 `assert_eq!(metadata.permissions().mode() & 0o077, 0)`。
  - `concurrent_first_open` 用 `Barrier` 同时放行 8 个线程，分别调用 `load_or_create` 并取出 ID。全部成功退出后重新加载 `reloaded`，`assert_eq!(ids.len(), 8)`，`assert!(ids.iter().all(|id| id == reloaded.device_id()))`，`assert_eq!(std::fs::read_dir(dir).unwrap().count(), 1)`。
  - `publish_conflict_reloads_winner` 预置合法文件后直接走创建分支，`assert_eq!(create_or_read(dir).unwrap().device_id(), original.device_id())`。再置空文件，`assert_eq!(create_or_read(dir).err().unwrap().kind(), ErrorKind::InvalidData)`，`assert_eq!(path.metadata().unwrap().len(), 0)`。

- [x] **Step 5** 运行 `cargo test -p local-first-core --lib identity::`，首次解析依赖后检查 `git diff -- Cargo.lock`。**Expected** 仅更新所需依赖，因缺少身份接口编译失败。依赖或工具链错误不算测试失败证据。

- [x] **Step 6** 在 `identity.rs` 实现身份接口。

  - `DeviceIdentity::from_pair(pair: &Ed25519KeyPair) -> io::Result<Self>` 私有保存 [pair.to_pkcs8()](https://docs.rs/aws-lc-rs/latest/aws_lc_rs/signature/struct.Ed25519KeyPair.html#method.to_pkcs8) 返回的 `aws_lc_rs::pkcs8::Document` 和 ID，不派生 `Debug` 或 Serde。
  - 用 `aws_lc_rs` 的 `signature::KeyPair`、`encoding::AsDer` 将 `pair.public_key()` 导出为 `PublicKeyX509Der<'static>`。`device_id_from_spki` 对完整 DER 调用 `digest::digest(&digest::SHA256, spki)`，用 `data_encoding::BASE32_NOPAD` 编码摘要。
  - `platform()` 经私有 `Platform::from_os(os: &str) -> Self` 映射 `std::env::consts::OS`，麒麟对应 `linux`。`display_name()` 调用 `fn format_name(platform: Platform, id: &str) -> String`。

- [x] **Step 7** 实现 `fn read_identity(dir: &Path) -> io::Result<Option<DeviceIdentity>>`。仅 `symlink_metadata` 对 `ed25519.pk8` 返回 `NotFound` 时返回 `Ok(None)`。拒绝非常规文件。用 `File::open` 只读，`take(4097)` 限制读取，超过 4096 字节即拒绝。用 `Ed25519KeyPair::from_pkcs8` 解析，经 `from_pair` 重新编码的 v2 DER 必须与原件相同。损坏返回 `InvalidData` 和可读原因，其他 I/O 错误保留 `ErrorKind`，不移走或覆盖文件。

- [x] **Step 8** 实现 `load_or_create`。拒绝空路径，先读，只有 `Ok(None)` 才 `create_dir_all` 并调用私有 `fn create_or_read(dir: &Path) -> io::Result<DeviceIdentity>`。用 `Ed25519KeyPair::generate()` 创建候选身份，在同目录 `NamedTempFile::new_in(dir)` 上 `write_all(candidate.pkcs8_der())`、`sync_all()`，再用 [persist_noclobber](https://docs.rs/tempfile/latest/tempfile/struct.NamedTempFile.html#method.persist_noclobber) 发布。成功才返回候选。遇 `AlreadyExists` 丢弃候选并用 `read_identity` 复读一次，若文件消失返回 `NotFound`，其余错误原样传播。禁止直接写最终路径或覆盖式重命名。

- [x] **Step 9** 运行 `cargo test -p local-first-core --locked --lib identity::`、`cargo check --locked --manifest-path crates/core/Cargo.toml`。**Expected** 新增测试全过，含 [rcgen 导入](https://docs.rs/rcgen/latest/rcgen/struct.KeyPair.html#method.from_pkcs8_der_and_sign_algo)，Core 独立编译成功。

- [x] **Step 10** 核对第 1 组差异，按调度要求交付实现提交 `feat: 持久化 Ed25519 设备身份并派生稳定展示名`。

### Task 2　桌面和发现服务共用展示名

**Files** 文件表第 2 组，Rust 测试就近放置，桌面验收复用 `discovery-sync.mjs`。

**Interfaces**

- 消费 Task 1 的 `DeviceIdentity`，将构造函数改为 `DiscoveryService::new(identity: &DeviceIdentity, on_change: impl Fn(DiscoverySnapshot) + Send + Sync + 'static) -> Self`。其余生命周期和 IPC 签名不变。
- 桌面私有 `fn identity_dir(value: Option<&OsStr>, app_local_data: impl FnOnce() -> tauri::Result<PathBuf>) -> Result<PathBuf, Box<dyn std::error::Error>>`。覆盖值是最终目录，默认目录追加 `identity`。

- [x] **Step 1** 在 Core `discovery/mod.rs` 用同一临时目录两次加载的身份分别构造服务 `a`、`b`，`identity` 为首次加载值。桌面 `discovery.rs` 注入假路径，不修改全局环境。

  ```rust
  // restart_keeps_name
  let expected = format!("{} · {}", identity.platform().label(), &identity.device_id()[..4]);
  assert_eq!(a.snapshot().local_name, expected);
  assert_eq!(b.snapshot().local_name, expected);
  assert_eq!(b.shared.local.display_name, expected);
  assert_ne!(a.shared.local.instance_id, b.shared.local.instance_id);
  assert_eq!(b.shared.local.instance_id.get_version_num(), 4);
  // identity_dir_precedence
  let base = PathBuf::from("Local/com.voidxing.localfirst");
  assert_eq!(identity_dir(None, || Ok(base.clone())).unwrap(), base.join("identity"));
  let value = OsStr::new("测试 设备/乙");
  assert_eq!(identity_dir(Some(value), || panic!()).unwrap(), PathBuf::from(value));
  assert!(identity_dir(Some(OsStr::new("")), || panic!()).is_err());
  ```

- [x] **Step 2** 分别运行 `cargo test -p local-first-core --locked restart_keeps_name`、`cargo test -p local-first --locked identity_dir_precedence`。**Expected** 分别因构造签名不符、缺少 `identity_dir` 而编译失败。

- [x] **Step 3** 在 `new` 中保留 `Uuid::new_v4()`，`DeviceInfo` 取 `identity.display_name()` 和 `identity.platform().label().to_owned()`。快照和公告继续读 `shared.local`。`peers.rs`、`loopback_tests.rs` 中各服务传入临时身份。`announce_v1_wire_contract`、`announce_refreshes_only_last_seen` 样例改为 `Windows · K7QD`，保留其余 v1 断言。

- [x] **Step 4** 在 `loopback_tests.rs` 让 `PeerProcess` 持有每次 `spawn` 创建的 `TempDir`，用 `Command::env` 传 `LOCAL_FIRST_IDENTITY_DIR`。`peer_child` 必须从该目录加载，保留 `WAITING <uuid>`。`solo_announcement_cadence` 从该目录重载身份并断言 `assert_eq!(device.display_name, format!("Windows · {}", &identity.device_id()[..4]))`。保留 `recover_network_replaces_socket_without_goodbye`、`recover_network_keeps_failure_retriable` 的同实例和同名检查。

- [x] **Step 5** 桌面 `setup` 调用 `identity_dir(std::env::var_os("LOCAL_FIRST_IDENTITY_DIR").as_deref(), || app.path().app_local_data_dir())`，两种构建共用。显式空值报错。[Tauri 本地应用目录](https://docs.rs/tauri/latest/tauri/path/struct.PathResolver.html#method.app_local_data_dir) 在 Windows 对应 `%LOCALAPPDATA%\com.voidxing.localfirst`。调用 `DeviceIdentity::load_or_create(&dir)`，失败时带身份加载上下文返回错误，成功才调用 `DiscoveryService::new(&identity, on_change)` 并进入原启动流程。

- [x] **Step 6** 在 `discovery-sync.mjs` 的 `launchDesktop` 覆盖子进程的 `LOCAL_FIRST_IDENTITY_DIR` 为 `join(profile, "identity-a")`。`launchFixturePeer` 给 `launchPeer(peerExe, port, identityDir)` 传 `join(profile, "identity-b-" + peerPort)` 并显式设置该变量。B0/B1/B2 重启复用目录，换网的另一台 B 独立，沿用 `finally` 清理。修改以下断言。

  ```js
  // 分别替换 assertDiscoverySync 和 assertOfflineLifecycle 的十六进制断言
  assert.match(initial.name, /^Windows · [A-Z2-7]{4}$/u);
  assert.match(aDevice.displayName, /^Windows · [A-Z2-7]{4}$/u);
  // assertOfflineLifecycle 原有 new Set(ids).size === 4 断言前
  assert.equal(b1.bDevice.displayName, b0.bDevice.displayName);
  assert.equal(b2.bDevice.displayName, b0.bDevice.displayName);
  // withDiscoveryFixture 的 verify 完成后
  await access(join(profile, "identity-a", "ed25519.pk8"));
  await access(join(profile, "identity-b-" + port, "ed25519.pk8"));
  ```

- [x] **Step 7** 更新 `docs/device-discovery/README.md` 的“功能与操作”和“报文与实例标识”。说明默认密钥路径、用户权限、损坏时停止启动并保留原件，以及名称与实例 UUID 的区别。第二个 PowerShell 窗口先设 `$env:LOCAL_FIRST_IDENTITY_DIR = Join-Path $env:LOCALAPPDATA 'LocalFirst-Test\B'` 再运行 `.\target\release\local-first.exe`。同目录共用 ID 和名称，独立目录模拟不同设备，v1 仍按实例过滤。

- [x] **Step 8** 运行回归。**Expected** 逐条退出 0，新增测试和现有 Windows 回环通过，`peer_child` 由夹具启动，Core 依赖树无 Tauri。

  ```powershell
  cargo fmt --all --check
  cargo test --workspace --locked
  cargo clippy --workspace --all-targets --locked
  cargo check --locked --manifest-path crates/core/Cargo.toml
  $tree = cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
  if ($LASTEXITCODE -ne 0 -or $tree -match '(?:^|\s)tauri(?:-[\w-]+)? v\d') { throw '检查 Core 依赖树' }
  node --check apps/desktop/tests/discovery-sync.mjs
  pnpm format:check
  pnpm lint
  git diff --check
  ```

- [x] **Step 9** 在 Windows 复跑[桌面夹具](../../device-discovery/plans/windows-acceptance.md#复跑与交付检查)。缺依赖时执行 `pnpm install --frozen-lockfile`。确认 1420 空闲，开发版退出后再构建 Release。

  ```powershell
  $artifacts = cargo test -p local-first-core --locked --lib --no-run --message-format=json
  $peer = @($artifacts | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'local_first_core' -and $_.profile.test -and $_.executable
  } | Select-Object -ExpandProperty executable)
  if ($peer.Count -ne 1) { throw '未唯一定位 Core 测试程序' }
  node apps/desktop/tests/discovery-sync.mjs $peer[0] --acceptance dev
  pnpm tauri build --no-bundle
  node apps/desktop/tests/discovery-sync.mjs $peer[0] --acceptance release
  ```

  **Expected** 两次输出 `T07 Windows offline lifecycle passed`，分别带 `(dev)`、`(release)`。A 的页面、快照和首包同名，B 两次重启均保持名称且 UUID 更新，两个临时目录均有密钥。

  另在专用终端运行 `pnpm dev`，从原终端执行 `node apps/desktop/tests/discovery-sync.mjs $peer[0]` 覆盖 `assertDiscoverySync`，随后停止本次 Vite。**Expected** 输出 `T04 WebView2 discovery sync passed`。重试、换网等完整模式留给 T13。

- [x] **Step 10** 核对第 2 组差异，按调度要求交付实现提交 `feat: 桌面发现使用持久身份展示名并隔离多实例测试`。向协调者返回变更、测试结果、未验证项及 T02/T04 接口。
