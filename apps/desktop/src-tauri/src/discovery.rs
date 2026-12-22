use std::ffi::OsStr;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use local_first_core::discovery::{
    DeviceInfo, DiscoveryConfig, DiscoveryService, DiscoverySnapshot,
};
use local_first_core::identity::DeviceIdentity;
use tauri::{Manager, RunEvent, State};

#[cfg(any(windows, target_os = "macos"))]
mod network_monitor;

#[cfg(any(windows, target_os = "macos"))]
use network_monitor::{NetworkMonitor, NetworkSource};

const LOOPBACK_PORT_ENV: &str = "LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT";
const IDENTITY_DIR_ENV: &str = "LOCAL_FIRST_IDENTITY_DIR";
pub(crate) struct DiscoveryState {
    runtime: Arc<Mutex<DiscoveryRuntime>>,
    #[cfg(any(windows, target_os = "macos"))]
    monitor: Mutex<Option<NetworkMonitor>>,
}

struct DiscoveryRuntime {
    config: Option<DiscoveryConfig>,
    interfaces: Vec<Ipv4Addr>,
    service: DiscoveryService,
}

impl DiscoveryRuntime {
    #[cfg(any(windows, target_os = "macos"))]
    fn apply_network_change(&mut self, config: Option<DiscoveryConfig>, interfaces: Vec<Ipv4Addr>) {
        self.config = config;
        self.interfaces = interfaces;
        self.service
            .recover_network_on_interfaces(config, &self.interfaces);
    }

    fn retry(&mut self) -> DiscoverySnapshot {
        match self.config {
            Some(config) => self.service.retry_on_interfaces(config, &self.interfaces),
            None => self.service.snapshot(),
        }
    }
}

fn parse_discovery_config(value: Option<&OsStr>) -> Result<DiscoveryConfig, String> {
    let Some(value) = value else {
        return Ok(DiscoveryConfig::default());
    };
    let port = value
        .to_str()
        .and_then(|value| value.parse::<NonZeroU16>().ok())
        .ok_or_else(|| format!("{LOOPBACK_PORT_ENV} 必须为 1 到 65535 的端口号"))?;
    Ok(DiscoveryConfig::loopback(port.get()))
}

fn identity_dir(
    value: Option<&OsStr>,
    app_local_data: impl FnOnce() -> tauri::Result<PathBuf>,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    match value {
        Some(dir) if dir.is_empty() => Err(format!("{IDENTITY_DIR_ENV} 不能为空").into()),
        Some(dir) => Ok(PathBuf::from(dir)),
        None => Ok(app_local_data()?.join("identity")),
    }
}

pub(crate) fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let port = std::env::var_os(LOOPBACK_PORT_ENV);
    let mut config = parse_discovery_config(port.as_deref())?;
    let dir = identity_dir(std::env::var_os(IDENTITY_DIR_ENV).as_deref(), || {
        app.path().app_local_data_dir()
    })?;
    let identity = DeviceIdentity::load_or_create(&dir)
        .map_err(|error| format!("无法加载设备身份（{}）：{error}", dir.display()))?;
    config.transfer_port = Some(crate::transfer::TransferRuntime::start(
        app,
        &identity,
        config.interface,
    )?);
    let app_handle = app.handle().clone();
    let service = DiscoveryService::new(&identity, move |snapshot| {
        crate::page_events::dispatch(&app_handle, "discovery-changed", &snapshot);
    });
    let runtime = Arc::new(Mutex::new(DiscoveryRuntime {
        config: Some(config),
        interfaces: vec![config.interface],
        service,
    }));
    app.manage(DiscoveryState {
        runtime: Arc::clone(&runtime),
        #[cfg(any(windows, target_os = "macos"))]
        monitor: Mutex::new(None),
    });
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(source) = NetworkSource::for_config(config) {
        match NetworkMonitor::start(source.clone(), config, Arc::clone(&runtime)) {
            Ok(monitor) => {
                *app.state::<DiscoveryState>()
                    .monitor
                    .lock()
                    .expect("设备发现网络监视锁已损坏") = Some(monitor);
                return Ok(());
            }
            Err(error) => {
                eprintln!("无法启动设备发现网络监视：{error}");
                source.start_once(config, &mut runtime.lock().expect("设备发现服务锁已损坏"));
                return Ok(());
            }
        }
    }
    // Core 会在快照中报告组播启动失败，页面可照常打开。
    let _ = runtime
        .lock()
        .expect("设备发现服务锁已损坏")
        .service
        .start(config);
    Ok(())
}

