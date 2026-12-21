use super::*;
use crate::transfer::{
    Incoming, IncomingItem, Item, ItemKind, ListenConfig, OutgoingItem, RejectReason,
    TransferEvent, TransferService, TransferState, TransferState::*,
};
use std::net::TcpListener;
use std::process::ExitStatus;
use tokio::io::{AsyncReadExt, duplex};
use tokio::runtime::{Builder, Handle, Runtime};
use tokio::sync::mpsc::{UnboundedReceiver, error::TryRecvError, unbounded_channel};
use tokio::time::timeout;

type Events = UnboundedReceiver<TransferEvent>;

fn start_node(
    rt: &Handle,
    identity: &DeviceIdentity,
    udp: u16,
) -> (TransferService, DiscoveryService, Events) {
    let (tx, events) = unbounded_channel();
    let config = ListenConfig {
        interface: Ipv4Addr::LOCALHOST,
        ..Default::default()
    };
    let transfer = TransferService::start(rt, identity, config, move |event| {
        tx.send(event).unwrap();
    })
    .unwrap();
    let mut discovery = DiscoveryService::new(identity, |_| {});
    discovery
        .start(DiscoveryConfig {
            transfer_port: Some(transfer.port()),
            ..DiscoveryConfig::loopback(udp)
        })
        .unwrap();
    (transfer, discovery, events)
}

struct ChildGuard(Child);

impl ChildGuard {
    fn wait(mut self) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "接收进程未及时退出");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn spawn_receiver(udp: u16, dir: &TempDir) -> (ChildGuard, thread::JoinHandle<Vec<String>>) {
    let mut child = ChildGuard(
        Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "discovery::loopback_tests::transfer_process::receiver_child",
                "--ignored",
                "--nocapture",
            ])
            .env(PORT_ENV, udp.to_string())
            .env(IDENTITY_DIR_ENV, dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = child.0.stdout.take().unwrap();
    let output = thread::spawn(move || {
        BufReader::new(stdout)
            .lines()
            .map(Result::unwrap)
            .filter(|line| line.starts_with("T08_OK "))
            .collect()
    });
    (child, output)
}

// 目标和地址都从服务取得。独立观察套接字只用来核对实际发出的公告。
fn discover_peer(
    identity: &DeviceIdentity,
    transfer: &TransferService,
    discovery: &DiscoveryService,
    observer: &UdpSocket,
) -> (String, Vec<SocketAddrV4>) {
    let deadline = Instant::now() + DISCOVERY_TIMEOUT;
    let target = loop {
        let snapshot = discovery.snapshot();
        match snapshot.status {
            DiscoveryStatus::Failed { message, .. } => panic!("发现失败，{message}"),
            DiscoveryStatus::Running if !snapshot.peers.is_empty() => {
                let [peer] = snapshot.peers.as_slice() else {
                    panic!("预期仅有一个对端，收到 {:?}", snapshot.peers);
                };
                break peer.device_id.clone();
            }
            _ => {}
        }
        assert!(Instant::now() < deadline, "等待发现对端超时");
        thread::sleep(Duration::from_millis(10));
    };
    assert_ne!(target, identity.device_id());
    let addrs = discovery.transfer_candidates(&target);

    let mut local = None;
    let mut remote = None;
    while local.is_none() || remote.is_none() {
        let (_, SocketAddr::V4(source), bytes) = receive_packet(observer, deadline) else {
            panic!("预期 IPv4 数据报");
        };
        let Some(Message::Announce(announcement)) = decode_packet(&bytes) else {
            panic!("预期有效的 v2 公告");
        };
        if announcement.device.device_id == identity.device_id() {
            local = Some(announcement);
        } else {
            remote = Some((source, announcement));
        }
    }
    let local = local.unwrap();
    let (source, remote) = remote.unwrap();
    assert_eq!(local.transfer_port, Some(transfer.port()));
    assert_eq!(remote.device.device_id, target);
    assert_eq!(*source.ip(), Ipv4Addr::LOCALHOST);
    assert_eq!(
        addrs,
        [SocketAddrV4::new(
            *source.ip(),
            remote.transfer_port.unwrap().get()
        )]
    );
    (target, addrs)
}

