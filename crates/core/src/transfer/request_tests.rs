//! 对端用 T04 原始连接和独立的报文编解码，避免同一实现掩盖收发错误。
use super::{
    DeviceIdentity, Endpoint, Incoming, ItemKind, ListenConfig, OutgoingItem, TransferEvent,
    TransferService, TransferState,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::num::NonZeroU16;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::time::timeout;
use uuid::Uuid;

mod lifecycle;
mod receiver;
mod roundtrip;
mod routes;
mod sender;

pub(super) async fn within_limit(test: impl Future<Output = ()>) {
    timeout(Duration::from_secs(5), test).await.unwrap();
}

pub(super) fn identity() -> (TempDir, DeviceIdentity) {
    let dir = tempfile::tempdir().unwrap();
    let id = DeviceIdentity::load_or_create(dir.path()).unwrap();
    (dir, id)
}

pub(super) const LOOPBACK: ListenConfig = ListenConfig {
    interface: Ipv4Addr::LOCALHOST,
    port: 0,
};

pub(super) fn addr(port: NonZeroU16) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, port.get())
}

pub(super) fn endpoint(identity: &DeviceIdentity) -> Endpoint {
    Endpoint::start(&Handle::current(), identity, LOOPBACK).unwrap()
}

pub(super) type Events = mpsc::UnboundedReceiver<TransferEvent>;

pub(super) fn service(identity: &DeviceIdentity) -> (TransferService, Events) {
    let (tx, rx) = mpsc::unbounded_channel();
    let service = TransferService::start(&Handle::current(), identity, LOOPBACK, move |event| {
        tx.send(event).unwrap();
    })
    .unwrap();
    (service, rx)
}

// 只适配检查状态的旧夹具，意外的进度仍交给原断言。
pub(super) fn state_notifier(
    events: mpsc::UnboundedSender<TransferEvent>,
) -> impl Fn(TransferEvent) + Send + Sync {
    let active = Mutex::new(HashSet::new());
    move |event| {
        let mut active = active.lock().unwrap();
        match &event {
            TransferEvent::State {
                transfer_id,
                state: TransferState::Sending { .. } | TransferState::Receiving,
            } => {
                active.insert(*transfer_id);
            }
            TransferEvent::State { transfer_id, .. } => {
                active.remove(transfer_id);
            }
            TransferEvent::Progress { transfer_id, .. } if active.contains(transfer_id) => return,
            _ => {}
        }
        events.send(event).unwrap();
    }
}

pub(super) fn state_service(identity: &DeviceIdentity) -> (TransferService, Events) {
    let (tx, rx) = mpsc::unbounded_channel();
    let service =
        TransferService::start(&Handle::current(), identity, LOOPBACK, state_notifier(tx)).unwrap();
    (service, rx)
}

pub(super) async fn state(events: &mut Events, id: Uuid) -> TransferState {
    match events.recv().await.unwrap() {
        TransferEvent::State { transfer_id, state } => {
            assert_eq!(transfer_id, id);
            state
        }
        other => panic!("预期状态事件，收到 {other:?}"),
    }
}

pub(super) async fn incoming(events: &mut Events, id: Uuid) -> Incoming {
    assert!(matches!(state(events, id).await, TransferState::Waiting));
    match events.recv().await.unwrap() {
        TransferEvent::Incoming(req) => {
            assert_eq!(req.offer.transfer_id, id);
            req
        }
        other => panic!("预期入站请求，收到 {other:?}"),
    }
}

pub(super) fn assert_no_events(events: &mut Events) {
    assert!(matches!(
        events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[derive(Default)]
pub(super) struct Counts {
    polls: AtomicUsize,
    drops: AtomicUsize,
}

impl Counts {
    pub(super) fn snapshot(&self) -> (usize, usize) {
        (
            self.polls.load(Ordering::SeqCst),
            self.drops.load(Ordering::SeqCst),
        )
    }
}

struct MemorySource {
    bytes: &'static [u8],
    counts: Arc<Counts>,
}

impl AsyncRead for MemorySource {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        self.counts.polls.fetch_add(1, Ordering::SeqCst);
        Pin::new(&mut self.bytes).poll_read(cx, buf)
    }
}

impl Drop for MemorySource {
    fn drop(&mut self) {
        self.counts.drops.fetch_add(1, Ordering::SeqCst);
    }
}

pub(super) fn tracked(kind: ItemKind) -> (OutgoingItem, Arc<Counts>) {
    let counts = Arc::new(Counts::default());
    let source = MemorySource {
        bytes: b"abc",
        counts: counts.clone(),
    };
    (
        OutgoingItem {
            kind,
            size: 3,
            source: Box::new(source),
        },
        counts,
    )
}

pub(super) async fn connect(
    ep: &Endpoint,
    peer: &DeviceIdentity,
    service: &TransferService,
) -> impl AsyncRead + AsyncWrite + Unpin + use<> {
    ep.connect(peer.device_id(), addr(service.port()))
        .await
        .unwrap()
        .into_parts()
        .1
}

pub(super) fn offer(id: Uuid) -> Value {
    json!({
        "type":"offer","transferId":id,"senderName":"甲","senderPlatform":"linux",
        "items":[{"index":0,"kind":"text","size":3}]
    })
}

pub(super) fn packet(msg: &Value) -> Vec<u8> {
    let json = serde_json::to_vec(msg).unwrap();
    let mut bytes = ((json.len() + 1) as u32).to_be_bytes().to_vec();
    bytes.push(0);
    bytes.extend_from_slice(&json);
    bytes
}

pub(super) async fn write_bytes(stream: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) {
    stream.write_all(bytes).await.unwrap();
    stream.flush().await.unwrap();
}

pub(super) async fn read_json(stream: &mut (impl AsyncRead + Unpin)) -> Value {
    let length = stream.read_u32().await.unwrap();
    assert!((1..=1_048_576).contains(&length));
    assert_eq!(stream.read_u8().await.unwrap(), 0);
    let mut json = vec![0; length as usize - 1];
    stream.read_exact(&mut json).await.unwrap();
    serde_json::from_slice(&json).unwrap()
}

pub(super) async fn assert_closed(stream: &mut (impl AsyncRead + Unpin)) {
    let mut tail = Vec::new();
    stream.take(1).read_to_end(&mut tail).await.unwrap();
    assert!(tail.is_empty(), "终结后仍收到数据 {tail:?}");
}
