use std::io;
use std::net::Ipv4Addr;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};

use local_first_core::identity::DeviceIdentity;
use local_first_core::transfer::{ListenConfig, TransferEvent, TransferService};
use tauri::{Manager, State};

mod records;

use records::TransferSnapshot;

pub(crate) struct TransferRuntime {
    service: Mutex<Option<TransferService>>,
    snapshot: Arc<Mutex<TransferSnapshot>>,
}

impl TransferRuntime {
    pub(crate) fn start(
        app: &mut tauri::App,
        identity: &DeviceIdentity,
        interface: Ipv4Addr,
    ) -> io::Result<NonZeroU16> {
        let snapshot = Arc::new(Mutex::new(TransferSnapshot::default()));
        let events = Arc::clone(&snapshot);
        let app_handle = app.handle().clone();
        let service = TransferService::start(
            tauri::async_runtime::handle().inner(),
            identity,
            ListenConfig {
                interface,
                ..Default::default()
            },
            move |event| match event {
                TransferEvent::Incoming(request) => {
                    request.reject();
                }
                event => {
                    let update = events.lock().expect("传输记录锁已损坏").apply(event);
                    if let Some(update) = update {
                        crate::page_events::dispatch(&app_handle, update.name(), &update);
                    }
                }
            },
        )?;
        let port = service.port();
        app.manage(Self {
            service: Mutex::new(Some(service)),
            snapshot,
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

#[tauri::command]
pub(crate) fn transfer_snapshot(state: State<'_, TransferRuntime>) -> TransferSnapshot {
    state.snapshot.lock().expect("传输记录锁已损坏").clone()
}