fn sample() -> Vec<u8> {
    (0..65_539).map(|i| (i % 251) as u8).collect()
}

fn run_transfer<T>(rt: &Runtime, work: impl Future<Output = T>) -> T {
    rt.block_on(async { timeout(Duration::from_secs(20), work).await.unwrap() })
}

#[test]
#[ignore = "由 discovered_roundtrip 在独立进程中启动"]
fn receiver_child() {
    let udp = env::var(PORT_ENV).unwrap().parse().unwrap();
    let dir = PathBuf::from(env::var_os(IDENTITY_DIR_ENV).unwrap());
    let identity = DeviceIdentity::load_or_create(&dir).unwrap();
    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    let observer = open_socket(DiscoveryConfig::loopback(udp), &[Ipv4Addr::LOCALHOST])
        .unwrap()
        .socket;
    let (transfer, mut discovery, mut events) = start_node(rt.handle(), &identity, udp);
    assert_ne!(transfer.port().get(), 45679);
    let (target, _) = discover_peer(&identity, &transfer, &discovery, &observer);

    let expected = sample();
    let id = run_transfer(&rt, async {
        let mut id = None;
        let mut incoming_count = 0;
        let mut states = Vec::new();
        let mut received = Vec::new();
        loop {
            match events.recv().await.unwrap() {
                TransferEvent::State { transfer_id, state } => {
                    assert_eq!(*id.get_or_insert(transfer_id), transfer_id);
                    let done = matches!(state, Completed | Rejected(_) | Failed(_));
                    states.push(state);
                    if done {
                        break;
                    }
                }
                TransferEvent::Progress { transfer_id, .. } => {
                    assert_eq!(Some(transfer_id), id);
                    assert!(matches!(states.as_slice(), [Waiting, Receiving]));
                }
                TransferEvent::Incoming(req) => {
                    incoming_count += 1;
                    assert!(matches!(states.as_slice(), [Waiting]));
                    assert_eq!(Some(req.offer.transfer_id), id);
                    assert_eq!(req.peer_id, target);
                    assert_eq!(
                        req.offer.items,
                        [Item {
                            index: 0,
                            size: 65_539,
                            kind: ItemKind::File {
                                name: "样本.bin".into()
                            },
                        }]
                    );
                    let (mut reader, writer) = duplex(4096);
                    assert!(req.accept(vec![IncomingItem {
                        index: 0,
                        sink: Box::new(writer)
                    }]));
                    reader.read_to_end(&mut received).await.unwrap();
                }
            }
        }
        assert!(matches!(states.as_slice(), [Waiting, Receiving, Completed]));
        assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
        assert_eq!(incoming_count, 1);
        assert_eq!(received, expected);
        id.unwrap()
    });
    discovery.stop();
    drop(transfer);
    println!("\nT08_OK {id} 65539");
}

#[test]
fn discovered_roundtrip() {
    let sender_dir = tempfile::tempdir().unwrap();
    let receiver_dir = tempfile::tempdir().unwrap();
    let identity = DeviceIdentity::load_or_create(sender_dir.path()).unwrap();
    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    let (observer, udp) = observer();
    let (transfer, mut discovery, mut events) = start_node(rt.handle(), &identity, udp);
    assert_eq!(
        TcpListener::bind((Ipv4Addr::LOCALHOST, 45679))
            .unwrap_err()
            .kind(),
        ErrorKind::AddrInUse
    );
    let (child, output) = spawn_receiver(udp, &receiver_dir);
    let child_pid = child.0.id();
    let (target, addrs) = discover_peer(&identity, &transfer, &discovery, &observer);
    let remote = addrs[0];
    assert_ne!(remote.port(), 45679);
    let id = run_transfer(&rt, async {
        let item = OutgoingItem {
            kind: ItemKind::File {
                name: "样本.bin".into(),
            },
            size: 65_539,
            source: Box::new(io::Cursor::new(sample())),
        };
        let id = transfer
            .send_candidates(&target, addrs, vec![item])
            .await
            .unwrap();
        assert_eq!(id.get_version_num(), 4);
        let mut states = Vec::new();
        loop {
            match events.recv().await.unwrap() {
                TransferEvent::State { transfer_id, state } => {
                    assert_eq!(transfer_id, id);
                    let done = matches!(state, Completed | Rejected(_) | Failed(_));
                    states.push(state);
                    if done {
                        break;
                    }
                }
                TransferEvent::Progress { transfer_id, .. } => {
                    assert_eq!(transfer_id, id);
                    assert!(matches!(
                        states.as_slice(),
                        [Connecting, Waiting, Sending { .. }]
                    ));
                }
                TransferEvent::Incoming(_) => panic!("发送端不应收到入站请求"),
            }
        }
        assert!(matches!(
            states.as_slice(),
            [Connecting, Waiting, Sending { .. }, Completed]
        ));
        assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
        id
    });

    let status = child.wait();
    let markers = output.join().unwrap();
    assert!(status.success());
    assert_eq!(markers, [format!("T08_OK {id} 65539")]);
    println!(
        "\n{}\nT13 T08 parent={} child={child_pid} udp={udp} sender_tcp={} receiver={remote}",
        markers[0],
        std::process::id(),
        transfer.port()
    );
    discovery.stop();
    drop(transfer);
}

