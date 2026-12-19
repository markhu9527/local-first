use super::candidates;
use super::frame::{FrameKind, FrameReader, PendingFrame, WireError, data_parts};
use super::item::{ItemSink, ItemSource};
use super::protocol::{Accepted, CancelReason, Control};
use super::service::{Decision, Emit, Job, select_sources};
use super::{
    Connection, Endpoint, Failure, Incoming, IncomingItem, OutgoingItem, RejectReason,
    TransferEvent, TransferSide, TransferState,
};
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, split};
use tokio::sync::oneshot;
use tokio::time::timeout;
use uuid::Uuid;

mod ending;
pub(super) use ending::SessionError;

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

/// 队列只存已完成的序号。队首帧跨短写和刷新保留，成功后才出队。
#[derive(Default)]
struct ReceiptQueue {
    indices: VecDeque<u32>,
    frame: Option<PendingFrame>,
}

impl ReceiptQueue {
    fn push(&mut self, index: u32) {
        self.indices.push_back(index);
    }

    fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    fn started(&self) -> bool {
        self.frame.as_ref().is_some_and(PendingFrame::started)
    }

    async fn write_one(&mut self, tx: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        let frame = match &mut self.frame {
            Some(frame) => frame,
            slot => slot.insert(PendingFrame::control(&Control::ItemReceived {
                index: self.indices[0],
            })?),
        };
        frame.write_to(tx).await?;
        self.frame = None;
        self.indices.pop_front();
        Ok(())
    }

    /// 读流或落地端挂起时继续写回执。切换方向不会重启读写操作。
    async fn drive<T>(
        &mut self,
        tx: &mut (impl AsyncWrite + Unpin),
        operation: impl Future<Output = T>,
    ) -> Result<T, Failure> {
        tokio::pin!(operation);
        while !self.is_empty() {
            tokio::select! {
                biased;
                result = &mut operation => return Ok(result),
                result = self.write_one(tx) => result.map_err(Failure::Io)?,
            }
        }
        Ok(operation.await)
    }
}

/// 一条连接始终只有一个读游标和一个写者。半帧被打断后直接释放连接。
pub(super) struct DataSession<R, W> {
    frames: FrameReader,
    rx: R,
    tx: W,
    receipts: Receipts,
    queue: ReceiptQueue,
    next_data: Option<(u32, u64)>,
    buffered: Option<Vec<u8>>,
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
            queue: ReceiptQueue::default(),
            next_data: None,
            buffered: None,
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

    async fn fail(&mut self, failure: Failure) -> SessionError {
        if self.queue.started() {
            self.closing = Closing::Abort;
        }
        let reason = match failure {
            Failure::Storage(_) => CancelReason::Storage,
            Failure::Protocol => CancelReason::Protocol,
            _ => return failure.into(),
        };
        if matches!(self.closing, Closing::Graceful)
            && let Ok(mut frame) = PendingFrame::control(&Control::Cancel { reason })
        {
            // 对端不读时也应立即释放源或落地端并报告原始错误。
            self.closing = tokio::select! {
                biased;
                result = frame.write_to(&mut self.tx) => match result {
                    Ok(()) => Closing::Graceful,
                    Err(_) => Closing::Abort,
                },
                _ = std::future::ready(()) => Closing::ResumeCancel(frame),
            };
        }
        failure.into()
    }

    /// 远端取消和网络错误直接返回，本地发现违规才发取消帧。
    async fn unexpected(&mut self, message: Result<Control, WireError>) -> SessionError {
        match message {
            Err(WireError::Io(e)) => Failure::Io(e).into(),
            Ok(Control::Cancel { reason }) => SessionError::Peer(reason),
            _ => self.fail(Failure::Protocol).await,
        }
    }

