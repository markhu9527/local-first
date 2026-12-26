use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use local_first_core::transfer::{Incoming, ItemKind, RejectReason, TransferEvent, TransferState};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::TransferError;
use super::download::FirstPath;
use super::receive::{Inbox, Prepared};
use super::records::{
    Direction, OfferedFile, RecordState, TransferContent, TransferRecord, TransferSnapshot, Update,
};
use super::send::Batch;
use super::text::TextBody;

type TextReply = oneshot::Sender<Result<String, TransferError>>;

pub(super) enum Job {
    Start {
        batch: Batch,
        paths: Option<Vec<PathBuf>>,
        replaces: Option<Uuid>,
        reply: oneshot::Sender<Result<Uuid, TransferError>>,
    },
    RetrySource(Uuid, oneshot::Sender<Option<(String, Vec<PathBuf>)>>),
    Incoming(Incoming, u64, std::time::Instant),
    AcceptText(Uuid, TextReply),
    Begin(
        Uuid,
        Vec<u32>,
        oneshot::Sender<Result<Vec<OfferedFile>, TransferError>>,
    ),
    Finish(
        Uuid,
        std::io::Result<Prepared>,
        oneshot::Sender<Result<(), TransferError>>,
    ),
    Reveal(Uuid, oneshot::Sender<Option<std::path::PathBuf>>),
    Dismiss(Option<Uuid>, oneshot::Sender<Result<(), TransferError>>),
    Event(TransferEvent),
    Cancel(Uuid, oneshot::Sender<bool>),
    Stop,
}

pub(super) async fn accept_text(
    jobs: &UnboundedSender<Job>,
    id: Uuid,
) -> Result<String, TransferError> {
    let (reply, result) = oneshot::channel();
    jobs.send(Job::AcceptText(id, reply))
        .map_err(|_| TransferError::TextInterrupted)?;
    result.await.map_err(|_| TransferError::TextInterrupted)?
}

fn clear_pending(snapshot: &Mutex<TransferSnapshot>, id: Uuid) -> Update {
    let mut records = snapshot.lock().expect("传输记录锁已损坏");
    if let Some(record) = records
        .records
        .iter_mut()
        .find(|record| record.transfer_id == id)
    {
        record.pending = None;
    }
    records.changed()
}

pub(super) async fn cancel_one(jobs: &UnboundedSender<Job>, id: Uuid) -> Result<(), TransferError> {
    let (reply, result) = oneshot::channel();
    jobs.send(Job::Cancel(id, reply))
        .map_err(|_| TransferError::CancelFailed)?;
    match result.await {
        Ok(true) => Ok(()),
        Ok(false) => Err(TransferError::CancelDenied),
        Err(_) => Err(TransferError::CancelFailed),
    }
}

fn outgoing_metadata(batch: &Batch) -> Option<(TransferContent, u128)> {
    let (first, rest) = batch.items.split_first()?;
    let mut total_bytes = u128::from(first.size);
    let content = match &first.kind {
        ItemKind::Text if rest.is_empty() => TransferContent::Text,
        ItemKind::Text => return None,
        ItemKind::File { name } => {
            for item in rest {
                if !matches!(item.kind, ItemKind::File { .. }) {
                    return None;
                }
                total_bytes += u128::from(item.size);
            }
            TransferContent::files(batch.items.len(), name)
        }
    };
    Some((content, total_bytes))
}

