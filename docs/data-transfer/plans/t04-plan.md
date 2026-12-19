# T04 建立双向认证的加密连接 Implementation Plan

> **For agentic workers** T01 验收后，由协调者另开 Codex 线程使用 `superpowers:executing-plans` 按 `- [ ]` 实施。协调者统一安排 Grok 评测并维护任务表。下文提交步骤仅供实现线程按调度执行。

**Goal** 给定完整目标设备 ID 和单个 IPv4 地址，在离线局域网内建立双向认证的加密连接。连错设备时，发送方在握手内中止，应用层收不到数据。

**Architecture** Core 端点启动时用 T01 身份生成一张自签 X.509 证书，收发共用签名材料。发送方逐次绑定目标 ID，接收方强制验证客户端证书。各端仅在本地握手与协议检查成功后，向 T05 交付对端 ID 和异步字节流。

**Tech Stack** Rust 2024、Tokio 1、rustls 0.23、tokio-rustls 0.26、rcgen 0.14、aws-lc-rs。

**Spec** [T04 验收](tasks.md#t04-建立双向认证的加密连接) · [连接与认证](../specs/communication-design.md#连接与认证) · [时限](../specs/communication-design.md#时限) · [核心库接口](../specs/communication-design.md#核心库接口) · [安全边界](../specs/communication-design.md#安全边界) · [T01 身份](t01-plan.md)

## Global Constraints

- 在 `feature/data-transfer-v03` 上调研，身份接口已核对 `eac1123`。执行前以已验收 T01 为基线，复核 `crates/core/src/identity.rs` 和清单。命令在仓库根目录用 PowerShell 逐条执行。
- Core 独立于 Tauri，目标为 Windows、macOS、麒麟 V10。仅用调用方的 Tokio 运行时和 IPv4。默认监听 `0.0.0.0:45679`，占用时回退到端口 `0`，两端开启 `TCP_NODELAY`。
- 仅 TLS 1.3 和 ALPN `local-first/1`，每次新建连接。身份是叶证书公钥的完整 SPKI DER 经 T01 派生的 52 字符 ID。无需外网、CA、主机名、有效期或配对，不把名称、前缀当作身份，不记录私钥。
- 测试自建运行时，每端独立 `tempfile::TempDir`，默认 `127.0.0.1:0`。不改 T01 身份、T02 发现、桌面或任务表。T05 负责首帧和会话，T08 负责公告与多地址尝试，T09–T11 负责会话退出、保活与限额。

## Review Focus

1. 同一地址刚成功连接，换成同前缀的错误 ID 仍须在握手中失败。见 `wrong_target_after_success`。
2. 证书公钥正确但握手签名无效，任一方向都必须拒绝。见 `bad_certificate_verify`。
3. 对端完全省略 ALPN 也按版本不兼容关闭，不能交付字节流。见 `missing_alpn`。
4. 时钟偏差、主机名无关或同一密钥重签证书，仍能识别同一设备。见 `reissued_leaf_keeps_id`。
5. TCP 阶段用去 6 秒后，TLS 只剩 4 秒。到期须释放套接字。见 `one_deadline_for_tcp_and_tls`。

---

## 文件结构

| 任务 | 路径与职责 |
| --- | --- |
| 1 | 修改 `crates/core/Cargo.toml`、`Cargo.lock`、`crates/core/src/lib.rs`，声明依赖并导出 `transfer` |
| 1 | 新建 `crates/core/src/transfer/mod.rs`，定义连接结果和错误。新建 `crates/core/src/transfer/tls.rs`、`crates/core/src/transfer/tls/tests.rs`，集中处理证书、签名、协商及握手测试 |
| 2 | 在 `crates/core/src/transfer/mod.rs` 增加监听、拨号和超时。新建 `crates/core/src/transfer/loopback_tests.rs` 验证端点生命周期及单地址时限 |

### Task 1　用持久身份完成双向 TLS 认证

**Files** 文件表第 1 组。测试为 `transfer::tls::tests`。

**Interfaces**

- 消费 `crate::identity` 的 `DeviceIdentity::load_or_create(dir: &Path) -> io::Result<Self>`、`device_id(&self) -> &str`、`pkcs8_der(&self) -> &[u8]` 和 `device_id_from_spki(spki: &[u8]) -> String`。
- `transfer` 定义 `pub enum ConnectError { IdentityMismatch, IncompatibleVersion, Timeout, Handshake(io::Error), Io(io::Error) }`，实现 `Debug`、`Display`、`Error`。`pub struct Connection` 私有字段为 `peer_id: String`、`stream: tokio_rustls::TlsStream<TcpStream>`。公开 `pub fn into_parts(self) -> (String, impl AsyncRead + AsyncWrite + Unpin + Send + 'static)`。
- `tls.rs` 向父模块提供 `Tls::new(identity: &DeviceIdentity) -> io::Result<Self>`、`async fn connect(&self, tcp: TcpStream, ip: Ipv4Addr, target_id: &str) -> Result<Connection, ConnectError>` 和 `async fn accept(&self, tcp: TcpStream) -> Result<Connection, ConnectError>`。`TcpStream` 均指 `tokio::net::TcpStream`。

- [x] **Step 1** 把 T01 的 `rcgen` 原配置移至普通依赖。按下列分区增补清单，`lib.rs` 加 `pub mod transfer;`，`transfer/mod.rs` 挂 `mod tls;`，`tls.rs` 挂 `#[cfg(test)] mod tests;`。保持 T01 后端。仅在目标平台构建受阻时按规格记录原因并统一调整。`tls12` 仅供测试夹具构造旧版对端。

  ```toml
  # [dependencies]
  tokio = { version = "1", features = ["rt", "net", "time", "io-util"] }
  rustls = { version = "0.23.49", default-features = false, features = ["std", "aws_lc_rs"] }
  tokio-rustls = { version = "0.26.6", default-features = false, features = ["aws_lc_rs"] }
  # [dev-dependencies]
  tokio = { version = "1", features = ["macros", "test-util"] }
  rustls = { version = "0.23.49", default-features = false, features = ["tls12"] }
  ```

- [x] **Step 2** 在 `tls/tests.rs` 用 `#[tokio::test]` 建立回环 TCP 对，`tokio::join!` 并行握手，测试限时 5 秒。`mutual_tls` 让甲连乙，`out` 和 `inc` 为两端成功结果。`reissued_leaf_keeps_id` 从各自目录重载甲乙，各用原密钥重签 SAN 为 `unrelated.invalid`、有效期为 2000-01-01 至 2001-01-01 的证书，替换两端证书复测。日期用 `rcgen::date_time_ymd`。

  ```rust
  assert_eq!(out.peer_id, b.device_id());
  assert_eq!(inc.peer_id, a.device_id());
  for conn in [&out, &inc] {
      let state = conn.stream.get_ref().1;
      assert_eq!(state.protocol_version(), Some(rustls::ProtocolVersion::TLSv1_3));
      assert_eq!(state.alpn_protocol(), Some(b"local-first/1".as_slice()));
      assert!(matches!(state.handshake_kind(), Some(rustls::HandshakeKind::Full | rustls::HandshakeKind::FullWithHelloRetryRequest)));
  }
  ```

- [x] **Step 3** 写下列拒绝测试。夹具只改变被测条件，用真实 `TlsConnector` 或 `TlsAcceptor` 配合 Step 9 的 `finish`，校验方走生产路径。`out`、`inc` 为两端结果，导入 `ConnectError::*`。检查 `Handshake(e)` 内因用 `e.get_ref().and_then(|v| v.downcast_ref::<rustls::Error>())`。

  | 测试 | 设置与断言 |
  | --- | --- |
  | `wrong_target_after_success` | 同一对端先成功，重连时只替换目标 ID 第 5 个字符为不同的合法 Base32 字符。`assert!(matches!(out, Err(IdentityMismatch)))`，`assert!(inc.is_err())`。再次用正确 ID 能成功。 |
  | `client_cert_required` | 测试客户端用 `with_no_client_auth()`。`assert!(matches!(inc, Err(Handshake(_))))`，内层为 `rustls::Error::NoCertificatesPresented`。 |
  | `bad_certificate_verify` | 仅测试端用 `CertifiedKey::new` 搭配原叶证书和第三把 Ed25519 签名密钥，经 `SingleCertAndKey` 替换配置里的 resolver。服务端错签时 `assert!(matches!(out, Err(Handshake(_))))`，客户端错签时 `assert!(matches!(inc, Err(Handshake(_))))`，核对内层均为 `InvalidCertificate(BadSignature)`。 |
  | `alpn_mismatch` | 服务端仅配置 `local-first/2`，`assert!(matches!(out, Err(IncompatibleVersion)))`，`assert!(matches!(inc, Err(IncompatibleVersion)))`。 |
  | `tls12_only` | 测试客户端仅启用 `rustls::version::TLS12`，保留正确 ALPN。`assert!(matches!(inc, Err(IncompatibleVersion)))`，`assert!(out.is_err())`。 |
  | `missing_alpn` | 两轮分别清空客户端、服务端的 `alpn_protocols`。两轮均断言本地生产端 `assert!(matches!(result, Err(IncompatibleVersion)))`。 |

  拒绝测试仅在校验端成功交付流时计数并写探针，断言 `assert_eq!(app_entries, 0)`。目标错误时独立检查监听方原始 `TlsAcceptor::accept` 失败，防止握手后才比 ID。按 [TLS 1.3 握手顺序](https://www.rfc-editor.org/rfc/rfc8446.html#section-4.4.4)，客户端可能先成功再收到拒绝。客户端缺证或错签时若已连上，只读并断言 `assert!(!matches!(read, Ok(n) if n > 0))`。禁止以 TCP 字节数判断应用数据。

- [x] **Step 4** 运行 `cargo test -p local-first-core --lib transfer::tls::`。**Expected** 因缺少 `Tls` 等接口编译失败。只有此轮允许更新锁文件，排除依赖错误并核对 `git diff -- Cargo.lock`。

- [x] **Step 5** 在 `mod.rs` 定义上述连接和错误类型。在 `tls.rs` 实现 `Tls::new`，用 `KeyPair::from_pkcs8_der_and_sign_algo` 和 `PKCS_ED25519` 导入 T01 材料，调用 `CertificateParams::default().self_signed(&pair)`。用 [CertifiedKey::from_der](https://docs.rs/rustls/latest/rustls/sign/struct.CertifiedKey.html#method.from_der) 校验本机证钥匹配，通过 `Arc<SingleCertAndKey>` 供双向配置复用。证书不落盘，初始化失败传回 `io::Error`。

- [x] **Step 6** 在 `tls.rs` 实现 `fn peer_id(cert: &CertificateDer<'_>) -> Result<String, rustls::Error>`，用 [ParsedCertificate](https://docs.rs/rustls/latest/rustls/server/struct.ParsedCertificate.html) 提取 `subject_public_key_info()` 交给 T01。实现 [ServerCertVerifier](https://docs.rs/rustls/latest/rustls/client/danger/trait.ServerCertVerifier.html) 和 [ClientCertVerifier](https://docs.rs/rustls/latest/rustls/server/danger/trait.ClientCertVerifier.html)。前者在 `verify_server_cert` 比对完整目标 ID，仅不符时返回 `InvalidCertificate(ApplicationVerificationFailure)`。后者要求客户端证书，`root_hint_subjects` 为空，`verify_client_cert` 验证叶证书可解析。解析错误直接返回。

- [x] **Step 7** 两个校验器仅声明并接受 `SignatureScheme::ED25519`。`verify_tls13_signature` 委托 [rustls::crypto::verify_tls13_signature](https://docs.rs/rustls/latest/rustls/crypto/index.html) 验证原消息、叶证书和签名，算法取自同一 provider 的 `signature_verification_algorithms`。TLS 1.2 回调返回错误。禁止手工断言握手签名有效。

- [x] **Step 8** 用 `builder_with_provider` 显式传 `Arc::new(rustls::crypto::aws_lc_rs::default_provider())`，`with_protocol_versions(&[&rustls::version::TLS13])`，双端 ALPN 列表仅 `b"local-first/1"`。服务端配置随启动构造，`send_tls13_tickets = 0`。`fn client_config(&self, target_id: &str) -> io::Result<ClientConfig>` 每次构造独立校验器，`Resumption::disabled()`，关闭早期数据，`ServerName` 取目标 IP。

- [x] **Step 9** 实现 `Tls::connect` 和 `Tls::accept`，用 `.map(Into::into)` 统一后交给 `fn finish(result: io::Result<tokio_rustls::TlsStream<TcpStream>>) -> Result<Connection, ConnectError>`。复核 `alpn_protocol()` 精确匹配，缺失也返回 `IncompatibleVersion`。只从当前连接 `peer_certificates()` 首张证书取 `peer_id`，缺证即失败。按 Step 3 下转错误，目标不符标记映射 `IdentityMismatch`，`NoApplicationProtocol`、对应远端告警、`ProtocolVersion` 告警及 [TLS 版本不兼容](https://docs.rs/rustls/latest/rustls/enum.PeerIncompatible.html) 的 `Tls12NotOfferedOrEnabled`、`SupportedVersionsExtensionRequired` 映射 `IncompatibleVersion`。其余握手错误保留在 `Handshake` 中，不匹配文案。

- [x] **Step 10** 运行 `cargo test -p local-first-core --locked --lib transfer::tls::`。**Expected** 上述 8 个测试均执行且通过，包括双向错签和缺失 ALPN。

- [x] **Step 11** 仅核对文件表第 1 组，按调度交付实现提交 `feat: 用设备身份建立双向认证的 TLS 1.3 通道`。

### Task 2　监听、连接和单地址时限

**Files** 文件表第 2 组。测试为 `transfer::loopback_tests`。

**Interfaces**

- 消费 Task 1 的 `Tls::new`、`Tls::connect`、`Tls::accept`、`Connection` 和 `ConnectError`。`transfer` 公开 `ListenConfig { pub interface: Ipv4Addr, pub port: u16 }`，实现 `Default`，以及下列 `Endpoint` 方法。

  ```rust
  pub fn start(runtime: &tokio::runtime::Handle, identity: &DeviceIdentity, config: ListenConfig) -> io::Result<Self>
  pub fn port(&self) -> NonZeroU16
  pub async fn connect(&self, target_id: &str, addr: SocketAddrV4) -> Result<Connection, ConnectError>
  pub async fn accept(&self) -> Result<Connection, ConnectError>
  pub fn stop(self)
  ```

- T05 在传入的运行时上驱动每次 `connect` 或 `accept`，成功后 `into_parts()` 得到完整对端 ID 和独占的双向流，接收方用此 ID 标识发送者。握手失败只结束本次调用，可继续 `accept`。`port()` 供 T08 发布。T04 不启动常驻会话任务。

- [x] **Step 1** 在 `mod.rs` 挂 `#[cfg(test)] mod loopback_tests;`。写 `listen_and_rebind`，用 `Builder::new_current_thread().enable_all().build()` 自建运行时，在 `block_on` 外把 `rt.handle()` 传给 `start`。先用 `ListenConfig { port: 0, ..Default::default() }` 验证 `assert!(ep.listener.local_addr().unwrap().ip().is_unspecified())` 并停止。再用回环端口 0 的 `cfg` 验证释放。

  ```rust
  let default = ListenConfig::default();
  assert_eq!((default.interface, default.port), (Ipv4Addr::UNSPECIFIED, 45679));
  let ep = Endpoint::start(rt.handle(), &a, cfg).unwrap();
  let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, ep.port().get());
  assert_eq!(ep.listener.local_addr().unwrap(), SocketAddr::V4(addr));
  assert_eq!(std::net::TcpListener::bind(addr).unwrap_err().kind(), ErrorKind::AddrInUse);
  ep.stop();
  assert!(std::net::TcpListener::bind(addr).is_ok());
  ```

- [x] **Step 2** 写 `occupied_port_is_reachable`。用回环 `std::net::TcpListener` 占住系统分配的端口 `busy`，乙首选该端口，甲用端口 0。`assert_ne!(b_ep.port().get(), busy)`。用 `tokio::join!` 运行 `a_ep.connect(b.device_id(), addr)` 与 `b_ep.accept()`，`addr` 用回环地址和乙实际端口。两端均检查 `assert!(conn.stream.get_ref().0.nodelay().unwrap())`，再按 T05 调用方式收发。全程限时 5 秒。

  ```rust
  let (peer_b, mut tx) = out.into_parts();
  let (peer_a, mut rx) = inc.into_parts();
  assert_eq!(peer_b, b.device_id());
  assert_eq!(peer_a, a.device_id());
  let mut buf = [0; 4];
  tx.write_all(b"\x00\x80\xffA").await.unwrap();
  tx.flush().await.unwrap();
  rx.read_exact(&mut buf).await.unwrap();
  assert_eq!(&buf, b"\x00\x80\xffA");
  rx.write_all(b"pong").await.unwrap();
  rx.flush().await.unwrap();
  tx.read_exact(&mut buf).await.unwrap();
  assert_eq!(&buf, b"pong");
  ```

- [x] **Step 3** 写下列 `#[tokio::test]`。准备完夹具才 `tokio::time::pause()`，记下 `start = tokio::time::Instant::now()`。用 `timeout(Duration::from_secs(11), attempt).await.unwrap()` 驱动，停滞时让虚拟时间自动推进。每例断言 `assert!(matches!(result, Err(ConnectError::Timeout)))` 和 `assert!((Duration::from_secs(10)..Duration::from_secs(11)).contains(&start.elapsed()))`。

  | 测试 | 安排与释放证据 |
  | --- | --- |
  | `stalled_dial_is_dropped` | `connect_with` 的拨号 future 取 `async move { Ok(receiver.await.unwrap()) }`，使用 `tokio::sync::oneshot::channel::<TcpStream>()`，保留发送端，超时后 `assert!(sender.is_closed())`。 |
  | `one_deadline_for_tcp_and_tls` | 先建真实 TCP 对并等到发送端 `tcp.writable().await`。拨号 future 经 `tokio::time::sleep(Duration::from_secs(6))` 返回连接，裸对端保持静默。到期后读完积压的 ClientHello，`assert!(!wire.is_empty())` 并检查关闭。 |
  | `silent_inbound_is_closed` | 裸客户端连接后不发数据，先由 `ep.listener.accept().await` 取出 `tcp`。暂停时钟，驱动 Step 7 的 `ep.accept_tcp(tcp)` 到超时，检查客户端观察到关闭。恢复后同一端点用 `ep.accept()` 再次完成正常双向握手。 |

  检查关闭前 `tokio::time::resume()`。裸对端 `read_to_end(&mut wire)` 限时 2 秒，超时即失败。对读取结果断言 `assert!(eof.is_ok() || eof.is_err_and(|e| matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted)))`。

- [x] **Step 4** 运行 `cargo test -p local-first-core --locked --lib transfer::loopback_tests::`。**Expected** 新测试因缺少 `Endpoint`、`ListenConfig` 或 `connect_with` 编译失败。

- [x] **Step 5** 在 `mod.rs` 实现 `ListenConfig::default`、`Endpoint::start` 及 `port`。启动时创建一次 `Tls`，按配置用 `std::net::TcpListener::bind`。仅首选端口非零且 `AddrInUse` 时，保持接口不变改绑端口 0 一次。其他错误原样返回。由 `local_addr()` 取得实际端口，设为非阻塞，在 [runtime.enter()](https://docs.rs/tokio/latest/tokio/runtime/struct.Handle.html#method.enter) 作用域内用 `tokio::net::TcpListener::from_std` 注册。`Endpoint` 独占监听，`stop(self)` 释放它，直接丢弃等效。不得跨 `await` 持有 enter guard。

- [x] **Step 6** 在 `mod.rs` 定义 `const CONNECT_TIMEOUT: Duration = Duration::from_secs(10)`。`connect` 将 `TcpStream::connect(addr)` 直接交给私有 `async fn connect_with(&self, target_id: &str, addr: SocketAddrV4, dial: impl Future<Output = io::Result<TcpStream>>) -> Result<Connection, ConnectError>`。同一个 `tokio::time::timeout` 包住 `dial.await`、`set_nodelay(true)` 和 `self.tls.connect(tcp, *addr.ip(), target_id)`，禁止在两个阶段重新计时。

- [x] **Step 7** 实现 `Endpoint::accept`。等待 `listener.accept()` 后调用私有 `async fn accept_tcp(&self, tcp: TcpStream) -> Result<Connection, ConnectError>`，从此处起限时 10 秒，设 `TCP_NODELAY` 并调用 `self.tls.accept(tcp)`。两条路径将 TCP 错误映射为 `Io`，到期映射为 `Timeout`，握手分类原样保留。超时直接丢弃持有套接字的 future，不分离任务。

- [x] **Step 8** 运行 `cargo test -p local-first-core --locked --lib transfer::loopback_tests::` 和 `cargo test -p local-first-core --locked --lib transfer::`。**Expected** 分别通过 5 个和 13 个用例，无忽略，无需外网或实际等待 10 秒。

- [x] **Step 9** 在隔离的 T04 工作区执行回归，逐条确认退出码。**Expected** 测试、格式、静态检查、Core 独立编译及差异检查通过，无新增警告，依赖树不含 Tauri 及插件。

  ```powershell
  cargo fmt --all --check
  cargo test --workspace --locked
  cargo clippy --workspace --all-targets --locked
  cargo check --locked --manifest-path crates/core/Cargo.toml
  $tree = cargo tree --locked --manifest-path crates/core/Cargo.toml --target all
  if ($LASTEXITCODE -ne 0 -or $tree -match '(?:^|\s)tauri(?:-[\w-]+)? v\d') { throw '检查 Core 依赖树' }
  git diff --check
  ```

- [x] **Step 10** 只核对文件表第 2 组，按调度交付实现提交 `feat: 支持 IPv4 监听回退和单地址十秒连接时限`。向协调者返回 T05 可用接口、实际命令结果和未验证项。真实 `offer` 冒充复测归 T06，防火墙及其他实机验证沿用[待验证清单](tasks.md#实机待验证清单)。