    async fn write_guarded(&mut self, mut frame: PendingFrame) -> Result<(), SessionError> {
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
                Ok(result.map_err(Failure::Io)?)
            }
        }
    }

    // 已在前一阶段开头的消息不能被下一阶段当作合法输入。
    async fn check_partial(&mut self) -> Result<(), SessionError> {
        if self.frames.has_partial() {
            let message = read_control(&mut self.frames, &mut self.rx).await;
            return Err(self.unexpected(message).await);
        }
        Ok(())
    }

    pub(super) async fn send_items(
        &mut self,
        items: Vec<(u32, OutgoingItem)>,
    ) -> Result<(), SessionError> {
        let result = self.send_all(items).await;
        self.finish_batch(result).await
    }

    async fn send_all(&mut self, items: Vec<(u32, OutgoingItem)>) -> Result<(), SessionError> {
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

    pub(super) async fn send_body(&mut self, mut source: ItemSource) -> Result<(), SessionError> {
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

    pub(super) async fn expect_receipt(&mut self, index: u32) -> Result<(), SessionError> {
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
    ) -> Result<(), SessionError> {
        tokio::select! {
            biased;
            started = self.queue.drive(&mut self.tx, self.frames.wait_start(&mut self.rx)) => {
                if let Err(e) = started? {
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

    pub(super) async fn send_accept(&mut self, items: Vec<Accepted>) -> Result<(), SessionError> {
        let frame = PendingFrame::control(&Control::Accept { items }).map_err(Failure::Io)?;
        self.guard_boundary(std::future::ready(Ok(()))).await?;
        self.write_guarded(frame).await?;
        self.check_partial().await
    }

    pub(super) async fn receive_items(
        &mut self,
        items: Vec<(IncomingItem, u64)>,
    ) -> Result<(), SessionError> {
        let result = self.receive_all(items).await;
        self.finish_batch(result).await
    }

    async fn finish_batch(&mut self, result: Result<(), SessionError>) -> Result<(), SessionError> {
        if result.is_err() {
            // 对端可能已停读。只在帧边界尝试关闭一次，不续写队列或受阻的取消帧。
            if !self.queue.started() && matches!(self.closing, Closing::Graceful) {
                tokio::select! {
                    biased;
                    _ = self.tx.shutdown() => {}
                    _ = std::future::ready(()) => {}
                }
            }
            self.queue = ReceiptQueue::default();
            self.closing = Closing::Abort;
        }
        result
    }

    async fn receive_all(&mut self, items: Vec<(IncomingItem, u64)>) -> Result<(), SessionError> {
        let next_data = |rest: &[(IncomingItem, u64)]| {
            rest.iter()
                .find(|(_, size)| *size != 0)
                .map(|(item, size)| (item.index, *size))
        };
        // 每段连续空条目只扫描一次。空条目不消费暂存帧。
        self.next_data = next_data(&items);
        let mut items = items.into_iter();
        while let Some((item, size)) = items.next() {
            let index = item.index;
            if size != 0 {
                self.next_data = next_data(items.as_slice());
            }
            self.receive_body(ItemSink::new(item, size)).await?;
            self.send_receipt(index).await?;
        }
        while !self.queue.is_empty() {
            tokio::select! {
                biased;
                message = read_control(&mut self.frames, &mut self.rx) => {
                    return Err(self.unexpected(message).await);
                }
                written = self.queue.write_one(&mut self.tx) => written.map_err(Failure::Io)?,
            }
        }
        self.check_partial().await
    }

    async fn read_data(&mut self) -> Result<Vec<u8>, SessionError> {
        let read = self.frames.read(&mut self.rx);
        match self.queue.drive(&mut self.tx, read).await? {
            Ok(body) if body[0] == 1 => Ok(body),
            Ok(body) => Err(self.unexpected(Control::decode(&body)).await),
            Err(e) => Err(self.unexpected(Err(e)).await),
        }
    }

    // 落地端挂起时最多暂存一帧，先校验帧头以免等待违规帧的载荷。
    async fn preview_next(&mut self, next: Option<(u32, u64)>) -> Result<(), SessionError> {
        if self.buffered.is_some() {
            return Ok(());
        }
        let kind = self
            .queue
            .drive(&mut self.tx, self.frames.read_kind(&mut self.rx))
            .await?;
        let (index, size) = match kind {
            Ok(FrameKind::Data { payload_len }) => match next {
                Some((index, size)) if payload_len as u64 <= size => (index, size),
                _ => return Err(self.fail(Failure::Protocol).await),
            },
            Ok(FrameKind::Control) => {
                let message = self
                    .queue
                    .drive(&mut self.tx, read_control(&mut self.frames, &mut self.rx))
                    .await?;
                return Err(self.unexpected(message).await);
            }
            Err(e) => return Err(self.unexpected(Err(e)).await),
        };
        let body = self.read_data().await?;
        if !data_parts(&body).is_ok_and(|(i, data)| i == index && data.len() as u64 <= size) {
            return Err(self.fail(Failure::Protocol).await);
        }
        self.buffered = Some(body);
        Ok(())
    }

    pub(super) async fn receive_body(&mut self, mut sink: ItemSink) -> Result<(), SessionError> {
        while sink.remaining() != 0 {
            let body = match self.buffered.take() {
                Some(body) => body,
                None => self.read_data().await?,
            };
            // 正常路径先写完当前块。短写挂起时，仍能处理断开和取消，
            // 若帧头已足以确定越界，不必等待挂起的写入或读取违规载荷。
            let remaining = sink.remaining();
            let write = sink.write_frame(&body);
            tokio::pin!(write);
            let result = tokio::select! {
                biased;
                result = &mut write => result,
                preview = async {
                    let next = match data_parts(&body) {
                        Ok((index, bytes)) if (bytes.len() as u64) < remaining => {
                            Some((index, remaining - bytes.len() as u64))
                        }
                        _ => self.next_data,
                    };
                    self.preview_next(next).await
                } => {
                    preview?;
                    self.queue.drive(&mut self.tx, write).await?
                }
            };
            if let Err(e) = result {
                return Err(self.fail(e).await);
            }
        }

        if self.next_data.is_none() {
            return self.guard_boundary(sink.finish()).await;
        }
        // 半帧由 reader 保留，不妨碍发布和回执。
        let finish = sink.finish();
        tokio::pin!(finish);
        let result = tokio::select! {
            biased;
            preview = self.preview_next(self.next_data) => {
                preview?;
                self.queue.drive(&mut self.tx, finish).await?
            }
            result = &mut finish => result,
        };
        match result {
            Ok(()) => Ok(()),
            Err(e) => Err(self.fail(e).await),
        }
    }

    pub(super) async fn send_receipt(&mut self, index: u32) -> Result<(), SessionError> {
        self.queue.push(index);
        tokio::select! {
            biased;
            result = self.queue.write_one(&mut self.tx) => Ok(result.map_err(Failure::Io)?),
            _ = std::future::ready(()) => Ok(()),
        }
    }
}

pub(super) async fn outbound(ep: Arc<Endpoint>, job: Job, emit: Emit) {
    let transfer_id = job.offer.transfer_id;
    let report = |state| emit(TransferEvent::State { transfer_id, state });
    report(TransferState::Connecting);
    let connection =
        candidates::connect_first(&job.candidates, |addr| ep.connect(&job.target_id, addr)).await;
    let conn = match connection {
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
    report(result.unwrap_or_else(|e| e.into_state(TransferSide::Receiver)));
    session.close().await;
}

async fn send_offer(
    session: &mut DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    job: Job,
    report: impl Fn(TransferState),
) -> Result<TransferState, SessionError> {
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
    let offer = match read_control(&mut session.frames, &mut session.rx).await {
        Ok(Control::Offer(offer)) => offer,
        other => {
            session.unexpected(other).await;
            return None;
        }
    };
    let transfer_id = offer.transfer_id;
    let (reply, decision) = oneshot::channel();
    let request = match Incoming::new(peer_id, offer, reply) {
        Ok(request) => request,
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
        Err(e) => {
            session.unexpected(Err(e)).await;
            return None;
        }
    };

    emit(TransferEvent::State {
        transfer_id,
        state: TransferState::Waiting,
    });
    emit(TransferEvent::Incoming(request));

    let decision = tokio::select! {
        biased;
        message = read_control(&mut session.frames, &mut session.rx) => {
            return Some((transfer_id, session.unexpected(message).await.into_state(TransferSide::Sender)));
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
        Ok(Decision::Accept(items)) => {
            let result = async {
                let accepted = items
                    .iter()
                    .map(|(item, _)| Accepted {
                        index: item.index,
                        offset: 0,
                    })
                    .collect();
                session.send_accept(accepted).await?;
                emit(TransferEvent::State {
                    transfer_id,
                    state: TransferState::Receiving,
                });
                session.receive_items(items).await?;
                Ok(TransferState::Completed)
            }
            .await;
            result.unwrap_or_else(|e: SessionError| e.into_state(TransferSide::Sender))
        }
        Err(_) => TransferState::Failed(Failure::DecisionDropped),
    };
    Some((transfer_id, end))
}

#[cfg(test)]
mod tests;
