use super::frame::{FrameReader, PendingFrame, WireError};
use super::protocol::{CancelReason, Control};
use super::service::{Decision, Emit, Job};
use super::{Connection, Endpoint, Failure, Incoming, RejectReason, TransferEvent, TransferState};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::oneshot;
use tokio::time::timeout;
use uuid::Uuid;

// 对端停止读取时，写帧或关闭流也必须能结束。超时后弃用整个连接。
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);

async fn write_frame(
    stream: &mut (impl AsyncWrite + Unpin),
    mut frame: PendingFrame,
) -> io::Result<()> {
    timeout(WRITE_TIMEOUT, frame.write_to(stream)).await?
}

async fn write_control(stream: &mut (impl AsyncWrite + Unpin), message: Control) -> io::Result<()> {
    write_frame(stream, PendingFrame::control(&message)?).await
}

async fn close(mut stream: impl AsyncWrite + Unpin) {
    let _ = timeout(WRITE_TIMEOUT, stream.shutdown()).await;
}

async fn read_control(
    reader: &mut FrameReader,
    stream: &mut (impl AsyncRead + Unpin),
) -> Result<Control, WireError> {
    Control::decode(&reader.read(stream).await?)
}

/// 收到对端的取消时直接结束，避免双方互发取消。
async fn unexpected(
    stream: &mut (impl AsyncWrite + Unpin),
    message: Result<Control, WireError>,
) -> TransferState {
    match message {
        Err(WireError::Io(e)) => return TransferState::Failed(Failure::Io(e)),
        Ok(Control::Cancel {
            reason: CancelReason::Protocol,
        }) => {}
        Ok(Control::Cancel {
            reason: CancelReason::Storage,
        }) => return TransferState::Failed(Failure::PeerStorage),
        _ => {
            let _ = write_control(
                stream,
                Control::Cancel {
                    reason: CancelReason::Protocol,
                },
            )
            .await;
        }
    }
    TransferState::Failed(Failure::Protocol)
}

pub(super) async fn outbound(ep: Arc<Endpoint>, job: Job, emit: Emit) {
    let transfer_id = job.offer.transfer_id;
    let report = |state| emit(TransferEvent::State { transfer_id, state });
    report(TransferState::Connecting);
    let end = match ep.connect(&job.target_id, job.addr).await {
        Err(e) => TransferState::Failed(Failure::Connect(e)),
        Ok(conn) => {
            let (_, mut stream) = conn.into_parts();
            let end = send_offer(&mut stream, job.frame, report).await;
            close(stream).await;
            end
        }
    };
    drop(job.sources);
    report(end);
}

async fn send_offer(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    frame: PendingFrame,
    report: impl Fn(TransferState),
) -> TransferState {
    if let Err(e) = write_frame(stream, frame).await {
        return TransferState::Failed(Failure::Io(e));
    }
    report(TransferState::Waiting);
    let mut reader = FrameReader::default();
    match read_control(&mut reader, stream).await {
        Ok(Control::Reject { reason }) => TransferState::Rejected(reason),
        other => unexpected(stream, other).await,
    }
}

pub(super) async fn inbound(conn: Connection, emit: Emit) {
    let (peer_id, mut stream) = conn.into_parts();
    let result = receive(&mut stream, peer_id, &emit).await;
    close(stream).await;
    if let Some((transfer_id, state)) = result {
        emit(TransferEvent::State { transfer_id, state });
    }
}

/// 只有整单通过校验并进入 Waiting 后，才有向调用方报告的终态。
async fn receive(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    peer_id: String,
    emit: &Emit,
) -> Option<(Uuid, TransferState)> {
    let mut reader = FrameReader::default();
    let first = read_control(&mut reader, stream).await.and_then(|message| {
        if let Control::Offer(offer) = &message {
            offer.validate()?;
        }
        Ok(message)
    });
    let offer = match first {
        Ok(Control::Offer(offer)) => offer,
        Err(WireError::Invalid) => {
            let _ = write_control(
                stream,
                Control::Reject {
                    reason: RejectReason::Invalid,
                },
            )
            .await;
            return None;
        }
        other => {
            unexpected(stream, other).await;
            return None;
        }
    };

    let transfer_id = offer.transfer_id;
    let (reply, decision) = oneshot::channel();
    emit(TransferEvent::State {
        transfer_id,
        state: TransferState::Waiting,
    });
    emit(TransferEvent::Incoming(Incoming {
        peer_id,
        offer: Arc::new(offer),
        reply,
    }));

    let end = tokio::select! {
        biased;
        message = read_control(&mut reader, stream) => unexpected(stream, message).await,
        result = decision => match result {
            Ok(Decision::Decline) => {
                let reason = RejectReason::Declined;
                match write_control(stream, Control::Reject { reason }).await {
                    Ok(()) => TransferState::Rejected(reason),
                    Err(e) => TransferState::Failed(Failure::Io(e)),
                }
            }
            Err(_) => TransferState::Failed(Failure::DecisionDropped),
        }
    };
    Some((transfer_id, end))
}

#[cfg(test)]
mod tests;
