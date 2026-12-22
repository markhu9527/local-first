use super::protocol::{Announcement, Message, decode_packet, encode_announce};
use super::tests::{peer, service_with_events, temporary_identity};
use super::transport::{MULTICAST_GROUP, open_socket, receive_datagram};
use super::{
    DeviceInfo, DiscoveryConfig, DiscoveryService, DiscoverySnapshot, DiscoveryStatus, WorkerSignal,
};
use crate::identity::{DeviceIdentity, Platform};
use std::env;
use std::io::{self, BufRead, BufReader, ErrorKind, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use socket2::{Domain, Protocol, Socket, Type};
use tempfile::TempDir;
use uuid::Uuid;

mod cancel_peer;
mod transfer_process;

const PORT_ENV: &str = "LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT";
const IDENTITY_DIR_ENV: &str = "LOCAL_FIRST_IDENTITY_DIR";
const CHILD_TEST: &str = "discovery::loopback_tests::peer_child";
const PREFIX: &str = "DISCOVERY_TEST ";
const READY_TIMEOUT: Duration = Duration::from_secs(5);
const FIRST_PACKET_TIMEOUT: Duration = Duration::from_secs(2);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

#[test]
#[ignore = "started by the UDP loopback tests"]
fn peer_child() {
    let port = env::var(PORT_ENV).unwrap().parse().unwrap();
    let dir = PathBuf::from(env::var_os(IDENTITY_DIR_ENV).unwrap());
    let identity = DeviceIdentity::load_or_create(&dir).unwrap();
    let started = Instant::now();
    let watching = Arc::new(AtomicBool::new(false));
    let watch_events = Arc::clone(&watching);
    let mut service = DiscoveryService::new(&identity, move |snapshot| match &snapshot.status {
        DiscoveryStatus::Running => {
            let observed = started.elapsed().as_micros();
            let watching = watch_events.load(Ordering::Acquire);
            let json = serde_json::to_string(&snapshot).unwrap();
            if snapshot.peers.is_empty() {
                println!("{PREFIX}RUNNING {}", unix_ms());
                if watching {
                    println!("{PREFIX}EMPTY_AT {observed}");
                }
            } else {
                println!("{PREFIX}FOUND {} {json}", unix_ms());
            }
            if watching {
                println!("{PREFIX}EVENT {json}");
            }
        }
        DiscoveryStatus::Failed { message, .. } => println!("{PREFIX}FAILED {message}"),
        DiscoveryStatus::Starting => {}
    });

    println!("{PREFIX}WAITING {}", service.shared.instance_id);
    let mut receiver = None;
    let mut cancel = None;
    for command in io::stdin().lock().lines() {
        match command.unwrap().as_str() {
            "GO" => service.start(DiscoveryConfig::loopback(port)).unwrap(),
            "LISTEN" => {
                receiver = Some(transfer_process::DesktopReceiver::start(
                    &identity,
                    &mut service,
                    port,
                ));
            }
            "CANCEL_LISTEN" => {
                cancel = Some(cancel_peer::CancelPeer::start(
                    &identity,
                    &mut service,
                    port,
                ));
            }
            command if command.starts_with("CANCEL_") => cancel
                .as_mut()
                .expect("CANCEL_LISTEN first")
                .step(command, &mut service),
            command @ ("NEXT" | "ACCEPT" | "DRAIN" | "DECLINE") => receiver
                .as_mut()
                .expect("LISTEN first")
                .step(command, &service),
            "WATCH" => {
                watching.store(true, Ordering::Release);
                println!("{PREFIX}WATCHING");
            }
            "SNAPSHOT" => println!(
                "{PREFIX}SNAPSHOT {}",
                serde_json::to_string(&service.snapshot()).unwrap()
            ),
            "OFFER" => transfer_process::offer_declined(&identity, &service),
            "OFFER_FILES" => transfer_process::offer_files(&identity, &service, false),
            "OFFER_PAIR" => transfer_process::offer_files(&identity, &service, true),
            "STOP" => break,
            command => {
                let id = command
                    .strip_prefix("LAST_SEEN ")
                    .unwrap_or_else(|| panic!("unexpected child command: {command}"));
                let seen = service
                    .shared
                    .state
                    .lock()
                    .unwrap()
                    .peers
                    .last_seen(id)
                    .map(|received| received.duration_since(started).as_micros());
                println!("{PREFIX}SEEN {}", json!({ "lastSeenUs": seen }));
            }
        }
    }
    if let Some(cancel) = cancel {
        cancel.shutdown(&mut service);
    }
    if let Some(receiver) = receiver {
        receiver.shutdown();
    }
    service.stop();
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

struct PeerProcess {
    child: Child,
    input: ChildStdin,
    output: Receiver<String>,
    instance_id: Uuid,
    identity_dir: TempDir,
}

impl PeerProcess {
    fn spawn(port: u16) -> Self {
        let identity_dir = tempfile::tempdir().unwrap();
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", CHILD_TEST, "--ignored", "--nocapture"])
            .env(PORT_ENV, port.to_string())
            .env(IDENTITY_DIR_ENV, identity_dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, output) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some((_, message)) = line.split_once(PREFIX)
                    && tx.send(message.to_owned()).is_err()
                {
                    break;
                }
            }
        });
        let mut peer = Self {
            child,
            input,
            output,
            instance_id: Uuid::nil(),
            identity_dir,
        };
        peer.instance_id = peer
            .wait_for("WAITING", Instant::now() + READY_TIMEOUT)
            .parse()
            .unwrap();
        peer
    }

    fn send(&mut self, command: &str) {
        writeln!(self.input, "{command}").unwrap();
        self.input.flush().unwrap();
    }

    fn wait_for(&self, expected: &str, deadline: Instant) -> String {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "pid {}: timed out waiting for {expected}",
                self.child.id()
            );
            let line = self.output.recv_timeout(remaining).unwrap_or_else(|error| {
                panic!("pid {}: waiting for {expected}: {error}", self.child.id())
            });
            let (tag, data) = line.split_once(' ').unwrap_or((&line, ""));
            assert_ne!(tag, "FAILED", "pid {}: {data}", self.child.id());
            if tag == expected {
                return data.to_owned();
            }
        }
    }

    fn running(&self) -> u128 {
        self.wait_for("RUNNING", Instant::now() + READY_TIMEOUT)
            .parse()
            .unwrap()
    }

    fn found(&self, deadline: Instant) -> (u128, DiscoverySnapshot) {
        let payload = self.wait_for("FOUND", deadline);
        let (ms, json) = payload.split_once(' ').unwrap();
        (ms.parse().unwrap(), serde_json::from_str(json).unwrap())
    }

    fn watch(&mut self) {
        self.send("WATCH");
        self.wait_for("WATCHING", Instant::now() + READY_TIMEOUT);
    }

    fn snapshot(&mut self) -> DiscoverySnapshot {
        self.send("SNAPSHOT");
        serde_json::from_str(&self.wait_for("SNAPSHOT", Instant::now() + READY_TIMEOUT)).unwrap()
    }

    fn stop(&mut self) {
        self.send("STOP");
        let deadline = Instant::now() + READY_TIMEOUT;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "pid {}: {status}", self.child.id());
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("pid {}: timed out waiting for exit", self.child.id());
    }
}

