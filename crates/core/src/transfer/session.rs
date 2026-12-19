use super::frame::{FrameKind, FrameReader, PendingFrame, WireError, data_parts};
use super::item::{ItemSink, ItemSource};
use super::protocol::{Accepted, CancelReason, Control};
use super::service::{Decision, Emit, Job, select_sources};
use super::{
    Connection, Endpoint, Failure, Incoming, OutgoingItem, RejectReason, TransferEvent,
    TransferState,
};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, split};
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

#[derive(Default)]
struct Receipts {
    // 只保留尚未回执的条目，值为 true 表示无需数据帧。
    pending: BTreeMap<u32, bool>,
    sent_through: Option<u32>,
    at_frame_start: Option<u32>,
}

impl Receipts {
    /// 发送期间持续收取有效回执，只有遇到异常或等到指定序号才返回。
    async fn read_until(
        &mut self,
        frames: &mut FrameReader,
        rx: &mut (impl AsyncRead + Unpin),
        target: Option<u32>,
    ) -> Result<Control, WireError> {
        loop {
            // 半帧可能跨过多次短写甚至多个条目，须沿用首字节到达时的上限。
            if !frames.has_partial() {
                self.at_frame_start = self.sent_through;
            }
            let message = read_control(frames, rx).await?;
            let Control::ItemReceived { index } = message else {
                return Ok(message);
            };
            let zero = self.pending.remove(&index).ok_or(WireError::Protocol)?;
            if !zero && self.at_frame_start < Some(index) {
                return Err(WireError::Protocol);
            }
            if target == Some(index) {
                return Ok(message);
            }
        }
    }
}

/// 一条连接始终只有一个读游标和一个写者。半帧被打断后直接释放连接。
pub(super) struct DataSession<R, W> {
    frames: FrameReader,
    rx: R,
    tx: W,
    receipts: Receipts,
    closing: Closing,
}

