use std::path::PathBuf;
use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, DragDropEvent, Manager, State, Window, WindowEvent};
use uuid::Uuid;

use super::TransferError;
use super::TransferRuntime;
use crate::discovery::DiscoveryState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Enter,
    Over,
    Drop,
    Leave,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Detail {
    phase: Phase,
    x: f64,
    y: f64,
    file_count: usize,
    has_folder: bool,
    drop_id: Option<u64>,
}

#[derive(Default)]
struct Session {
    ticket: u64,
    pending: Option<(u64, Phase)>,
    entered: bool,
    checking: bool,
    at: (f64, f64),
    last_over: Option<(f64, f64)>,
    pending_over: Option<(f64, f64)>,
    file_count: usize,
    enter_has_folder: bool,
    has_folder: bool,
    staged: Option<(u64, Vec<PathBuf>)>,
}

impl Session {
    fn begin(&mut self, phase: Phase, at: (f64, f64)) -> u64 {
        self.ticket += 1;
        self.staged = None;
        self.pending = Some((self.ticket, phase));
        self.checking = true;
        self.pending_over = None;
        self.at = at;
        if phase == Phase::Enter {
            self.entered = true;
            self.enter_has_folder = false;
            self.has_folder = false;
            self.file_count = 0;
            self.last_over = None;
        }
        self.ticket
    }

    fn finish(&mut self, ticket: u64, paths: Vec<PathBuf>, has_folder: bool) -> Option<Detail> {
        let (current, phase) = self.pending?;
        if current != ticket {
            return None;
        }
        self.pending = None;
        self.checking = false;
        match phase {
            Phase::Enter => {
                if let Some(at) = self.pending_over.take() {
                    self.at = at;
                }
                self.file_count = paths.len();
                self.enter_has_folder = has_folder;
                self.has_folder = has_folder;
                self.last_over = Some(self.at);
                Some(self.detail(Phase::Enter, None))
            }
            Phase::Drop => {
                self.pending_over = None;
                self.file_count = paths.len();
                self.has_folder = self.enter_has_folder || has_folder;
                if !self.has_folder && !paths.is_empty() {
                    self.staged = Some((ticket, paths));
                }
                Some(self.detail(Phase::Drop, Some(ticket)))
            }
            Phase::Over | Phase::Leave => None,
        }
    }

    fn over(&mut self, at: (f64, f64)) -> Option<Detail> {
        if !self.entered {
            return None;
        }
        if self.checking {
            self.pending_over = Some(at);
            return None;
        }
        if self.last_over == Some(at) {
            return None;
        }
        self.at = at;
        self.last_over = Some(at);
        Some(self.detail(Phase::Over, None))
    }

    fn leave(&mut self) -> Detail {
        self.ticket += 1;
        self.pending = None;
        self.checking = false;
        self.pending_over = None;
        self.staged = None;
        self.entered = false;
        self.detail(Phase::Leave, None)
    }

    fn take(&mut self, drop_id: u64) -> Result<Vec<PathBuf>, TransferError> {
        match &self.staged {
            Some((id, _)) if *id == drop_id => Ok(self.staged.take().unwrap().1),
            _ => Err(TransferError::StaleDrop),
        }
    }

    fn detail(&self, phase: Phase, drop_id: Option<u64>) -> Detail {
        Detail {
            phase,
            x: self.at.0,
            y: self.at.1,
            file_count: self.file_count,
            has_folder: self.has_folder,
            drop_id,
        }
    }
}

fn css(position: tauri::PhysicalPosition<f64>, scale: f64) -> Option<(f64, f64)> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    Some((position.x / scale, position.y / scale))
}

fn contains_folder(paths: &[PathBuf]) -> bool {
    paths.iter().any(|path| path.is_dir())
}

#[derive(Default)]
pub(crate) struct DragState(Mutex<Session>);

fn emit(app: &AppHandle, detail: &Detail) {
    crate::page_events::dispatch(app, "file-drag", detail);
}

