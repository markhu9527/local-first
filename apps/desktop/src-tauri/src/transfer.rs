use std::io;
use std::net::Ipv4Addr;
use std::num::NonZeroU16;
use std::sync::Mutex;

use local_first_core::identity::DeviceIdentity;
use local_first_core::transfer::{ListenConfig, TransferEvent, TransferService};
use tauri::Manager;

pub(crate) struct TransferRuntime {
    service: Mutex<Option<TransferService>>,
}

impl TransferRuntime {
    pub(crate) fn start(
        app: &mut tauri::App,
        identity: &DeviceIdentity,
        interface: Ipv4Addr,
    ) -> io::Result<NonZeroU16> {
        let service = TransferService::start(
            tauri::async_runtime::handle().inner(),
            identity,
            ListenConfig {
                interface,
                ..Default::default()
            },
            |event| {
                if let TransferEvent::Incoming(request) = event {
                    request.reject();
                }
            },
        )?;
        let port = service.port();
        app.manage(Self {
            service: Mutex::new(Some(service)),
        });
        Ok(port)
    }

    pub(crate) fn shutdown(&self) -> io::Result<()> {
        let Some(service) = self.service.lock().expect("传输服务锁已损坏").take() else {
            return Ok(());
        };
        tauri::async_runtime::block_on(service.shutdown())
    }
}