pub(super) fn offer_declined(identity: &DeviceIdentity, discovery: &DiscoveryService) {
    let snapshot = discovery.snapshot();
    let [peer] = snapshot.peers.as_slice() else {
        panic!("预期仅有一个对端，收到 {:?}", snapshot.peers);
    };
    let target = peer.device_id.clone();
    let addrs = discovery.transfer_candidates(&target);
    assert_eq!(addrs.len(), 1);
    let addr = addrs[0];
    assert_eq!(*addr.ip(), Ipv4Addr::LOCALHOST);

    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    let (tx, mut events) = unbounded_channel();
    let transfer = TransferService::start(
        rt.handle(),
        identity,
        ListenConfig {
            interface: Ipv4Addr::LOCALHOST,
            port: 0,
        },
        move |event| {
            tx.send(event).unwrap();
        },
    )
    .unwrap();
    let item = OutgoingItem {
        kind: ItemKind::File {
            name: "样本.bin".into(),
        },
        size: 65_539,
        source: Box::new(io::Cursor::new(sample())),
    };
    run_transfer(&rt, async {
        let id = transfer
            .send_candidates(&target, addrs, vec![item])
            .await
            .unwrap();
        let mut states = Vec::new();
        loop {
            match events.recv().await.unwrap() {
                TransferEvent::State { transfer_id, state } => {
                    assert_eq!(transfer_id, id);
                    let done = matches!(
                        state,
                        Rejected(_) | Failed(_) | Completed | Cancelled { .. }
                    );
                    states.push(state);
                    if done {
                        break;
                    }
                }
                _ => panic!("发送端只应收到状态事件"),
            }
        }
        assert!(matches!(
            states.as_slice(),
            [Connecting, Waiting, Rejected(RejectReason::Declined)]
        ));
    });
    rt.block_on(transfer.shutdown()).unwrap();
    println!(
        "{PREFIX}DECLINED {}",
        json!({"deviceId":target,"address":addr.to_string(),"reason":"declined"})
    );
}

fn file_item(name: &str, bytes: Vec<u8>) -> OutgoingItem {
    OutgoingItem {
        kind: ItemKind::File { name: name.into() },
        size: bytes.len() as u64,
        source: Box::new(io::Cursor::new(bytes)),
    }
}

fn terminal_label(state: TransferState) -> &'static str {
    match state {
        Completed => "completed",
        Rejected(RejectReason::Declined) => "declined",
        Rejected(RejectReason::Timeout) => "timeout",
        other => panic!("未预期的传输终态 {other:?}"),
    }
}

