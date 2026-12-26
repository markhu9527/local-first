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
use super::text::{self, TextBody};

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

    fn undecided(&mut self, id: Uuid, now: Instant) -> Result<&mut Slot, TransferError> {
        let Some(slot) = self.slots.get_mut(&id) else {
            return Err(TransferError::RequestExpired);
        };
        if now >= slot.deadline || slot.preparing.is_some() {
            return Err(TransferError::RequestExpired);
        }
        Ok(slot)
    }

    pub(super) fn accept_text(
        &mut self,
        id: Uuid,
        now: Instant,
    ) -> Result<TextBody, TransferError> {
        let slot = self.undecided(id, now)?;
        let (item, body) = text::target(&slot.incoming.offer.items)?;
        let slot = self.slots.remove(&id).expect("答复句柄应仍在");
        if !slot.incoming.accept(vec![item]) {
            return Err(TransferError::RequestExpired);
        }
        Ok(body)
    }

    pub(super) fn begin(
        &mut self,
        id: Uuid,
        indices: &[u32],
        now: Instant,
    ) -> Result<Vec<OfferedFile>, TransferError> {
        let slot = self.undecided(id, now)?;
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
    use crate::transfer::queue::{Job, accept_text, cancel_one, drive};
    use crate::transfer::records::{
        CancelBy, Direction, OfferedFile, RecordState, TransferContent, TransferSnapshot, Update,
    };
    use local_first_core::identity::{DeviceIdentity, Platform};
    use local_first_core::transfer::{
        CancelReason, Failure, Incoming, Item, ItemKind, ListenConfig, Offer, OutgoingItem,
        RejectReason, TransferEvent, TransferService, TransferSide, TransferState,
    };
    use std::net::{Ipv4Addr, SocketAddrV4};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::io::AsyncWriteExt;
    use tokio::sync::{mpsc, oneshot};
    use uuid::Uuid;

    async fn bounded<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(2), future)
            .await
            .expect("等待传输事件或答复超时")
    }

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
        receiver: Arc<TransferService>,
        events: mpsc::UnboundedReceiver<TransferEvent>,
        sender_events: mpsc::UnboundedReceiver<TransferEvent>,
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
            let (sender_tx, sender_events) = mpsc::unbounded_channel();
            let sender = TransferService::start(
                &tokio::runtime::Handle::current(),
                &sender_id,
                listen,
                move |event| {
                    let _ = sender_tx.send(event);
                },
            )
            .unwrap();
            let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, receiver.port().get());
            Self {
                _sender_dir: sender_dir,
                _receiver_dir: receiver_dir,
                sender,
                receiver: Arc::new(receiver),
                events,
                sender_events,
                target: receiver_id.device_id().to_owned(),
                addr,
            }
        }

        async fn offer_zero(&mut self) -> Incoming {
            self.offer(vec![OutgoingItem {
                kind: ItemKind::File {
                    name: "空.txt".into(),
                },
                size: 0,
                source: Box::new(tokio::io::empty()),
            }])
            .await
        }

        async fn offer_text(&mut self, bytes: Vec<u8>) -> Incoming {
            self.offer(vec![OutgoingItem {
                kind: ItemKind::Text,
                size: bytes.len() as u64,
                source: Box::new(std::io::Cursor::new(bytes)),
            }])
            .await
        }

        async fn offer(&mut self, items: Vec<OutgoingItem>) -> Incoming {
            let id = bounded(self.sender.send(&self.target, self.addr, items))
                .await
                .unwrap();
            let mut waiting = None;
            loop {
                match bounded(self.events.recv()).await.unwrap() {
                    TransferEvent::State {
                        transfer_id,
                        state: TransferState::Waiting,
                    } => waiting = Some(transfer_id),
                    TransferEvent::Incoming(request) => {
                        assert_eq!(waiting, Some(id));
                        assert_eq!(request.offer.transfer_id, id);
                        return request;
                    }
                    _ => {}
                }
            }
        }

        async fn sender_terminal(&mut self, id: Uuid) -> TransferState {
            loop {
                if let TransferEvent::State { transfer_id, state } =
                    bounded(self.sender_events.recv()).await.unwrap()
                    && transfer_id == id
                    && !matches!(
                        state,
                        TransferState::Connecting
                            | TransferState::Waiting
                            | TransferState::Sending { .. }
                    )
                {
                    return state;
                }
            }
        }

        async fn shutdown(self) {
            bounded(self.sender.shutdown()).await.unwrap();
            bounded(Arc::into_inner(self.receiver).unwrap().shutdown())
                .await
                .unwrap();
        }
    }

    struct Queue {
        tx: mpsc::UnboundedSender<Job>,
        snapshot: Arc<Mutex<TransferSnapshot>>,
        updates: mpsc::UnboundedReceiver<Update>,
        driver: tokio::task::JoinHandle<()>,
    }

    impl Queue {
        fn start(pair: &Pair) -> Self {
            let (tx, rx) = mpsc::unbounded_channel();
            let (publish, updates) = mpsc::unbounded_channel();
            let snapshot = Arc::new(Mutex::new(TransferSnapshot::default()));
            let drive_snapshot = Arc::clone(&snapshot);
            let service = Arc::clone(&pair.receiver);
            let driver = tokio::spawn(async move {
                drive(
                    rx,
                    &drive_snapshot,
                    |_| async { unreachable!() },
                    |update| {
                        let _ = publish.send(update);
                    },
                    &mut Inbox::default(),
                    || {},
                    move |id| {
                        let service = Arc::clone(&service);
                        async move { service.cancel(id).await }
                    },
                )
                .await;
            });
            Self {
                tx,
                snapshot,
                updates,
                driver,
            }
        }

        fn incoming(&self, request: Incoming) -> Uuid {
            let id = request.offer.transfer_id;
            self.tx
                .send(Job::Incoming(request, 1_000, Instant::now()))
                .unwrap();
            id
        }

        fn accept(&self, id: Uuid) -> oneshot::Receiver<Result<String, TransferError>> {
            let (reply, result) = oneshot::channel();
            self.tx.send(Job::AcceptText(id, reply)).unwrap();
            result
        }

        async fn begin(
            &self,
            id: Uuid,
            indices: Vec<u32>,
        ) -> Result<Vec<OfferedFile>, TransferError> {
            let (reply, result) = oneshot::channel();
            self.tx.send(Job::Begin(id, indices, reply)).unwrap();
            bounded(result).await.unwrap()
        }

        async fn finish(
            &self,
            id: Uuid,
            items: std::io::Result<super::Prepared>,
        ) -> Result<(), TransferError> {
            let (reply, result) = oneshot::channel();
            self.tx.send(Job::Finish(id, items, reply)).unwrap();
            bounded(result).await.unwrap()
        }

        fn state(&self, transfer_id: Uuid, state: TransferState) {
            self.tx
                .send(Job::Event(TransferEvent::State { transfer_id, state }))
                .unwrap();
        }

        // 暂扣 Core 终态，先把接收中与进度事件送进真实队列。
        async fn hold_terminal(&self, pair: &mut Pair, id: Uuid) -> TransferState {
            loop {
                let event = bounded(pair.events.recv()).await.unwrap();
                match event {
                    TransferEvent::State { transfer_id, state } => {
                        assert_eq!(transfer_id, id);
                        if !matches!(state, TransferState::Receiving) {
                            return state;
                        }
                        self.state(id, state);
                    }
                    TransferEvent::Progress { transfer_id, .. } => {
                        assert_eq!(transfer_id, id);
                        self.tx.send(Job::Event(event)).unwrap();
                    }
                    _ => panic!("意外的收件事件"),
                }
            }
        }

        async fn stop(self) {
            self.tx.send(Job::Stop).unwrap();
            bounded(self.driver).await.unwrap();
        }
    }

    #[tokio::test]
    async fn text_accept_checks_type_id_deadline_and_single_use() {
        let mut pair = Pair::start().await;
        let mut inbox = Inbox::default();
        let mut snapshot = TransferSnapshot::default();
        let arrived = Instant::now();
        let deadline = arrived + Duration::from_secs(60);
        let file = pair.offer_zero().await;
        let file_id = file.offer.transfer_id;
        assert!(inbox.accept(file, 1_000, arrived, &mut snapshot));
        assert_eq!(
            inbox.accept_text(file_id, arrived).unwrap_err(),
            TransferError::InvalidText
        );
        assert_eq!(inbox.begin(file_id, &[0], arrived).unwrap().len(), 1);
        assert_eq!(
            inbox.accept_text(file_id, arrived).unwrap_err(),
            TransferError::RequestExpired
        );

        let expired = pair.offer_text(vec![1]).await;
        let expired_id = expired.offer.transfer_id;
        assert!(inbox.accept(expired, 1_000, arrived, &mut snapshot));
        assert_eq!(
            inbox.accept_text(expired_id, deadline).unwrap_err(),
            TransferError::RequestExpired
        );
        assert_eq!(
            inbox.begin(expired_id, &[], deadline),
            Err(TransferError::RequestExpired)
        );

        let valid = pair.offer_text(b"abc".to_vec()).await;
        let id = valid.offer.transfer_id;
        assert!(inbox.accept(valid, 1_000, arrived, &mut snapshot));
        let mut duplicate = pair.offer_text(b"def".to_vec()).await;
        let other_id = duplicate.offer.transfer_id;
        Arc::get_mut(&mut duplicate.offer).unwrap().transfer_id = id;
        assert!(!inbox.accept(duplicate, 2_000, arrived, &mut snapshot));
        assert!(matches!(
            pair.sender_terminal(other_id).await,
            TransferState::Rejected(RejectReason::Declined)
        ));
        assert_eq!(
            inbox.accept_text(other_id, arrived).unwrap_err(),
            TransferError::RequestExpired
        );
        let body = inbox
            .accept_text(id, deadline - Duration::from_millis(1))
            .unwrap();
        assert_eq!(
            inbox
                .accept_text(id, deadline - Duration::from_millis(1))
                .unwrap_err(),
            TransferError::RequestExpired
        );
        assert_eq!(bounded(body).await.unwrap().unwrap(), "abc");
        drop(inbox);
        pair.shutdown().await;
    }

    #[tokio::test]
    async fn text_decline_and_legacy_rejection() {
        let mut pair = Pair::start().await;
        let queue = Queue::start(&pair);
        let id = queue.incoming(pair.offer_text(vec![1]).await);
        assert_eq!(
            queue.begin(id, vec![0]).await,
            Err(TransferError::InvalidIndex)
        );
        assert!(queue.snapshot.lock().unwrap().records[0].pending.is_some());
        assert!(queue.begin(id, vec![]).await.unwrap().is_empty());
        assert!(queue.snapshot.lock().unwrap().records[0].pending.is_none());
        assert_eq!(
            queue.begin(id, vec![]).await,
            Err(TransferError::RequestExpired)
        );
        queue.state(id, queue.hold_terminal(&mut pair, id).await);
        queue.stop().await;
        assert!(matches!(
            pair.sender_terminal(id).await,
            TransferState::Rejected(RejectReason::Declined)
        ));

        let legacy = pair.offer_text(vec![2]).await;
        let id = legacy.offer.transfer_id;
        assert!(legacy.reject());
        assert!(matches!(
            pair.sender_terminal(id).await,
            TransferState::Rejected(RejectReason::Declined)
        ));
        pair.shutdown().await;
    }

    #[tokio::test]
    async fn invalid_manifests_are_declined_as_a_whole() {
        let mut pair = Pair::start().await;
        let mut inbox = Inbox::default();
        let mut snapshot = TransferSnapshot::default();
        let text = |size| OutgoingItem {
            kind: ItemKind::Text,
            size,
            source: Box::new(tokio::io::empty()),
        };
        let file = OutgoingItem {
            kind: ItemKind::File {
                name: "file".into(),
            },
            size: 0,
            source: Box::new(tokio::io::empty()),
        };
        for items in [
            vec![],
            vec![text(0)],
            vec![text(1), text(1)],
            vec![text(1), file],
        ] {
            let request = pair.offer(items).await;
            let id = request.offer.transfer_id;
            assert!(!inbox.accept(request, 1_000, Instant::now(), &mut snapshot));
            assert!(snapshot.records.is_empty());
            assert!(matches!(
                pair.sender_terminal(id).await,
                TransferState::Rejected(RejectReason::Declined)
            ));
        }
        pair.shutdown().await;
    }

    #[tokio::test]
    async fn split_utf8_interleaved_deliveries() {
        let mut pair = Pair::start().await;
        let mut queue = Queue::start(&pair);
        let expected = " ".repeat(65_535) + "🙂\r\n";
        let first = queue.incoming(pair.offer_text(expected.as_bytes().to_vec()).await);
        let mut first_result = queue.accept(first);
        for pending in [true, false] {
            let Some(Update::Changed(snapshot)) = bounded(queue.updates.recv()).await else {
                panic!("待确认状态未发布");
            };
            assert_eq!(snapshot.records[0].pending.is_some(), pending);
            assert_eq!(snapshot.records[0].state, RecordState::Waiting);
        }
        let completed = queue.hold_terminal(&mut pair, first).await;
        assert!(matches!(completed, TransferState::Completed));
        assert_eq!(
            bounded(accept_text(&queue.tx, first)).await,
            Err(TransferError::RequestExpired)
        );
        assert!(matches!(
            first_result.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(
            queue.snapshot.lock().unwrap().records[0].state,
            RecordState::Receiving
        );

        let second = queue.incoming(pair.offer_text(b"second".to_vec()).await);
        let (second_result, _) = tokio::join!(bounded(accept_text(&queue.tx, second)), async {
            queue.state(second, queue.hold_terminal(&mut pair, second).await);
        });
        assert_eq!(second_result.unwrap(), "second");
        assert!(matches!(
            first_result.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        queue.state(first, completed);
        assert!(bounded(first_result).await.unwrap().unwrap() == expected);
        queue.state(first, TransferState::Completed);
        assert_eq!(
            bounded(accept_text(&queue.tx, first)).await,
            Err(TransferError::RequestExpired)
        );
        let snapshot = queue.snapshot.lock().unwrap().clone();
        assert!(
            snapshot
                .records
                .iter()
                .all(|r| r.state == RecordState::Completed && r.pending.is_none())
        );
        assert!(!serde_json::to_string(&snapshot).unwrap().contains("second"));
        queue.stop().await;
        pair.shutdown().await;
    }

    #[tokio::test]
    async fn terminal_wins() {
        let mut pair = Pair::start().await;
        let queue = Queue::start(&pair);
        for terminal in [
            TransferState::Cancelled {
                by: TransferSide::Sender,
                reason: CancelReason::User,
            },
            TransferState::Failed(Failure::Io(std::io::Error::other("io"))),
            TransferState::Rejected(RejectReason::Declined),
        ] {
            let id = queue.incoming(pair.offer_text(b"ready".to_vec()).await);
            let mut result = queue.accept(id);
            assert!(matches!(
                queue.hold_terminal(&mut pair, id).await,
                TransferState::Completed
            ));
            assert!(matches!(
                result.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));
            queue.state(id, terminal);
            assert_eq!(
                bounded(result).await.unwrap(),
                Err(TransferError::TextInterrupted)
            );
            queue.state(id, TransferState::Completed);
        }
        let snapshot = Arc::clone(&queue.snapshot);
        queue.stop().await;
        assert!(
            snapshot
                .lock()
                .unwrap()
                .records
                .iter()
                .all(|r| r.state.is_terminal() && r.state != RecordState::Completed)
        );
        pair.shutdown().await;
    }

    #[tokio::test]
    async fn invalid_no_receipt() {
        let mut pair = Pair::start().await;
        let queue = Queue::start(&pair);
        let id = queue.incoming(pair.offer_text(vec![0xff]).await);
        let result = queue.accept(id);
        let failed = queue.hold_terminal(&mut pair, id).await;
        assert!(matches!(failed, TransferState::Failed(Failure::Storage(_))));
        queue.state(id, failed);
        assert_eq!(
            bounded(result).await.unwrap(),
            Err(TransferError::InvalidText)
        );
        let sender_state = pair.sender_terminal(id).await;
        assert!(matches!(
            sender_state,
            TransferState::Failed(Failure::PeerStorage)
        ));
        queue.stop().await;
        pair.shutdown().await;
    }

    #[tokio::test]
    async fn stop_and_channel_close_discard_ready_text() {
        for stop in [true, false] {
            let mut pair = Pair::start().await;
            let queue = Queue::start(&pair);
            let mut results = Vec::new();
            for byte in [1, 2] {
                let id = queue.incoming(pair.offer_text(vec![byte]).await);
                results.push(queue.accept(id));
                assert!(matches!(
                    queue.hold_terminal(&mut pair, id).await,
                    TransferState::Completed
                ));
            }
            if stop {
                queue.stop().await;
            } else {
                drop(queue.tx);
                bounded(queue.driver).await.unwrap();
            }
            for result in results {
                assert!(bounded(result).await.is_err());
            }
            pair.shutdown().await;
        }
    }

    #[tokio::test]
    async fn command_interrupted_if_queue_closes_before_or_after_submission() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let id = Uuid::new_v4();
        let (pending, _) = tokio::join!(bounded(accept_text(&tx, id)), async {
            drop(bounded(rx.recv()).await.unwrap());
        });
        assert_eq!(pending, Err(TransferError::TextInterrupted));
        drop(rx);
        assert_eq!(
            bounded(accept_text(&tx, id)).await,
            Err(TransferError::TextInterrupted)
        );
    }

    #[tokio::test]
    async fn cancel_during_text_receive_or_complete_without_body() {
        for cancel in [true, false] {
            let mut pair = Pair::start().await;
            let queue = Queue::start(&pair);
            // 仅给出第一帧，第二帧保持阻塞，确保真正执行到接收中。
            let (mut writer, source) = tokio::io::duplex(65_536);
            bounded(writer.write_all(&vec![b'a'; 65_536]))
                .await
                .unwrap();
            let id = queue.incoming(
                pair.offer(vec![OutgoingItem {
                    kind: ItemKind::Text,
                    size: 65_537,
                    source: Box::new(source),
                }])
                .await,
            );
            let result = queue.accept(id);
            for _ in 0..2 {
                let event = bounded(pair.events.recv()).await.unwrap();
                queue.tx.send(Job::Event(event)).unwrap();
            }
            assert_eq!(
                bounded(accept_text(&queue.tx, id)).await,
                Err(TransferError::RequestExpired)
            );
            assert_eq!(
                queue.snapshot.lock().unwrap().records[0].transferred_bytes,
                65_536
            );
            if cancel {
                bounded(cancel_one(&queue.tx, id)).await.unwrap();
                let terminal = queue.hold_terminal(&mut pair, id).await;
                assert!(matches!(
                    terminal,
                    TransferState::Cancelled {
                        by: TransferSide::Receiver,
                        ..
                    }
                ));
                queue.state(id, terminal);
            } else {
                queue.state(id, TransferState::Completed);
            }
            assert_eq!(
                bounded(result).await.unwrap(),
                Err(TransferError::TextInterrupted)
            );
            queue.stop().await;
            pair.shutdown().await;
        }
    }

    async fn late_prepare_case(terminal: TransferState, expected: RecordState) {
        let mut pair = Pair::start().await;
        let request = pair.offer_zero().await;
        let id = request.offer.transfer_id;
        let dir = tempfile::tempdir().unwrap();
        let queue = Queue::start(&pair);
        queue.state(id, TransferState::Waiting);
        queue.incoming(request);
        let files = queue.begin(id, vec![0]).await.unwrap();
        let duplicate = queue.begin(id, vec![0]).await;
        let prepared = prepare(dir.path(), id, files, Cleanups::default());
        queue.state(id, terminal);
        let late_result = queue.finish(id, prepared).await;
        let snapshot = queue.snapshot.lock().unwrap().clone();
        queue.stop().await;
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
        let queue = Queue::start(&pair);
        let id = queue.incoming(pair.offer_zero().await);
        let dir = tempfile::tempdir().unwrap();
        let files = queue.begin(id, vec![0]).await.unwrap();
        let prepared = prepare(dir.path(), id, files, Cleanups::default());
        queue.finish(id, prepared).await.unwrap();
        let terminal = queue.hold_terminal(&mut pair, id).await;
        assert!(matches!(terminal, TransferState::Completed));
        queue.state(id, terminal);
        // 迟到的失败事件不能清除已经发布的文件路径。
        queue.state(id, TransferState::Failed(Failure::Protocol));
        let (reveal_reply, revealed) = oneshot::channel();
        queue.tx.send(Job::Reveal(id, reveal_reply)).unwrap();
        let path = bounded(revealed).await.unwrap();
        let current = queue.snapshot.lock().unwrap().clone();
        queue.stop().await;
        pair.shutdown().await;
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
        let queue = Queue::start(&pair);
        queue.incoming(request);
        let files = queue.begin(id, vec![0]).await.unwrap();
        let prepared = prepare(&blocked, id, files, Cleanups::default());
        let result = queue.finish(id, prepared).await;
        let current = queue.snapshot.lock().unwrap().clone();
        assert_eq!(result.unwrap_err(), TransferError::SaveFailed);
        assert!(current.records[0].pending.is_some());
        assert!(matches!(
            current.records[0].content,
            TransferContent::Files {
                accepted_count: None,
                ..
            }
        ));
        // 下载目录不可用时仍能接收文本，等待文本终态也不阻塞文件答复。
        let text_id = queue.incoming(pair.offer_text(b"ok".to_vec()).await);
        let text = queue.accept(text_id);
        let completed = queue.hold_terminal(&mut pair, text_id).await;
        queue.begin(id, vec![]).await.unwrap();
        queue.state(id, queue.hold_terminal(&mut pair, id).await);
        queue.state(text_id, completed);
        assert_eq!(bounded(text).await.unwrap().unwrap(), "ok");
        assert_eq!(
            queue.snapshot.lock().unwrap().records[0].state,
            RecordState::Rejected {
                reason: RejectReason::Declined
            }
        );
        queue.stop().await;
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