enum Closing {
    Graceful,
    ResumeCancel(PendingFrame),
    Abort,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> DataSession<R, W> {
    pub(super) fn new(frames: FrameReader, rx: R, tx: W) -> Self {
        Self {
            frames,
            rx,
            tx,
            receipts: Receipts::default(),
            closing: Closing::Graceful,
        }
    }

    pub(super) async fn close(mut self) {
        match self.closing {
            Closing::Abort => return,
            Closing::ResumeCancel(frame) => {
                if write_frame(&mut self.tx, frame).await.is_err() {
                    return;
                }
            }
            Closing::Graceful => {}
        }
        close(self.tx).await;
    }

    async fn fail(&mut self, failure: Failure) -> Failure {
        let reason = match failure {
            Failure::Storage(_) => CancelReason::Storage,
            Failure::Protocol => CancelReason::Protocol,
            _ => return failure,
        };
        if matches!(self.closing, Closing::Graceful)
            && let Ok(mut frame) = PendingFrame::control(&Control::Cancel { reason })
        {
            // 对端不读时也应立即释放源或落地端并报告原始错误。关闭时续写同一帧。
            self.closing = tokio::select! {
                biased;
                result = frame.write_to(&mut self.tx) => match result {
                    Ok(()) => Closing::Graceful,
                    Err(_) => Closing::Abort,
                },
                _ = std::future::ready(()) => Closing::ResumeCancel(frame),
            };
        }
        failure
    }

    /// 远端取消和网络错误直接返回，本地发现违规才发取消帧。
    async fn unexpected(&mut self, message: Result<Control, WireError>) -> Failure {
        match message {
            Err(WireError::Io(e)) => Failure::Io(e),
            Ok(Control::Cancel {
                reason: CancelReason::Protocol,
            }) => Failure::Protocol,
            Ok(Control::Cancel {
                reason: CancelReason::Storage,
            }) => Failure::PeerStorage,
            _ => self.fail(Failure::Protocol).await,
        }
    }

    async fn write_guarded(&mut self, mut frame: PendingFrame) -> Result<(), Failure> {
        tokio::select! {
            biased;
            message = self.receipts.read_until(&mut self.frames, &mut self.rx, None) => {
                if frame.started() {
                    self.closing = Closing::Abort;
                }
                Err(self.unexpected(message).await)
            }
            result = timeout(WRITE_TIMEOUT, frame.write_to(&mut self.tx)) => {
                let result = result.unwrap_or_else(|e| Err(e.into()));
                if result.is_err() {
                    self.closing = Closing::Abort;
                }
                result.map_err(Failure::Io)
            }
        }
    }

    // 已在前一阶段开头的消息不能被下一阶段当作合法输入。
    async fn check_partial(&mut self) -> Result<(), Failure> {
        if self.frames.has_partial() {
            let message = read_control(&mut self.frames, &mut self.rx).await;
            return Err(self.unexpected(message).await);
        }
        Ok(())
    }

    pub(super) async fn send_items(
        &mut self,
        items: Vec<(u32, OutgoingItem)>,
    ) -> Result<(), Failure> {
        self.receipts.pending = items.iter().map(|(i, item)| (*i, item.size == 0)).collect();
        for (index, item) in items {
            if item.size != 0 {
                self.send_body(ItemSource::new(index, item)).await?;
                self.receipts.sent_through = Some(index);
            }
        }
        while let Some((&index, _)) = self.receipts.pending.first_key_value() {
            self.expect_receipt(index).await?;
        }
        Ok(())
    }

    pub(super) async fn send_body(&mut self, mut source: ItemSource) -> Result<(), Failure> {
        while source.remaining() != 0 {
            // 有效回执在读分支内部消化，短读中的 next_frame 始终是同一个 future。
            let next = tokio::select! {
                biased;
                message = self.receipts.read_until(&mut self.frames, &mut self.rx, None) => {
                    return Err(self.unexpected(message).await);
                }
                result = source.next_frame() => result,
            };
            match next {
                Ok(Some((frame, _))) => self.write_guarded(frame).await?,
                Ok(None) => break,
                Err(e) => return Err(self.fail(Failure::Storage(e)).await),
            }
        }
        Ok(())
    }

    pub(super) async fn expect_receipt(&mut self, index: u32) -> Result<(), Failure> {
        match self
            .receipts
            .read_until(&mut self.frames, &mut self.rx, Some(index))
            .await
        {
            Ok(Control::ItemReceived { .. }) => Ok(()),
            other => Err(self.unexpected(other).await),
        }
    }

    /// 确认前和落地端发布前，即使只到了一个字节也要先按原阶段处理整帧。
    async fn guard_boundary(
        &mut self,
        operation: impl Future<Output = Result<(), Failure>>,
    ) -> Result<(), Failure> {
        tokio::select! {
            biased;
            started = self.frames.wait_start(&mut self.rx) => {
                if let Err(e) = started {
                    return Err(self.unexpected(Err(e)).await);
                }
                self.check_partial().await
            }
            result = operation => match result {
                Ok(()) => Ok(()),
                Err(e) => Err(self.fail(e).await),
            }
        }
    }

    async fn write_response(&mut self, message: Control) -> Result<(), Failure> {
        let frame = PendingFrame::control(&message).map_err(Failure::Io)?;
        self.guard_boundary(std::future::ready(Ok(()))).await?;
        self.write_guarded(frame).await?;
        self.check_partial().await
    }

    pub(super) async fn send_accept(&mut self, items: Vec<Accepted>) -> Result<(), Failure> {
        self.write_response(Control::Accept { items }).await
    }

    pub(super) async fn receive_body(&mut self, mut sink: ItemSink) -> Result<(), Failure> {
        while sink.remaining() != 0 {
            let body = match self.frames.read(&mut self.rx).await {
                Ok(body) if body[0] == 1 => body,
                Ok(body) => return Err(self.unexpected(Control::decode(&body)).await),
                Err(e) => return Err(self.unexpected(Err(e)).await),
            };
            // 正常路径先写完当前块。短写挂起时，仍能处理断开和取消，
            // 若帧头已足以确定越界，不必等待挂起的写入或读取违规载荷。
            let remaining = sink.remaining();
            let write = sink.write_frame(&body);
            tokio::pin!(write);
            let result = tokio::select! {
                biased;
                result = &mut write => result,
                kind = self.frames.read_kind(&mut self.rx) => match kind {
                    Ok(FrameKind::Data { payload_len }) => {
                        if data_parts(&body).is_ok_and(|(_, current)| (current.len() + payload_len) as u64 <= remaining) {
                            write.await
                        } else {
                            Err(Failure::Protocol)
                        }
                    }
                    Ok(FrameKind::Control) => {
                        let message = read_control(&mut self.frames, &mut self.rx).await;
                        return Err(self.unexpected(message).await);
                    }
                    Err(e) => return Err(self.unexpected(Err(e)).await),
                }
            };
            if let Err(e) = result {
                return Err(self.fail(e).await);
            }
        }

        self.guard_boundary(sink.finish()).await
    }

    pub(super) async fn send_receipt(&mut self, index: u32) -> Result<(), Failure> {
        self.write_response(Control::ItemReceived { index }).await
    }
}

pub(super) async fn outbound(ep: Arc<Endpoint>, job: Job, emit: Emit) {
    let transfer_id = job.offer.transfer_id;
    let report = |state| emit(TransferEvent::State { transfer_id, state });
    report(TransferState::Connecting);
    let conn = match ep.connect(&job.target_id, job.addr).await {
        Err(e) => {
            drop(job);
            report(TransferState::Failed(Failure::Connect(e)));
            return;
        }
        Ok(conn) => conn,
    };
    let (rx, tx) = split(conn.into_parts().1);
    let mut session = DataSession::new(FrameReader::default(), rx, tx);
    let result = send_offer(&mut session, job, report).await;
    report(result.unwrap_or_else(TransferState::Failed));
    session.close().await;
}

async fn send_offer(
    session: &mut DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    job: Job,
    report: impl Fn(TransferState),
) -> Result<TransferState, Failure> {
    write_frame(&mut session.tx, job.frame)
        .await
        .map_err(Failure::Io)?;
    report(TransferState::Waiting);
    let items = match read_control(&mut session.frames, &mut session.rx).await {
        Ok(Control::Reject { reason }) => return Ok(TransferState::Rejected(reason)),
        Ok(Control::Accept { items }) => items,
        other => return Err(session.unexpected(other).await),
    };
    if items.is_empty() {
        return Ok(TransferState::Rejected(RejectReason::Declined));
    }
    let selected = match select_sources(job.offer, job.sources, items) {
        Ok(items) => items,
        Err(e) => return Err(session.fail(e).await),
    };
    report(TransferState::Sending);
    session.send_items(selected).await?;
    Ok(TransferState::Completed)
}

pub(super) async fn inbound(conn: Connection, emit: Emit) {
    let (peer_id, stream) = conn.into_parts();
    let (rx, tx) = split(stream);
    let mut session = DataSession::new(FrameReader::default(), rx, tx);
    let result = receive(&mut session, peer_id, &emit).await;
    if let Some((transfer_id, state)) = result {
        emit(TransferEvent::State { transfer_id, state });
    }
    session.close().await;
}

/// 只有整单通过校验并进入 Waiting 后，才有向调用方报告的终态。
async fn receive(
    session: &mut DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    peer_id: String,
    emit: &Emit,
) -> Option<(Uuid, TransferState)> {
    let first = read_control(&mut session.frames, &mut session.rx)
        .await
        .and_then(|message| {
            if let Control::Offer(offer) = &message {
                offer.validate()?;
            }
            Ok(message)
        });
    let offer = match first {
        Ok(Control::Offer(offer)) => offer,
        Err(WireError::Invalid) => {
            let _ = write_control(
                &mut session.tx,
                Control::Reject {
                    reason: RejectReason::Invalid,
                },
            )
            .await;
            return None;
        }
        other => {
            session.unexpected(other).await;
            return None;
        }
    };

    let offer = Arc::new(offer);
    let transfer_id = offer.transfer_id;
    let (reply, decision) = oneshot::channel();
    emit(TransferEvent::State {
        transfer_id,
        state: TransferState::Waiting,
    });
    emit(TransferEvent::Incoming(Incoming {
        peer_id,
        offer: offer.clone(),
        reply,
    }));

    let decision = tokio::select! {
        biased;
        message = read_control(&mut session.frames, &mut session.rx) => {
            return Some((transfer_id, TransferState::Failed(session.unexpected(message).await)));
        }
        result = decision => result,
    };
    let end = match decision {
        Ok(Decision::Decline) => {
            let reason = RejectReason::Declined;
            match write_control(&mut session.tx, Control::Reject { reason }).await {
                Ok(()) => TransferState::Rejected(reason),
                Err(e) => TransferState::Failed(Failure::Io(e)),
            }
        }
        Ok(Decision::Accept(mut items)) => {
            let result = async {
                let item = items.pop().ok_or(Failure::DecisionDropped)?;
                let [entry] = offer.items.as_slice() else {
                    return Err(Failure::DecisionDropped);
                };
                let index = entry.index;
                if item.index != index {
                    return Err(Failure::DecisionDropped);
                }
                session
                    .send_accept(vec![Accepted { index, offset: 0 }])
                    .await?;
                emit(TransferEvent::State {
                    transfer_id,
                    state: TransferState::Receiving,
                });
                session
                    .receive_body(ItemSink::new(item, entry.size))
                    .await?;
                session.send_receipt(index).await?;
                Ok(TransferState::Completed)
            }
            .await;
            result.unwrap_or_else(TransferState::Failed)
        }
        Err(_) => TransferState::Failed(Failure::DecisionDropped),
    };
    Some((transfer_id, end))
}

#[cfg(test)]
mod tests;
