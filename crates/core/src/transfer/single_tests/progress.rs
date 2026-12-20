use super::{
    IncomingItem, ItemKind, OutgoingItem, TransferService, TransferState, TransferState::*, addr,
    identity, source,
};
use crate::transfer::request_tests::LOOPBACK;
use crate::transfer::{CancelReason, Failure, Incoming, RejectReason, TransferEvent, TransferSide};
use std::time::{Duration, Instant as WallClock};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::yield_now;
use tokio::time::{Instant, advance, pause, resume, timeout};
use uuid::Uuid;

const BLOCK: usize = 65_536;
const LIMIT: Duration = Duration::from_secs(5);

struct History {
    events: mpsc::UnboundedReceiver<(Instant, TransferEvent)>,
    states: Vec<(Instant, TransferState)>,
    progress: Vec<(Instant, u128, u128)>,
}

impl History {
    fn service(identity: &crate::identity::DeviceIdentity) -> (TransferService, Self) {
        let (tx, events) = mpsc::unbounded_channel();
        let service =
            TransferService::start(&Handle::current(), identity, LOOPBACK, move |event| {
                tx.send((Instant::now(), event)).unwrap();
            })
            .unwrap();
        (
            service,
            Self {
                events,
                states: Vec::new(),
                progress: Vec::new(),
            },
        )
    }

    fn push(&mut self, id: Uuid, (at, event): (Instant, TransferEvent)) {
        match event {
            TransferEvent::State { transfer_id, state } => {
                assert_eq!(transfer_id, id);
                assert!(!self.has_terminal(), "重复终态或状态出现在终态之后");
                self.states.push((at, state));
            }
            TransferEvent::Progress {
                transfer_id,
                transferred_bytes,
                total_bytes,
            } => {
                assert_eq!(transfer_id, id);
                assert!(matches!(
                    self.states.last(),
                    Some((_, Sending { .. } | Receiving))
                ));
                self.progress.push((at, transferred_bytes, total_bytes));
            }
            TransferEvent::Incoming(req) => panic!("意外收到入站请求 {req:?}"),
        }
    }

    async fn next(&mut self, id: Uuid) {
        let event = self.events.recv().await.unwrap();
        self.push(id, event);
    }

    fn has_terminal(&self) -> bool {
        matches!(
            self.states.last(),
            Some((_, Completed | Rejected(_) | Failed(_) | Cancelled { .. }))
        )
    }

    async fn finish(&mut self, id: Uuid) {
        while !self.has_terminal() {
            self.next(id).await;
        }
    }

    fn drain(&mut self, id: Uuid) {
        while let Ok(event) = self.events.try_recv() {
            self.push(id, event);
        }
    }