fn treat_as_leave(window: &Window) {
    let detail = window
        .app_handle()
        .state::<DragState>()
        .0
        .lock()
        .expect("拖放状态锁已损坏")
        .leave();
    emit(window.app_handle(), &detail);
}

fn start_paths(
    window: &Window,
    phase: Phase,
    paths: Vec<PathBuf>,
    position: tauri::PhysicalPosition<f64>,
) {
    if paths.is_empty() {
        treat_as_leave(window);
        return;
    }
    let Some(at) = window
        .scale_factor()
        .ok()
        .and_then(|scale| css(position, scale))
    else {
        treat_as_leave(window);
        return;
    };
    let ticket = window
        .app_handle()
        .state::<DragState>()
        .0
        .lock()
        .expect("拖放状态锁已损坏")
        .begin(phase, at);
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let has_folder = contains_folder(&paths);
        let finish_app = app.clone();
        let _ = app.run_on_main_thread(move || {
            let detail = finish_app
                .state::<DragState>()
                .0
                .lock()
                .expect("拖放状态锁已损坏")
                .finish(ticket, paths, has_folder);
            if let Some(detail) = detail {
                emit(&finish_app, &detail);
            }
        });
    });
}

pub(crate) fn on_window_event(window: &Window, event: &WindowEvent) {
    if window.label() != "main" {
        return;
    }
    let WindowEvent::DragDrop(drag) = event else {
        return;
    };
    match drag {
        DragDropEvent::Enter { paths, position } => {
            start_paths(window, Phase::Enter, paths.clone(), *position);
        }
        DragDropEvent::Drop { paths, position } => {
            start_paths(window, Phase::Drop, paths.clone(), *position);
        }
        DragDropEvent::Over { position } => {
            let Some(at) = window
                .scale_factor()
                .ok()
                .and_then(|scale| css(*position, scale))
            else {
                return;
            };
            let detail = window
                .app_handle()
                .state::<DragState>()
                .0
                .lock()
                .expect("拖放状态锁已损坏")
                .over(at);
            if let Some(detail) = detail {
                emit(window.app_handle(), &detail);
            }
        }
        DragDropEvent::Leave => treat_as_leave(window),
        _ => {}
    }
}

#[tauri::command]
pub(crate) async fn transfer_send_drop(
    drag: State<'_, DragState>,
    state: State<'_, TransferRuntime>,
    discovery: State<'_, DiscoveryState>,
    drop_id: u64,
    device_id: String,
) -> Result<Uuid, TransferError> {
    let paths = drag.0.lock().expect("拖放状态锁已损坏").take(drop_id)?;
    state.send_paths(&discovery, &device_id, paths).await
}

#[cfg(test)]
mod tests {
    use super::TransferError;
    use super::{Detail, Phase, Session, contains_folder, css};
    use serde_json::json;
    use std::path::PathBuf;
    use tauri::PhysicalPosition;

    fn fixture() -> (tempfile::TempDir, Vec<PathBuf>, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let sample = dir.path().join("样本.bin");
        let empty = dir.path().join("空.txt");
        let folder = dir.path().join("folder");
        std::fs::write(&sample, b"sample").unwrap();
        std::fs::write(&empty, []).unwrap();
        std::fs::create_dir(&folder).unwrap();
        (dir, vec![sample, empty], folder)
    }

    fn put(s: &mut Session, phase: Phase, paths: Vec<PathBuf>) -> Detail {
        let ticket = s.begin(phase, (80.5, 41.0));
        s.finish(ticket, paths.clone(), contains_folder(&paths))
            .unwrap()
    }

