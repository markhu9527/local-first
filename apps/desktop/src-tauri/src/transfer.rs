use std::ffi::OsStr;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use local_first_core::discovery::DeviceInfo;
use local_first_core::identity::DeviceIdentity;
use local_first_core::transfer::{ListenConfig, TransferEvent, TransferService};
use tauri::{Manager, State};
use tauri_plugin_dialog::{DialogExt, FilePath};
use tokio::sync::mpsc;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::discovery::DiscoveryState;

mod download;
pub(crate) mod drag;
mod queue;
mod receive;
mod records;
mod send;
mod source;

use download::Cleanups;
use queue::{Job, cancel_one, dismiss_records, drive};
use receive::Inbox;
use records::TransferSnapshot;
use send::{enqueue, prepare};

const DOWNLOAD_DIR_ENV: &str = "LOCAL_FIRST_DOWNLOAD_DIR";
const RESPOND_FAILED: &str = "请求已失效";
const SAVE_FAILED: &str = "保存失败";
const REVEAL_DENIED: &str = "该记录无法在文件夹中显示";
const REVEAL_FAILED: &str = "无法在文件夹中显示";
const REVEAL_MOVED: &str = "文件已被移走或删除";

pub(crate) struct TransferRuntime {
    jobs: mpsc::UnboundedSender<Job>,
    task: Mutex<Option<tokio::task::JoinHandle<io::Result<()>>>>,
    snapshot: Arc<Mutex<TransferSnapshot>>,
    cleanups: Cleanups,
}

impl TransferRuntime {
    pub(crate) fn start(
        app: &mut tauri::App,
        identity: &DeviceIdentity,
        interface: Ipv4Addr,
    ) -> io::Result<NonZeroU16> {
        let snapshot = Arc::new(Mutex::new(TransferSnapshot::default()));
        let cleanups = Cleanups::default();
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
                    let started_at = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|elapsed| elapsed.as_millis() as u64)
                        .unwrap_or(0);
                    let _ = events.send(Job::Incoming(request, started_at, Instant::now()));
                }
                event => {
                    let _ = events.send(Job::Event(event));
                }
            },
        )?;
        let port = service.port();
        let app_handle = app.handle().clone();
        let drive_snapshot = Arc::clone(&snapshot);
        let drive_cleanups = Arc::clone(&cleanups);
        let task = tauri::async_runtime::handle().inner().spawn(async move {
            let mut inbox = Inbox::default();
            let attention_app = app_handle.clone();
            let service = Arc::new(service);
            let submit_service = Arc::clone(&service);
            let cancel_service = Arc::clone(&service);
            drive(
                rx,
                &drive_snapshot,
                move |batch| {
                    let service = Arc::clone(&submit_service);
                    async move { enqueue(&service, batch).await }
                },
                |update| {
                    crate::page_events::dispatch(&app_handle, update.name(), &update);
                },
                &mut inbox,
                || request_attention(&attention_app),
                move |id| {
                    let service = Arc::clone(&cancel_service);
                    async move { service.cancel(id).await }
                },
            )
            .await;
            let service = Arc::into_inner(service).expect("传输服务仍被取消任务占用");
            let shutdown = service.shutdown().await;
            let mut tasks = {
                let mut held = drive_cleanups.lock().expect("清理集合锁已损坏");
                std::mem::take(&mut *held)
            };
            while tasks.join_next().await.is_some() {}
            drop(inbox);
            shutdown
        });
        app.manage(Self {
            jobs,
            task: Mutex::new(Some(task)),
            snapshot,
            cleanups,
        });
        Ok(port)
    }

    pub(crate) async fn send_paths(
        &self,
        discovery: &DiscoveryState,
        device_id: &str,
        paths: Vec<PathBuf>,
    ) -> Result<Uuid, String> {
        start_paths(&self.jobs, paths, None, || {
            discovery.transfer_target(device_id)
        })
        .await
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

const RETRY_DENIED: &str = "该记录无法重新发送";
const START_FAILED: &str = "无法开始发送";

async fn retry_source(
    jobs: &mpsc::UnboundedSender<Job>,
    id: Uuid,
) -> Result<(String, Vec<PathBuf>), String> {
    let (reply, result) = oneshot::channel();
    jobs.send(Job::RetrySource(id, reply))
        .map_err(|_| START_FAILED.to_string())?;
    result
        .await
        .map_err(|_| START_FAILED.to_string())?
        .ok_or_else(|| RETRY_DENIED.to_string())
}

async fn start_paths(
    jobs: &mpsc::UnboundedSender<Job>,
    paths: Vec<PathBuf>,
    replaces: Option<Uuid>,
    lookup: impl FnOnce() -> (Option<DeviceInfo>, Vec<SocketAddrV4>),
) -> Result<Uuid, String> {
    let batch = prepare(&paths, lookup).await?;
    let (reply, result) = oneshot::channel();
    jobs.send(Job::Start {
        batch,
        paths,
        replaces,
        reply,
    })
    .map_err(|_| START_FAILED.to_string())?;
    result.await.map_err(|_| START_FAILED.to_string())?
}

#[tauri::command]
pub(crate) fn transfer_snapshot(state: State<'_, TransferRuntime>) -> TransferSnapshot {
    state.snapshot.lock().expect("传输记录锁已损坏").clone()
}

#[tauri::command]
pub(crate) async fn transfer_retry(
    state: State<'_, TransferRuntime>,
    discovery: State<'_, DiscoveryState>,
    transfer_id: Uuid,
) -> Result<Uuid, String> {
    let (device_id, paths) = retry_source(&state.jobs, transfer_id).await?;
    start_paths(&state.jobs, paths, Some(transfer_id), || {
        discovery.transfer_target(&device_id)
    })
    .await
}

fn request_attention(app: &tauri::AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(window) = handle.get_webview_window("main") else {
            return;
        };
        if matches!(window.is_focused(), Ok(false)) {
            let _ = window.request_user_attention(Some(tauri::UserAttentionType::Informational));
        }
    });
}

