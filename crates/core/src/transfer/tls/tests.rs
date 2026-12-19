use super::*;
use crate::transfer::ConnectError::*;
use rcgen::date_time_ymd;
use rustls::client::{ResolvesClientCert, WantsClientCert};
use rustls::{ConfigBuilder, HandshakeKind, ProtocolVersion, SupportedProtocolVersion};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;

type Attempt = Result<Connection, ConnectError>;

struct Device {
    dir: TempDir,
    identity: DeviceIdentity,
    tls: Tls,
}

impl Device {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let identity = DeviceIdentity::load_or_create(dir.path()).unwrap();
        let tls = Tls::new(&identity).unwrap();
        Self { dir, identity, tls }
    }

    fn device_id(&self) -> &str {
        self.identity.device_id()
    }

    fn key(&self) -> Arc<CertifiedKey> {
        self.tls
            .cert
            .resolve(&[], &[SignatureScheme::ED25519])
            .unwrap()
    }

    fn reissue(&mut self) {
        let reloaded = DeviceIdentity::load_or_create(self.dir.path()).unwrap();
        let der = PrivatePkcs8KeyDer::from(reloaded.pkcs8_der());
        let pair = KeyPair::from_pkcs8_der_and_sign_algo(&der, &PKCS_ED25519).unwrap();
        let mut params = CertificateParams::new(vec!["unrelated.invalid".into()]).unwrap();
        params.not_before = date_time_ymd(2000, 1, 1);
        params.not_after = date_time_ymd(2001, 1, 1);
        let leaf = params.self_signed(&pair).unwrap();
        let key = CertifiedKey::from_der(
            vec![leaf.into()],
            der.clone_key().into(),
            &self.tls.provider,
        )
        .unwrap();
        let cert = Arc::new(SingleCertAndKey::from(key));
        self.tls.cert = cert.clone();
        Arc::make_mut(&mut self.tls.server).cert_resolver = cert;
    }
}

async fn with_peers(test: impl AsyncFnOnce(Device, Device, TcpListener)) {
    timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        test(Device::new(), Device::new(), listener).await;
    })
    .await
    .unwrap();
}

async fn tcp_pair(listener: &TcpListener) -> (TcpStream, TcpStream) {
    let (client, server) = tokio::join!(
        TcpStream::connect(listener.local_addr().unwrap()),
        listener.accept(),
    );
    (client.unwrap(), server.unwrap().0)
}

async fn handshake(
    a: &Device,
    b: &Device,
    listener: &TcpListener,
    target: &str,
) -> (Attempt, Attempt) {
    let (tx, rx) = tcp_pair(listener).await;
    tokio::join!(
        a.tls.connect(tx, Ipv4Addr::LOCALHOST, target),
        b.tls.accept(rx)
    )
}

async fn assert_mutual(a: &Device, b: &Device, listener: &TcpListener) {
    let (out, inc) = handshake(a, b, listener, b.device_id()).await;
    let (out, inc) = (out.unwrap(), inc.unwrap());
    assert_eq!(out.peer_id, b.device_id());
    assert_eq!(inc.peer_id, a.device_id());
    for conn in [&out, &inc] {
        let state = conn.stream.get_ref().1;
        assert_eq!(state.protocol_version(), Some(ProtocolVersion::TLSv1_3));
        assert_eq!(state.alpn_protocol(), Some(b"local-first/1".as_slice()));
        assert!(matches!(
            state.handshake_kind(),
            Some(HandshakeKind::Full | HandshakeKind::FullWithHelloRetryRequest)
        ));
    }
}

#[tokio::test]
async fn mutual_tls() {
    with_peers(async |a, b, listener| {
        assert_mutual(&a, &b, &listener).await;
    })
    .await;
}

#[tokio::test]
async fn reissued_leaf_keeps_id() {
    with_peers(async |mut a, mut b, listener| {
        assert_mutual(&a, &b, &listener).await;
        a.reissue();
        b.reissue();
        assert_mutual(&a, &b, &listener).await;
    })
    .await;
}

// 只在校验方交付连接后模拟应用层写入，握手流量不计入探针。
async fn rejected(mut result: Attempt) -> ConnectError {
    let mut app_entries = 0;
    if let Ok(conn) = &mut result {
        app_entries += 1;
        let _ = conn.stream.write_all(b"probe").await;
        let _ = conn.stream.flush().await;
    }
    assert_eq!(app_entries, 0);
    result.err().unwrap()
}

async fn assert_handshake_error(result: Attempt, expected: rustls::Error) {
    let error = rejected(result).await;
    let Handshake(e) = error else {
        panic!("意外的错误类型 {error:?}");
    };
    assert_eq!(
        e.get_ref().and_then(|v| v.downcast_ref::<rustls::Error>()),
        Some(&expected)
    );
}

// TLS 1.3 客户端可能在收到服务端的拒绝告警前完成本地握手。
async fn assert_no_reply(out: Attempt) {
    if let Ok(mut conn) = out {
        let read = conn.stream.read(&mut [0; 1]).await;
        assert!(!matches!(read, Ok(n) if n > 0));
    }
}

