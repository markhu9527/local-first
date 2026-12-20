use super::*;
use crate::transfer::{
    CancelReason, Incoming, IncomingItem, ItemKind, ListenConfig, OutgoingItem, TransferEvent,
    TransferService, TransferSide, TransferState,
};
use std::sync::mpsc::Receiver;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::runtime::{Builder, Handle};
use tokio::sync::oneshot;
use tokio::time::timeout;

pub(super) struct CancelPeer {
    handle: Handle,
    transfer: Option<TransferService>,
    incoming: Receiver<Incoming>,
    held: Option<Incoming>,
    reader: Option<DuplexStream>,
    writers: Vec<DuplexStream>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
    closed: bool,
}

impl CancelPeer {
    pub(super) fn start(
        identity: &DeviceIdentity,
        discovery: &mut DiscoveryService,
        udp: u16,
    ) -> Self {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        let handle = rt.handle().clone();
        let (incoming_tx, incoming) = mpsc::channel();
        let transfer =
            TransferService::start(
                &handle,
                identity,
                ListenConfig {
                    interface: Ipv4Addr::LOCALHOST,
                    port: 0,
                },
                move |event| match event {
                    TransferEvent::Incoming(request) => {
                        println!("{PREFIX}CANCEL_PENDING {}", request.offer.transfer_id);
                        incoming_tx.send(request).unwrap();
                    }
                    TransferEvent::State {
                        transfer_id,
                        state: TransferState::Cancelled { by, reason },
                    } => {
                        println!(
                            "{PREFIX}CANCEL_END {}",
                            json!({
                                "id": transfer_id,
                                "by": match by {
                                    TransferSide::Sender => "sender",
                                    TransferSide::Receiver => "receiver",
                                },
                                "reason": match reason {
                                    CancelReason::User => "user",
                                    CancelReason::Shutdown => "shutdown",
                                    other => panic!("未预期的取消原因 {other:?}"),
                                },
                            })
                        );
                    }
                    TransferEvent::State {
                        state:
                            TransferState::Completed
                            | TransferState::Rejected(_)
                            | TransferState::Failed(_),
                        ..
                    } => {
                        println!("{PREFIX}FAILED unexpected terminal");
                    }
                    TransferEvent::State { .. } | TransferEvent::Progress { .. } => {}
                },
            )
            .unwrap();
        discovery
            .start(DiscoveryConfig {
                transfer_port: Some(transfer.port()),
                ..DiscoveryConfig::loopback(udp)
            })
            .unwrap();
        println!("{PREFIX}LISTENING {}", transfer.port());
        let (stop, stop_rx) = oneshot::channel();
        let thread = thread::spawn(move || {
            rt.block_on(async {
                let _ = stop_rx.await;
            });
        });
        Self {
            handle,
            transfer: Some(transfer),
            incoming,
            held: None,
            reader: None,
            writers: Vec::new(),
            stop: Some(stop),
            thread: Some(thread),
            closed: false,
        }
    }

    pub(super) fn step(&mut self, command: &str, discovery: &mut DiscoveryService) {
        if command == "CANCEL_SHUTDOWN" {
            self.close(discovery);
            println!("{PREFIX}CANCEL_STOPPED");
            return;
        }
        if let Some(id) = command.strip_prefix("CANCEL_HOLD ") {
            self.hold(id, discovery);
            return;
        }
        if command == "CANCEL_OFFER" {
            self.offer(discovery);
            return;
        }
        if let Some(id) = command.strip_prefix("CANCEL_USER ") {
            let id = id.parse().unwrap();
            let transfer = self.transfer.as_ref().expect("transfer");
            let cancelled = self.run(async { transfer.cancel(id).await });
            assert!(cancelled);
            return;
        }
        panic!("unexpected cancel command: {command}");
    }

    fn hold(&mut self, id: &str, discovery: &DiscoveryService) {
        let id: Uuid = id.parse().unwrap();
        let request = self.take_incoming(id);
        assert_eq!(request.peer_id, discovery.snapshot().peers[0].device_id);
        let items = &request.offer.items;
        assert_eq!(items.len(), 1);
        let ItemKind::File { name } = &items[0].kind else {
            panic!("预期文件条目");
        };
        assert_eq!(
            (items[0].index, name.as_str(), items[0].size),
            (0, "发送.bin", 65_536)
        );
        let (reader, writer) = duplex(1);
        assert!(request.accept(vec![IncomingItem {
            index: 0,
            sink: Box::new(writer),
        }]));
        let mut reader = reader;
        let first = self.run(async {
            let mut first = [0u8; 1];
            reader.read_exact(&mut first).await.unwrap();
            first[0]
        });
        assert_eq!(first, 7);
        self.reader = Some(reader);
        println!("{PREFIX}CANCEL_BLOCKED {id}");
    }

    fn offer(&mut self, discovery: &DiscoveryService) {
        let snapshot = discovery.snapshot();
        let [peer] = snapshot.peers.as_slice() else {
            panic!("预期仅有一个对端，收到 {:?}", snapshot.peers);
        };
        let target = peer.device_id.clone();
        let addrs = discovery.transfer_candidates(&target);
        assert_eq!(addrs.len(), 1);
        let (mut done_writer, done_reader) = duplex(16);
        self.run(async {
            done_writer.write_all(b"done").await.unwrap();
        });
        drop(done_writer);
        let (mut unfinished_writer, unfinished_reader) = duplex(65_536);
        self.run(async {
            unfinished_writer
                .write_all(&vec![7u8; 65_536])
                .await
                .unwrap();
        });
        self.writers.push(unfinished_writer);
        let transfer = self.transfer.as_ref().expect("transfer");
        let id = self.run(async {
            transfer
                .send_candidates(
                    &target,
                    addrs,
                    vec![
                        OutgoingItem {
                            kind: ItemKind::File {
                                name: "完成.bin".into(),
                            },
                            size: 4,
                            source: Box::new(done_reader),
                        },
                        OutgoingItem {
                            kind: ItemKind::File {
                                name: "未完.bin".into(),
                            },
                            size: 65_537,
                            source: Box::new(unfinished_reader),
                        },
                    ],
                )
                .await
                .unwrap()
        });
        println!("{PREFIX}CANCEL_SENT {id}");
    }

    fn take_incoming(&mut self, id: Uuid) -> Incoming {
        if let Some(held) = self.held.take() {
            if held.offer.transfer_id == id {
                return held;
            }
            self.held = Some(held);
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match self.incoming.try_recv() {
                Ok(request) if request.offer.transfer_id == id => return request,
                Ok(request) => {
                    assert!(self.held.is_none(), "已有未答复请求");
                    self.held = Some(request);
                }
                Err(mpsc::TryRecvError::Empty) => {
                    assert!(Instant::now() < deadline, "等待入站请求超时");
                    thread::sleep(Duration::from_millis(10));
                }
                Err(mpsc::TryRecvError::Disconnected) => panic!("入站通道已关闭"),
            }
        }
    }

    fn run<T>(&self, work: impl Future<Output = T>) -> T {
        self.handle
            .block_on(async { timeout(Duration::from_secs(20), work).await.unwrap() })
    }

    fn close(&mut self, discovery: &mut DiscoveryService) {
        if self.closed {
            return;
        }
        self.closed = true;
        discovery.stop();
        if let Some(transfer) = self.transfer.take() {
            self.run(async { transfer.shutdown().await.unwrap() });
        }
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }

    pub(super) fn shutdown(mut self, discovery: &mut DiscoveryService) {
        self.close(discovery);
    }
}
