use super::super::frame::PendingFrame;
use super::super::protocol::Control;
use super::super::{CancelReason, Failure, TransferSide, TransferState};
use std::io;
use std::time::Duration;
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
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

enum Closing {
    Idle,
    Writing {
        frame: PendingFrame,
        resume_on_cancel: bool,
    },
    ResumeCancel(PendingFrame),
    Abort,
}

pub(super) struct FrameWriter<W> {
    tx: W,
    closing: Closing,
}

impl<W: AsyncWrite + Unpin> FrameWriter<W> {
    pub(super) fn new(tx: W) -> Self {
        Self {
            tx,
            closing: Closing::Idle,
        }
    }

    pub(super) fn begin(&mut self, frame: PendingFrame) {
        self.begin_frame(frame, true);
    }

    pub(super) fn begin_terminal(&mut self, frame: PendingFrame) {
        self.begin_frame(frame, false);
    }

    fn begin_frame(&mut self, frame: PendingFrame, resume_on_cancel: bool) {
        debug_assert!(self.is_idle());
        self.closing = Closing::Writing {
            frame,
            resume_on_cancel,
        };
    }

    pub(super) fn is_idle(&self) -> bool {
        matches!(self.closing, Closing::Idle)
    }

    pub(super) fn abort(&mut self) {
        self.closing = Closing::Abort;
    }

    pub(super) async fn flush_frame(&mut self) -> io::Result<()> {
        let frame = match &mut self.closing {
            Closing::Writing { frame, .. } | Closing::ResumeCancel(frame) => frame,
            Closing::Idle | Closing::Abort => unreachable!("没有可写入的帧"),
        };
        let result = frame.write_to(&mut self.tx).await;
        self.closing = if result.is_ok() {
            Closing::Idle
        } else {
            Closing::Abort
        };
        result
    }

    pub(super) async fn flush_with_timeout(&mut self) -> io::Result<()> {
        match timeout(WRITE_TIMEOUT, self.flush_frame()).await {
            Ok(result) => result,
            Err(e) => {
                self.abort();
                Err(e.into())
            }
        }
    }

    pub(super) async fn try_notice(&mut self, reason: CancelReason) {
        match &self.closing {
            Closing::Abort | Closing::ResumeCancel(_) => return,
            Closing::Writing { frame, .. } if frame.started() => {
                self.abort();
                return;
            }
            _ => {}
        }
        if let Ok(frame) = PendingFrame::control(&Control::Cancel { reason }) {
            self.closing = Closing::ResumeCancel(frame);
            // 只尝试立即可写的部分，使原始错误和资源释放无需等对端。
            tokio::select! {
                biased;
                _ = self.flush_frame() => {}
                _ = std::future::ready(()) => {}
            }
        }
    }

    pub(super) async fn end(mut self, mut notice: Option<CancelReason>) {
        let _ = timeout(CLOSE_TIMEOUT, async {
            match &self.closing {
                Closing::Abort => return Ok(()),
                Closing::ResumeCancel(_) => {
                    self.flush_frame().await?;
                    notice = None;
                }
                Closing::Writing {
                    frame,
                    resume_on_cancel,
                } if frame.started() => {
                    // 末条回执或拒绝一旦送达，对端可能先进入终态。
                    if notice.is_none() || !resume_on_cancel {
                        return Ok(());
                    }
                    self.flush_frame().await?;
                }
                _ => {}
            }
            if let Some(reason) = notice {
                self.closing =
                    Closing::ResumeCancel(PendingFrame::control(&Control::Cancel { reason })?);
                self.flush_frame().await?;
            }
            self.tx.shutdown().await
        })
        .await;
    }
}
