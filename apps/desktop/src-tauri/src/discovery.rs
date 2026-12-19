use std::ffi::OsStr;
use std::net::Ipv4Addr;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use local_first_core::discovery::{DiscoveryConfig, DiscoveryService, DiscoverySnapshot};
use local_first_core::identity::DeviceIdentity;
use tauri::{Config, Manager, RunEvent, State};

#[cfg(windows)]
mod network_monitor;

#[cfg(windows)]
use network_monitor::{NetworkMonitor, NetworkSource};

const LOOPBACK_PORT_ENV: &str = "LOCAL_FIRST_DISCOVERY_LOOPBACK_PORT";
const IDENTITY_DIR_ENV: &str = "LOCAL_FIRST_IDENTITY_DIR";
const MAIN_WINDOW: &str = "main";

pub(crate) struct DiscoveryState {
    runtime: Arc<Mutex<DiscoveryRuntime>>,
    #[cfg(windows)]
    monitor: Mutex<Option<NetworkMonitor>>,
}

struct DiscoveryRuntime {
    config: Option<DiscoveryConfig>,
    interfaces: Vec<Ipv4Addr>,
    service: DiscoveryService,
}

impl DiscoveryRuntime {
    #[cfg(windows)]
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

fn main_origin(config: &Config) -> String {
    if tauri::is_dev()
        && let Some(url) = &config.build.dev_url
    {
        return url.origin().ascii_serialization();
    }
    if cfg!(windows) {
        let https = config
            .app
            .windows
            .iter()
            .any(|window| window.label == MAIN_WINDOW && window.use_https_scheme);
        if https {
            "https://tauri.localhost".into()
        } else {
            "http://tauri.localhost".into()
        }
    } else {
        "tauri://localhost".into()
    }
}

pub(crate) fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let port = std::env::var_os(LOOPBACK_PORT_ENV);
    let config = parse_discovery_config(port.as_deref())?;
    let dir = identity_dir(std::env::var_os(IDENTITY_DIR_ENV).as_deref(), || {
        app.path().app_local_data_dir()
    })?;
    let identity = DeviceIdentity::load_or_create(&dir)
        .map_err(|error| format!("无法加载设备身份（{}）：{error}", dir.display()))?;
    let origin = serde_json::to_string(&main_origin(app.config()))?;
    let app_handle = app.handle().clone();
    let service = DiscoveryService::new(&identity, move |snapshot| {
        if let Some(window) = app_handle.get_webview_window(MAIN_WINDOW)
            && let Ok(detail) = serde_json::to_string(&snapshot)
        {
            // Check the origin in the document that actually receives the script.
            let _ = window.eval(format!(
                "if (this.location.protocol + '//' + this.location.host === {origin}) {{\
                   this.dispatchEvent(new CustomEvent('discovery-changed', {{ detail: {detail} }}));\
                 }}"
            ));
        }
    });
    let runtime = Arc::new(Mutex::new(DiscoveryRuntime {
        config: Some(config),
        interfaces: vec![config.interface],
        service,
    }));
    app.manage(DiscoveryState {
        runtime: Arc::clone(&runtime),
        #[cfg(windows)]
        monitor: Mutex::new(None),
    });
    #[cfg(windows)]
    if let Some(source) = NetworkSource::for_config(config) {
        match NetworkMonitor::start(source, config, Arc::clone(&runtime)) {
            Ok(monitor) => {
                *app.state::<DiscoveryState>()
                    .monitor
                    .lock()
                    .expect("设备发现网络监视锁已损坏") = Some(monitor);
                return Ok(());
            }
            Err(error) => eprintln!("无法启动设备发现网络监视：{error}"),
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
    if matches!(event, RunEvent::Exit)
        && let Some(state) = app.try_state::<DiscoveryState>()
    {
        #[cfg(windows)]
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