impl Drop for PeerProcess {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn observer() -> (UdpSocket, u16) {
    let socket = open_socket(DiscoveryConfig::loopback(0), &[Ipv4Addr::LOCALHOST])
        .unwrap()
        .socket;
    let port = socket.local_addr().unwrap().port();
    (socket, port)
}

fn try_receive_packet(
    socket: &UdpSocket,
    deadline: Instant,
) -> Option<(Instant, SocketAddr, Vec<u8>)> {
    let mut bytes = [0; 65_535];
    while Instant::now() < deadline {
        match receive_datagram(socket, &mut bytes) {
            Ok((length, source)) => {
                let received = Instant::now();
                return (received <= deadline)
                    .then(|| (received, source, bytes[..length].to_vec()));
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                ) => {}
            Err(error) => panic!("observer receive failed: {error}"),
        }
    }
    None
}

fn receive_packet(socket: &UdpSocket, deadline: Instant) -> (Instant, SocketAddr, Vec<u8>) {
    try_receive_packet(socket, deadline)
        .expect("timed out receiving an IPv4 loopback multicast packet")
}

fn announcement(socket: &UdpSocket, deadline: Instant) -> (Instant, Announcement) {
    let (received, source, bytes) = receive_packet(socket, deadline);
    assert_eq!(source.ip(), Ipv4Addr::LOCALHOST);
    let Some(Message::Announce(wire)) = decode_packet(&bytes) else {
        panic!("expected a valid announcement");
    };
    (received, wire)
}

fn loopback_sender(source: Ipv4Addr) -> UdpSocket {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).unwrap();
    socket.bind(&SocketAddr::from((source, 0)).into()).unwrap();
    socket.set_multicast_if_v4(&Ipv4Addr::LOCALHOST).unwrap();
    socket.set_multicast_loop_v4(true).unwrap();
    socket.set_multicast_ttl_v4(1).unwrap();
    socket.into()
}

fn assert_single_peer(snapshot: &DiscoverySnapshot, peer: &DeviceInfo) {
    assert_eq!(snapshot.status, DiscoveryStatus::Running);
    assert_eq!(snapshot.peers.as_slice(), std::slice::from_ref(peer));
}