fn download_dir(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    match std::env::var_os(DOWNLOAD_DIR_ENV) {
        Some(value) if value.is_empty() => Err(SAVE_FAILED.into()),
        Some(value) => Ok(PathBuf::from(value)),
        None => app
            .path()
            .download_dir()
            .map_err(|_| SAVE_FAILED.to_string()),
    }
}

#[tauri::command]
pub(crate) async fn transfer_cancel(
    state: State<'_, TransferRuntime>,
    transfer_id: Uuid,
) -> Result<(), String> {
    cancel_one(&state.jobs, transfer_id).await
}

fn reveal_saved(path: &Path, show: impl FnOnce(&Path) -> Result<(), ()>) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => show(path).map_err(|_| REVEAL_FAILED.to_string()),
        Ok(_) => Err(REVEAL_FAILED.to_string()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(REVEAL_MOVED.to_string()),
        Err(_) => Err(REVEAL_FAILED.to_string()),
    }
}

#[tauri::command]
pub(crate) async fn transfer_dismiss(
    state: State<'_, TransferRuntime>,
    transfer_id: Option<Uuid>,
) -> Result<(), String> {
    dismiss_records(&state.jobs, transfer_id).await
}

#[tauri::command]
pub(crate) async fn transfer_reveal(
    state: State<'_, TransferRuntime>,
    transfer_id: Uuid,
) -> Result<(), String> {
    let (reply, result) = oneshot::channel();
    state
        .jobs
        .send(Job::Reveal(transfer_id, reply))
        .map_err(|_| REVEAL_FAILED.to_string())?;
    let Some(path) = result.await.map_err(|_| REVEAL_FAILED.to_string())? else {
        return Err(REVEAL_DENIED.to_string());
    };
    tokio::task::spawn_blocking(move || {
        reveal_saved(&path, |saved| {
            tauri_plugin_opener::reveal_item_in_dir(saved).map_err(|_| ())
        })
    })
    .await
    .map_err(|_| REVEAL_FAILED.to_string())?
}

#[tauri::command]
pub(crate) async fn transfer_respond(
    app: tauri::AppHandle,
    state: State<'_, TransferRuntime>,
    transfer_id: Uuid,
    indices: Vec<u32>,
) -> Result<(), String> {
    let (reply, begun) = oneshot::channel();
    state
        .jobs
        .send(Job::Begin(transfer_id, indices, reply))
        .map_err(|_| RESPOND_FAILED.to_string())?;
    let files = begun.await.map_err(|_| RESPOND_FAILED.to_string())??;
    if files.is_empty() {
        return Ok(());
    }
    let prepared = match download_dir(&app) {
        Ok(dir) => {
            let cleanups = Arc::clone(&state.cleanups);
            tokio::task::spawn_blocking(move || {
                receive::prepare(&dir, transfer_id, files, cleanups)
            })
            .await
            .unwrap_or_else(|_| Err(io::Error::other(SAVE_FAILED)))
        }
        Err(_) => Err(io::Error::other(SAVE_FAILED)),
    };
    let (reply, finished) = oneshot::channel();
    state
        .jobs
        .send(Job::Finish(transfer_id, prepared, reply))
        .map_err(|_| RESPOND_FAILED.to_string())?;
    finished.await.map_err(|_| RESPOND_FAILED.to_string())?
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

    #[test]
    fn moved_file() {
        let dir = tempfile::tempdir().unwrap();
        let dst = dir.path().join("空.txt");
        std::fs::write(&dst, []).unwrap();
        assert_eq!(
            super::reveal_saved(&dst, |p| {
                assert_eq!(p, dst.as_path());
                Ok(())
            }),
            Ok(())
        );
        assert_eq!(
            super::reveal_saved(&dst, |_| Err(())).unwrap_err(),
            "无法在文件夹中显示"
        );
        std::fs::rename(&dst, dst.with_extension("moved")).unwrap();
        assert_eq!(
            super::reveal_saved(&dst, |_| unreachable!()).unwrap_err(),
            "文件已被移走或删除"
        );
    }
}
