use std::future::poll_fn;
use std::task::Poll;
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

pub(super) const IO_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
pub(super) enum Phase {
    First(Instant),
    Offering,
    Local(Instant),
    Remote(Instant),
    Active,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Expiry {
    NoOffer,
    Reject,
    GiveUp,
    Io,
}

pub(super) struct Timing {
    pub(super) rx: Instant,
    pub(super) tx: Instant,
}

impl Timing {
    pub(super) fn new(at: Instant) -> Self {
        Self { rx: at, tx: at }
    }

    pub(super) fn ping_at(&self) -> Instant {
        self.tx + Duration::from_secs(5)
    }

    pub(super) fn deadline(
        &self,
        phase: Phase,
        writing_since: Option<Instant>,
    ) -> (Instant, Expiry) {
        let rx = self.rx + IO_TIMEOUT;
        let io = writing_since.map_or(rx, |since| rx.min(since + IO_TIMEOUT));
        let phase = match phase {
            Phase::First(since) => (since + Duration::from_secs(10), Expiry::NoOffer),
            Phase::Local(since) => (since + Duration::from_secs(60), Expiry::Reject),
            Phase::Remote(since) => (since + Duration::from_secs(65), Expiry::GiveUp),
            Phase::Offering | Phase::Active => return (io, Expiry::Io),
        };
        if io <= phase.0 {
            (io, Expiry::Io)
        } else {
            phase
        }
    }
}

pub(super) async fn wait_until(at: Instant) {
    let timer = sleep_until(at);
    tokio::pin!(timer);
    // I/O 或决定也可能在截止时刻唤醒任务，优先按当前时间裁决。
    poll_fn(|cx| {
        if Instant::now() >= at {
            Poll::Ready(())
        } else {
            timer.as_mut().poll(cx)
        }
    })
    .await;
}