    #[test]
    fn css_and_phases() {
        let (_dir, paths, _folder) = fixture();
        assert_eq!(
            css(PhysicalPosition::new(101., 50.), 1.25),
            Some((80.8, 40.))
        );
        assert_eq!(
            css(PhysicalPosition::new(120.75, 61.5), 1.5),
            Some((80.5, 41.))
        );
        assert_eq!(css(PhysicalPosition::new(1., 1.), 0.), None);
        let mut s = Session::default();
        let enter = put(&mut s, Phase::Enter, paths.clone());
        assert_eq!(
            json!(enter),
            json!({"phase":"enter","x":80.5,"y":41.0,"fileCount":2,"hasFolder":false,"dropId":null})
        );
        assert!(s.over((80.5, 41.)).is_none());
        let over = s.over((81., 41.)).unwrap();
        assert_eq!(
            json!(over),
            json!({"phase":"over","x":81.0,"y":41.0,"fileCount":2,"hasFolder":false,"dropId":null})
        );
        assert!(s.over((81., 41.)).is_none());
        assert_eq!(
            json!(s.leave()),
            json!({"phase":"leave","x":81.0,"y":41.0,"fileCount":2,"hasFolder":false,"dropId":null})
        );
        assert!(s.over((82., 41.)).is_none());
    }

    #[test]
    fn mixed_folder() {
        let (_dir, paths, folder) = fixture();
        let mut s = Session::default();
        let mixed = vec![paths[0].clone(), folder];
        assert!(put(&mut s, Phase::Enter, mixed.clone()).has_folder);
        assert!(s.over((82., 41.)).unwrap().has_folder);
        let dropped = put(&mut s, Phase::Drop, mixed.clone());
        assert!(dropped.has_folder && s.take(dropped.drop_id.unwrap()).is_err());
        put(&mut s, Phase::Enter, mixed);
        let changed = put(&mut s, Phase::Drop, paths);
        assert!(changed.has_folder && s.take(changed.drop_id.unwrap()).is_err());
    }

    #[test]
    fn latest_drop_once() {
        let (_dir, paths, _folder) = fixture();
        let mut s = Session::default();
        let stale = TransferError::StaleDrop;
        let one = vec![paths[1].clone()];
        assert_eq!(s.take(1).unwrap_err(), stale);
        put(&mut s, Phase::Enter, paths.clone());
        assert!(s.take(1).is_err());
        let first = put(&mut s, Phase::Drop, paths.clone()).drop_id.unwrap();
        let next = put(&mut s, Phase::Drop, one.clone());
        let id = next.drop_id.unwrap();
        assert!(id > first);
        assert_eq!(
            json!(next),
            json!({"phase":"drop","x":80.5,"y":41.0,"fileCount":1,"hasFolder":false,"dropId":id})
        );
        assert_eq!(s.take(first).unwrap_err(), stale);
        assert_eq!(s.take(id).unwrap(), one);
        assert_eq!(s.take(id).unwrap_err(), stale);
    }

    #[test]
    fn late_check() {
        let (_dir, paths, _folder) = fixture();
        let mut s = Session::default();
        let one = vec![paths[1].clone()];
        let old = put(&mut s, Phase::Drop, paths.clone()).drop_id.unwrap();
        let t = s.begin(Phase::Enter, (10., 20.));
        assert!(s.take(old).is_err() && s.over((20., 30.)).is_none());
        s.leave();
        assert!(s.finish(t, paths.clone(), false).is_none());
        let t = s.begin(Phase::Drop, (1., 2.));
        let id = put(&mut s, Phase::Drop, one.clone()).drop_id.unwrap();
        assert!(s.finish(t, paths.clone(), false).is_none());
        assert_eq!(s.take(id).unwrap(), one);
    }

    #[test]
    fn drop_rechecks_paths() {
        let (_dir, paths, folder) = fixture();
        let mut s = Session::default();
        let one = vec![paths[1].clone()];
        put(&mut s, Phase::Enter, one.clone());
        let id = put(&mut s, Phase::Drop, paths.clone()).drop_id.unwrap();
        assert_eq!(s.take(id).unwrap(), paths);
        put(&mut s, Phase::Enter, one);
        let changed = put(&mut s, Phase::Drop, vec![paths[0].clone(), folder]);
        assert!(changed.has_folder && s.take(changed.drop_id.unwrap()).is_err());
    }
}
