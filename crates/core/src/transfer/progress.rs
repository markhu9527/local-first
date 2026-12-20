use super::TransferEvent;
use super::service::Emit;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

const INTERVAL: Duration = Duration::from_millis(250);

pub(super) struct Progress {
    transfer_id: Uuid,
    total_bytes: u128,
    transferred_bytes: u128,
    emit: Emit,
    next_report: Option<Instant>,
}

impl Progress {
    pub(super) fn new(transfer_id: Uuid, sizes: impl IntoIterator<Item = u64>, emit: Emit) -> Self {
        Self {
            transfer_id,
            total_bytes: sizes.into_iter().map(u128::from).sum(),
            transferred_bytes: 0,
            emit,
            next_report: None,
        }
    }

    pub(super) fn total_bytes(&self) -> u128 {
        self.total_bytes
    }

    pub(super) fn record(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        self.transferred_bytes += n as u128;
        if self.next_report.is_some_and(|next| Instant::now() < next) {
            return;
        }
        (self.emit)(TransferEvent::Progress {
            transfer_id: self.transfer_id,
            transferred_bytes: self.transferred_bytes,
            total_bytes: self.total_bytes,
        });
        self.next_report = Some(Instant::now() + INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::Progress;
    use crate::transfer::TransferEvent;
    use crate::transfer::service::Emit;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::time::{Instant, advance};
    use uuid::Uuid;

    type Reports<T> = Arc<Mutex<Vec<T>>>;

    fn observe<T: Send + 'static>(
        id: Uuid,
        sample: impl Fn(u128, u128) -> T + Send + Sync + 'static,
    ) -> (Reports<T>, Emit) {
        let reports = Reports::default();
        let emit = {
            let reports = reports.clone();
            Arc::new(move |event| {
                let TransferEvent::Progress {
                    transfer_id,
                    transferred_bytes,
                    total_bytes,
                } = event
                else {
                    panic!("预期进度事件，收到 {event:?}");
                };
                assert_eq!(transfer_id, id);
                reports
                    .lock()
                    .unwrap()
                    .push(sample(transferred_bytes, total_bytes));
            })
        };
        (reports, emit)
    }

    #[tokio::test(start_paused = true)]
    async fn burst_boundary() {
        let start = Instant::now();
        let id = Uuid::new_v4();
        let (reports, emit) = observe(id, move |bytes, total| {
            assert_eq!(total, 1_048_591);
            ((Instant::now() - start).as_millis(), bytes)
        });
        let mut progress = Progress::new(id, [1_048_591], emit);
        for _ in 0..16 {
            progress.record(65_536);
        }
        for (delay, n) in [(249, 1), (1, 2), (249, 3), (1, 4), (0, 5)] {
            if delay != 0 {
                advance(Duration::from_millis(delay)).await;
            }
            progress.record(n);
        }
        drop(progress);
        advance(Duration::from_secs(1)).await;
        assert_eq!(
            *reports.lock().unwrap(),
            [(0, 65_536), (250, 1_048_579), (500, 1_048_586)]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn scope() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let (tx, tx_emit) = observe(a, |bytes, total| (bytes, total));
        let (rx, rx_emit) = observe(a, |bytes, total| (bytes, total));
        let (other, b_emit) = observe(b, |bytes, total| (bytes, total));
        let (empty, zero_emit) = observe(Uuid::nil(), |bytes, total| (bytes, total));
        let mut sender = Progress::new(a, [3, 0, 4], tx_emit);
        let mut receiver = Progress::new(a, [3, 0, 4], rx_emit);
        let mut another = Progress::new(b, [u64::MAX, 1], b_emit);
        let mut zero = Progress::new(Uuid::nil(), [0], zero_emit);

        for n in [3, 0, 1] {
            sender.record(n);
            receiver.record(n);
        }
        another.record(1);
        zero.record(0);
        advance(Duration::from_millis(250)).await;
        sender.record(3);
        receiver.record(3);

        assert_eq!(*tx.lock().unwrap(), [(3, 7), (7, 7)]);
        assert_eq!(*rx.lock().unwrap(), *tx.lock().unwrap());
        assert_eq!(*other.lock().unwrap(), [(1, 1u128 << 64)]);
        assert!(empty.lock().unwrap().is_empty());
    }
}
