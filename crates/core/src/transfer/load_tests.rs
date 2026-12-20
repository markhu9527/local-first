use super::request_tests::{LOOPBACK, addr};
use super::{
    Incoming, IncomingItem, Item, ItemKind, OutgoingItem, TransferEvent, TransferService,
    TransferSide, TransferState,
};
use crate::identity::DeviceIdentity;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::time::timeout;
use uuid::Uuid;

mod stream;
#[cfg(windows)]
mod windows;
use stream::{BLOCK, Generator, Verifier};

const INTERVAL_NS: u64 = 250_000_000;

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stats {
    count: u64,
    min_gap_ns: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Sample {
    bytes: u64,
    verified: u64,
    blocks: u64,
    elapsed_ns: u64,
    mib_s: f64,
    tx: Stats,
    rx: Stats,
}

struct Observation {
    events: mpsc::Receiver<(Instant, TransferEvent)>,
    overflow: Arc<AtomicBool>,
}

impl Observation {
    fn start(identity: &DeviceIdentity) -> (TransferService, Self) {
        let (tx, events) = mpsc::channel(8);
        let overflow = Arc::new(AtomicBool::new(false));
        let missed = overflow.clone();
        let service =
            TransferService::start(&Handle::current(), identity, LOOPBACK, move |event| {
                let at = Instant::now();
                if tx.try_send((at, event)).is_err() {
                    missed.store(true, Ordering::Relaxed);
                }
            })
            .unwrap();
        (service, Self { events, overflow })
    }

    async fn next(&mut self) -> (Instant, TransferEvent) {
        self.events.recv().await.expect("传输事件通道提前关闭")
    }

    async fn state(&mut self, id: Uuid) -> TransferState {
        let (_, event) = self.next().await;
        let TransferEvent::State { transfer_id, state } = event else {
            panic!("预期状态事件，收到 {event:?}");
        };
        assert_eq!(transfer_id, id);
        state
    }

    async fn incoming(&mut self, id: Uuid) -> Incoming {
        assert!(matches!(self.state(id).await, TransferState::Waiting));
        let (_, event) = self.next().await;
        let TransferEvent::Incoming(req) = event else {
            panic!("预期入站请求，收到 {event:?}");
        };
        assert_eq!(req.offer.transfer_id, id);
        req
    }

    async fn completed(&mut self, id: Uuid, bytes: u64, side: TransferSide) -> (Instant, Stats) {
        let active = self.state(id).await;
        assert!(
            matches!(
                (side, &active),
                (TransferSide::Sender, TransferState::Sending { .. })
                    | (TransferSide::Receiver, TransferState::Receiving)
            ),
            "{side:?} 活跃状态错误：{active:?}"
        );

        let mut stats = Stats::default();
        let mut last_bytes = 0;
        let mut last_at = None;
        loop {
            let (at, event) = self.next().await;
            match event {
                TransferEvent::Progress {
                    transfer_id,
                    transferred_bytes,
                    total_bytes,
                } => {
                    assert_eq!(transfer_id, id);
                    assert_eq!(total_bytes, u128::from(bytes));
                    assert!(last_bytes < transferred_bytes && transferred_bytes <= total_bytes);
                    if let Some(previous) = last_at.replace(at) {
                        let gap = nanos(at - previous);
                        stats.min_gap_ns = Some(stats.min_gap_ns.map_or(gap, |min| min.min(gap)));
                    }
                    last_bytes = transferred_bytes;
                    stats.count += 1;
                }
                TransferEvent::State {
                    transfer_id,
                    state: TransferState::Completed,
                } => {
                    assert_eq!(transfer_id, id);
                    return (at, stats);
                }
                other => panic!("{side:?} 预期进度或完成，收到 {other:?}"),
            }
        }
    }

    async fn assert_closed(mut self) {
        let extra = self.events.recv().await;
        assert!(extra.is_none(), "终态后仍收到 {extra:?}");
        assert!(
            !self.overflow.load(Ordering::Relaxed),
            "回调事件通道溢出或提前断开"
        );
    }
}

async fn run_sample(root: &Path, bytes: u64) -> Sample {
    timeout(Duration::from_secs(120), async {
        let a = DeviceIdentity::load_or_create(&root.join("a")).unwrap();
        let b = DeviceIdentity::load_or_create(&root.join("b")).unwrap();
        let (tx, mut sender) = Observation::start(&a);
        let (rx, mut receiver) = Observation::start(&b);
        let kind = ItemKind::File {
            name: "load.bin".into(),
        };
        let id = tx
            .send(
                b.device_id(),
                addr(rx.port()),
                vec![OutgoingItem {
                    kind: kind.clone(),
                    size: bytes,
                    source: Box::new(Generator::new(bytes)),
                }],
            )
            .await
            .unwrap();
        assert!(matches!(sender.state(id).await, TransferState::Connecting));
        assert!(matches!(sender.state(id).await, TransferState::Waiting));
        let req = receiver.incoming(id).await;
        assert_eq!(req.peer_id, a.device_id());
        assert_eq!(req.offer.sender_name, a.display_name());
        assert_eq!(req.offer.sender_platform, a.platform());
        assert_eq!(
            req.offer.items,
            [Item {
                index: 0,
                kind,
                size: bytes
            }]
        );

        let (sink, verified) = Verifier::new(bytes);
        let items = vec![IncomingItem {
            index: 0,
            sink: Box::new(sink),
        }];
        let t0 = Instant::now();
        assert!(req.accept(items));
        let ((sent_at, tx_stats), (received_at, rx_stats), verified) = tokio::join!(
            sender.completed(id, bytes, TransferSide::Sender),
            receiver.completed(id, bytes, TransferSide::Receiver),
            verified,
        );
        let (verified, blocks) = verified.expect("校验端未完成");
        let elapsed_ns = nanos(sent_at.max(received_at) - t0);
        let (sent, received) = tokio::join!(tx.shutdown(), rx.shutdown());
        sent.unwrap();
        received.unwrap();
        tokio::join!(sender.assert_closed(), receiver.assert_closed());

        let sample = Sample {
            bytes,
            verified,
            blocks,
            elapsed_ns,
            mib_s: rate(verified, elapsed_ns),
            tx: tx_stats,
            rx: rx_stats,
        };
        assert_eq!(
            (sample.bytes, sample.verified, sample.blocks),
            (bytes, bytes, bytes.div_ceil(BLOCK))
        );
        assert!(sample.elapsed_ns > 0 && sample.mib_s.is_finite() && sample.mib_s > 0.0);
        for side in [&sample.tx, &sample.rx] {
            assert!((1..sample.blocks).contains(&side.count), "{side:?}");
            assert!(side.count <= 1 + sample.elapsed_ns / INTERVAL_NS);
            assert_eq!(side.min_gap_ns.is_some(), side.count >= 2);
            assert!(
                side.min_gap_ns.is_none_or(|gap| gap >= INTERVAL_NS),
                "{side:?}"
            );
        }
        sample
    })
    .await
    .expect("流式回环样本超时")
}

fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap()
}

fn rate(verified: u64, elapsed_ns: u64) -> f64 {
    verified as f64 * 1e9 / elapsed_ns as f64 / 1_048_576.0
}

#[tokio::test]
async fn load_smoke() {
    assert_eq!(rate(1_073_741_824, 2_000_000_000), 512.0);
    let root = tempfile::tempdir().unwrap();
    let sample = run_sample(root.path(), 2_097_155).await;
    assert_eq!(sample.blocks, 33);
}
