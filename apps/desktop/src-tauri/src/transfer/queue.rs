use std::future::Future;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use local_first_core::transfer::{Incoming, IncomingItem, ItemKind, TransferEvent};
use tokio::sync::mpsc::UnboundedReceiver;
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
    Stop,
}

pub(super) async fn drive<Fut>(
    mut rx: UnboundedReceiver<Job>,
    snapshot: &Mutex<TransferSnapshot>,
    submit: impl Fn(Batch) -> Fut,
    mut publish: impl FnMut(Update),
    inbox: &mut Inbox,
    mut attention: impl FnMut(),
) where
    Fut: Future<Output = Result<Uuid, String>>,
{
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
                    Ok((accepted_count, total_bytes)) => {
                        let update = {
                            let mut records = snapshot.lock().expect("传输记录锁已损坏");
                            if let Some(record) = records
                                .records
                                .iter_mut()
                                .find(|record| record.transfer_id == id)
                            {
                                record.pending = None;
                                record.accepted_count = Some(accepted_count);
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
            Job::Stop => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Job, drive};
    use crate::transfer::receive::Inbox;
    use crate::transfer::records::TransferSnapshot;
    use crate::transfer::send::Batch;
    use local_first_core::discovery::DeviceInfo;
    use local_first_core::identity::Platform;
    use local_first_core::transfer::{ItemKind, OutgoingItem, TransferEvent, TransferState};
    use serde_json::json;
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::sync::Mutex;
    use std::time::Duration;
    use tokio::sync::{mpsc, oneshot};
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
        tx.send(Job::Start(offered, reply)).unwrap();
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
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.await.unwrap(), Ok(id));
        assert_eq!(updates.len(), 5);
        assert_eq!(updates[0]["records"].as_array().unwrap().len(), 1);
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
            ),
        )
        .await
        .unwrap();
        assert!(result.await.unwrap().is_err() && updates.is_empty());
        assert_eq!(*snapshot.lock().unwrap(), TransferSnapshot::default());
    }
}