#[tokio::test]
async fn wrong_target_after_success() {
    with_peers(async |a, b, listener| {
        assert_mutual(&a, &b, &listener).await;
        let mut wrong = b.device_id().to_owned();
        let other = if &wrong[4..5] == "A" { "B" } else { "A" };
        wrong.replace_range(4..5, other);

        let (out, inc) = handshake(&a, &b, &listener, &wrong).await;
        assert!(matches!(rejected(out).await, IdentityMismatch));
        assert!(inc.is_err());

        // 绕过服务端 finish，确保客户端在 TLS 握手内就中止。
        let (tx, rx) = tcp_pair(&listener).await;
        let acceptor = TlsAcceptor::from(b.tls.server.clone());
        let (out, inc) = tokio::join!(
            a.tls.connect(tx, Ipv4Addr::LOCALHOST, &wrong),
            acceptor.accept(rx)
        );
        assert!(matches!(rejected(out).await, IdentityMismatch));
        assert!(inc.is_err());
        assert_mutual(&a, &b, &listener).await;
    })
    .await;
}

fn client_builder(
    a: &Device,
    b: &Device,
    version: &'static SupportedProtocolVersion,
) -> ConfigBuilder<ClientConfig, WantsClientCert> {
    ClientConfig::builder_with_provider(a.tls.provider.clone())
        .with_protocol_versions(&[version])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(VerifyServer {
            target_id: b.device_id().to_owned(),
            algorithms: a.tls.provider.signature_verification_algorithms,
        }))
}

async fn custom_client(
    config: ClientConfig,
    b: &Device,
    listener: &TcpListener,
) -> (Attempt, Attempt) {
    let (tx, rx) = tcp_pair(listener).await;
    let connector = TlsConnector::from(Arc::new(config));
    let (out, inc) = tokio::join!(
        connector.connect(ServerName::from(Ipv4Addr::LOCALHOST), tx),
        b.tls.accept(rx)
    );
    (finish(out.map(Into::into)), inc)
}

#[tokio::test]
async fn client_cert_required() {
    with_peers(async |a, b, listener| {
        let mut config = client_builder(&a, &b, &rustls::version::TLS13).with_no_client_auth();
        config.alpn_protocols = vec![b"local-first/1".to_vec()];
        let (out, inc) = custom_client(config, &b, &listener).await;
        assert_handshake_error(inc, rustls::Error::NoCertificatesPresented).await;
        assert_no_reply(out).await;
    })
    .await;
}

#[tokio::test]
async fn bad_certificate_verify() {
    with_peers(async |a, mut b, listener| {
        let third = Device::new();
        let wrong_signer = |device: &Device| {
            let key = CertifiedKey::new(device.key().cert.clone(), third.key().key.clone());
            Arc::new(SingleCertAndKey::from(key))
        };
        let bad_signature = rustls::Error::InvalidCertificate(CertificateError::BadSignature);
        let original = b.tls.server.clone();
        Arc::make_mut(&mut b.tls.server).cert_resolver = wrong_signer(&b);
        let (out, inc) = handshake(&a, &b, &listener, b.device_id()).await;
        assert_handshake_error(out, bad_signature.clone()).await;
        assert!(inc.is_err());
        b.tls.server = original;

        let mut config = a.tls.client_config(b.device_id()).unwrap();
        config.client_auth_cert_resolver = wrong_signer(&a);
        let (out, inc) = custom_client(config, &b, &listener).await;
        assert_handshake_error(inc, bad_signature).await;
        assert_no_reply(out).await;
    })
    .await;
}

#[tokio::test]
async fn alpn_mismatch() {
    with_peers(async |a, mut b, listener| {
        Arc::make_mut(&mut b.tls.server).alpn_protocols = vec![b"local-first/2".to_vec()];
        let (out, inc) = handshake(&a, &b, &listener, b.device_id()).await;
        assert!(matches!(rejected(out).await, IncompatibleVersion));
        assert!(matches!(rejected(inc).await, IncompatibleVersion));
    })
    .await;
}

#[tokio::test]
async fn tls12_only() {
    with_peers(async |a, b, listener| {
        let mut config = client_builder(&a, &b, &rustls::version::TLS12)
            .with_client_cert_resolver(a.tls.cert.clone());
        config.alpn_protocols = vec![b"local-first/1".to_vec()];
        let (out, inc) = custom_client(config, &b, &listener).await;
        assert!(matches!(rejected(inc).await, IncompatibleVersion));
        assert!(out.is_err());
    })
    .await;
}

#[tokio::test]
async fn missing_alpn() {
    with_peers(async |a, mut b, listener| {
        let mut config = a.tls.client_config(b.device_id()).unwrap();
        config.alpn_protocols.clear();
        let (_, inc) = custom_client(config, &b, &listener).await;
        assert!(matches!(rejected(inc).await, IncompatibleVersion));

        Arc::make_mut(&mut b.tls.server).alpn_protocols.clear();
        let (out, _) = handshake(&a, &b, &listener, b.device_id()).await;
        assert!(matches!(rejected(out).await, IncompatibleVersion));
    })
    .await;
}