pub(super) async fn drive<Fut, C>(
    mut rx: UnboundedReceiver<Job>,
    snapshot: &Mutex<TransferSnapshot>,
    submit: impl Fn(Batch) -> Fut,
    mut publish: impl FnMut(Update),
    inbox: &mut Inbox,
    mut attention: impl FnMut(),
    cancel: impl Fn(Uuid) -> C,
) where
    Fut: Future<Output = Result<Uuid, TransferError>>,
    C: Future<Output = bool> + Send + 'static,
{
    let mut sources = HashMap::<Uuid, Vec<PathBuf>>::new();
    let mut saved = HashMap::<Uuid, FirstPath>::new();
    let mut texts = HashMap::<Uuid, (TextBody, TextReply)>::new();
    let mut cancels = tokio::task::JoinSet::new();
    while let Some(job) = rx.recv().await {
        match job {
            Job::Start {
                batch,
                paths,
                replaces,
                reply,
            } => {
                let Some((content, total_bytes)) = outgoing_metadata(&batch) else {
                    let _ = reply.send(Err(TransferError::StartFailed));
                    continue;
                };
                let paths = paths.filter(|_| matches!(content, TransferContent::Files { .. }));
                if let Some(old) = replaces {
                    let allowed = {
                        let records = snapshot.lock().expect("传输记录锁已损坏");
                        records.records.iter().any(|record| {
                            record.transfer_id == old
                                && record.can_retry()
                                && record.peer.device_id == batch.peer.device_id
                        }) && paths
                            .as_ref()
                            .is_some_and(|paths| sources.get(&old) == Some(paths))
                    };
                    if !allowed {
                        let _ = reply.send(Err(TransferError::RetryDenied));
                        continue;
                    }
                }
                let peer = batch.peer.clone();
                match submit(batch).await {
                    Ok(id) => {
                        if let Some(old) = replaces {
                            sources.remove(&old);
                        }
                        if let Some(paths) = paths {
                            sources.insert(id, paths);
                        }
                        let started_at = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|elapsed| elapsed.as_millis() as u64)
                            .unwrap_or(0);
                        let update = {
                            let mut records = snapshot.lock().expect("传输记录锁已损坏");
                            if let Some(old) = replaces {
                                records.records.retain(|record| record.transfer_id != old);
                            }
                            records.records.push(TransferRecord {
                                transfer_id: id,
                                direction: Direction::Send,
                                peer,
                                content,
                                transferred_bytes: 0,
                                total_bytes,
                                state: RecordState::Connecting,
                                started_at,
                                ended_at: None,
                                pending: None,
                                had_later_send: false,
                            });
                            records.changed()
                        };
                        publish(update);
                        let _ = reply.send(Ok(id));
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Job::RetrySource(id, reply) => {
                let source = {
                    let records = snapshot.lock().expect("传输记录锁已损坏");
                    records.records.iter().find_map(|record| {
                        (record.transfer_id == id && record.can_retry())
                            .then(|| {
                                sources
                                    .get(&id)
                                    .map(|paths| (record.peer.device_id.clone(), paths.clone()))
                            })
                            .flatten()
                    })
                };
                let _ = reply.send(source);
            }
            Job::Incoming(request, started_at, arrived) => {
                let created = {
                    let mut records = snapshot.lock().expect("传输记录锁已损坏");
                    inbox.accept(request, started_at, arrived, &mut records)
                };
                if created {
                    let update = snapshot.lock().expect("传输记录锁已损坏").changed();
                    publish(update);
                    attention();
                }
            }
            Job::AcceptText(id, reply) => match inbox.accept_text(id, std::time::Instant::now()) {
                Ok(body) => {
                    texts.insert(id, (body, reply));
                    publish(clear_pending(snapshot, id));
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            },
            Job::Begin(id, indices, reply) => {
                let result = inbox.begin(id, &indices, std::time::Instant::now());
                if result.as_ref().is_ok_and(|files| files.is_empty()) {
                    publish(clear_pending(snapshot, id));
                }
                let _ = reply.send(result);
            }
            Job::Finish(id, items, reply) => {
                let result = inbox.finish(id, items, std::time::Instant::now());
                match result {
                    Ok((count, total_bytes, first)) => {
                        let update = {
                            let mut records = snapshot.lock().expect("传输记录锁已损坏");
                            if let Some(record) = records
                                .records
                                .iter_mut()
                                .find(|record| record.transfer_id == id)
                                && let TransferContent::Files {
                                    accepted_count,
                                    first_file_name,
                                    ..
                                } = &mut record.content
                            {
                                saved.insert(id, first.path);
                                record.pending = None;
                                *accepted_count = Some(count);
                                record.total_bytes = total_bytes;
                                *first_file_name = first.name;
                            }
                            records.changed()
                        };
                        publish(update);
                        let _ = reply.send(Ok(()));
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Job::Reveal(id, reply) => {
                let path = {
                    let records = snapshot.lock().expect("传输记录锁已损坏");
                    reveal_path(&records, &saved, id)
                };
                let _ = reply.send(path);
            }
            Job::Dismiss(id, reply) => {
                let result = {
                    let mut records = snapshot.lock().expect("传输记录锁已损坏");
                    dismiss(&mut records, &mut sources, &mut saved, id)
                };
                match result {
                    Ok(Some(update)) => {
                        publish(update);
                        let _ = reply.send(Ok(()));
                    }
                    Ok(None) => {
                        let _ = reply.send(Ok(()));
                    }
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Job::Event(event) => {
                let id = match &event {
                    TransferEvent::State { transfer_id, state }
                        if !matches!(state, TransferState::Waiting) =>
                    {
                        inbox.release(*transfer_id);
                        Some(*transfer_id)
                    }
                    _ => None,
                };
                let update = snapshot.lock().expect("传输记录锁已损坏").apply(event);
                let Some(update) = update else { continue };
                let mut delivery = None;
                if let (Some(id), Update::Changed(records)) = (id, &update)
                    && let Some(record) = records
                        .records
                        .iter()
                        .find(|record| record.transfer_id == id)
                    && record.state.is_terminal()
                {
                    if matches!(
                        record.state,
                        RecordState::Completed
                            | RecordState::Rejected {
                                reason: RejectReason::Invalid
                            }
                    ) {
                        sources.remove(&id);
                    }
                    if record.direction == Direction::Receive
                        && record.state != RecordState::Completed
                    {
                        saved.remove(&id);
                    }
                    if let Some((mut body, reply)) = texts.remove(&id) {
                        // 写入端关闭仅代表正文就绪，首个终态决定能否交付。
                        let result = match (&record.state, body.try_recv()) {
                            (RecordState::Completed, Ok(Ok(text))) => Ok(text),
                            (_, Ok(Err(TransferError::InvalidText))) => {
                                Err(TransferError::InvalidText)
                            }
                            _ => Err(TransferError::TextInterrupted),
                        };
                        delivery = Some((reply, result));
                    }
                }
                publish(update);
                if let Some((reply, result)) = delivery {
                    let _ = reply.send(result);
                }
            }
            Job::Cancel(id, reply) => {
                while cancels.try_join_next().is_some() {}
                let allowed = snapshot
                    .lock()
                    .expect("传输记录锁已损坏")
                    .records
                    .iter()
                    .find(|record| record.transfer_id == id)
                    .is_some_and(TransferRecord::can_cancel);
                if !allowed {
                    let _ = reply.send(false);
                    continue;
                }
                let fut = cancel(id);
                cancels.spawn(async move {
                    let ok = fut.await;
                    let _ = reply.send(ok);
                });
            }
            Job::Stop => break,
        }
    }
    drop(rx);
    drop(texts);
    while cancels.join_next().await.is_some() {}
}

fn mark_later_send(snapshot: &mut TransferSnapshot, index: usize) {
    let record = &snapshot.records[index];
    if record.direction != Direction::Send {
        return;
    }
    let started = record.started_at;
    let peer = record.peer.device_id.clone();
    let removed = record.transfer_id;
    for (other_index, other) in snapshot.records.iter_mut().enumerate() {
        if other.transfer_id == removed || other.peer.device_id != peer {
            continue;
        }
        let Some(ended) = other.ended_at else {
            continue;
        };
        if ended < started || (ended == started && other_index < index) {
            other.had_later_send = true;
        }
    }
}

pub(super) fn dismiss(
    snapshot: &mut TransferSnapshot,
    sources: &mut HashMap<Uuid, Vec<PathBuf>>,
    saved: &mut HashMap<Uuid, FirstPath>,
    id: Option<Uuid>,
) -> Result<Option<Update>, TransferError> {
    match id {
        Some(id) => {
            let Some(index) = snapshot
                .records
                .iter()
                .position(|record| record.transfer_id == id)
            else {
                return Err(TransferError::DismissDenied);
            };
            if !snapshot.records[index].state.is_terminal() {
                return Err(TransferError::DismissDenied);
            }
            mark_later_send(snapshot, index);
            snapshot.records.remove(index);
            sources.remove(&id);
            saved.remove(&id);
            Ok(Some(snapshot.changed()))
        }
        None => {
            let removed: Vec<(usize, Uuid, bool)> = snapshot
                .records
                .iter()
                .enumerate()
                .filter(|(_, record)| record.state.is_terminal())
                .map(|(index, record)| {
                    (
                        index,
                        record.transfer_id,
                        record.direction == Direction::Send,
                    )
                })
                .collect();
            if removed.is_empty() {
                return Ok(None);
            }
            for (index, _, is_send) in removed.iter().rev() {
                if *is_send {
                    mark_later_send(snapshot, *index);
                }
            }
            for (_, id, _) in &removed {
                sources.remove(id);
                saved.remove(id);
            }
            snapshot
                .records
                .retain(|record| !record.state.is_terminal());
            Ok(Some(snapshot.changed()))
        }
    }
}

pub(super) async fn dismiss_records(
    jobs: &UnboundedSender<Job>,
    id: Option<Uuid>,
) -> Result<(), TransferError> {
    let (reply, result) = oneshot::channel();
    jobs.send(Job::Dismiss(id, reply))
        .map_err(|_| TransferError::DismissFailed)?;
    result.await.map_err(|_| TransferError::DismissFailed)?
}

pub(super) fn reveal_path(
    snapshot: &TransferSnapshot,
    saved: &HashMap<Uuid, FirstPath>,
    id: Uuid,
) -> Option<std::path::PathBuf> {
    let record = snapshot
        .records
        .iter()
        .find(|record| record.transfer_id == id)?;
    if record.direction != Direction::Receive
        || record.state != RecordState::Completed
        || !matches!(record.content, TransferContent::Files { .. })
    {
        return None;
    }
    saved.get(&id)?.get().cloned()
}

#[cfg(test)]
mod tests {
    use super::TransferError;
    use super::{Job, cancel_one, dismiss, dismiss_records, drive, reveal_path};
    use crate::transfer::download::FirstPath;
    use crate::transfer::receive::Inbox;
    use crate::transfer::records::{
        CancelBy, Direction, FailReason, PendingOffer, RecordState, TransferContent,
        TransferRecord, TransferSnapshot,
    };
    use crate::transfer::send::{Batch, prepare_text};
    use crate::transfer::{retry_source, start_batch, start_paths};
    use local_first_core::discovery::DeviceInfo;
    use local_first_core::identity::Platform;
    use local_first_core::transfer::{
        CancelReason, Failure, ItemKind, OutgoingItem, RejectReason, TransferEvent, TransferSide,
        TransferState,
    };
    use serde_json::json;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::path::PathBuf;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::AsyncReadExt;
    use tokio::sync::{Notify, mpsc, oneshot};
    use uuid::Uuid;

    fn peer() -> DeviceInfo {
        DeviceInfo {
            device_id: "A".repeat(52),
            display_name: "Windows · AAAA".into(),
            platform: Platform::Windows,
        }
    }

    fn batch() -> Batch {
        Batch {
            peer: peer(),
            candidates: vec![SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9)],
            items: vec![OutgoingItem {
                kind: ItemKind::File {
                    name: "样本.bin".into(),
                },
                size: 100,
                source: Box::new(tokio::io::empty()),
            }],
        }
    }

    fn text_batch() -> Batch {
        prepare_text("测试正文".into(), || {
            (
                Some(peer()),
                vec![SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9)],
            )
        })
        .unwrap()
    }

    #[tokio::test]
    async fn early_events() {
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let (reply, result) = oneshot::channel();
        let mut offered = batch();
        offered.items.push(OutgoingItem {
            kind: ItemKind::File {
                name: "大.bin".into(),
            },
            size: 900,
            source: Box::new(tokio::io::empty()),
        });
        offered.items.push(OutgoingItem {
            kind: ItemKind::File {
                name: "空.txt".into(),
            },
            size: 0,
            source: Box::new(tokio::io::empty()),
        });
        tx.send(Job::Start {
            batch: offered,
            paths: Some(Vec::new()),
            replaces: None,
            reply,
        })
        .unwrap();
        let id = Uuid::from_u128(1);
        let mut updates = Vec::new();
        let submit_tx = tx.clone();
        let mut inbox = Inbox::default();
        tokio::time::timeout(
            Duration::from_secs(2),
            drive(
                rx,
                &snapshot,
                |_: Batch| {
                    let submit_tx = submit_tx.clone();
                    let snapshot = &snapshot;
                    async move {
                        assert!(snapshot.try_lock().is_ok());
                        for state in [
                            TransferState::Connecting,
                            TransferState::Waiting,
                            TransferState::Sending {
                                accepted_indices: vec![0, 2],
                                total_bytes: 100,
                            },
                        ] {
                            submit_tx
                                .send(Job::Event(TransferEvent::State {
                                    transfer_id: id,
                                    state,
                                }))
                                .unwrap();
                        }
                        submit_tx
                            .send(Job::Event(TransferEvent::Progress {
                                transfer_id: id,
                                transferred_bytes: 42,
                                total_bytes: 100,
                            }))
                            .unwrap();
                        submit_tx
                            .send(Job::Event(TransferEvent::State {
                                transfer_id: id,
                                state: TransferState::Completed,
                            }))
                            .unwrap();
                        submit_tx.send(Job::Stop).unwrap();
                        Ok(id)
                    }
                },
                |update| {
                    assert!(snapshot.try_lock().is_ok());
                    updates.push(json!(update));
                },
                &mut inbox,
                || {},
                |_| std::future::ready(false),
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.await.unwrap(), Ok(id));
        assert_eq!(updates.len(), 5);
        assert_eq!(updates[0]["records"].as_array().unwrap().len(), 1);
        assert_eq!(updates[0]["records"][0]["kind"], "files");
        assert_eq!(updates[0]["records"][0]["state"]["kind"], "connecting");
        assert_eq!(updates[1]["records"][0]["state"]["kind"], "waiting");
        assert_eq!(updates[1]["records"][0]["acceptedCount"], json!(null));
        assert_eq!(updates[1]["records"][0]["totalBytes"], "1000");
        assert_eq!(updates[2]["records"][0]["state"]["kind"], "sending");
        for i in [2, 4] {
            let r = &updates[i]["records"][0];
            assert_eq!(
                json!([r["fileCount"], r["acceptedCount"], r["totalBytes"]]),
                json!([3, 2, "100"])
            );
        }
        assert!(updates[2]["records"][0].get("endedAt").is_none());
        assert_eq!(updates[3], json!({"transferId":id,"transferredBytes":"42"}));
        assert!(updates[4]["records"][0]["endedAt"].is_u64());
        assert_eq!(updates[4]["sequence"], 4);
        assert_eq!(updates[4]["records"][0]["transferredBytes"], "100");
        assert_eq!(updates[4]["records"][0]["state"]["kind"], "completed");
    }

    #[tokio::test]
    async fn early_events_for_text() {
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let id = Uuid::from_u128(1);
        let mut updates = Vec::new();
        let mut inbox = Inbox::default();
        let submit = |_: Batch| {
            for state in [
                TransferState::Connecting,
                TransferState::Waiting,
                TransferState::Rejected(RejectReason::Declined),
            ] {
                tx.send(Job::Event(TransferEvent::State {
                    transfer_id: id,
                    state,
                }))
                .unwrap();
            }
            std::future::ready(Ok(id))
        };
        let caller = async {
            assert_eq!(start_batch(&tx, text_batch(), None, None).await, Ok(id));
            assert_eq!(retry_source(&tx, id).await, Err(TransferError::RetryDenied));
            tx.send(Job::Stop).unwrap();
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                drive(
                    rx,
                    &snapshot,
                    submit,
                    |update| updates.push(json!(update)),
                    &mut inbox,
                    || {},
                    |_| std::future::ready(false),
                ),
                caller
            );
        })
        .await
        .unwrap();
        assert_eq!(updates.len(), 3);
        for frame in &updates {
            let rows = frame["records"].as_array().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["transferId"], json!(id));
            assert_eq!(rows[0]["kind"], "text");
            assert_eq!(rows[0]["totalBytes"], "12");
            assert!(!frame.to_string().contains("测试正文"));
        }
        assert_eq!(updates[1]["records"][0]["state"]["kind"], "waiting");
        assert_eq!(
            updates[2]["records"][0]["state"],
            json!({"kind": "rejected", "reason": "declined"})
        );
    }

    #[tokio::test]
    async fn failed_enqueue() {
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let mut inbox = Inbox::default();
        let submit = |batch: Batch| {
            assert!(snapshot.try_lock().is_ok());
            assert_eq!(batch.items.len(), 1, "无效清单不应提交给 Core");
            std::future::ready(Err(match batch.items[0].kind {
                ItemKind::Text => TransferError::StartFailed,
                ItemKind::File { .. } => TransferError::TooManyFiles,
            }))
        };
        let caller = async {
            assert_eq!(
                start_batch(&tx, batch(), Some(Vec::new()), None).await,
                Err(TransferError::TooManyFiles)
            );
            assert_eq!(
                start_batch(&tx, text_batch(), None, None).await,
                Err(TransferError::StartFailed)
            );
            let mut empty = batch();
            empty.items.clear();
            let mut mixed = batch();
            mixed.items.extend(text_batch().items);
            let mut multiple = text_batch();
            multiple.items.extend(text_batch().items);
            for invalid in [empty, mixed, multiple] {
                assert_eq!(
                    start_batch(&tx, invalid, None, None).await,
                    Err(TransferError::StartFailed)
                );
            }
            tx.send(Job::Stop).unwrap();
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                drive(
                    rx,
                    &snapshot,
                    submit,
                    |_| panic!("入队失败不应发布记录"),
                    &mut inbox,
                    || {},
                    |_| std::future::ready(false),
                ),
                caller
            );
        })
        .await
        .unwrap();
        assert_eq!(*snapshot.lock().unwrap(), TransferSnapshot::default());
    }

    fn sample_paths(root: &std::path::Path) -> (PathBuf, PathBuf, Vec<PathBuf>) {
        let dir = root.join("私有目录");
        std::fs::create_dir(&dir).unwrap();
        let sample = dir.join("样本.bin");
        let empty = dir.join("空.txt");
        std::fs::write(&sample, b"old").unwrap();
        std::fs::write(&empty, []).unwrap();
        (sample.clone(), empty.clone(), vec![sample, empty])
    }

    #[tokio::test]
    async fn retry_keeps_source_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let (_sample, empty, paths) = sample_paths(dir.path());
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let submits = AtomicUsize::new(0);
        let offline = AtomicBool::new(false);
        let old = Uuid::from_u128(1);
        let lookup = || {
            if offline.load(Ordering::SeqCst) {
                (Some(peer()), vec![])
            } else {
                (
                    Some(peer()),
                    vec![SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9)],
                )
            }
        };
        let mut inbox = Inbox::default();
        let caller = async {
            let started = start_paths(&tx, paths.clone(), None, lookup).await.unwrap();
            assert_eq!(started, old);
            tx.send(Job::Event(TransferEvent::State {
                transfer_id: old,
                state: TransferState::Rejected(RejectReason::Declined),
            }))
            .unwrap();
            // 迟到的完成事件不能清除仍可重发的文件路径。
            tx.send(Job::Event(TransferEvent::State {
                transfer_id: old,
                state: TransferState::Completed,
            }))
            .unwrap();
            assert_eq!(
                retry_source(&tx, old).await.unwrap(),
                (peer().device_id, paths.clone())
            );
            let before = snapshot.lock().unwrap().clone();
            for supplied in [None, Some(paths.clone())] {
                assert_eq!(
                    start_batch(&tx, text_batch(), supplied, Some(old)).await,
                    Err(TransferError::RetryDenied)
                );
                assert_eq!(*snapshot.lock().unwrap(), before);
                assert_eq!(retry_source(&tx, old).await.unwrap().1, paths);
            }
            let expected = [
                TransferError::FileUnreadable {
                    file_name: "空.txt".into(),
                },
                TransferError::FolderUnsupported,
                TransferError::PeerOffline,
                TransferError::TooManyFiles,
                TransferError::StartFailed,
            ];
            for i in 0..5 {
                match i {
                    0 => std::fs::rename(&empty, empty.with_extension("bak")).unwrap(),
                    1 => {
                        let _ = std::fs::remove_file(empty.with_extension("bak"));
                        std::fs::create_dir(&empty).unwrap();
                    }
                    2 => {
                        std::fs::remove_dir(&empty).unwrap();
                        std::fs::write(&empty, []).unwrap();
                        offline.store(true, Ordering::SeqCst);
                    }
                    3 => offline.store(false, Ordering::SeqCst),
                    _ => {}
                }
                let source = retry_source(&tx, old).await.unwrap();
                let result = start_paths(&tx, source.1, Some(old), lookup).await;
                assert_eq!(result.unwrap_err(), expected[i]);
                assert_eq!(submits.load(Ordering::SeqCst), [0, 0, 0, 1, 2][i]);
                assert_eq!(*snapshot.lock().unwrap(), before);
                assert_eq!(
                    retry_source(&tx, old).await.unwrap(),
                    (peer().device_id, paths.clone())
                );
                assert!(!serde_json::to_string(&before).unwrap().contains("私有目录"));
            }
            tx.send(Job::Stop).unwrap();
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                drive(
                    rx,
                    &snapshot,
                    |_: Batch| {
                        let snapshot = &snapshot;
                        let submits = &submits;
                        async move {
                            assert!(snapshot.try_lock().is_ok());
                            let n = submits.load(Ordering::SeqCst);
                            if n == 0 && snapshot.lock().unwrap().records.is_empty() {
                                Ok(old)
                            } else {
                                let retry = submits.fetch_add(1, Ordering::SeqCst);
                                if retry == 0 {
                                    Err(TransferError::TooManyFiles)
                                } else {
                                    Err(TransferError::StartFailed)
                                }
                            }
                        }
                    },
                    |update| {
                        assert!(snapshot.try_lock().is_ok());
                        let _ = json!(update);
                    },
                    &mut inbox,
                    || {},
                    |_| std::future::ready(false),
                ),
                caller
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn retry_replaces_once() {
        let dir = tempfile::tempdir().unwrap();
        let (sample, _empty, paths) = sample_paths(dir.path());
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let submits = AtomicUsize::new(0);
        let port = AtomicU16::new(9);
        let collecting = AtomicBool::new(false);
        let old = Uuid::from_u128(1);
        let new = Uuid::from_u128(2);
        let lookup = || {
            (
                Some(peer()),
                vec![SocketAddrV4::new(
                    Ipv4Addr::LOCALHOST,
                    port.load(Ordering::SeqCst),
                )],
            )
        };
        let mut inbox = Inbox::default();
        let updates = Mutex::new(Vec::<serde_json::Value>::new());
        let caller = async {
            let started = start_paths(&tx, paths.clone(), None, lookup).await.unwrap();
            assert_eq!(started, old);
            tx.send(Job::Event(TransferEvent::State {
                transfer_id: old,
                state: TransferState::Rejected(RejectReason::Declined),
            }))
            .unwrap();
            retry_source(&tx, old).await.unwrap();
            let other = TransferRecord {
                transfer_id: Uuid::from_u128(9),
                direction: Direction::Receive,
                peer: peer(),
                content: TransferContent::files(1, "其他.bin"),
                transferred_bytes: 0,
                total_bytes: 1,
                state: crate::transfer::records::RecordState::Rejected {
                    reason: RejectReason::Declined,
                },
                started_at: 2,
                ended_at: Some(2),
                pending: None,
                had_later_send: false,
            };
            snapshot.lock().unwrap().records.push(other.clone());
            let before = snapshot.lock().unwrap().clone();
            let first_source = retry_source(&tx, old).await.unwrap();
            let second_source = retry_source(&tx, old).await.unwrap();
            std::fs::write(&sample, b"fresh!").unwrap();
            port.store(10, Ordering::SeqCst);
            collecting.store(true, Ordering::SeqCst);
            let first = start_paths(&tx, first_source.1, Some(old), lookup).await;
            let second = start_paths(&tx, second_source.1, Some(old), lookup).await;
            let new_id = first.unwrap();
            assert_ne!(new_id, old);
            assert_eq!(second.unwrap_err(), TransferError::RetryDenied);
            assert_eq!(submits.load(Ordering::SeqCst), 1);
            let published = updates.lock().unwrap().clone();
            let frame = &published[0];
            assert_eq!(frame["sequence"], before.sequence + 1);
            assert_eq!(frame["records"].as_array().unwrap().len(), 2);
            assert_eq!(frame["records"][0], json!(other));
            let r = &frame["records"][1];
            assert_eq!(r["transferId"], json!(new));
            assert_eq!(r["state"]["kind"], "connecting");
            assert_eq!(r["transferredBytes"], "0");
            assert_eq!(r["totalBytes"], "6");
            assert!(r["acceptedCount"].is_null() && r.get("pending").is_none());
            assert_eq!(published[1]["records"][1]["state"]["kind"], "waiting");
            assert_eq!(published.len(), 2);
            assert!(
                !serde_json::to_string(&published)
                    .unwrap()
                    .contains("私有目录")
            );
            assert!(retry_source(&tx, old).await.is_err());
            assert!(retry_source(&tx, new).await.is_err());
            tx.send(Job::Event(TransferEvent::State {
                transfer_id: new,
                state: TransferState::Failed(Failure::PeerStorage),
            }))
            .unwrap();
            assert_eq!(retry_source(&tx, new).await.unwrap().1, paths);
            tx.send(Job::Stop).unwrap();
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                drive(
                    rx,
                    &snapshot,
                    |mut batch: Batch| {
                        let snapshot = &snapshot;
                        let submits = &submits;
                        let tx = tx.clone();
                        async move {
                            assert!(snapshot.try_lock().is_ok());
                            if snapshot.lock().unwrap().records.is_empty() {
                                return Ok(old);
                            }
                            submits.fetch_add(1, Ordering::SeqCst);
                            assert_eq!((batch.candidates[0].port(), batch.items[0].size), (10, 6));
                            let mut bytes = Vec::new();
                            batch.items[0].source.read_to_end(&mut bytes).await.unwrap();
                            assert_eq!(bytes.as_slice(), b"fresh!");
                            tx.send(Job::Event(TransferEvent::State {
                                transfer_id: new,
                                state: TransferState::Waiting,
                            }))
                            .unwrap();
                            tx.send(Job::Event(TransferEvent::State {
                                transfer_id: old,
                                state: TransferState::Completed,
                            }))
                            .unwrap();
                            tx.send(Job::Event(TransferEvent::Progress {
                                transfer_id: old,
                                transferred_bytes: 3,
                                total_bytes: 3,
                            }))
                            .unwrap();
                            Ok(new)
                        }
                    },
                    |update| {
                        assert!(snapshot.try_lock().is_ok());
                        if collecting.load(Ordering::SeqCst) {
                            updates.lock().unwrap().push(json!(update));
                        }
                    },
                    &mut inbox,
                    || {},
                    |_| std::future::ready(false),
                ),
                caller
            );
        })
        .await
        .unwrap();
    }

    async fn register(tx: &mpsc::UnboundedSender<Job>, id: Uuid) -> Result<Uuid, TransferError> {
        let (reply, result) = oneshot::channel();
        tx.send(Job::Start {
            batch: batch(),
            paths: Some(Vec::new()),
            replaces: None,
            reply,
        })
        .unwrap();
        let got = result.await.unwrap()?;
        assert_eq!(got, id);
        Ok(got)
    }

    #[tokio::test]
    async fn cancel_does_not_block_events() {
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let a = Uuid::from_u128(1);
        let b = Uuid::from_u128(2);
        let next = Mutex::new([a, b].into_iter());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let published = Arc::new(Mutex::new(Vec::new()));
        let mut inbox = Inbox::default();
        let caller_tx = tx.clone();
        let cancel_calls = Arc::clone(&calls);
        let cancel_entered = Arc::clone(&entered);
        let cancel_release = Arc::clone(&release);
        let publish_out = Arc::clone(&published);
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                drive(
                    rx,
                    &snapshot,
                    |_: Batch| {
                        let id = next.lock().unwrap().next().unwrap();
                        async move { Ok(id) }
                    },
                    |update| {
                        assert!(snapshot.try_lock().is_ok());
                        publish_out.lock().unwrap().push(json!(update));
                    },
                    &mut inbox,
                    || {},
                    |id| {
                        assert!(snapshot.try_lock().is_ok());
                        cancel_calls.lock().unwrap().push(id);
                        let entered = Arc::clone(&cancel_entered);
                        let release = Arc::clone(&cancel_release);
                        async move {
                            if id == a {
                                entered.notify_one();
                                release.notified().await;
                            }
                            true
                        }
                    },
                ),
                async {
                    register(&caller_tx, a).await.unwrap();
                    register(&caller_tx, b).await.unwrap();
                    let first = tokio::spawn({
                        let tx = caller_tx.clone();
                        async move { cancel_one(&tx, a).await }
                    });
                    entered.notified().await;
                    let second = tokio::spawn({
                        let tx = caller_tx.clone();
                        async move { cancel_one(&tx, b).await }
                    });
                    assert_eq!(second.await.unwrap(), Ok(()));
                    caller_tx
                        .send(Job::Event(TransferEvent::State {
                            transfer_id: a,
                            state: TransferState::Cancelled {
                                by: TransferSide::Sender,
                                reason: CancelReason::User,
                            },
                        }))
                        .unwrap();
                    loop {
                        if published.lock().unwrap().len() == 3 {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                    assert_eq!(
                        cancel_one(&caller_tx, a).await.unwrap_err(),
                        TransferError::CancelDenied
                    );
                    assert_eq!(
                        cancel_one(&caller_tx, Uuid::nil()).await.unwrap_err(),
                        TransferError::CancelDenied
                    );
                    assert_eq!(*calls.lock().unwrap(), [a, b]);
                    let published = published.lock().unwrap().clone();
                    assert_eq!(published.len(), 3);
                    assert_eq!(published[2]["sequence"], 3);
                    assert_eq!(
                        published[2]["records"][0]["state"],
                        json!({"kind":"cancelled","by":"local","reason":"user"})
                    );
                    release.notify_one();
                    assert_eq!(first.await.unwrap(), Ok(()));
                    caller_tx.send(Job::Stop).unwrap();
                }
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cancel_loses_to_completion() {
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let a = Uuid::from_u128(1);
        let mut inbox = Inbox::default();
        let caller_tx = tx.clone();
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                drive(
                    rx,
                    &snapshot,
                    |_: Batch| async move { Ok(a) },
                    |_| {},
                    &mut inbox,
                    || {},
                    |_| async { false },
                ),
                async {
                    register(&caller_tx, a).await.unwrap();
                    caller_tx
                        .send(Job::Event(TransferEvent::State {
                            transfer_id: a,
                            state: TransferState::Sending {
                                accepted_indices: vec![0],
                                total_bytes: 100,
                            },
                        }))
                        .unwrap();
                    loop {
                        if snapshot.lock().unwrap().records[0].state == RecordState::Sending {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                    let before = snapshot.lock().unwrap().clone();
                    assert_eq!(
                        cancel_one(&caller_tx, a).await.unwrap_err(),
                        TransferError::CancelDenied
                    );
                    assert_eq!(*snapshot.lock().unwrap(), before);
                    caller_tx
                        .send(Job::Event(TransferEvent::State {
                            transfer_id: a,
                            state: TransferState::Completed,
                        }))
                        .unwrap();
                    loop {
                        if snapshot.lock().unwrap().records[0].state == RecordState::Completed {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                    let ended = snapshot.lock().unwrap().clone();
                    assert_eq!(ended.records[0].state, RecordState::Completed);
                    assert_eq!(ended.sequence, before.sequence + 1);
                    caller_tx.send(Job::Stop).unwrap();
                }
            );
        })
        .await
        .unwrap();
        assert_eq!(
            cancel_one(&tx, a).await.unwrap_err(),
            TransferError::CancelFailed
        );
    }

    fn sample_record(id: Uuid, direction: Direction, state: RecordState) -> TransferRecord {
        TransferRecord {
            transfer_id: id,
            direction,
            peer: peer(),
            content: TransferContent::Files {
                file_count: 1,
                first_file_name: "空.txt".into(),
                accepted_count: Some(1),
            },
            transferred_bytes: 0,
            total_bytes: 0,
            state,
            started_at: 1,
            ended_at: Some(2),
            pending: None,
            had_later_send: false,
        }
    }

    fn sample_text_record(id: Uuid, direction: Direction, state: RecordState) -> TransferRecord {
        TransferRecord {
            content: TransferContent::Text,
            total_bytes: 12,
            ..sample_record(id, direction, state)
        }
    }

    #[test]
    fn text_record_shape() {
        let record = TransferRecord {
            started_at: 1_000,
            ended_at: None,
            pending: Some(PendingOffer {
                files: None,
                expires_at: 61_000,
            }),
            ..sample_text_record(Uuid::from_u128(1), Direction::Receive, RecordState::Waiting)
        };
        let j = json!(record);
        assert_eq!(j["kind"], "text");
        assert_eq!(j["state"]["kind"], "waiting");
        assert_eq!(j["totalBytes"], "12");
        assert_eq!(j["pending"], json!({"expiresAt": 61000}));
        assert!(
            ["fileCount", "firstFileName", "acceptedCount", "text"]
                .iter()
                .all(|k| j.get(*k).is_none())
        );
    }

    #[test]
    fn text_send_cannot_retry() {
        let mut record =
            sample_text_record(Uuid::from_u128(1), Direction::Send, RecordState::Waiting);
        assert!(record.can_cancel());
        for state in [
            RecordState::Failed {
                reason: FailReason::Io,
            },
            RecordState::Rejected {
                reason: RejectReason::Declined,
            },
            RecordState::Cancelled {
                by: CancelBy::Local,
                reason: CancelReason::User,
            },
        ] {
            record.state = state;
            assert!(!record.can_retry());
        }
    }

    #[test]
    fn reveal_requires_completion() {
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("私有目录");
        std::fs::create_dir(&private).unwrap();
        let dst = private.join("空.txt");
        std::fs::write(&dst, []).unwrap();
        let slot: FirstPath = std::sync::Arc::new(OnceLock::new());
        slot.set(dst.clone()).unwrap();

        let sent = Uuid::from_u128(2);
        let receiving = Uuid::from_u128(3);
        let failed = Uuid::from_u128(4);
        let completed = Uuid::from_u128(5);
        let text = Uuid::from_u128(6);
        let unknown = Uuid::from_u128(9);
        let snapshot = TransferSnapshot {
            sequence: 0,
            records: vec![
                sample_record(sent, Direction::Send, RecordState::Completed),
                sample_record(receiving, Direction::Receive, RecordState::Receiving),
                sample_record(
                    failed,
                    Direction::Receive,
                    RecordState::Failed {
                        reason: FailReason::Storage,
                    },
                ),
                sample_record(completed, Direction::Receive, RecordState::Completed),
                sample_text_record(text, Direction::Receive, RecordState::Completed),
            ],
        };
        let mut saved = std::collections::HashMap::new();
        saved.insert(sent, slot.clone());
        saved.insert(receiving, slot.clone());
        saved.insert(failed, slot.clone());
        saved.insert(text, slot.clone());
        saved.insert(completed, slot);

        let unknown = reveal_path(&snapshot, &saved, unknown);
        let sent = reveal_path(&snapshot, &saved, sent);
        let receiving = reveal_path(&snapshot, &saved, receiving);
        let failed = reveal_path(&snapshot, &saved, failed);
        let completed = reveal_path(&snapshot, &saved, completed);
        assert_eq!([unknown, sent, receiving, failed], [None, None, None, None]);
        assert_eq!(completed, Some(dst.clone()));
        assert_eq!(reveal_path(&snapshot, &saved, text), None);
        assert!(
            !serde_json::to_string(&snapshot)
                .unwrap()
                .contains("私有目录")
        );
    }

    #[test]
    fn dismiss_only_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path().join("私有目录");
        std::fs::create_dir(&private).unwrap();
        let dst = private.join("空.txt");
        std::fs::write(&dst, []).unwrap();
        let slot: FirstPath = std::sync::Arc::new(OnceLock::new());
        slot.set(dst.clone()).unwrap();

        let waiting_id = Uuid::from_u128(1);
        let live = Uuid::from_u128(2);
        let old = Uuid::from_u128(3);
        let got = Uuid::from_u128(4);
        let rejected = Uuid::from_u128(5);
        let cancelled = Uuid::from_u128(6);
        let unknown = Uuid::from_u128(9);
        let waiting = sample_record(waiting_id, Direction::Receive, RecordState::Waiting);
        let mut sending = sample_record(live, Direction::Send, RecordState::Sending);
        sending.transferred_bytes = 100;
        sending.total_bytes = 100;
        sending.ended_at = None;
        let mut snapshot = TransferSnapshot {
            sequence: 7,
            records: vec![
                waiting.clone(),
                sending.clone(),
                sample_record(
                    old,
                    Direction::Send,
                    RecordState::Failed {
                        reason: FailReason::Io,
                    },
                ),
                sample_record(got, Direction::Receive, RecordState::Completed),
                sample_record(
                    rejected,
                    Direction::Receive,
                    RecordState::Rejected {
                        reason: RejectReason::Declined,
                    },
                ),
                sample_record(
                    cancelled,
                    Direction::Send,
                    RecordState::Cancelled {
                        by: crate::transfer::records::CancelBy::Local,
                        reason: CancelReason::User,
                    },
                ),
            ],
        };
        let mut sources = std::collections::HashMap::new();
        sources.insert(live, vec![dst.clone()]);
        sources.insert(old, vec![dst.clone()]);
        let mut saved = std::collections::HashMap::new();
        saved.insert(got, slot);

        let denied = [
            dismiss(&mut snapshot, &mut sources, &mut saved, Some(unknown)).unwrap_err(),
            dismiss(&mut snapshot, &mut sources, &mut saved, Some(waiting_id)).unwrap_err(),
            dismiss(&mut snapshot, &mut sources, &mut saved, Some(live)).unwrap_err(),
        ];
        assert_eq!(denied, [const { TransferError::DismissDenied }; 3]);

        let first = dismiss(&mut snapshot, &mut sources, &mut saved, Some(old))
            .unwrap()
            .unwrap();
        let seq_after_one = snapshot.sequence;
        let second = dismiss(&mut snapshot, &mut sources, &mut saved, None)
            .unwrap()
            .unwrap();
        let seq_after_all = snapshot.sequence;
        let third = dismiss(&mut snapshot, &mut sources, &mut saved, None).unwrap();
        let sequences = [7, seq_after_one, seq_after_all, snapshot.sequence];
        let changed = [
            matches!(first, crate::transfer::records::Update::Changed(_)),
            matches!(second, crate::transfer::records::Update::Changed(_)),
            third.is_some(),
        ];
        assert_eq!(denied, [const { TransferError::DismissDenied }; 3]);
        assert_eq!(sequences, [7, 8, 9, 9]);
        assert_eq!(changed, [true, true, false]);
        if let crate::transfer::records::Update::Changed(frame) = &second {
            assert_eq!(frame.records, snapshot.records);
        }
        assert!(!sources.contains_key(&old) && sources.contains_key(&live));
        assert!(saved.is_empty() && dst.is_file());
        assert_eq!(snapshot.records, vec![waiting, sending]);
    }

    #[tokio::test]
    async fn dismiss_during_retry() {
        let dir = tempfile::tempdir().unwrap();
        let (_sample, _empty, paths) = sample_paths(dir.path());
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let submits = AtomicUsize::new(0);
        let old = Uuid::from_u128(1);
        let lookup = || {
            (
                Some(peer()),
                vec![SocketAddrV4::new(Ipv4Addr::LOCALHOST, 9)],
            )
        };
        let mut inbox = Inbox::default();
        let frames = Mutex::new(Vec::<serde_json::Value>::new());
        let caller = async {
            let started = start_paths(&tx, paths.clone(), None, lookup).await.unwrap();
            assert_eq!(started, old);
            tx.send(Job::Event(TransferEvent::State {
                transfer_id: old,
                state: TransferState::Rejected(RejectReason::Declined),
            }))
            .unwrap();
            let source = retry_source(&tx, old).await.unwrap();
            frames.lock().unwrap().clear();
            dismiss_records(&tx, Some(old)).await.unwrap();
            submits.store(0, Ordering::SeqCst);
            let late = start_paths(&tx, source.1, Some(old), lookup).await;
            tx.send(Job::Event(TransferEvent::Progress {
                transfer_id: old,
                transferred_bytes: 3,
                total_bytes: 3,
            }))
            .unwrap();
            tx.send(Job::Event(TransferEvent::State {
                transfer_id: old,
                state: TransferState::Completed,
            }))
            .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert_eq!(late.unwrap_err(), TransferError::RetryDenied);
            assert!(retry_source(&tx, old).await.is_err());
            let extra_submits = submits.load(Ordering::SeqCst);
            assert_eq!(extra_submits, 0);
            let frames_after_lookup = frames.lock().unwrap().clone();
            assert_eq!(frames_after_lookup.len(), 1);
            assert!(
                frames_after_lookup[0]["records"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            tx.send(Job::Stop).unwrap();
        };
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                drive(
                    rx,
                    &snapshot,
                    |_: Batch| {
                        submits.fetch_add(1, Ordering::SeqCst);
                        async move { Ok(old) }
                    },
                    |update| {
                        frames.lock().unwrap().push(json!(update));
                    },
                    &mut inbox,
                    || {},
                    |_| std::future::ready(false),
                ),
                caller
            );
        })
        .await
        .unwrap();

        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let new = Uuid::from_u128(2);
        let next = Mutex::new([old, new].into_iter());
        let mut inbox = Inbox::default();
        let caller_tx = tx.clone();
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                drive(
                    rx,
                    &snapshot,
                    |_: Batch| {
                        let id = next.lock().unwrap().next().unwrap();
                        async move { Ok(id) }
                    },
                    |_| {},
                    &mut inbox,
                    || {},
                    |_| std::future::ready(false),
                ),
                async {
                    start_paths(&caller_tx, paths.clone(), None, lookup)
                        .await
                        .unwrap();
                    caller_tx
                        .send(Job::Event(TransferEvent::State {
                            transfer_id: old,
                            state: TransferState::Rejected(RejectReason::Declined),
                        }))
                        .unwrap();
                    let source = retry_source(&caller_tx, old).await.unwrap();
                    let replaced = start_paths(&caller_tx, source.1, Some(old), lookup)
                        .await
                        .unwrap();
                    assert_eq!(replaced, new);
                    let delete_replaced = dismiss_records(&caller_tx, Some(old)).await;
                    let remaining_id = snapshot.lock().unwrap().records[0].transfer_id;
                    assert_eq!(delete_replaced.unwrap_err(), TransferError::DismissDenied);
                    assert_eq!(remaining_id, new);
                    caller_tx.send(Job::Stop).unwrap();
                }
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn dismissed_send_keeps_errors_cleared() {
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let ids = [
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            Uuid::from_u128(3),
            Uuid::from_u128(4),
        ];
        let next = Mutex::new(ids.into_iter());
        let mut inbox = Inbox::default();
        let caller_tx = tx.clone();
        tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(
                drive(
                    rx,
                    &snapshot,
                    |_: Batch| {
                        let id = next.lock().unwrap().next().unwrap();
                        async move { Ok(id) }
                    },
                    |_| {},
                    &mut inbox,
                    || {},
                    |_| std::future::ready(false),
                ),
                async {
                    for id in ids {
                        register(&caller_tx, id).await.unwrap();
                    }
                    caller_tx
                        .send(Job::Event(TransferEvent::State {
                            transfer_id: ids[0],
                            state: TransferState::Failed(Failure::Io(std::io::Error::other("io"))),
                        }))
                        .unwrap();
                    caller_tx
                        .send(Job::Event(TransferEvent::State {
                            transfer_id: ids[1],
                            state: TransferState::Completed,
                        }))
                        .unwrap();
                    caller_tx
                        .send(Job::Event(TransferEvent::State {
                            transfer_id: ids[2],
                            state: TransferState::Failed(Failure::Io(std::io::Error::other("io"))),
                        }))
                        .unwrap();
                    loop {
                        let ready = {
                            let records = snapshot.lock().unwrap();
                            records.records.len() == 4
                                && records.records[..3]
                                    .iter()
                                    .all(|record| record.state.is_terminal())
                        };
                        if ready {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                    caller_tx
                        .send(Job::Event(TransferEvent::State {
                            transfer_id: ids[3],
                            state: TransferState::Failed(Failure::Io(std::io::Error::other("io"))),
                        }))
                        .unwrap();
                    loop {
                        if snapshot.lock().unwrap().records[3].state.is_terminal() {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                    {
                        let mut records = snapshot.lock().unwrap();
                        records.records[0].ended_at = Some(10);
                        records.records[1].started_at = 20;
                        records.records[1].ended_at = Some(30);
                        records.records[2].peer.device_id = "B".repeat(52);
                        records.records[2].ended_at = Some(10);
                        records.records[3].started_at = 40;
                        records.records[3].ended_at = Some(50);
                    }
                    dismiss_records(&caller_tx, Some(ids[1])).await.unwrap();
                    let current = snapshot.lock().unwrap().clone();
                    let flags: Vec<bool> = current
                        .records
                        .iter()
                        .map(|record| {
                            json!(record)
                                .get("hadLaterSend")
                                .and_then(|value| value.as_bool())
                                .unwrap_or(false)
                        })
                        .collect();
                    assert_eq!(flags, [true, false, false]);
                    caller_tx.send(Job::Stop).unwrap();
                }
            );
        })
        .await
        .unwrap();
    }
}