#[test]
fn unavailable_interface_does_not_stop_other_multicast_interfaces() {
    let (observer, port) = observer();
    let (mut service, events) = service_with_events();
    let config = DiscoveryConfig {
        port,
        ..DiscoveryConfig::default()
    };
    let interfaces = [Ipv4Addr::BROADCAST, Ipv4Addr::LOCALHOST];

    service.recover_network_on_interfaces(Some(config), &interfaces);
    assert_eq!(
        events.recv_timeout(READY_TIMEOUT).unwrap().status,
        DiscoveryStatus::Running
    );
    let (_, wire) = announcement(&observer, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(wire.device, service.shared.local);
    assert_eq!(wire.instance_id, service.shared.instance_id);
    assert_eq!(wire.transfer_port, None);

    service.stop();
    let (_, source, packet) = receive_packet(&observer, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(source.ip(), Ipv4Addr::LOCALHOST);
    assert_eq!(
        decode_packet(&packet),
        Some(Message::Goodbye {
            device_id: wire.device.device_id,
            instance_id: wire.instance_id
        })
    );
}

#[test]
fn recover_network_replaces_socket_without_goodbye() {
    let (old_observer, old_port) = observer();
    let (new_observer, new_port) = observer();
    assert_ne!(old_port, new_port);

    let a = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 45679);
    let sender = loopback_sender(*a.ip());
    let old_network = (MULTICAST_GROUP, old_port);
    let new_network = (MULTICAST_GROUP, new_port);
    let old_peer = Announcement {
        transfer_port: NonZeroU16::new(a.port()),
        ..peer(1)
    };
    let new_peer = Announcement {
        transfer_port: NonZeroU16::new(a.port()),
        ..peer(2)
    };
    let id = &old_peer.device.device_id;
    let new_id = &new_peer.device.device_id;
    let old_packet = encode_announce(&old_peer).unwrap();
    let new_packet = encode_announce(&new_peer).unwrap();
    let (mut service, events) = service_with_events();

    service.start(DiscoveryConfig::loopback(old_port)).unwrap();
    let (_, old_announcement) = announcement(&old_observer, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(
        events.recv_timeout(READY_TIMEOUT).unwrap().status,
        DiscoveryStatus::Running
    );
    sender.send_to(&old_packet, old_network).unwrap();
    let before = events.recv_timeout(READY_TIMEOUT).unwrap();
    assert_single_peer(&before, &old_peer.device);
    assert_eq!(service.snapshot(), before);
    assert_eq!(service.transfer_candidates(id), [a]);
    assert_eq!(
        announcement(&old_observer, Instant::now() + FIRST_PACKET_TIMEOUT).1,
        old_peer
    );

    // macOS 默认只为 lo0 分配 127.0.0.1，Windows 可用第二个回环地址。
    #[cfg(windows)]
    {
        let b = SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), 45680);
        let secondary = loopback_sender(*b.ip());
        let packet = encode_announce(&Announcement {
            transfer_port: NonZeroU16::new(b.port()),
            ..old_peer.clone()
        })
        .unwrap();
        secondary.send_to(&packet, old_network).unwrap();
        let deadline = Instant::now() + DISCOVERY_TIMEOUT;
        while service.transfer_candidates(id).len() < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(service.transfer_candidates(id), [b, a]);
    }
    assert_eq!(service.snapshot(), before);
    assert_eq!(events.try_iter().count(), 0);

    let switch_requested = Instant::now();
    service.recover_network(Some(DiscoveryConfig::loopback(new_port)));
    let starting = events.recv_timeout(READY_TIMEOUT).unwrap();
    let running_empty = events.recv_timeout(READY_TIMEOUT).unwrap();
    assert_eq!(starting.sequence, before.sequence + 1);
    assert_eq!(starting.status, DiscoveryStatus::Starting);
    assert!(starting.peers.is_empty());
    assert_eq!(running_empty.sequence, starting.sequence + 1);
    assert_eq!(running_empty.status, DiscoveryStatus::Running);
    assert!(running_empty.peers.is_empty());
    assert_eq!(running_empty.local_name, before.local_name);
    assert!(service.transfer_candidates(id).is_empty());

    let (first_on_new_port, new_announcement) =
        announcement(&new_observer, switch_requested + FIRST_PACKET_TIMEOUT);
    assert_eq!(new_announcement.instance_id, old_announcement.instance_id);
    assert_eq!(new_announcement.device, old_announcement.device);
    assert!(first_on_new_port.duration_since(switch_requested) <= FIRST_PACKET_TIMEOUT);

    sender.send_to(&new_packet, new_network).unwrap();
    let joined = events.recv_timeout(READY_TIMEOUT).unwrap();
    assert_eq!(joined.sequence, running_empty.sequence + 1);
    assert_single_peer(&joined, &new_peer.device);
    assert_single_peer(&service.snapshot(), &new_peer.device);
    assert_eq!(service.transfer_candidates(new_id), [a]);

    let quiet_until = Instant::now() + Duration::from_secs(4);
    let mut old_announcements = 0;
    let mut old_goodbyes = 0;
    while Instant::now() < quiet_until {
        sender.send_to(&old_packet, old_network).unwrap();
        sender.send_to(&new_packet, new_network).unwrap();
        let next_replay = quiet_until.min(Instant::now() + Duration::from_millis(250));
        while let Some((_, _, packet)) = try_receive_packet(&old_observer, next_replay) {
            match decode_packet(&packet) {
                Some(Message::Announce(wire))
                    if wire.instance_id == old_announcement.instance_id =>
                {
                    old_announcements += 1;
                }
                Some(Message::Goodbye { instance_id, .. })
                    if instance_id == old_announcement.instance_id =>
                {
                    old_goodbyes += 1;
                }
                _ => {}
            }
        }
    }
    assert_eq!(old_announcements, 0);
    assert_eq!(old_goodbyes, 0);
    assert_eq!(service.snapshot(), joined);
    assert!(service.transfer_candidates(id).is_empty());
    assert_eq!(service.transfer_candidates(new_id), [a]);
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    println!(
        "Core switch {old_port}->{new_port}, sequences {}->{}, first packet {:?}, old announcements {old_announcements}, old goodbyes {old_goodbyes}",
        before.sequence,
        joined.sequence,
        first_on_new_port.duration_since(switch_requested)
    );
}

