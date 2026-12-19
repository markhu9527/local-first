use super::{ConnectError, Connection, Endpoint, ListenConfig};
use crate::identity::DeviceIdentity;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener as StdListener};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::runtime::{Builder, Handle};
use tokio::sync::oneshot;
use tokio::time::{self, Instant, timeout};

mod candidate_order;

fn identity() -> (TempDir, DeviceIdentity) {
    let dir = tempfile::tempdir().unwrap();
    let id = DeviceIdentity::load_or_create(dir.path()).unwrap();
    (dir, id)
}

fn loopback(port: u16) -> ListenConfig {
    ListenConfig {
        interface: Ipv4Addr::LOCALHOST,
        port,
    }
}

fn addr(ep: &Endpoint) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, ep.port().get())
}

#[test]
fn listen_and_rebind() {
    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    let (_dir, a) = identity();
    let default = ListenConfig::default();
    assert_eq!(
        (default.interface, default.port),
        (Ipv4Addr::UNSPECIFIED, 45679)
    );
    let ep = Endpoint::start(rt.handle(), &a, ListenConfig { port: 0, ..default }).unwrap();
    assert!(ep.listener.local_addr().unwrap().ip().is_unspecified());
    ep.stop();

    let ep = Endpoint::start(rt.handle(), &a, loopback(0)).unwrap();
    let local = addr(&ep);
    assert_eq!(ep.listener.local_addr().unwrap(), SocketAddr::V4(local));
    assert_eq!(
        StdListener::bind(local).unwrap_err().kind(),
        ErrorKind::AddrInUse
    );
    ep.stop();
    assert!(StdListener::bind(local).is_ok());

    let rebound = Endpoint::start(rt.handle(), &a, loopback(local.port())).unwrap();
    assert_eq!(addr(&rebound), local);
    drop(rebound);
    assert!(StdListener::bind(local).is_ok());
}

#[tokio::test]
async fn occupied_port_is_reachable() {
    timeout(Duration::from_secs(5), async {
        let occupied = StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let busy = occupied.local_addr().unwrap().port();
        let (_dir_a, a) = identity();
        let (_dir_b, b) = identity();
        let a_ep = Endpoint::start(&Handle::current(), &a, loopback(0)).unwrap();
        let b_ep = Endpoint::start(&Handle::current(), &b, loopback(busy)).unwrap();
        assert_ne!(b_ep.port().get(), busy);
        assert_eq!(
            b_ep.listener.local_addr().unwrap(),
            SocketAddr::V4(addr(&b_ep))
        );

        let (out, inc) = tokio::join!(a_ep.connect(b.device_id(), addr(&b_ep)), b_ep.accept());
        let (out, inc) = (out.unwrap(), inc.unwrap());
        for conn in [&out, &inc] {
            assert!(conn.stream.get_ref().0.nodelay().unwrap());
        }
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
    })
    .await
    .unwrap();
}

async fn assert_timeout(attempt: impl Future<Output = Result<Connection, ConnectError>>) {
    time::pause();
    let start = Instant::now();
    let result = timeout(Duration::from_secs(11), attempt).await.unwrap();
    assert!(matches!(result, Err(ConnectError::Timeout)));
    assert!((Duration::from_secs(10)..Duration::from_secs(11)).contains(&start.elapsed()));
    time::resume();
}

async fn tcp_pair(ep: &Endpoint) -> (TcpStream, TcpStream) {
    timeout(Duration::from_secs(5), async {
        let client = TcpStream::connect(addr(ep)).await.unwrap();
        let (server, _) = ep.listener.accept().await.unwrap();
        client.writable().await.unwrap();
        (client, server)
    })
    .await
    .unwrap()
}

pub(super) async fn read_until_closed(mut peer: TcpStream) -> Vec<u8> {
    let mut wire = Vec::new();
    let eof = timeout(Duration::from_secs(2), peer.read_to_end(&mut wire))
        .await
        .unwrap();
    assert!(
        eof.is_ok()
            || eof.is_err_and(|e| matches!(
                e.kind(),
                ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
            ))
    );
    wire
}

#[tokio::test]
async fn stalled_dial_is_dropped() {
    let (_dir_a, a) = identity();
    let (_dir_b, b) = identity();
    let ep = Endpoint::start(&Handle::current(), &a, loopback(0)).unwrap();
    let (sender, receiver) = oneshot::channel::<TcpStream>();
    let dial = async move { Ok(receiver.await.unwrap()) };
    assert_timeout(ep.connect_with(b.device_id(), addr(&ep), dial)).await;
    assert!(sender.is_closed());
}

#[tokio::test]
async fn one_deadline_for_tcp_and_tls() {
    let (_dir_a, a) = identity();
    let (_dir_b, b) = identity();
    let a_ep = Endpoint::start(&Handle::current(), &a, loopback(0)).unwrap();
    let b_ep = Endpoint::start(&Handle::current(), &b, loopback(0)).unwrap();
    let (tcp, peer) = tcp_pair(&b_ep).await;
    let dial = async move {
        time::sleep(Duration::from_secs(6)).await;
        Ok(tcp)
    };
    assert_timeout(a_ep.connect_with(b.device_id(), addr(&b_ep), dial)).await;
    let wire = read_until_closed(peer).await;
    assert!(!wire.is_empty(), "必须已发送 ClientHello 并进入 TLS 阶段");
}

#[tokio::test]
async fn handshake_budget() {
    let (_dir, identity) = identity();
    let ep = Endpoint::start(&Handle::current(), &identity, loopback(0)).unwrap();
    let (client, tcp) = tcp_pair(&ep).await;
    time::pause();
    let start = Instant::now();
    let handshake = ep.accept_tcp(tcp);
    time::advance(Duration::from_secs(6)).await;
    let result = timeout(Duration::from_secs(5), handshake)
        .await
        .expect("握手应使用接入时开始的十秒预算");
    assert!(matches!(result, Err(ConnectError::Timeout)));
    assert!((10..11).contains(&start.elapsed().as_secs()));
    time::resume();
    assert!(read_until_closed(client).await.is_empty());
}

#[tokio::test]
async fn silent_inbound_is_closed() {
    let (_dir_a, a) = identity();
    let (_dir_b, b) = identity();
    let ep = Endpoint::start(&Handle::current(), &b, loopback(0)).unwrap();
    let (client, tcp) = tcp_pair(&ep).await;
    assert_timeout(async { ep.accept_tcp(tcp).await }).await;
    read_until_closed(client).await;

    let a_ep = Endpoint::start(&Handle::current(), &a, loopback(0)).unwrap();
    timeout(Duration::from_secs(5), async {
        let (out, inc) = tokio::join!(a_ep.connect(b.device_id(), addr(&ep)), ep.accept());
        assert_eq!(out.unwrap().into_parts().0, b.device_id());
        assert_eq!(inc.unwrap().into_parts().0, a.device_id());
    })
    .await
    .unwrap();
}