pub(super) fn offer_files(identity: &DeviceIdentity, discovery: &DiscoveryService, pair: bool) {
    let snapshot = discovery.snapshot();
    let [peer] = snapshot.peers.as_slice() else {
        panic!("预期仅有一个对端，收到 {:?}", snapshot.peers);
    };
    let target = peer.device_id.clone();
    let addrs = discovery.transfer_candidates(&target);
    assert_eq!(addrs.len(), 1);
    let addr = addrs[0];
    assert_eq!(*addr.ip(), Ipv4Addr::LOCALHOST);

    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    let (tx, mut events) = unbounded_channel();
    let transfer = TransferService::start(
        rt.handle(),
        identity,
        ListenConfig {
            interface: Ipv4Addr::LOCALHOST,
            port: 0,
        },
        move |event| {
            tx.send(event).unwrap();
        },
    )
    .unwrap();
    let results = rt.block_on(async {
        timeout(Duration::from_secs(85), async {
            let ids = if pair {
                let first = transfer
                    .send_candidates(
                        &target,
                        addrs.clone(),
                        vec![
                            file_item("甲.bin", sample()),
                            file_item("空.txt", Vec::new()),
                        ],
                    )
                    .await
                    .unwrap();
                let second = transfer
                    .send_candidates(
                        &target,
                        addrs,
                        vec![
                            file_item("乙.bin", sample()),
                            file_item("空.txt", Vec::new()),
                        ],
                    )
                    .await
                    .unwrap();
                vec![first, second]
            } else {
                vec![
                    transfer
                        .send_candidates(
                            &target,
                            addrs,
                            vec![
                                file_item("样本.bin", sample()),
                                file_item("CON.txt", Vec::new()),
                                file_item("图<片>?*.txt. ", vec![0, 255, 1]),
                            ],
                        )
                        .await
                        .unwrap(),
                ]
            };
            let mut done = serde_json::Map::new();
            while done.len() < ids.len() {
                match events.recv().await.unwrap() {
                    TransferEvent::State { transfer_id, state }
                        if ids.contains(&transfer_id)
                            && matches!(
                                state,
                                Completed | Rejected(_) | Failed(_) | Cancelled { .. }
                            ) =>
                    {
                        done.insert(transfer_id.to_string(), json!(terminal_label(state)));
                    }
                    TransferEvent::State { transfer_id, .. }
                    | TransferEvent::Progress { transfer_id, .. }
                        if ids.contains(&transfer_id) => {}
                    other => panic!("发送端收到意外事件 {other:?}"),
                }
            }
            done
        })
        .await
        .unwrap()
    });
    rt.block_on(transfer.shutdown()).unwrap();
    println!(
        "{PREFIX}FILE_RESULTS {}",
        serde_json::Value::Object(results)
    );
}

pub(super) struct DesktopReceiver {
    rt: Runtime,
    transfer: TransferService,
    events: Events,
    pending: Option<Incoming>,
    readers: Option<(tokio::io::DuplexStream, tokio::io::DuplexStream, u8)>,
}

