use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use local_first_core::transfer::{Incoming, IncomingItem, Item, ItemKind};
use uuid::Uuid;

use super::TransferError;
use super::download::{Cleanups, DownloadSink, FirstPath};
use super::records::{OfferedFile, TransferRecord, TransferSnapshot};

pub(super) struct FirstDownload {
    pub(super) name: String,
    pub(super) path: FirstPath,
}

pub(super) type Prepared = (Vec<IncomingItem>, FirstDownload);

const DECIDE_FOR: Duration = Duration::from_secs(60);

struct Slot {
    incoming: Incoming,
    deadline: Instant,
    preparing: Option<u128>,
}

#[derive(Default)]
pub(super) struct Inbox {
    slots: HashMap<Uuid, Slot>,
}

impl Inbox {
    pub(super) fn accept(
        &mut self,
        request: Incoming,
        started_at: u64,
        arrived: Instant,
        snapshot: &mut TransferSnapshot,
    ) -> bool {
        let id = request.offer.transfer_id;
        if snapshot
            .records
            .iter()
            .any(|record| record.transfer_id == id)
            || self.slots.contains_key(&id)
        {
            request.reject();
            return false;
        }
        let Some(record) = TransferRecord::incoming(&request.peer_id, &request.offer, started_at)
        else {
            request.reject();
            return false;
        };
        snapshot.records.push(record);
        self.slots.insert(
            id,
            Slot {
                incoming: request,
                deadline: arrived + DECIDE_FOR,
                preparing: None,
            },
        );
        true
    }

    pub(super) fn release(&mut self, id: Uuid) {
        self.slots.remove(&id);
    }

    pub(super) fn begin(
        &mut self,
        id: Uuid,
        indices: &[u32],
        now: Instant,
    ) -> Result<Vec<OfferedFile>, TransferError> {
        let Some(slot) = self.slots.get_mut(&id) else {
            return Err(TransferError::RequestExpired);
        };
        if now >= slot.deadline || slot.preparing.is_some() {
            return Err(TransferError::RequestExpired);
        }
        let files = select(&slot.incoming.offer.items, indices)?;
        if files.is_empty() {
            let slot = self.slots.remove(&id).expect("答复句柄应仍在");
            if !slot.incoming.reject() {
                return Err(TransferError::RequestExpired);
            }
            return Ok(files);
        }
        slot.preparing = Some(files.iter().map(|file| u128::from(file.size)).sum());
        Ok(files)
    }

    pub(super) fn finish(
        &mut self,
        id: Uuid,
        items: io::Result<Prepared>,
        now: Instant,
    ) -> Result<(u32, u128, FirstDownload), TransferError> {
        let Some(slot) = self.slots.get_mut(&id) else {
            return Err(TransferError::RequestExpired);
        };
        let Some(total_bytes) = slot.preparing else {
            return Err(TransferError::RequestExpired);
        };
        if now >= slot.deadline {
            return Err(TransferError::RequestExpired);
        }
        let (items, first) = match items {
            Ok(prepared) => prepared,
            Err(_) => {
                slot.preparing = None;
                return Err(TransferError::SaveFailed);
            }
        };
        let accepted_count = u32::try_from(items.len()).unwrap_or(u32::MAX);
        let slot = self.slots.remove(&id).expect("答复句柄应仍在");
        if !slot.incoming.accept(items) {
            return Err(TransferError::RequestExpired);
        }
        Ok((accepted_count, total_bytes, first))
    }
}

pub(super) fn select(files: &[Item], indices: &[u32]) -> Result<Vec<OfferedFile>, TransferError> {
    let mut remaining: BTreeMap<u32, &Item> = files.iter().map(|item| (item.index, item)).collect();
    let mut selected = Vec::with_capacity(indices.len());
    for index in indices {
        let Some(item) = remaining.remove(index) else {
            return Err(TransferError::InvalidIndex);
        };
        let ItemKind::File { name } = &item.kind else {
            return Err(TransferError::InvalidIndex);
        };
        selected.push(OfferedFile {
            index: item.index,
            name: name.clone(),
            size: item.size,
        });
    }
    Ok(selected)
}

