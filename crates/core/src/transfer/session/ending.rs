use super::super::frame::PendingFrame;
use super::super::protocol::Control;
use super::super::{CancelReason, Failure, TransferSide, TransferState};
use super::timing::{Phase, Timing, wait_until};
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
    Notice { wait_for_peer: bool },
    Ping,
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
    #[cfg(test)]
    pub(super) fn new(tx: W) -> Self {
        Self::at(tx, Instant::now())
    }

    pub(super) fn at(tx: W, established: Instant) -> Self {
        Self {
            tx,
            closing: Closing::Idle,
            timing: Timing::new(established),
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
        let since = self.writing_since().unwrap_or_else(Instant::now);
        self.closing = Closing::Writing {
            frame,
            since,
            purpose,
        };
    }

    pub(super) fn begin_ping(&mut self) -> io::Result<()> {
        debug_assert!(self.is_idle());
        self.begin_frame(PendingFrame::control(&Control::Ping)?, Purpose::Ping);
        Ok(())
    }

    pub(super) fn is_ping(&self) -> bool {
        matches!(
            self.closing,
            Closing::Writing {
                purpose: Purpose::Ping,
                ..
            }
        )
    }

    pub(super) fn finish_started_ping_at_close(&mut self) {
        if let Closing::Writing { frame, purpose, .. } = &mut self.closing
            && *purpose == Purpose::Ping
            && frame.started()
        {
            *purpose = Purpose::Notice {
                wait_for_peer: false,
            };
        }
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
        let (deadline, _) = self.timing.deadline(Phase::Offering, self.writing_since());
        tokio::select! {
            biased;
            () = wait_until(deadline) => {
                self.abort();
                Err(io::ErrorKind::TimedOut.into())
            }
            result = self.flush_frame() => result,
        }
    }

    pub(super) fn defer_notice(&mut self, frame: PendingFrame, wait_for_peer: bool) {
        match &self.closing {
            Closing::Abort
            | Closing::Writing {
                purpose: Purpose::Notice { .. },
                ..
            } => return,
            Closing::Writing { frame, .. } if frame.started() => {
                self.abort();
                return;
            }
            _ => {}
        }
        self.begin_frame(frame, Purpose::Notice { wait_for_peer });
    }

    pub(super) fn waits_for_peer(&self) -> bool {
        matches!(
            self.closing,
            Closing::Writing {
                purpose: Purpose::Notice {
                    wait_for_peer: true
                },
                ..
            }
        )
    }

    pub(super) async fn try_notice(&mut self, reason: CancelReason) {
        if let Ok(frame) = PendingFrame::control(&Control::Cancel { reason }) {
            self.defer_notice(frame, false);
        }
        if matches!(
            self.closing,
            Closing::Writing {
                purpose: Purpose::Notice { .. },
                ..
            }
        ) {
            // 只尝试立即可写的部分，使原始错误和资源释放无需等对端。
            tokio::select! {
                biased;
                _ = self.flush_frame() => {}
                _ = std::future::ready(()) => {}
            }
        }
    }

    pub(super) async fn end(self, notice: Option<CancelReason>) {
        self.end_with(notice, std::future::ready(())).await;
    }

    pub(super) async fn end_with(
        mut self,
        mut notice: Option<CancelReason>,
        after_shutdown: impl Future<Output = ()>,
    ) {
        let start = Instant::now();
        let (io_at, _) = self.timing.deadline(Phase::Active, self.writing_since());
        let deadline = (start + CLOSE_TIMEOUT).min(io_at);
        if deadline <= start {
            return;
        }
        let _ = timeout_at(deadline, async {
            match &self.closing {
                Closing::Abort => return Ok(()),
                Closing::Writing {
                    purpose: Purpose::Notice { .. },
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
                self.begin_frame(
                    frame,
                    Purpose::Notice {
                        wait_for_peer: false,
                    },
                );
                self.flush_frame().await?;
            }
            self.tx.shutdown().await?;
            after_shutdown.await;
            Ok::<(), io::Error>(())
        })
        .await;
    }
}