impl DesktopReceiver {
    pub(super) fn start(
        identity: &DeviceIdentity,
        discovery: &mut DiscoveryService,
        udp: u16,
    ) -> Self {
        let rt = Builder::new_current_thread().enable_all().build().unwrap();
        let (tx, events) = unbounded_channel();
        let transfer = TransferService::start(
            rt.handle(),
            identity,
            ListenConfig {
                interface: Ipv4Addr::LOCALHOST,
                port: 0,
            },
            move |event| {
                tx.send(event).unwrap();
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
        Self {
            rt,
            transfer,
            events,
            pending: None,
            readers: None,
        }
    }

    pub(super) fn step(&mut self, command: &str, discovery: &DiscoveryService) {
        match command {
            "NEXT" => self.next(discovery),
            "ACCEPT" => self.accept(),
            "DRAIN" => self.drain(),
            "DECLINE" => self.decline(),
            other => panic!("unexpected receiver command: {other}"),
        }
    }

    fn next(&mut self, discovery: &DiscoveryService) {
        let request = run_transfer(&self.rt, async {
            let mut waiting = false;
            loop {
                match self.events.recv().await.unwrap() {
                    TransferEvent::State { state: Waiting, .. } => waiting = true,
                    TransferEvent::Incoming(request) => {
                        assert!(waiting);
                        break request;
                    }
                    TransferEvent::Progress { .. } => {}
                    other => panic!("NEXT 收到意外事件 {other:?}"),
                }
            }
        });
        assert_eq!(request.peer_id, discovery.snapshot().peers[0].device_id);
        let manifest = request
            .offer
            .items
            .iter()
            .map(|item| {
                let ItemKind::File { name } = &item.kind else {
                    panic!("预期文件条目");
                };
                (item.index, name.as_str(), item.size)
            })
            .collect::<Vec<_>>();
        assert_eq!(manifest, [(0, "样本.bin", 65_539), (1, "空.txt", 0)]);
        let id = request.offer.transfer_id;
        self.pending = Some(request);
        println!("{PREFIX}PENDING {id}");
    }

    fn accept(&mut self) {
        let request = self.pending.take().expect("没有待确认请求");
        let id = request.offer.transfer_id;
        let (reader_a, writer_a) = duplex(4096);
        let (reader_b, writer_b) = duplex(4096);
        assert!(request.accept(vec![
            IncomingItem {
                index: 0,
                sink: Box::new(writer_a),
            },
            IncomingItem {
                index: 1,
                sink: Box::new(writer_b),
            },
        ]));
        let first = run_transfer(&self.rt, async {
            loop {
                match self.events.recv().await.unwrap() {
                    TransferEvent::State {
                        transfer_id,
                        state: Receiving,
                    } => {
                        assert_eq!(transfer_id, id);
                        break;
                    }
                    TransferEvent::State { transfer_id, state } => {
                        assert_eq!(transfer_id, id);
                        assert!(matches!(state, Waiting | Receiving));
                    }
                    TransferEvent::Progress { transfer_id, .. } => assert_eq!(transfer_id, id),
                    other => panic!("ACCEPT 收到意外事件 {other:?}"),
                }
            }
            let mut reader_a = reader_a;
            let mut first = [0u8; 1];
            reader_a.read_exact(&mut first).await.unwrap();
            (reader_a, first[0])
        });
        self.readers = Some((first.0, reader_b, first.1));
        println!("{PREFIX}RECEIVING");
    }

    fn drain(&mut self) {
        let (mut reader_a, mut reader_b, first) = self.readers.take().expect("尚未开始接收");
        let (received, id) = run_transfer(&self.rt, async {
            let mut sample_bytes = vec![first];
            reader_a.read_to_end(&mut sample_bytes).await.unwrap();
            let mut empty = Vec::new();
            reader_b.read_to_end(&mut empty).await.unwrap();
            let mut id = None;
            loop {
                match self.events.recv().await.unwrap() {
                    TransferEvent::Progress { transfer_id, .. } => {
                        if let Some(id) = id {
                            assert_eq!(transfer_id, id);
                        } else {
                            id = Some(transfer_id);
                        }
                    }
                    TransferEvent::State {
                        transfer_id,
                        state: Completed,
                    } => {
                        if let Some(id) = id {
                            assert_eq!(transfer_id, id);
                        }
                        break ([sample_bytes, empty], transfer_id);
                    }
                    TransferEvent::State { transfer_id, state } => {
                        assert_eq!(id.unwrap_or(transfer_id), transfer_id);
                        id = Some(transfer_id);
                        assert!(matches!(state, Receiving | Completed));
                    }
                    other => panic!("DRAIN 收到意外事件 {other:?}"),
                }
            }
        });
        assert_eq!(received, [sample(), vec![]]);
        println!("{PREFIX}RECEIVED {id}");
    }

    fn decline(&mut self) {
        let request = self.pending.take().expect("没有待确认请求");
        let id = request.offer.transfer_id;
        assert!(request.reject());
        run_transfer(&self.rt, async {
            loop {
                match self.events.recv().await.unwrap() {
                    TransferEvent::State {
                        transfer_id,
                        state: Rejected(RejectReason::Declined),
                    } => {
                        assert_eq!(transfer_id, id);
                        break;
                    }
                    TransferEvent::Progress { transfer_id, .. } => assert_eq!(transfer_id, id),
                    TransferEvent::State { transfer_id, state } => {
                        assert_eq!(transfer_id, id);
                        assert!(matches!(state, Waiting | Rejected(RejectReason::Declined)));
                    }
                    other => panic!("DECLINE 收到意外事件 {other:?}"),
                }
            }
        });
        println!("{PREFIX}REJECTED {id}");
    }

    pub(super) fn shutdown(self) {
        self.rt.block_on(self.transfer.shutdown()).unwrap();
    }
}
