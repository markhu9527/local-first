use super::super::frame::PendingFrame;
use super::super::protocol::Control;
use super::super::{CancelReason, Failure, TransferSide, TransferState};
use super::timing::{IO_TIMEOUT, Timing, wait_until};
use std::io;
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::time::{Instant, timeout_at};

const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(in crate::transfer) enum SessionError {
    Local(Failure),
    Peer(CancelReason),
}

impl From<Failure> for SessionError {
    fn from(failure: Failure) -> Self {
        Self::Local(failure)
    }
}

impl SessionError {
    pub(in crate::transfer) fn into_state(self, peer: TransferSide) -> TransferState {
        match self {
            Self::Peer(reason @ (CancelReason::User | CancelReason::Shutdown)) => {
                TransferState::Cancelled { by: peer, reason }
            }
            Self::Peer(CancelReason::Storage) => TransferState::Failed(Failure::PeerStorage),
            Self::Peer(CancelReason::Protocol) => TransferState::Failed(Failure::Protocol),
            Self::Local(failure) => TransferState::Failed(failure),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Ordinary,
    Terminal,
    Notice,
}

enum Closing {
    Idle,
    Writing {
        frame: PendingFrame,
        since: Instant,
        purpose: Purpose,
    },
    Abort,
}

pub(super) struct FrameWriter<W> {
    tx: W,
    closing: Closing,
    pub(super) timing: Timing,
}

impl<W: AsyncWrite + Unpin> FrameWriter<W> {
    pub(super) fn new(tx: W) -> Self {
        Self {
            tx,
            closing: Closing::Idle,
            timing: Timing::new(Instant::now()),
        }
    }

    pub(super) fn begin(&mut self, frame: PendingFrame) {
        debug_assert!(self.is_idle());
        self.begin_frame(frame, Purpose::Ordinary);
    }

    pub(super) fn begin_terminal(&mut self, frame: PendingFrame) {
        debug_assert!(self.is_idle());
        self.begin_frame(frame, Purpose::Terminal);
    }

    fn begin_frame(&mut self, frame: PendingFrame, purpose: Purpose) {
        self.closing = Closing::Writing {
            frame,
            since: Instant::now(),
            purpose,
        };
    }

    pub(super) fn writing_since(&self) -> Option<Instant> {
        match self.closing {
            Closing::Writing { since, .. } => Some(since),
            Closing::Idle | Closing::Abort => None,
        }
    }

    pub(super) fn is_idle(&self) -> bool {
        matches!(self.closing, Closing::Idle)
    }

    pub(super) fn abort(&mut self) {
        self.closing = Closing::Abort;
    }

    pub(super) async fn flush_frame(&mut self) -> io::Result<()> {
        let frame = match &mut self.closing {
            Closing::Writing { frame, .. } => frame,
            Closing::Idle | Closing::Abort => unreachable!("没有可写入的帧"),
        };
        let result = frame.write_to(&mut self.tx).await;
        self.closing = if result.is_ok() {
            self.timing.tx = Instant::now();
            Closing::Idle
        } else {
            Closing::Abort
        };
        result
    }

    pub(super) async fn flush_with_timeout(&mut self) -> io::Result<()> {
        let deadline = self.writing_since().expect("没有可写入的帧") + IO_TIMEOUT;
        tokio::select! {
            biased;
            () = wait_until(deadline) => {
                self.abort();
                Err(io::ErrorKind::TimedOut.into())
            }
            result = self.flush_frame() => result,
        }
    }

    pub(super) async fn try_notice(&mut self, reason: CancelReason) {
        match &self.closing {
            Closing::Abort
            | Closing::Writing {
                purpose: Purpose::Notice,
                ..
            } => return,
            Closing::Writing { frame, .. } if frame.started() => {
                self.abort();
                return;
            }
            _ => {}
        }
        if let Ok(frame) = PendingFrame::control(&Control::Cancel { reason }) {
            self.begin_frame(frame, Purpose::Notice);
            // 只尝试立即可写的部分，使原始错误和资源释放无需等对端。
            tokio::select! {
                biased;
                _ = self.flush_frame() => {}
                _ = std::future::ready(()) => {}
            }
        }
    }

    pub(super) async fn end(mut self, mut notice: Option<CancelReason>) {
        let start = Instant::now();
        let limit = start + CLOSE_TIMEOUT;
        let deadline = self
            .writing_since()
            .map_or(limit, |since| limit.min(since + IO_TIMEOUT));
        if deadline <= start {
            return;
        }
        let _ = timeout_at(deadline, async {
            match &self.closing {
                Closing::Abort => return Ok(()),
                Closing::Writing {
                    purpose: Purpose::Notice,
                    ..
                } => {
                    self.flush_frame().await?;
                    notice = None;
                }
                Closing::Writing { frame, purpose, .. } if frame.started() => {
                    // 末条回执或拒绝一旦送达，对端可能先进入终态。
                    if notice.is_none() || *purpose == Purpose::Terminal {
                        return Ok(());
                    }
                    self.flush_frame().await?;
                }
                _ => {}
            }
            if let Some(reason) = notice {
                let frame = PendingFrame::control(&Control::Cancel { reason })?;
                self.begin_frame(frame, Purpose::Notice);
                self.flush_frame().await?;
            }
            self.tx.shutdown().await
        })
        .await;
    }
}
