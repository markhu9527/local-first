#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use macos::{AdapterFingerprint, Sampler};
#[cfg(windows)]
use windows::{AdapterFingerprint, Sampler};

use std::io;
use std::net::Ipv4Addr;
use std::sync::mpsc::{self, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

#[cfg(debug_assertions)]
use std::path::PathBuf;

use super::DiscoveryRuntime;
use local_first_core::discovery::{DiscoveryConfig, DiscoveryFailure};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
#[cfg(debug_assertions)]
const NETWORK_STATE_FILE: &str = "LOCAL_FIRST_DISCOVERY_NETWORK_STATE_FILE";

#[derive(Debug)]
struct NetworkSample {
    config: Option<DiscoveryConfig>,
    adapters: Vec<AdapterFingerprint>,
    // Windows 的上次唤醒时间，或 macOS 合并链路与唤醒通知后的计数。
    generation: Option<u64>,
}

impl NetworkSample {
    fn new(
        config: DiscoveryConfig,
        mut adapters: Vec<AdapterFingerprint>,
        generation: Option<u64>,
    ) -> Self {
        for adapter in &mut adapters {
            adapter.addresses.sort_unstable();
            adapter.addresses.dedup();
            adapter.gateways.sort_unstable();
            adapter.gateways.dedup();
        }
        adapters.sort_unstable();
        adapters.dedup();
        Self {
            config: (!adapters.is_empty()).then_some(config),
            adapters,
            generation,
        }
    }

    fn discovery_config(&self, initial: DiscoveryConfig) -> Option<DiscoveryConfig> {
        self.config.map(|config| DiscoveryConfig {
            transfer_port: initial.transfer_port,
            ..config
        })
    }

    fn multicast_interfaces(&self) -> Vec<Ipv4Addr> {
        if self.adapters.is_empty() {
            return self.config.iter().map(|config| config.interface).collect();
        }
        self.adapters
            .iter()
            .map(AdapterFingerprint::multicast_interface)
            .collect()
    }
}

#[derive(Clone)]
pub(super) enum NetworkSource {
    Native,
    #[cfg(debug_assertions)]
    Loopback(PathBuf),
}

impl NetworkSource {
    pub(super) fn for_config(config: DiscoveryConfig) -> Option<Self> {
        #[cfg(debug_assertions)]
        if config.interface == Ipv4Addr::LOCALHOST
            && let Some(path) = std::env::var_os(NETWORK_STATE_FILE)
        {
            return Some(Self::Loopback(path.into()));
        }
        config.interface.is_unspecified().then_some(Self::Native)
    }

    // 在监视线程上创建和释放原生通知订阅。
    fn open(self, config: DiscoveryConfig) -> impl FnMut() -> io::Result<NetworkSample> {
        let mut sampler = None;
        move || match &self {
            Self::Native => sampler.get_or_insert_with(Sampler::new).sample(config),
            #[cfg(debug_assertions)]
            Self::Loopback(path) => parse_loopback_sample(&std::fs::read_to_string(path)?),
        }
    }

    pub(super) fn start_once(self, initial: DiscoveryConfig, runtime: &mut DiscoveryRuntime) {
        // 创建监视线程失败时，macOS 仍需显式选择组播出口。
        #[cfg(target_os = "macos")]
        let sample = self.open(initial)().ok();
        #[cfg(windows)]
        let sample = None;
        apply_sample(runtime, initial, sample.as_ref());
    }
}

fn apply_sample(
    runtime: &mut DiscoveryRuntime,
    initial: DiscoveryConfig,
    sample: Option<&NetworkSample>,
) {
    if let Some(sample) = sample {
        runtime.apply_network_change(
            sample.discovery_config(initial),
            sample.multicast_interfaces(),
        );
    } else {
        // 首次采样失败。Windows 保持原启动策略，macOS 等待有效网卡，避免走隧道。
        #[cfg(windows)]
        let _ = runtime.service.start(initial);
        #[cfg(target_os = "macos")]
        runtime.apply_network_change(None, vec![]);
    }
}

#[cfg(any(debug_assertions, test))]
fn parse_loopback_sample(input: &str) -> io::Result<NetworkSample> {
    use std::num::NonZeroU16;

    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "回环网络样本无效");
    let mut lines = input.lines();
    let line = lines.next().ok_or_else(invalid)?;
    if lines.next().is_some() {
        return Err(invalid());
    }
    let words: Vec<_> = line.split_ascii_whitespace().collect();
    let (config, wake) = match words.as_slice() {
        ["online", port, wake] => {
            let port = port.parse::<NonZeroU16>().map_err(|_| invalid())?;
            (Some(DiscoveryConfig::loopback(port.get())), wake)
        }
        ["offline", wake] => (None, wake),
        _ => return Err(invalid()),
    };
    Ok(NetworkSample {
        config,
        adapters: vec![],
        generation: Some(wake.parse().map_err(|_| invalid())?),
    })
}