#[test]
fn recover_network_keeps_failure_retriable() {
    let (old_observer, old_port) = observer();
    let (new_observer, new_port) = observer();
    assert_ne!(old_port, new_port);
    let (mut service, events) = service_with_events();
    service.start(DiscoveryConfig::loopback(old_port)).unwrap();
    let (_, old_announcement) = announcement(&old_observer, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(
        events.recv_timeout(READY_TIMEOUT).unwrap().status,
        DiscoveryStatus::Running
    );

    let old_peer = peer(1);
    loopback_sender(Ipv4Addr::LOCALHOST)
        .send_to(
            &encode_announce(&old_peer).unwrap(),
            (MULTICAST_GROUP, old_port),
        )
        .unwrap();
    let before = events.recv_timeout(READY_TIMEOUT).unwrap();
    assert_single_peer(&before, &old_peer.device);

    let offline = service.recover_network(None);
    assert_eq!(
        offline,
        DiscoverySnapshot {
            sequence: before.sequence + 1,
            local_name: before.local_name.clone(),
            local_platform: before.local_platform,
            status: DiscoveryStatus::Failed {
                reason: crate::discovery::DiscoveryFailure::NoNetwork,
                message: "无可用网络".into(),
            },
            peers: vec![],
        }
    );
    assert!(service.worker.is_none());
    assert_eq!(events.recv_timeout(READY_TIMEOUT).unwrap(), offline);
    assert_eq!(service.recover_network(None), offline);
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));

    let invalid = DiscoveryConfig::loopback(0);
    let mut previous = offline;
    for automatic in [true, false] {
        let response = if automatic {
            service.recover_network(Some(invalid))
        } else {
            service.retry(invalid)
        };
        let starting = events.recv_timeout(READY_TIMEOUT).unwrap();
        let failed = events.recv_timeout(READY_TIMEOUT).unwrap();
        assert_eq!(
            starting,
            DiscoverySnapshot {
                sequence: previous.sequence + 1,
                status: DiscoveryStatus::Starting,
                ..previous.clone()
            }
        );
        assert_eq!(
            failed,
            DiscoverySnapshot {
                sequence: starting.sequence + 1,
                status: DiscoveryStatus::Failed {
                    reason: crate::discovery::DiscoveryFailure::InvalidPort,
                    message: "设备发现端口必须大于 0".into(),
                },
                ..starting
            }
        );
        assert_eq!(response, failed);
        assert!(service.worker.is_none());
        previous = failed;
    }

    let config = DiscoveryConfig::loopback(new_port);
    let retried_at = Instant::now();
    service.retry(config);
    let (first_packet, recovered) = announcement(&new_observer, retried_at + FIRST_PACKET_TIMEOUT);
    assert_eq!(recovered, old_announcement);
    let starting = events.recv_timeout(READY_TIMEOUT).unwrap();
    let running = events.recv_timeout(READY_TIMEOUT).unwrap();
    assert_eq!(starting.status, DiscoveryStatus::Starting);
    assert_eq!(starting.sequence, previous.sequence + 1);
    assert!(starting.peers.is_empty());
    assert_eq!(
        running,
        DiscoverySnapshot {
            sequence: starting.sequence + 1,
            status: DiscoveryStatus::Running,
            ..starting
        }
    );
    assert!(service.worker.is_some());
    assert_eq!(service.retry(config), running);
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
    println!(
        "Core retry on {new_port}, first packet {:?}, empty Running sequence {}",
        first_packet.duration_since(retried_at),
        running.sequence
    );
}