impl DiscoveryState {
    pub(crate) fn transfer_target(
        &self,
        device_id: &str,
    ) -> (Option<DeviceInfo>, Vec<SocketAddrV4>) {
        let runtime = self.runtime.lock().expect("设备发现服务锁已损坏");
        let peer = runtime
            .service
            .snapshot()
            .peers
            .into_iter()
            .find(|peer| peer.device_id == device_id);
        let candidates = runtime.service.transfer_candidates(device_id);
        (peer, candidates)
    }
}

#[tauri::command]
pub(crate) fn discovery_snapshot(state: State<'_, DiscoveryState>) -> DiscoverySnapshot {
    state
        .runtime
        .lock()
        .expect("设备发现服务锁已损坏")
        .service
        .snapshot()
}

#[tauri::command]
pub(crate) fn discovery_retry(state: State<'_, DiscoveryState>) -> DiscoverySnapshot {
    state.runtime.lock().expect("设备发现服务锁已损坏").retry()
}

pub(crate) fn on_run_event(app: &tauri::AppHandle, event: RunEvent) {
    if !matches!(event, RunEvent::Exit) {
        return;
    }
    if let Some(state) = app.try_state::<DiscoveryState>() {
        #[cfg(any(windows, target_os = "macos"))]
        {
            let monitor = state
                .monitor
                .lock()
                .expect("设备发现网络监视锁已损坏")
                .take();
            if let Some(monitor) = monitor {
                monitor.stop();
            }
        }
        state
            .runtime
            .lock()
            .expect("设备发现服务锁已损坏")
            .service
            .stop();
    }
    if let Some(transfer) = app.try_state::<crate::transfer::TransferRuntime>()
        && let Err(error) = transfer.shutdown()
    {
        eprintln!("无法停止传输服务：{error}");
    }
}

#[cfg(test)]
mod tests {
    use super::{identity_dir, parse_discovery_config};
    use std::ffi::OsStr;
    use std::net::Ipv4Addr;
    use std::path::PathBuf;

    #[test]
    fn identity_dir_precedence() {
        let base = PathBuf::from("Local/com.voidxing.localfirst");
        assert_eq!(
            identity_dir(None, || Ok(base.clone())).unwrap(),
            base.join("identity")
        );
        let value = OsStr::new("测试 设备/乙");
        assert_eq!(
            identity_dir(Some(value), || panic!()).unwrap(),
            PathBuf::from(value)
        );
        assert!(identity_dir(Some(OsStr::new("")), || panic!()).is_err());
    }

    #[test]
    fn discovery_config_respects_explicit_loopback() {
        let default = parse_discovery_config(None).unwrap();
        assert_eq!(default.interface, Ipv4Addr::UNSPECIFIED);
        assert_eq!(default.port, 45678);
        for (value, port) in [("1", 1), ("45173", 45173), ("65535", 65535)] {
            let config = parse_discovery_config(Some(OsStr::new(value))).unwrap();
            assert_eq!(config.interface, Ipv4Addr::LOCALHOST);
            assert_eq!(config.port, port);
        }
        for invalid in ["", "0", "65536", "invalid"] {
            let error = parse_discovery_config(Some(OsStr::new(invalid))).unwrap_err();
            assert!(error.contains("LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT"));
        }
    }
}
