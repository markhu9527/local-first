use std::ffi::OsStr;
use std::io;
use std::net::Ipv4Addr;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use local_first_core::identity::DeviceIdentity;
use local_first_core::transfer::{ListenConfig, TransferEvent, TransferService};
use tauri::{Manager, State};
use tauri_plugin_dialog::{DialogExt, FilePath};
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::discovery::DiscoveryState;

mod download;
mod queue;
mod records;
mod send;

use queue::{Job, drive};
use records::TransferSnapshot;
use send::{enqueue, prepare};

pub(crate) struct TransferRuntime {
    jobs: mpsc::UnboundedSender<Job>,
    task: Mutex<Option<tokio::task::JoinHandle<io::Result<()>>>>,
    snapshot: Arc<Mutex<TransferSnapshot>>,
}

impl TransferRuntime {
    pub(crate) fn start(
        app: &mut tauri::App,
        identity: &DeviceIdentity,
        interface: Ipv4Addr,
    ) -> io::Result<NonZeroU16> {
        let snapshot = Arc::new(Mutex::new(TransferSnapshot::default()));
        let (jobs, rx) = mpsc::unbounded_channel();
        let events = jobs.clone();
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
                    let _ = events.send(Job::Event(event));
                }
            },
        )?;
        let port = service.port();
        let app_handle = app.handle().clone();
        let drive_snapshot = Arc::clone(&snapshot);
        let task = tauri::async_runtime::handle().inner().spawn(async move {
            drive(
                rx,
                &drive_snapshot,
                |batch| enqueue(&service, batch),
                |update| {
                    crate::page_events::dispatch(&app_handle, update.name(), &update);
                },
            )
            .await;
            service.shutdown().await
        });
        app.manage(Self {
            jobs,
            task: Mutex::new(Some(task)),
            snapshot,
        });
        Ok(port)
    }

    pub(crate) async fn send_paths(
        &self,
        discovery: &DiscoveryState,
        device_id: &str,
        paths: Vec<PathBuf>,
    ) -> Result<Uuid, String> {
        let batch = prepare(paths, || discovery.transfer_target(device_id)).await?;
        let (reply, result) = oneshot::channel();
        self.jobs
            .send(Job::Start(batch, reply))
            .map_err(|_| "无法开始发送".to_string())?;
        result.await.map_err(|_| "无法开始发送".to_string())?
    }

    pub(crate) fn shutdown(&self) -> io::Result<()> {
        let Some(task) = self.task.lock().expect("传输任务锁已损坏").take() else {
            return Ok(());
        };
        let _ = self.jobs.send(Job::Stop);
        tauri::async_runtime::block_on(async {
            task.await
                .map_err(|error| io::Error::other(error.to_string()))?
        })
    }
}

const TEST_PICK_FILES_ENV: &str = "LOCAL_FIRST_TEST_PICK_FILES";
const PICK_FAILED: &str = "无法选择文件";

fn test_files(raw: Option<&OsStr>) -> Result<Option<Vec<PathBuf>>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let text = raw.to_str().ok_or_else(|| PICK_FAILED.to_string())?;
    serde_json::from_str(text)
        .map(Some)
        .map_err(|_| PICK_FAILED.to_string())
}

async fn pick_files(app: &tauri::AppHandle) -> Result<Vec<PathBuf>, String> {
    if let Some(paths) = test_files(std::env::var_os(TEST_PICK_FILES_ENV).as_deref())? {
        return Ok(paths);
    }
    let main = app
        .get_webview_window("main")
        .ok_or_else(|| PICK_FAILED.to_string())?;
    let (tx, rx) = oneshot::channel();
    app.dialog()
        .file()
        .set_parent(&main)
        .pick_files(move |files| {
            let _ = tx.send(files);
        });
    let Some(files) = rx.await.map_err(|_| PICK_FAILED.to_string())? else {
        return Ok(Vec::new());
    };
    files
        .into_iter()
        .map(|file: FilePath| file.into_path().map_err(|_| PICK_FAILED.to_string()))
        .collect()
}

#[tauri::command]
pub(crate) fn transfer_snapshot(state: State<'_, TransferRuntime>) -> TransferSnapshot {
    state.snapshot.lock().expect("传输记录锁已损坏").clone()
}

#[tauri::command]
pub(crate) async fn transfer_pick_and_send(
    app: tauri::AppHandle,
    state: State<'_, TransferRuntime>,
    discovery: State<'_, DiscoveryState>,
    device_id: String,
) -> Result<Option<Uuid>, String> {
    let paths = pick_files(&app).await?;
    if paths.is_empty() {
        return Ok(None);
    }
    state
        .send_paths(&discovery, &device_id, paths)
        .await
        .map(Some)
}

#[cfg(test)]
mod tests {
    use super::test_files;
    use std::ffi::OsStr;
    use std::path::PathBuf;

    #[test]
    fn picker_override() {
        assert_eq!(test_files(None).unwrap(), None);
        assert_eq!(
            test_files(Some(OsStr::new("[]"))).unwrap(),
            Some(Vec::<PathBuf>::new())
        );
        assert_eq!(
            test_files(Some(OsStr::new("bad"))).unwrap_err(),
            "无法选择文件"
        );
    }
}