#[test]
fn retry_keeps_failed_start_retriable() {
    let (mut service, events) = service_with_events();
    let config = DiscoveryConfig::loopback(0);

    let start_error = service.start(config).unwrap_err();
    assert_eq!(start_error.kind(), ErrorKind::InvalidInput);
    let first = events.recv_timeout(READY_TIMEOUT).unwrap();
    assert_eq!(first.sequence, 1);
    assert_eq!(
        first.status,
        DiscoveryStatus::Failed {
            reason: crate::discovery::DiscoveryFailure::InvalidPort,
            message: "设备发现端口必须大于 0".into(),
        }
    );
    assert!(first.peers.is_empty());
    assert_eq!(service.snapshot(), first);

    let mut previous = first.clone();
    for _ in 0..2 {
        let response = service.retry(config);
        let starting = events.recv_timeout(READY_TIMEOUT).unwrap();
        let failed = events.recv_timeout(READY_TIMEOUT).unwrap();
        assert_eq!(
            starting,
            DiscoverySnapshot {
                sequence: previous.sequence + 1,
                local_name: first.local_name.clone(),
                local_platform: first.local_platform,
                status: DiscoveryStatus::Starting,
                peers: vec![],
            }
        );
        assert_eq!(
            failed,
            DiscoverySnapshot {
                sequence: previous.sequence + 2,
                ..first.clone()
            }
        );
        assert_eq!(response, failed);
        assert!(service.worker.is_none());
        previous = failed;
    }

    assert_eq!(previous.sequence, first.sequence + 4);
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn retry_reaps_failed_worker() {
    let (_observer, port) = observer();
    let (mut service, events) = service_with_events();
    let config = DiscoveryConfig::loopback(port);
    let original_local = service.shared.local.clone();
    let original_instance = service.shared.instance_id;

    service.start(config).unwrap();
    let running = events.recv_timeout(READY_TIMEOUT).unwrap();
    assert_eq!(running.status, DiscoveryStatus::Running);
    assert!(running.peers.is_empty());

    let peer = peer(2);
    service.shared.receive_datagram(
        &encode_announce(&peer).unwrap(),
        Ipv4Addr::LOCALHOST,
        Instant::now(),
    );
    let joined = events.recv_timeout(READY_TIMEOUT).unwrap();
    assert_single_peer(&joined, &peer.device);

    let failure = DiscoveryStatus::Failed {
        reason: crate::discovery::DiscoveryFailure::Receive,
        message: "测试发现线程回收".into(),
    };
    service.shared.set_status(failure.clone());
    let failed = events.recv_timeout(READY_TIMEOUT).unwrap();
    assert_eq!(failed.status, failure);
    assert_eq!(failed.peers, vec![peer.device]);
    let old_worker = service.worker.as_ref().unwrap();
    assert!(!old_worker.thread.is_finished());
    let old_signal = Arc::clone(&old_worker.signal);
    let old_thread_id = old_worker.thread.thread().id();

    let response = service.retry(config);
    assert_eq!(
        old_signal.load(Ordering::Acquire),
        WorkerSignal::Rebuild as u8
    );
    let new_thread_id = service.worker.as_ref().unwrap().thread.thread().id();
    assert_ne!(new_thread_id, old_thread_id);
    assert_eq!(service.shared.local, original_local);
    assert_eq!(service.shared.instance_id, original_instance);

    let starting = events.recv_timeout(READY_TIMEOUT).unwrap();
    let running = events.recv_timeout(READY_TIMEOUT).unwrap();
    assert_eq!(
        starting,
        DiscoverySnapshot {
            sequence: failed.sequence + 1,
            local_name: failed.local_name,
            local_platform: failed.local_platform,
            status: DiscoveryStatus::Starting,
            peers: vec![],
        }
    );
    assert_eq!(
        running,
        DiscoverySnapshot {
            sequence: failed.sequence + 2,
            status: DiscoveryStatus::Running,
            ..starting.clone()
        }
    );
    assert!(response == starting || response == running);
    for _ in 0..8 {
        assert_eq!(service.retry(config), running);
        assert_eq!(
            service.worker.as_ref().unwrap().thread.thread().id(),
            new_thread_id
        );
    }
    assert!(matches!(events.try_recv(), Err(mpsc::TryRecvError::Empty)));
}

#[test]
fn solo_announcement_cadence() {
    let (socket, port) = observer();
    assert!(socket.multicast_loop_v4().unwrap());
    assert_eq!(socket.multicast_ttl_v4().unwrap(), 1);
    let mut a = PeerProcess::spawn(port);

    let go = Instant::now();
    a.send("GO");
    let (first, wire) = announcement(&socket, go + FIRST_PACKET_TIMEOUT);
    let (second, repeated) = announcement(&socket, first + Duration::from_secs(4));
    assert!(second - first >= Duration::from_millis(2500));
    assert_eq!(wire, repeated);
    assert_eq!(wire.instance_id, a.instance_id);
    assert_eq!(wire.instance_id.get_version_num(), 4);
    let identity = DeviceIdentity::load_or_create(a.identity_dir.path()).unwrap();
    assert_eq!(wire.device.platform, identity.platform());
    assert_eq!(wire.transfer_port, None);
    assert_eq!(
        wire.device.display_name,
        format!(
            "{} · {}",
            identity.platform().label(),
            &identity.device_id()[..4]
        )
    );

    let snapshot = a.snapshot();
    assert_eq!(wire.device.device_id, identity.device_id());
    assert_eq!(snapshot.local_name, wire.device.display_name);
    assert_eq!(snapshot.local_platform, identity.platform());
    assert_eq!(snapshot.status, DiscoveryStatus::Running);
    assert!(snapshot.peers.is_empty());
    println!(
        "solo: first={}ms, interval={}ms, peers=0, TTL=1",
        (first - go).as_millis(),
        (second - first).as_millis()
    );
    a.stop();
}

#[test]
fn stop_sends_one_goodbye_and_releases_socket() {
    let (socket, port) = observer();
    let mut a = PeerProcess::spawn(port);
    a.send("GO");
    a.running();
    a.watch();
    let (_, a_announcement) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(a_announcement.instance_id, a.instance_id);

    assert_eq!(a_announcement.transfer_port, None);
    let mut b = DiscoveryService::new(&temporary_identity(), |_| {});
    let b_id = b.shared.instance_id;
    b.start(DiscoveryConfig {
        transfer_port: NonZeroU16::new(45679),
        ..DiscoveryConfig::loopback(port)
    })
    .unwrap();
    let deadline = Instant::now() + FIRST_PACKET_TIMEOUT;
    let b_announcement = loop {
        let (_, wire) = announcement(&socket, deadline);
        if wire.instance_id == b_id {
            break wire;
        }
    };
    let payload = a.wait_for("EVENT", Instant::now() + DISCOVERY_TIMEOUT);
    let joined: DiscoverySnapshot = serde_json::from_str(&payload).unwrap();
    assert_eq!(b_announcement.transfer_port, NonZeroU16::new(45679));
    let b_row = &b_announcement.device;
    assert_single_peer(&joined, b_row);
    assert_eq!(
        serde_json::to_value(&joined.peers[0]).unwrap(),
        json!({
            "deviceId": b_row.device_id, "displayName": b_row.display_name, "platform": std::env::consts::OS
        })
    );
    assert_eq!(a.snapshot(), joined);

    let bind_address = (Ipv4Addr::UNSPECIFIED, port);
    assert_eq!(
        UdpSocket::bind(bind_address).unwrap_err().kind(),
        ErrorKind::AddrInUse
    );

    let stop_requested = Instant::now();
    b.stop();
    b.stop();
    let deadline = stop_requested + Duration::from_secs(1);
    let goodbye_received = loop {
        let (received, source, bytes) = try_receive_packet(&socket, deadline)
            .expect("timed out waiting for B's goodbye packet");
        let packet: Value = serde_json::from_slice(&bytes).unwrap();
        if packet["type"] == "goodbye" && packet["instanceId"] == json!(b_id) {
            assert_eq!(source, SocketAddr::from((Ipv4Addr::LOCALHOST, port)));
            assert!(bytes.len() <= 512);
            assert_eq!(
                packet,
                json!({ "version": 2, "type": "goodbye", "deviceId": b_row.device_id, "instanceId": b_id })
            );
            break received;
        }
    };
    let payload = a.wait_for("EVENT", goodbye_received + Duration::from_secs(1));
    let removed: DiscoverySnapshot = serde_json::from_str(&payload).unwrap();
    assert_eq!(removed.status, DiscoveryStatus::Running);
    assert!(removed.peers.is_empty());
    assert_eq!(removed.sequence, joined.sequence + 1);
    assert_eq!(a.snapshot(), removed);

    let deadline = goodbye_received + Duration::from_secs(4);
    while let Some((_, _, bytes)) = try_receive_packet(&socket, deadline) {
        let packet: Value = serde_json::from_slice(&bytes).unwrap();
        assert_ne!(
            packet["instanceId"],
            json!(b_id),
            "B sent after goodbye: {packet}"
        );
    }
    a.stop();
    drop(socket);
    assert!(UdpSocket::bind(bind_address).is_ok());
    println!(
        "one goodbye after {}ms, sequence {} -> {}, no subsequent B packets for 4s, rebound port {port}",
        (goodbye_received - stop_requested).as_millis(),
        joined.sequence,
        removed.sequence
    );
}

#[test]
fn oversized_datagram_keeps_receiving() {
    let (socket, port) = observer();
    let mut a = PeerProcess::spawn(port);
    a.send("GO");
    a.running();
    let (_, a_announcement) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(a_announcement.instance_id, a.instance_id);

    let oversized = peer(3);
    let mut bytes = encode_announce(&oversized).unwrap();
    bytes.resize(600, b' ');
    let group = SocketAddr::from((MULTICAST_GROUP, port));
    let sender = loopback_sender(Ipv4Addr::LOCALHOST);
    assert_eq!(sender.send_to(&bytes, group).unwrap(), bytes.len());
    let (_, source, received) = receive_packet(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(source.ip(), Ipv4Addr::LOCALHOST);
    assert_eq!(received.len(), 600);
    assert_eq!(received, bytes);

    let mut b = PeerProcess::spawn(port);
    b.send("GO");
    let (_, b_wire) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(b_wire.instance_id, b.instance_id);
    let (_, found) = a.found(Instant::now() + DISCOVERY_TIMEOUT);
    assert_single_peer(&found, &b_wire.device);
    assert_single_peer(&a.snapshot(), &b_wire.device);
    println!("oversized: 600 bytes observed, following valid peer accepted");
    a.stop();
    b.stop();
}

#[test]
fn replayed_announcements_keep_device_order_across_sources() {
    let (observer, port) = observer();
    let mut a = PeerProcess::spawn(port);
    a.send("GO");
    a.running();
    let (_, local) = announcement(&observer, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(local.instance_id, a.instance_id);
    let local_packet = encode_announce(&local).unwrap();

    let initial = a.snapshot();
    assert_eq!(initial.status, DiscoveryStatus::Running);
    assert!(initial.peers.is_empty());

    let primary = loopback_sender(Ipv4Addr::LOCALHOST);
    #[cfg(windows)]
    let secondary = loopback_sender(Ipv4Addr::new(127, 0, 0, 2));
    #[cfg(target_os = "macos")]
    let secondary = loopback_sender(Ipv4Addr::LOCALHOST);
    let group = SocketAddr::from((MULTICAST_GROUP, port));
    let local_source = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let send_and_observe = |sender: &UdpSocket, packet: &[u8]| {
        let sender_addr = sender.local_addr().unwrap();
        assert_eq!(sender.send_to(packet, group).unwrap(), packet.len());
        let deadline = Instant::now() + FIRST_PACKET_TIMEOUT;
        loop {
            let (_, source, bytes) = receive_packet(&observer, deadline);
            if source == sender_addr {
                assert_eq!(bytes.as_slice(), packet);
                return source;
            }
            assert_eq!(source, local_source);
            assert_eq!(bytes, local_packet);
        }
    };
    let expect_change = |a: &mut PeerProcess, delta, expected: &[DeviceInfo]| {
        let (_, event) = a.found(Instant::now() + DISCOVERY_TIMEOUT);
        assert_eq!(event.status, DiscoveryStatus::Running);
        assert_eq!(event.peers, expected);
        assert_eq!(event.sequence, initial.sequence + delta);
        assert_eq!(a.snapshot(), event);
        event
    };

    let (p, q) = (peer(2), peer(1));
    assert_ne!(p.device.device_id, q.device.device_id);
    assert_eq!(&p.device.device_id[..4], &q.device.device_id[..4]);
    assert_eq!(p.device.display_name, q.device.display_name);
    let mut renamed = p.clone();
    renamed.device.display_name = "Zulu".into();
    let mut updated = renamed.clone();
    updated.device.platform = Platform::MacOs;
    let p_packet = encode_announce(&p).unwrap();

    let primary_source = send_and_observe(&primary, &p_packet);
    let first = expect_change(&mut a, 1, std::slice::from_ref(&p.device));

    send_and_observe(&primary, &p_packet);
    let secondary_source = send_and_observe(&secondary, &p_packet);
    let single_replay = a.snapshot();
    assert_eq!(single_replay, first);

    send_and_observe(&secondary, &local_packet);
    send_and_observe(&primary, &encode_announce(&q).unwrap());
    let together = expect_change(&mut a, 2, &[p.device, q.device.clone()]);

    send_and_observe(&primary, &p_packet);
    send_and_observe(&secondary, &p_packet);
    let double_replay = a.snapshot();
    assert_eq!(double_replay, together);

    send_and_observe(&secondary, &encode_announce(&renamed).unwrap());
    let after_rename = expect_change(&mut a, 3, &[renamed.device, q.device.clone()]);
    send_and_observe(&primary, &encode_announce(&updated).unwrap());
    let after_platform = expect_change(&mut a, 4, &[updated.device, q.device]);

    let row_counts = [
        &initial,
        &first,
        &single_replay,
        &together,
        &double_replay,
        &after_rename,
        &after_platform,
    ]
    .map(|snapshot| snapshot.peers.len());
    println!(
        "sources {primary_source} and {secondary_source}, same-name IDs [{}, {}], row counts {row_counts:?}",
        together.peers[0].device_id, together.peers[1].device_id
    );
    a.stop();
}

#[test]
fn same_identity_is_filtered() {
    let (socket, port) = observer();
    let dir = tempfile::tempdir().unwrap();
    let config = DiscoveryConfig::loopback(port);
    let start = || {
        let identity = DeviceIdentity::load_or_create(dir.path()).unwrap();
        let (tx, events) = mpsc::channel();
        let mut service = DiscoveryService::new(&identity, move |s| tx.send(s).unwrap());
        service.start(config).unwrap();
        assert_eq!(
            events.recv_timeout(READY_TIMEOUT).unwrap().status,
            DiscoveryStatus::Running
        );
        (service, events)
    };
    let (a, a_events) = start();
    let (_, a_wire) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
    let (b, b_events) = start();
    let (_, b_wire) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(a_wire.device, b_wire.device);
    assert_ne!(a_wire.instance_id, b_wire.instance_id);
    let deadline = Instant::now() + DISCOVERY_TIMEOUT;
    let mut repeats = [
        announcement(&socket, deadline).1,
        announcement(&socket, deadline).1,
    ];
    if repeats[0].instance_id == b_wire.instance_id {
        repeats.swap(0, 1);
    }
    assert_eq!(repeats, [a_wire, b_wire]);
    assert!(a.snapshot().peers.is_empty());
    assert!(b.snapshot().peers.is_empty());

    let mut c = DiscoveryService::new(&temporary_identity(), |_| {});
    c.start(config).unwrap();
    let (_, c_wire) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
    assert_eq!(c_wire.instance_id, c.shared.instance_id);
    for (service, events) in [(&a, &a_events), (&b, &b_events)] {
        let snapshot = events.recv_timeout(DISCOVERY_TIMEOUT).unwrap();
        assert_single_peer(&snapshot, &c_wire.device);
        assert_eq!(service.snapshot(), snapshot);
    }
}

#[test]
fn datagrams_survive_receive_timeout_boundary() {
    let (receiver, port) = observer();
    let sender = loopback_sender(Ipv4Addr::LOCALHOST);
    let destination = SocketAddrV4::new(MULTICAST_GROUP, port);
    // 两端都用 Winsock 的接收超时计时，模拟心跳恰逢对端读超时。
    let interval = Duration::from_millis(1);
    receiver.set_read_timeout(Some(interval)).unwrap();
    sender.set_read_timeout(Some(interval)).unwrap();

    thread::scope(|scope| {
        scope.spawn(|| {
            for sequence in 0..32u8 {
                let error = sender.recv_from(&mut [0]).unwrap_err();
                assert!(matches!(
                    error.kind(),
                    ErrorKind::TimedOut | ErrorKind::WouldBlock
                ));
                sender.send_to(&[sequence], destination).unwrap();
            }
        });

        let deadline = Instant::now() + FIRST_PACKET_TIMEOUT;
        for sequence in 0..32u8 {
            let (_, _, bytes) = receive_packet(&receiver, deadline);
            assert_eq!(bytes, [sequence]);
        }
    });
}

#[test]
fn discovers_in_all_start_orders() {
    for order in ["simultaneous", "A first", "B first"] {
        let (socket, port) = observer();
        let mut a = PeerProcess::spawn(port);
        let mut b = PeerProcess::spawn(port);
        assert_ne!(a.instance_id, b.instance_id);

        let first_device = match order {
            "A first" => {
                a.send("GO");
                let (_, wire) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
                assert_eq!(wire.instance_id, a.instance_id);
                b.send("GO");
                wire
            }
            "B first" => {
                b.send("GO");
                let (_, wire) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
                assert_eq!(wire.instance_id, b.instance_id);
                a.send("GO");
                wire
            }
            _ => {
                a.send("GO");
                b.send("GO");
                announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT).1
            }
        };
        let (_, second_device) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
        let (a_wire, b_wire) = if first_device.instance_id == a.instance_id {
            (first_device, second_device)
        } else {
            (second_device, first_device)
        };
        assert_eq!(a_wire.instance_id, a.instance_id);
        assert_eq!(b_wire.instance_id, b.instance_id);
        assert_ne!(a_wire.device.device_id, b_wire.device.device_id);

        let both_running = a.running().max(b.running());
        let deadline = Instant::now() + DISCOVERY_TIMEOUT;
        let (a_found, a_event) = a.found(deadline);
        let (b_found, b_event) = b.found(deadline);
        assert_single_peer(&a_event, &b_wire.device);
        assert_single_peer(&b_event, &a_wire.device);
        assert_single_peer(&a.snapshot(), &b_wire.device);
        assert_single_peer(&b.snapshot(), &a_wire.device);
        let a_elapsed = a_found.saturating_sub(both_running);
        let b_elapsed = b_found.saturating_sub(both_running);
        println!("{order}: A<-B={a_elapsed}ms, B<-A={b_elapsed}ms");
        assert!(a_elapsed <= DISCOVERY_TIMEOUT.as_millis());
        assert!(b_elapsed <= DISCOVERY_TIMEOUT.as_millis());
        a.stop();
        b.stop();
    }
}

#[test]
fn snapshot_and_event_use_real_announcements() {
    for already_discovered in [true, false] {
        let (socket, port) = observer();
        let mut a = PeerProcess::spawn(port);
        let mut b = PeerProcess::spawn(port);
        a.send("GO");
        a.running();
        let (_, wire) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
        assert_eq!(wire.instance_id, a.instance_id);

        if already_discovered {
            b.send("GO");
            let (_, wire) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
            assert_eq!(wire.instance_id, b.instance_id);
            let (_, before_watch) = a.found(Instant::now() + DISCOVERY_TIMEOUT);
            assert_single_peer(&before_watch, &wire.device);
            a.watch();
            let snapshot = a.snapshot();
            assert_single_peer(&snapshot, &wire.device);
            assert_eq!(snapshot.sequence, before_watch.sequence);
            println!("first snapshot: sequence={}, peers=1", snapshot.sequence);
        } else {
            a.watch();
            let initial = a.snapshot();
            assert_eq!(initial.status, DiscoveryStatus::Running);
            assert!(initial.peers.is_empty());

            b.send("GO");
            let (_, wire) = announcement(&socket, Instant::now() + FIRST_PACKET_TIMEOUT);
            assert_eq!(wire.instance_id, b.instance_id);
            let payload = a.wait_for("EVENT", Instant::now() + DISCOVERY_TIMEOUT);
            let event = serde_json::from_str::<DiscoverySnapshot>(&payload).unwrap();
            assert_single_peer(&event, &wire.device);
            assert!(event.sequence > initial.sequence);
            println!(
                "later event: sequence={} -> {}, peers=1",
                initial.sequence, event.sequence
            );
        }
        a.stop();
        b.stop();
    }
}