fn record_sample(previous: &mut Option<NetworkSample>, sample: io::Result<NetworkSample>) -> bool {
    let Ok(mut sample) = sample else {
        return false;
    };
    let changed = if let Some(previous) = previous.as_ref() {
        sample.generation = sample.generation.or(previous.generation);
        sample.config != previous.config
            || sample.adapters != previous.adapters
            || (previous.generation.is_some() && sample.generation != previous.generation)
    } else {
        true
    };
    *previous = Some(sample);
    changed
}

#[derive(Default)]
struct Recovery {
    failed_samples: u8,
}

impl Recovery {
    fn retry_due(&mut self, failure: Option<DiscoveryFailure>) -> bool {
        if !matches!(
            failure,
            Some(
                DiscoveryFailure::NoNetwork
                    | DiscoveryFailure::Multicast
                    | DiscoveryFailure::Announce
                    | DiscoveryFailure::Receive
            )
        ) {
            self.failed_samples = 0;
            return false;
        }
        // 采样间隔 2 秒，每次分别等待 1、2、4、8 个周期。持续失败时交给手动重试或下次网络变化。
        self.failed_samples = self.failed_samples.saturating_add(1);
        matches!(self.failed_samples, 1 | 3 | 7 | 15)
    }
}

pub(super) struct NetworkMonitor {
    stop: Sender<()>,
    thread: JoinHandle<()>,
}

impl NetworkMonitor {
    pub(super) fn start(
        source: NetworkSource,
        initial: DiscoveryConfig,
        runtime: Arc<Mutex<DiscoveryRuntime>>,
    ) -> io::Result<Self> {
        let (stop, requests) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("local-first-network-monitor".into())
            .spawn(move || {
                let auto_retry =
                    cfg!(target_os = "macos") && matches!(source, NetworkSource::Native);
                let mut sample = source.open(initial);
                let mut previous = None;
                let mut first = true;
                let mut recovery = Recovery::default();
                while first
                    || requests.recv_timeout(SAMPLE_INTERVAL) == Err(RecvTimeoutError::Timeout)
                {
                    let result = sample();
                    let check_failure = auto_retry && result.is_ok();
                    let rebuild = record_sample(&mut previous, result) || first;
                    first = false;
                    if !rebuild && !check_failure {
                        continue;
                    }
                    let mut runtime = runtime.lock().expect("设备发现服务锁已损坏");
                    if requests.try_recv() != Err(TryRecvError::Empty) {
                        break;
                    }
                    if rebuild {
                        recovery = Recovery::default();
                        apply_sample(&mut runtime, initial, previous.as_ref());
                    } else if runtime.config.is_some()
                        && recovery.retry_due(runtime.service.failure())
                    {
                        runtime.retry();
                    }
                }
            })?;
        Ok(Self { stop, thread })
    }

    pub(super) fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.thread.join();
    }
}

#[cfg(test)]
mod tests {
    use super::{Recovery, parse_loopback_sample, record_sample};
    use local_first_core::discovery::{DiscoveryConfig, DiscoveryFailure};
    use std::io;

    #[test]
    fn transient_errors_back_off_until_recovery_and_skip_permanent_failures() {
        let mut recovery = Recovery::default();
        for failure in [
            DiscoveryFailure::Multicast,
            DiscoveryFailure::Announce,
            DiscoveryFailure::NoNetwork,
            DiscoveryFailure::Receive,
        ] {
            assert!(!recovery.retry_due(None));
            let retries: Vec<_> = (1..=300)
                .filter(|_| recovery.retry_due(Some(failure.clone())))
                .collect();
            assert_eq!(retries, [1, 3, 7, 15]);
        }
        assert!(!recovery.retry_due(Some(DiscoveryFailure::Bind { port: 45678 })));
        assert!(recovery.retry_due(Some(DiscoveryFailure::Announce)));
    }