    fn quiet(&mut self) {
        assert!(matches!(
            self.events.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }

    fn state_sequence(&self) -> Vec<&TransferState> {
        self.states.iter().map(|(_, state)| state).collect()
    }

    fn assert_progress(&self, since: Instant, expected: &[(u128, u128, u128)]) {
        let actual: Vec<_> = self
            .progress
            .iter()
            .map(|(at, moved, total)| ((*at - since).as_millis(), *moved, *total))
            .collect();
        assert_eq!(actual, expected);
    }
}

struct Pair {
    tx: TransferService,
    rx: TransferService,
    sent: History,
    received: History,
    target: String,
    _identities: [TempDir; 2],
}

impl Pair {
    fn new() -> Self {
        let (a_dir, a) = identity();
        let (b_dir, b) = identity();
        let (tx, sent) = History::service(&a);
        let (rx, received) = History::service(&b);
        Self {
            tx,
            rx,
            sent,
            received,
            target: b.device_id().into(),
            _identities: [a_dir, b_dir],
        }
    }

    async fn offer(&mut self, items: Vec<OutgoingItem>) -> (Uuid, Incoming) {
        timeout(LIMIT, async {
            let id = self
                .tx
                .send(&self.target, addr(self.rx.port()), items)
                .await
                .unwrap();
            self.sent.next(id).await;
            self.sent.next(id).await;
            self.received.next(id).await;
            assert!(matches!(
                self.sent.state_sequence().as_slice(),
                [Connecting, Waiting]
            ));
            assert!(matches!(
                self.received.state_sequence().as_slice(),
                [Waiting]
            ));
            let (_, event) = self.received.events.recv().await.unwrap();
            let TransferEvent::Incoming(req) = event else {
                panic!("预期入站请求，收到 {event:?}");
            };
            assert_eq!(req.offer.transfer_id, id);
            self.sent.quiet();
            self.received.quiet();
            (id, req)
        })
        .await
        .unwrap()
    }

    async fn finish(&mut self, id: Uuid) {
        tokio::join!(self.sent.finish(id), self.received.finish(id));
        advance(Duration::from_secs(1)).await;
        self.sent.quiet();
        self.received.quiet();
    }

    fn assert_completed(&self, since: Instant, terminal_ms: u128, reports: &[(u128, u128, u128)]) {
        assert!(matches!(
            self.sent.state_sequence().as_slice(),
            [Connecting, Waiting, Sending { .. }, Completed]
        ));
        assert!(matches!(
            self.received.state_sequence().as_slice(),
            [Waiting, Receiving, Completed]
        ));
        for history in [&self.sent, &self.received] {
            let (active, _) = history.states[history.states.len() - 2];
            let (terminal, _) = history.states.last().unwrap();
            assert_eq!(active, since);
            assert_eq!((*terminal - since).as_millis(), terminal_ms);
            history.assert_progress(since, reports);
        }
    }
}

// Keep a runnable task while waiting on real sockets so Tokio cannot auto-advance time.
async fn paused_io(work: impl Future<Output = ()>) {
    pause();
    let start = WallClock::now();
    tokio::pin!(work);
    loop {
        tokio::select! {
            biased;
            () = &mut work => break,
            () = yield_now() => assert!(start.elapsed() < LIMIT, "停钟 I/O 超时"),
        }
    }
    resume();
}

fn outgoing(size: u64) -> (DuplexStream, OutgoingItem) {
    let (feed, reader) = duplex(BLOCK);
    (
        feed,
        OutgoingItem {
            kind: ItemKind::Text,
            size,
            source: Box::new(reader),
        },
    )
}

fn incoming_pipe(index: u32) -> (DuplexStream, IncomingItem) {
    let (drain, writer) = duplex(BLOCK);
    (
        drain,
        IncomingItem {
            index,
            sink: Box::new(writer),
        },
    )
}

async fn check_bytes(drain: &mut DuplexStream, expected: &[u8]) {
    let mut actual = vec![0; expected.len()];
    drain.read_exact(&mut actual).await.unwrap();
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn timed_pair() {
    let mut pair = Pair::new();
    let (mut feed, item) = outgoing(196_611);
    let (id, req) = pair.offer(vec![item]).await;
    let (mut drain, sink) = incoming_pipe(0);
    paused_io(async {
        let since = Instant::now();
        assert!(req.accept(vec![sink]));
        for (delay, n, value) in [(0, BLOCK, 1), (249, BLOCK, 2), (1, BLOCK, 3), (0, 3, 4)] {
            if delay != 0 {
                advance(Duration::from_millis(delay)).await;
            }
            let bytes = vec![value; n];
            feed.write_all(&bytes).await.unwrap();
            check_bytes(&mut drain, &bytes).await;
        }
        pair.finish(id).await;
        pair.assert_completed(since, 250, &[(0, 65_536, 196_611), (250, 196_608, 196_611)]);
    })
    .await;
}

#[tokio::test]
async fn ends() {
    for decline in [true, false] {
        let mut pair = Pair::new();
        let (_feed, item) = outgoing(0);
        let (id, req) = pair.offer(vec![item]).await;
        paused_io(async {
            let since = Instant::now();
            if decline {
                assert!(req.reject());
            } else {
                let (_drain, sink) = incoming_pipe(0);
                assert!(req.accept(vec![sink]));
            }
            pair.finish(id).await;
            if decline {
                assert!(matches!(
                    pair.sent.state_sequence().as_slice(),
                    [Connecting, Waiting, Rejected(RejectReason::Declined)]
                ));
                assert!(matches!(
                    pair.received.state_sequence().as_slice(),
                    [Waiting, Rejected(RejectReason::Declined)]
                ));
                for history in [&pair.sent, &pair.received] {
                    assert_eq!(history.states.last().unwrap().0, since);
                    assert!(history.progress.is_empty());
                }
            } else {
                pair.assert_completed(since, 0, &[]);
            }
        })
        .await;
    }

    for cancel in [false, true] {
        let mut pair = Pair::new();
        let (mut feed, item) = outgoing(65_539);
        let (id, req) = pair.offer(vec![item]).await;
        let (mut drain, sink) = incoming_pipe(0);
        paused_io(async {
            let since = Instant::now();
            assert!(req.accept(vec![sink]));
            let bytes = vec![19; BLOCK];
            feed.write_all(&bytes).await.unwrap();
            check_bytes(&mut drain, &bytes).await;

            if cancel {
                assert!(pair.tx.cancel(id).await);
            } else {
                drop(feed);
            }
            pair.finish(id).await;

            let sent = pair.sent.state_sequence();
            let received = pair.received.state_sequence();
            if cancel {
                assert!(
                    matches!(
                        sent.as_slice(),
                        [
                            Connecting,
                            Waiting,
                            Sending { .. },
                            Cancelled {
                                by: TransferSide::Sender,
                                reason: CancelReason::User
                            }
                        ]
                    ),
                    "{sent:?}"
                );
                assert!(
                    matches!(
                        received.as_slice(),
                        [
                            Waiting,
                            Receiving,
                            Cancelled {
                                by: TransferSide::Sender,
                                reason: CancelReason::User
                            }
                        ]
                    ),
                    "{received:?}"
                );
            } else {
                assert!(
                    matches!(
                        sent.as_slice(),
                        [
                            Connecting,
                            Waiting,
                            Sending { .. },
                            Failed(Failure::Storage(_))
                        ]
                    ),
                    "{sent:?}"
                );
                assert!(
                    matches!(
                        received.as_slice(),
                        [Waiting, Receiving, Failed(Failure::PeerStorage)]
                    ),
                    "{received:?}"
                );
            }
            for history in [&pair.sent, &pair.received] {
                assert_eq!(history.states.last().unwrap().0, since);
                history.assert_progress(since, &[(0, 65_536, 65_539)]);
            }
        })
        .await;
    }
}

#[tokio::test]
async fn idle_heartbeat() {
    let mut pair = Pair::new();
    let (mut feed, item) = outgoing(65_539);
    let (id, req) = pair.offer(vec![item]).await;
    let (mut drain, sink) = incoming_pipe(0);
    paused_io(async {
        let since = Instant::now();
        assert!(req.accept(vec![sink]));
        let bytes = vec![19; BLOCK];
        feed.write_all(&bytes).await.unwrap();
        check_bytes(&mut drain, &bytes).await;

        advance(Duration::from_secs(5)).await;
        pair.sent.drain(id);
        pair.received.drain(id);
        for history in [&pair.sent, &pair.received] {
            assert!(!history.has_terminal());
            history.assert_progress(since, &[(0, 65_536, 65_539)]);
        }

        feed.write_all(b"end").await.unwrap();
        check_bytes(&mut drain, b"end").await;
        pair.finish(id).await;
        pair.assert_completed(
            since,
            5_000,
            &[(0, 65_536, 65_539), (5_000, 65_539, 65_539)],
        );
    })
    .await;
}

#[tokio::test]
async fn selected() {
    for delay in [0, 250] {
        let mut pair = Pair::new();
        let (first, _) = source(&b"abc"[..], 3, None);
        let (unselected, reads) = source(&b""[..], 99, None);
        let (empty, _) = source(&b""[..], 0, None);
        let (mut feed, last) = outgoing(4);
        let (id, req) = pair.offer(vec![first, unselected, empty, last]).await;
        let (mut a, first) = incoming_pipe(0);
        let (mut b, empty) = incoming_pipe(2);
        let (mut c, last) = incoming_pipe(3);
        paused_io(async {
            let since = Instant::now();
            assert!(req.accept(vec![last, empty, first]));
            check_bytes(&mut a, b"abc").await;
            assert_eq!(b.read(&mut [0]).await.unwrap(), 0);
            if delay != 0 {
                advance(Duration::from_millis(delay)).await;
            }
            feed.write_all(b"defg").await.unwrap();
            check_bytes(&mut c, b"defg").await;
            pair.finish(id).await;
            assert!(matches!(
                pair.sent.state_sequence()[2],
                Sending { accepted_indices, total_bytes: 7 }
                    if accepted_indices.as_slice() == [0, 2, 3]
            ));
            let first = [(0, 3, 7)];
            let both = [(0, 3, 7), (250, 7, 7)];
            let expected: &[_] = if delay == 0 { &first } else { &both };
            pair.assert_completed(since, u128::from(delay), expected);
            assert_eq!(reads.polls.load(std::sync::atomic::Ordering::SeqCst), 0);
        })
        .await;
    }
}
