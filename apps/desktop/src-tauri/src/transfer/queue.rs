use std::future::Future;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use local_first_core::transfer::{Incoming, IncomingItem, ItemKind, TransferEvent};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::receive::Inbox;
use super::records::{
    Direction, OfferedFile, RecordState, TransferRecord, TransferSnapshot, Update,
};
use super::send::Batch;

pub(super) enum Job {
    Start(Batch, oneshot::Sender<Result<Uuid, String>>),
    Incoming(Incoming, u64, std::time::Instant),
    Begin(
        Uuid,
        Vec<u32>,
        oneshot::Sender<Result<Vec<OfferedFile>, String>>,
    ),
    Finish(
        Uuid,
        std::io::Result<Vec<IncomingItem>>,
        oneshot::Sender<Result<(), String>>,
    ),
    Event(TransferEvent),
    Cancel(Uuid, oneshot::Sender<bool>),
    Stop,
}

pub(super) async fn cancel_one(jobs: &UnboundedSender<Job>, id: Uuid) -> Result<(), String> {
    let (reply, result) = oneshot::channel();
    jobs.send(Job::Cancel(id, reply))
        .map_err(|_| "无法取消传输".to_string())?;
    match result.await {
        Ok(true) => Ok(()),
        Ok(false) => Err("该记录无法取消".into()),
        Err(_) => Err("无法取消传输".into()),
    }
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
    Fut: Future<Output = Result<Uuid, String>>,
    C: Future<Output = bool> + Send + 'static,
{
    let mut cancels = tokio::task::JoinSet::new();
    while let Some(job) = rx.recv().await {
        match job {
            Job::Start(batch, reply) => {
                let peer = batch.peer.clone();
                let file_count = u32::try_from(batch.items.len()).unwrap_or(u32::MAX);
                let first_file_name = match batch.items.first().map(|item| &item.kind) {
                    Some(ItemKind::File { name }) => name.clone(),
                    _ => String::new(),
                };
                let total_bytes = batch.items.iter().map(|item| u128::from(item.size)).sum();
                match submit(batch).await {
                    Ok(id) => {
                        let started_at = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|elapsed| elapsed.as_millis() as u64)
                            .unwrap_or(0);
                        let update = {
                            let mut records = snapshot.lock().expect("传输记录锁已损坏");
                            records.records.push(TransferRecord {
                                transfer_id: id,
                                direction: Direction::Send,
                                peer,
                                file_count,
                                first_file_name,
                                accepted_count: None,
                                transferred_bytes: 0,
                                total_bytes,
                                state: RecordState::Connecting,
                                started_at,
                                pending: None,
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
            Job::Begin(id, indices, reply) => {
                let result = inbox.begin(id, &indices, std::time::Instant::now());
                if result.as_ref().is_ok_and(|files| files.is_empty()) {
                    let update = {
                        let mut records = snapshot.lock().expect("传输记录锁已损坏");
                        if let Some(record) = records
                            .records
                            .iter_mut()
                            .find(|record| record.transfer_id == id)
                        {
                            record.pending = None;
                        }
                        records.changed()
                    };
                    publish(update);
                }
                let _ = reply.send(result);
            }
            Job::Finish(id, items, reply) => {
                let result = inbox.finish(id, items, std::time::Instant::now());
                match result {
                    Ok(total_bytes) => {
                        let update = {
                            let mut records = snapshot.lock().expect("传输记录锁已损坏");
                            if let Some(record) = records
                                .records
                                .iter_mut()
                                .find(|record| record.transfer_id == id)
                            {
                                record.pending = None;
                                record.total_bytes = total_bytes;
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
            Job::Event(event) => {
                if let TransferEvent::State { transfer_id, state } = &event
                    && !matches!(state, local_first_core::transfer::TransferState::Waiting)
                {
                    inbox.release(*transfer_id);
                }
                let update = snapshot.lock().expect("传输记录锁已损坏").apply(event);
                if let Some(update) = update {
                    publish(update);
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
    while cancels.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    use super::{Job, cancel_one, drive};
    use crate::transfer::receive::Inbox;
    use crate::transfer::records::{RecordState, TransferSnapshot};
    use crate::transfer::send::Batch;
    use local_first_core::discovery::DeviceInfo;
    use local_first_core::identity::Platform;
    use local_first_core::transfer::{
        CancelReason, ItemKind, OutgoingItem, TransferEvent, TransferSide, TransferState,
    };
    use serde_json::json;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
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

    #[tokio::test]
    async fn early_events() {
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let (reply, result) = oneshot::channel();
        tx.send(Job::Start(batch(), reply)).unwrap();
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
                            TransferState::Sending,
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
        assert_eq!(updates[0]["records"][0]["state"]["kind"], "connecting");
        assert_eq!(updates[1]["records"][0]["state"]["kind"], "waiting");
        assert_eq!(updates[2]["records"][0]["state"]["kind"], "sending");
        assert_eq!(updates[3], json!({"transferId":id,"transferredBytes":"42"}));
        assert_eq!(updates[4]["sequence"], 4);
        assert_eq!(updates[4]["records"][0]["transferredBytes"], "100");
        assert_eq!(updates[4]["records"][0]["state"]["kind"], "completed");
    }

    #[tokio::test]
    async fn failed_enqueue() {
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Mutex::new(TransferSnapshot::default());
        let (reply, result) = oneshot::channel();
        tx.send(Job::Start(batch(), reply)).unwrap();
        let submit_tx = tx.clone();
        let mut updates = Vec::new();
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
                        submit_tx.send(Job::Stop).unwrap();
                        Err("文件太多，请分批发送".into())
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
        assert!(result.await.unwrap().is_err() && updates.is_empty());
        assert_eq!(*snapshot.lock().unwrap(), TransferSnapshot::default());
    }

    async fn register(tx: &mpsc::UnboundedSender<Job>, id: Uuid) -> Result<Uuid, String> {
        let (reply, result) = oneshot::channel();
        tx.send(Job::Start(batch(), reply)).unwrap();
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
                        "该记录无法取消"
                    );
                    assert_eq!(
                        cancel_one(&caller_tx, Uuid::nil()).await.unwrap_err(),
                        "该记录无法取消"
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
                            state: TransferState::Sending,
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
                        "该记录无法取消"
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
        assert_eq!(cancel_one(&tx, a).await.unwrap_err(), "无法取消传输");
    }
}