    #[cfg(all(debug_assertions, target_os = "macos"))]
    #[test]
    fn monitor_waits_for_first_valid_sample_and_recovers_on_the_same_address() {
        use super::{DiscoveryRuntime, NetworkMonitor, NetworkSource};
        use local_first_core::discovery::{DiscoveryService, DiscoveryStatus};
        use local_first_core::identity::DeviceIdentity;
        use std::net::{Ipv4Addr, UdpSocket};
        use std::sync::{Arc, Mutex, mpsc};
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("network");
        let identity = DeviceIdentity::load_or_create(dir.path()).unwrap();
        let (tx, rx) = mpsc::channel();
        let service = DiscoveryService::new(&identity, move |snapshot| {
            let _ = tx.send(snapshot.status);
        });
        let port = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let initial = DiscoveryConfig {
            transfer_port: std::num::NonZeroU16::new(51001),
            ..DiscoveryConfig::loopback(port)
        };
        let runtime = Arc::new(Mutex::new(DiscoveryRuntime {
            config: Some(initial),
            interfaces: vec![initial.interface],
            service,
        }));
        let monitor = NetworkMonitor::start(
            NetworkSource::Loopback(path.clone()),
            initial,
            runtime.clone(),
        )
        .unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let offline = || {
            assert!(matches!(
                next(),
                DiscoveryStatus::Failed {
                    reason: DiscoveryFailure::NoNetwork,
                    ..
                }
            ))
        };
        let online = || {
            assert_eq!(next(), DiscoveryStatus::Starting);
            assert_eq!(next(), DiscoveryStatus::Running);
            let state = runtime.lock().unwrap();
            assert_eq!(state.interfaces, [Ipv4Addr::LOCALHOST]);
            assert_eq!(state.config, Some(initial));
        };
        offline();
        std::fs::write(&path, format!("online {port} 1")).unwrap();
        online();
        std::fs::write(&path, format!("online {port} 2")).unwrap();
        online();
        std::fs::write(&path, "offline 2").unwrap();
        offline();
        std::fs::write(&path, format!("online {port} 2")).unwrap();
        online();
        monitor.stop();
        runtime.lock().unwrap().service.stop();
        assert!(UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok());
    }

    #[test]
    fn loopback_sample_rejects_invalid_input() {
        let online = parse_loopback_sample("online 45173 7\n").unwrap();
        assert_eq!(online.config, Some(DiscoveryConfig::loopback(45173)));
        assert_eq!(online.generation, Some(7));
        let offline = parse_loopback_sample("offline 8\n").unwrap();
        assert_eq!(offline.config, None);
        assert_eq!(offline.generation, Some(8));

        let mut previous = Some(online);
        for input in [
            "",
            "online 0 0",
            "online 65536 0",
            "offline -1",
            "offline 0 extra",
            "offline 0\nonline 45173 7",
        ] {
            let bad_sample = parse_loopback_sample(input);
            assert_eq!(
                bad_sample.as_ref().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert!(!record_sample(&mut previous, bad_sample), "{input:?}");
            let saved = previous.as_ref().unwrap();
            assert_eq!(saved.config, Some(DiscoveryConfig::loopback(45173)));
            assert_eq!(saved.generation, Some(7));
        }
    }

    #[test]
    fn sample_preserves_tcp_port() {
        let initial = DiscoveryConfig {
            transfer_port: std::num::NonZeroU16::new(51001),
            ..DiscoveryConfig::loopback(45173)
        };
        let offline = parse_loopback_sample("offline 1").unwrap();
        let online = parse_loopback_sample("online 45174 2").unwrap();
        assert_eq!(offline.discovery_config(initial), None);
        assert_eq!(
            online.discovery_config(initial),
            Some(DiscoveryConfig {
                port: 45174,
                ..initial
            })
        );
    }
}
