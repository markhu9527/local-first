//! 局域网 IPv4 组播设备发现及其状态快照。

mod peers;
mod protocol;
mod transport;

#[cfg(all(test, any(windows, target_os = "macos")))]
mod loopback_tests;

use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::identity::{DeviceIdentity, Platform};
use peers::PeerTable;
use protocol::{Announcement, Message, decode_packet, encode_announce, encode_goodbye};
use transport::{DiscoverySocket, SOCKET_TIMEOUT, open_socket};

const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(3);
const EXPIRY_CHECK_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscoveryConfig {
    pub interface: Ipv4Addr,
    pub port: u16,
    /// 传输服务实际监听的 TCP 端口。未启动服务时省略此字段。
    pub transfer_port: Option<NonZeroU16>,
}

impl DiscoveryConfig {
    pub fn loopback(port: u16) -> Self {
        Self {
            interface: Ipv4Addr::LOCALHOST,
            port,
            transfer_port: None,
        }
    }
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            interface: Ipv4Addr::UNSPECIFIED,
            port: 45678,
            transfer_port: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub device_id: String,
    pub display_name: String,
    pub platform: Platform,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "camelCase")]
pub enum DiscoveryFailure {
    NoNetwork,
    InvalidPort,
    Socket,
    Bind { port: u16 },
    Multicast,
    Worker,
    Encode,
    Announce,
    ReadTimeout,
    Receive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DiscoveryStatus {
    Starting,
    Running,
    /// reason 供界面本地化，message 保留底层诊断信息。
    Failed {
        reason: DiscoveryFailure,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoverySnapshot {
    pub sequence: u64,
    pub local_name: String,
    pub local_platform: Platform,
    pub status: DiscoveryStatus,
    pub peers: Vec<DeviceInfo>,
}

struct State {
    sequence: u64,
    status: DiscoveryStatus,
    peers: PeerTable,
}

struct Shared {
    local: DeviceInfo,
    instance_id: Uuid,
    state: Mutex<State>,
    on_change: Box<dyn Fn(DiscoverySnapshot) + Send + Sync>,
}

impl Shared {
    fn snapshot(&self, state: &State) -> DiscoverySnapshot {
        DiscoverySnapshot {
            sequence: state.sequence,
            local_name: self.local.display_name.clone(),
            local_platform: self.local.platform,
            status: state.status.clone(),
            peers: state.peers.devices(),
        }
    }

    fn update(&self, change: impl FnOnce(&mut State) -> bool) {
        let snapshot = {
            let mut state = self.state.lock().expect("设备发现状态锁已损坏");
            if !change(&mut state) {
                return;
            }
            state.sequence += 1;
            self.snapshot(&state)
        };
        (self.on_change)(snapshot);
    }

    fn set_status(&self, status: DiscoveryStatus) {
        self.update(|state| {
            if state.status == status {
                return false;
            }
            state.status = status;
            true
        });
    }

    fn reset(&self, status: DiscoveryStatus) {
        self.update(|state| {
            let cleared = state.peers.clear();
            let changed = state.status != status;
            state.status = status;
            cleared || changed
        });
    }

    fn receive_datagram(&self, packet: &[u8], source: Ipv4Addr, received: Instant) {
        let Some(message) = decode_packet(packet) else {
            return;
        };
        self.update(|state| match message {
            Message::Announce(a) => {
                state
                    .peers
                    .receive_announcement(&self.local.device_id, a, source, received)
            }
            Message::Goodbye {
                device_id,
                instance_id,
            } => state.peers.remove(&device_id, instance_id),
        });
    }

    fn check_expiry(&self, now: Instant, next_check: &mut Instant) {
        if now < *next_check {
            return;
        }
        self.update(|state| state.peers.expire(now));
        *next_check += EXPIRY_CHECK_INTERVAL;
        if *next_check <= now {
            *next_check = now + EXPIRY_CHECK_INTERVAL;
        }
    }
}

#[repr(u8)]
enum WorkerSignal {
    Run = 0,
    Exit = 1,
    Rebuild = 2,
}

struct Worker {
    signal: Arc<AtomicU8>,
    thread: JoinHandle<()>,
}

pub struct DiscoveryService {
    shared: Arc<Shared>,
    worker: Option<Worker>,
}

impl DiscoveryService {
    pub fn new(
        identity: &DeviceIdentity,
        on_change: impl Fn(DiscoverySnapshot) + Send + Sync + 'static,
    ) -> Self {
        let local = DeviceInfo {
            device_id: identity.device_id().to_owned(),
            display_name: identity.display_name(),
            platform: identity.platform(),
        };
        Self {
            shared: Arc::new(Shared {
                local,
                instance_id: Uuid::new_v4(),
                state: Mutex::new(State {
                    sequence: 0,
                    status: DiscoveryStatus::Starting,
                    peers: PeerTable::default(),
                }),
                on_change: Box::new(on_change),
            }),
            worker: None,
        }
    }

    /// 收发线程建立后返回，首份公告发送成功后状态变为 `Running`。
    pub fn start(&mut self, config: DiscoveryConfig) -> io::Result<()> {
        self.start_on_interfaces(config, &[config.interface])
    }

    fn start_on_interfaces(
        &mut self,
        config: DiscoveryConfig,
        interfaces: &[Ipv4Addr],
    ) -> io::Result<()> {
        if self.worker.is_some() {
            return Err(io::Error::new(
                ErrorKind::AlreadyExists,
                "设备发现线程已启动",
            ));
        }
        self.shared.reset(DiscoveryStatus::Starting);
        match self.spawn_worker(config, interfaces) {
            Ok(worker) => {
                self.worker = Some(worker);
                Ok(())
            }
            Err((reason, error)) => {
                self.shared.set_status(DiscoveryStatus::Failed {
                    reason,
                    message: error.to_string(),
                });
                Err(error)
            }
        }
    }

    /// 回收失败的收发线程，使用同一实例重新启动并返回最新快照。
    pub fn retry(&mut self, config: DiscoveryConfig) -> DiscoverySnapshot {
        self.retry_on_interfaces(config, &[config.interface])
    }

    /// 通过当前网卡重试，同一组网卡复用发现端口。
    pub fn retry_on_interfaces(
        &mut self,
        config: DiscoveryConfig,
        interfaces: &[Ipv4Addr],
    ) -> DiscoverySnapshot {
        let snapshot = self.snapshot();
        if !matches!(snapshot.status, DiscoveryStatus::Failed { .. }) {
            return snapshot;
        }

        self.recover_network_on_interfaces(Some(config), interfaces)
    }

    /// 等待旧线程退出并清空列表，在当前网络上重建同一实例的发现会话。
    pub fn recover_network(&mut self, config: Option<DiscoveryConfig>) -> DiscoverySnapshot {
        let interfaces = config
            .as_ref()
            .map_or(&[][..], |config| std::slice::from_ref(&config.interface));
        self.recover_network_on_interfaces(config, interfaces)
    }

    /// 在一个套接字上加入所选 IPv4 网卡，并通过成功加入的网卡收发公告。
    pub fn recover_network_on_interfaces(
        &mut self,
        config: Option<DiscoveryConfig>,
        interfaces: &[Ipv4Addr],
    ) -> DiscoverySnapshot {
        self.stop_worker(WorkerSignal::Rebuild);
        if let Some(config) = config {
            let _ = self.start_on_interfaces(config, interfaces);
        } else {
            self.shared.reset(DiscoveryStatus::Failed {
                reason: DiscoveryFailure::NoNetwork,
                message: "无可用网络".into(),
            });
        }
        self.snapshot()
    }

    pub fn snapshot(&self) -> DiscoverySnapshot {
        let state = self.shared.state.lock().expect("设备发现状态锁已损坏");
        self.shared.snapshot(&state)
    }

    /// 供网络监视器检查重试条件，避免定时复制整个在线设备表。
    pub fn failure(&self) -> Option<DiscoveryFailure> {
        let state = self.shared.state.lock().expect("设备发现状态锁已损坏");
        match &state.status {
            DiscoveryStatus::Failed { reason, .. } => Some(reason.clone()),
            _ => None,
        }
    }

    /// 按完整设备 ID 查询当前实例未过期的传输地址，最近收到公告的来源在前。
    /// 仅返回公告中带 TCP 端口的来源，连接时仍需核对对端身份。
    pub fn transfer_candidates(&self, device_id: &str) -> Vec<SocketAddrV4> {
        let state = self.shared.state.lock().expect("设备发现状态锁已损坏");
        state.peers.transfer_candidates(device_id, Instant::now())
    }

    pub fn stop(&mut self) {
        self.stop_worker(WorkerSignal::Exit);
    }

    fn stop_worker(&mut self, signal: WorkerSignal) {
        if let Some(worker) = self.worker.take() {
            worker.signal.store(signal as u8, Ordering::Release);
            let _ = worker.thread.join();
        }
    }

    fn spawn_worker(
        &self,
        config: DiscoveryConfig,
        interfaces: &[Ipv4Addr],
    ) -> Result<Worker, (DiscoveryFailure, io::Error)> {
        if config.port == 0 {
            return Err((
                DiscoveryFailure::InvalidPort,
                io::Error::new(ErrorKind::InvalidInput, "设备发现端口必须大于 0"),
            ));
        }
        let socket = open_socket(config, interfaces)?;
        let shared = Arc::clone(&self.shared);
        let signal = Arc::new(AtomicU8::new(WorkerSignal::Run as u8));
        let worker_signal = Arc::clone(&signal);
        let thread = thread::Builder::new()
            .name("local-first-discovery".into())
            .spawn(move || {
                if let Err((reason, message)) =
                    run_discovery(&shared, socket, &worker_signal, config.transfer_port)
                    && worker_signal.load(Ordering::Acquire) == WorkerSignal::Run as u8
                {
                    shared.set_status(DiscoveryStatus::Failed { reason, message });
                }
            })
            .map_err(|error| {
                (
                    DiscoveryFailure::Worker,
                    io::Error::new(error.kind(), format!("无法创建设备发现线程：{error}")),
                )
            })?;
        Ok(Worker { signal, thread })
    }
}

impl Drop for DiscoveryService {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_discovery(
    shared: &Shared,
    socket: DiscoverySocket,
    signal: &AtomicU8,
    transfer_port: Option<NonZeroU16>,
) -> Result<(), (DiscoveryFailure, String)> {
    let packet = encode_announce(&Announcement {
        device: shared.local.clone(),
        instance_id: shared.instance_id,
        transfer_port,
    })
    .map_err(|error| {
        (
            DiscoveryFailure::Encode,
            format!("无法编码本机公告：{error}"),
        )
    })?;
    let announce = || {
        socket.announce(&packet).map_err(|error| {
            (
                DiscoveryFailure::Announce,
                format!("无法发送设备公告：{error}"),
            )
        })
    };
    if signal.load(Ordering::Acquire) != WorkerSignal::Run as u8 {
        return Ok(());
    }
    announce()?;
    let started = Instant::now();
    let mut next_announcement = started + ANNOUNCE_INTERVAL;
    let mut next_check = started + EXPIRY_CHECK_INTERVAL;
    let mut read_timeout = SOCKET_TIMEOUT;
    shared.set_status(DiscoveryStatus::Running);

    // Winsock 将被截断的 UDP 报文报为接收错误。完整接收后再校验协议长度。
    let mut buffer = vec![0; 65_535];
    while signal.load(Ordering::Acquire) == WorkerSignal::Run as u8 {
        let now = Instant::now();
        shared.check_expiry(now, &mut next_check);
        if now >= next_announcement {
            announce()?;
            next_announcement += ANNOUNCE_INTERVAL;
            if next_announcement <= now {
                next_announcement = now + ANNOUNCE_INTERVAL;
            }
        }

        let remaining = next_check
            .min(next_announcement)
            .saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            continue;
        }
        let timeout_ms = remaining.min(SOCKET_TIMEOUT).as_millis().max(1) as u64;
        let timeout = Duration::from_millis(timeout_ms);
        if timeout != read_timeout {
            socket
                .socket
                .set_read_timeout(Some(timeout))
                .map_err(|error| {
                    (
                        DiscoveryFailure::ReadTimeout,
                        format!("无法设置设备发现接收超时：{error}"),
                    )
                })?;
            read_timeout = timeout;
        }

        let received = transport::receive_datagram(&socket.socket, &mut buffer);
        if signal.load(Ordering::Acquire) != WorkerSignal::Run as u8 {
            break;
        }
        match received {
            Ok((length, SocketAddr::V4(source))) => {
                shared.receive_datagram(&buffer[..length], *source.ip(), Instant::now());
            }
            Ok((_, SocketAddr::V6(_))) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                ) => {}
            Err(error) => {
                return Err((
                    DiscoveryFailure::Receive,
                    format!("无法接收设备公告：{error}"),
                ));
            }
        }
    }
    if signal.load(Ordering::Acquire) == WorkerSignal::Exit as u8
        && let Ok(packet) = encode_goodbye(&shared.local.device_id, shared.instance_id)
    {
        let _ = socket.send(&packet);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::protocol::Announcement;
    use super::{DeviceInfo, DiscoveryService, DiscoverySnapshot};
    use crate::identity::{DeviceIdentity, Platform};
    use data_encoding::BASE32_NOPAD;
    use std::sync::mpsc::{self, Receiver};
    use uuid::Uuid;

    pub(super) fn peer(suffix: u8) -> Announcement {
        let mut bytes = [0; 32];
        bytes[31] = suffix;
        Announcement {
            device: DeviceInfo {
                device_id: BASE32_NOPAD.encode(&bytes),
                display_name: "Windows · AAAA".into(),
                platform: Platform::Windows,
            },
            instance_id: Uuid::new_v4(),
            transfer_port: None,
        }
    }

    pub(super) fn temporary_identity() -> DeviceIdentity {
        let dir = tempfile::tempdir().unwrap();
        DeviceIdentity::load_or_create(dir.path()).unwrap()
    }

    pub(super) fn service_with_events() -> (DiscoveryService, Receiver<DiscoverySnapshot>) {
        let (tx, events) = mpsc::channel();
        let service = DiscoveryService::new(&temporary_identity(), move |snapshot| {
            tx.send(snapshot).unwrap()
        });
        (service, events)
    }

    #[test]
    fn restart_keeps_name() {
        let dir = tempfile::tempdir().unwrap();
        let identity = DeviceIdentity::load_or_create(dir.path()).unwrap();
        let a = DiscoveryService::new(&identity, |_| {});
        let reloaded = DeviceIdentity::load_or_create(dir.path()).unwrap();
        let b = DiscoveryService::new(&reloaded, |_| {});
        let expected = format!(
            "{} · {}",
            identity.platform().label(),
            &identity.device_id()[..4]
        );

        assert_eq!(a.snapshot().local_name, expected);
        assert_eq!(b.snapshot().local_name, expected);
        assert_eq!(b.shared.local.display_name, expected);
        assert_eq!(b.shared.local.platform, identity.platform());
        assert_eq!(b.snapshot().local_platform, identity.platform());
        assert_eq!(b.shared.local.device_id, identity.device_id());
        assert_eq!(a.shared.local, b.shared.local);
        assert_ne!(a.shared.instance_id, b.shared.instance_id);
        assert_eq!(b.shared.instance_id.get_version_num(), 4);
    }
}