pub(super) fn prepare(
    dir: &Path,
    id: Uuid,
    files: Vec<OfferedFile>,
    cleanups: Cleanups,
) -> io::Result<Prepared> {
    std::fs::create_dir_all(dir)?;
    let first_index = files.iter().map(|file| file.index).min();
    let first_name = first_index
        .and_then(|index| {
            files
                .iter()
                .find(|file| file.index == index)
                .map(|file| file.name.clone())
        })
        .unwrap_or_default();
    let first_path: FirstPath = Arc::new(OnceLock::new());
    let mut items = Vec::with_capacity(files.len());
    for file in files {
        match DownloadSink::create(dir, id, file.index, &file.name, file.size, cleanups.clone()) {
            Ok(mut sink) => {
                if Some(file.index) == first_index {
                    sink.track_first(Arc::clone(&first_path));
                }
                items.push(IncomingItem {
                    index: file.index,
                    sink: Box::new(sink),
                });
            }
            Err(error) => {
                drop(items);
                return Err(error);
            }
        }
    }
    Ok((
        items,
        FirstDownload {
            name: first_name,
            path: first_path,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::TransferError;
    use super::{Inbox, prepare, select};
    use crate::transfer::download::Cleanups;
    use crate::transfer::queue::{Job, drive};
    use crate::transfer::records::{
        CancelBy, Direction, OfferedFile, RecordState, TransferContent, TransferSnapshot,
    };
    use local_first_core::identity::{DeviceIdentity, Platform};
    use local_first_core::transfer::{
        CancelReason, Failure, Item, ItemKind, ListenConfig, Offer, OutgoingItem, RejectReason,
        TransferEvent, TransferService, TransferSide, TransferState,
    };
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::io::AsyncWriteExt;
    use tokio::sync::{mpsc, oneshot};
    use uuid::Uuid;

    fn verified_offer() -> Offer {
        Offer {
            transfer_id: Uuid::from_u128(9),
            sender_name: "冒名".into(),
            sender_platform: Platform::Windows,
            items: vec![
                Item {
                    index: 7,
                    size: u64::MAX,
                    kind: ItemKind::File {
                        name: "甲.bin".into(),
                    },
                },
                Item {
                    index: 2,
                    size: 1,
                    kind: ItemKind::File { name: "乙".into() },
                },
            ],
        }
    }

    #[test]
    fn selection_is_atomic() {
        let offer = verified_offer();
        let files = &offer.items;
        assert!(select(files, &[]).unwrap().is_empty());
        assert_eq!(select(files, &[2]).unwrap()[0].index, 2);
        assert!(select(files, &[7, 7]).is_err() && select(files, &[0]).is_err());
    }

    struct Pair {
        _sender_dir: tempfile::TempDir,
        _receiver_dir: tempfile::TempDir,
        sender: TransferService,
        receiver: TransferService,
        events: mpsc::UnboundedReceiver<TransferEvent>,
        target: String,
        addr: SocketAddrV4,
    }

    impl Pair {
        async fn start() -> Self {
            let sender_dir = tempfile::tempdir().unwrap();
            let receiver_dir = tempfile::tempdir().unwrap();
            let sender_id = DeviceIdentity::load_or_create(sender_dir.path()).unwrap();
            let receiver_id = DeviceIdentity::load_or_create(receiver_dir.path()).unwrap();
            let (tx, events) = mpsc::unbounded_channel();
            let listen = ListenConfig {
                interface: Ipv4Addr::LOCALHOST,
                port: 0,
            };
            let receiver = TransferService::start(
                &tokio::runtime::Handle::current(),
                &receiver_id,
                listen,
                move |event| {
                    let _ = tx.send(event);
                },
            )
            .unwrap();
            let sender = TransferService::start(
                &tokio::runtime::Handle::current(),
                &sender_id,
                listen,
                |_| {},
            )
            .unwrap();
            let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, receiver.port().get());
            Self {
                _sender_dir: sender_dir,
                _receiver_dir: receiver_dir,
                sender,
                receiver,
                events,
                target: receiver_id.device_id().to_owned(),
                addr,
            }
        }

        async fn offer_zero(&mut self) -> local_first_core::transfer::Incoming {
            self.sender
                .send(
                    &self.target,
                    self.addr,
                    vec![OutgoingItem {
                        kind: ItemKind::File {
                            name: "空.txt".into(),
                        },
                        size: 0,
                        source: Box::new(tokio::io::empty()),
                    }],
                )
                .await
                .unwrap();
            let mut waiting = None;
            loop {
                match self.events.recv().await.unwrap() {
                    TransferEvent::State {
                        transfer_id,
                        state: TransferState::Waiting,
                    } => waiting = Some(transfer_id),
                    TransferEvent::Incoming(request) => {
                        assert_eq!(waiting, Some(request.offer.transfer_id));
                        return request;
                    }
                    _ => {}
                }
            }
        }

        async fn shutdown(self) {
            self.sender.shutdown().await.unwrap();
            self.receiver.shutdown().await.unwrap();
        }
    }

    async fn wait_record(snapshot: &Arc<Mutex<TransferSnapshot>>) -> TransferSnapshot {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            {
                let current = snapshot.lock().unwrap().clone();
                if current.records.len() == 1 {
                    return current;
                }
            }
            assert!(Instant::now() < deadline, "未登记入站记录");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn late_prepare_case(terminal: TransferState, expected: RecordState) {
        let mut pair = Pair::start().await;
        let request = pair.offer_zero().await;
        let id = request.offer.transfer_id;
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Arc::new(Mutex::new(TransferSnapshot::default()));
        let drive_snapshot = Arc::clone(&snapshot);
        let driver = tokio::spawn(async move {
            let mut inbox = Inbox::default();
            drive(
                rx,
                &drive_snapshot,
                |_: crate::transfer::send::Batch| async { unreachable!() },
                |_| {},
                &mut inbox,
                || {},
                |_| std::future::ready(false),
            )
            .await;
        });
        tx.send(Job::Event(TransferEvent::State {
            transfer_id: id,
            state: TransferState::Waiting,
        }))
        .unwrap();
        tx.send(Job::Incoming(request, 1_000, Instant::now()))
            .unwrap();
        wait_record(&snapshot).await;
        let (reply, begun) = oneshot::channel();
        tx.send(Job::Begin(id, vec![0], reply)).unwrap();
        let files = begun.await.unwrap().unwrap();
        let (dup_reply, duplicate) = oneshot::channel();
        tx.send(Job::Begin(id, vec![0], dup_reply)).unwrap();
        let duplicate = duplicate.await.unwrap();
        let prepared = prepare(dir.path(), id, files, Cleanups::default());
        tx.send(Job::Event(TransferEvent::State {
            transfer_id: id,
            state: terminal,
        }))
        .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (finish_reply, late_result) = oneshot::channel();
        tx.send(Job::Finish(id, prepared, finish_reply)).unwrap();
        let late_result = late_result.await.unwrap();
        tx.send(Job::Stop).unwrap();
        driver.await.unwrap();
        let snapshot = snapshot.lock().unwrap().clone();
        assert_eq!(snapshot.records.len(), 1);
        assert!(duplicate.is_err());
        assert_eq!(late_result.unwrap_err(), TransferError::RequestExpired);
        assert!(snapshot.records[0].pending.is_none());
        assert_eq!(snapshot.records[0].state, expected);
        assert!(matches!(
            snapshot.records[0].content,
            TransferContent::Files {
                accepted_count: None,
                ..
            }
        ));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        pair.shutdown().await;
    }

    #[tokio::test]
    async fn late_prepare() {
        late_prepare_case(
            TransferState::Rejected(RejectReason::Timeout),
            RecordState::from_core(
                Direction::Receive,
                TransferState::Rejected(RejectReason::Timeout),
            ),
        )
        .await;
        late_prepare_case(
            TransferState::Failed(Failure::Io(std::io::Error::other("io"))),
            RecordState::from_core(
                Direction::Receive,
                TransferState::Failed(Failure::Io(std::io::Error::other("io"))),
            ),
        )
        .await;
        for reason in [CancelReason::User, CancelReason::Shutdown] {
            late_prepare_case(
                TransferState::Cancelled {
                    by: TransferSide::Sender,
                    reason,
                },
                RecordState::Cancelled {
                    by: CancelBy::Peer,
                    reason,
                },
            )
            .await;
        }
    }

    #[tokio::test]
    async fn accepted_zero() {
        let mut pair = Pair::start().await;
        let request = pair.offer_zero().await;
        let id = request.offer.transfer_id;
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Arc::new(Mutex::new(TransferSnapshot::default()));
        let drive_snapshot = Arc::clone(&snapshot);
        let driver = tokio::spawn(async move {
            let mut inbox = Inbox::default();
            drive(
                rx,
                &drive_snapshot,
                |_: crate::transfer::send::Batch| async { unreachable!() },
                |_| {},
                &mut inbox,
                || {},
                |_| std::future::ready(false),
            )
            .await;
        });
        tx.send(Job::Incoming(request, 1_000, Instant::now()))
            .unwrap();
        wait_record(&snapshot).await;
        let (reply, begun) = oneshot::channel();
        tx.send(Job::Begin(id, vec![0], reply)).unwrap();
        let files = begun.await.unwrap().unwrap();
        let prepared = prepare(dir.path(), id, files, Cleanups::default());
        let (finish_reply, finished) = oneshot::channel();
        tx.send(Job::Finish(id, prepared, finish_reply)).unwrap();
        let result = finished.await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let remain = deadline.saturating_duration_since(Instant::now());
            let event = tokio::time::timeout(remain, pair.events.recv())
                .await
                .expect("接收完成超时")
                .expect("事件通道关闭");
            let same = match &event {
                TransferEvent::State { transfer_id, .. }
                | TransferEvent::Progress { transfer_id, .. } => *transfer_id == id,
                TransferEvent::Incoming(request) => request.offer.transfer_id == id,
                _ => false,
            };
            if !same {
                continue;
            }
            let done = matches!(
                &event,
                TransferEvent::State {
                    transfer_id,
                    state: TransferState::Completed
                } if *transfer_id == id
            );
            tx.send(Job::Event(event)).unwrap();
            if done {
                break;
            }
        }
        let (reveal_reply, revealed) = oneshot::channel();
        tx.send(Job::Reveal(id, reveal_reply)).unwrap();
        let path = revealed.await.unwrap();
        let current = snapshot.lock().unwrap().clone();
        tx.send(Job::Stop).unwrap();
        driver.await.unwrap();
        pair.shutdown().await;
        assert_eq!(result, Ok(()));
        let r = &current.records[0];
        assert!(matches!(
            r.content,
            TransferContent::Files {
                accepted_count: Some(1),
                ..
            }
        ));
        assert_eq!((r.total_bytes, r.pending.is_none()), (0, true));
        assert_eq!(path, Some(dir.path().join("空.txt")));
    }

    #[tokio::test]
    async fn first_published_path() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("_CON.txt"), b"old").unwrap();
        let files = vec![
            OfferedFile {
                index: 2,
                name: "尾.txt".into(),
                size: 0,
            },
            OfferedFile {
                index: 1,
                name: "CON.txt".into(),
                size: 0,
            },
        ];
        let (mut items, first) =
            prepare(dir.path(), Uuid::new_v4(), files, Cleanups::default()).unwrap();
        assert_eq!(first.name, "CON.txt");
        assert!(first.path.get().is_none());
        items.sort_by_key(|i| i.index);
        for item in &mut items {
            item.sink.shutdown().await.unwrap();
            assert_eq!(first.path.get(), Some(&dir.path().join("_CON (1).txt")));
        }
        assert!(dir.path().join("尾.txt").is_file());
    }

    #[tokio::test]
    async fn prepare_failure_retries() {
        let mut pair = Pair::start().await;
        let request = pair.offer_zero().await;
        let id = request.offer.transfer_id;
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("not-a-dir");
        std::fs::write(&blocked, b"x").unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Arc::new(Mutex::new(TransferSnapshot::default()));
        let drive_snapshot = Arc::clone(&snapshot);
        let driver = tokio::spawn(async move {
            let mut inbox = Inbox::default();
            drive(
                rx,
                &drive_snapshot,
                |_: crate::transfer::send::Batch| async { unreachable!() },
                |_| {},
                &mut inbox,
                || {},
                |_| std::future::ready(false),
            )
            .await;
        });
        tx.send(Job::Incoming(request, 1_000, Instant::now()))
            .unwrap();
        wait_record(&snapshot).await;
        let (reply, begun) = oneshot::channel();
        tx.send(Job::Begin(id, vec![0], reply)).unwrap();
        let files = begun.await.unwrap().unwrap();
        let prepared = prepare(&blocked, id, files, Cleanups::default());
        let (finish_reply, finished) = oneshot::channel();
        tx.send(Job::Finish(id, prepared, finish_reply)).unwrap();
        let result = finished.await.unwrap();
        let current = snapshot.lock().unwrap().clone();
        assert_eq!(result.unwrap_err(), TransferError::SaveFailed);
        assert!(current.records[0].pending.is_some());
        assert!(matches!(
            current.records[0].content,
            TransferContent::Files {
                accepted_count: None,
                ..
            }
        ));
        let (reject_reply, rejected) = oneshot::channel();
        tx.send(Job::Begin(id, vec![], reject_reply)).unwrap();
        rejected.await.unwrap().unwrap();
        tx.send(Job::Stop).unwrap();
        driver.await.unwrap();
        pair.shutdown().await;
    }

    #[tokio::test]
    async fn elapsed_before_finish() {
        let mut pair = Pair::start().await;
        let request = pair.offer_zero().await;
        let id = request.offer.transfer_id;
        let dir = tempfile::tempdir().unwrap();
        let mut inbox = Inbox::default();
        let mut snapshot = TransferSnapshot::default();
        let arrived = Instant::now();
        assert!(inbox.accept(request, 1_000, arrived, &mut snapshot));
        let files = inbox.begin(id, &[0], Instant::now()).unwrap();
        let items = prepare(dir.path(), id, files, Cleanups::default());
        let result = inbox.finish(id, items, arrived + Duration::from_secs(60));
        assert!(result.is_err());
        assert_eq!(snapshot.records[0].state, RecordState::Waiting);
        drop(inbox);
        pair.shutdown().await;
    }
}
