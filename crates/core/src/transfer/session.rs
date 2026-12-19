use super::cancel::{Active, Lease, Stop};
use super::candidates;
use super::frame::{FrameKind, FrameReader, PendingFrame, WireError, data_parts};
use super::item::{ItemSink, ItemSource};
use super::protocol::{Accepted, CancelReason, Control};
use super::service::{Decision, Emit, Job, select_sources};
use super::{
    Connection, Endpoint, Failure, Incoming, IncomingItem, Offer, OutgoingItem, RejectReason,
    TransferEvent, TransferSide, TransferState,
};
use std::collections::{BTreeMap, VecDeque};
use std::future::{pending, ready};
use std::io;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, split};
use tokio::sync::oneshot;
use tokio::time::Instant;

mod ending;
mod timing;
use ending::FrameWriter;
pub(super) use ending::SessionError;
use timing::{Expiry, Phase, wait_until};

type Outcome = Result<TransferState, SessionError>;
type Sources = Vec<Box<dyn AsyncRead + Unpin + Send>>;

async fn read_control(
    reader: &mut FrameReader,
    stream: &mut (impl AsyncRead + Unpin),
) -> Result<Control, WireError> {
    Control::decode(&reader.read(stream).await?)
}

enum Step<I, T> {
    Read(I),
    Work(T),
    Flushed(io::Result<()>),
    PingDue,
    Expired(Expiry),
}

#[derive(Clone, Copy)]
enum Priority {
    Read,
    Work,
}

// 一轮处理一帧或一项本地操作，活动时间更新后重新计算期限。
async fn step<I, T>(
    tx: &mut FrameWriter<impl AsyncWrite + Unpin>,
    phase: Phase,
    read: impl Future<Output = I>,
    work: impl Future<Output = T>,
    priority: Priority,
) -> Step<I, T> {
    let writing_since = tx.writing_since();
    let (deadline, expiry) = tx.timing.deadline(phase, writing_since);
    let ping_at = tx.timing.ping_at();
    let io = async {
        let write = tx.flush_frame();
        let ping = wait_until(ping_at);
        tokio::pin!(read, work, write, ping);
        match priority {
            Priority::Read => tokio::select! {
                biased;
                result = &mut read => Step::Read(result),
                result = &mut work => Step::Work(result),
                result = &mut write, if writing_since.is_some() => Step::Flushed(result),
                () = &mut ping, if writing_since.is_none() => Step::PingDue,
            },
            Priority::Work => tokio::select! {
                biased;
                result = &mut work => Step::Work(result),
                result = &mut write, if writing_since.is_some() => Step::Flushed(result),
                () = &mut ping, if writing_since.is_none() => Step::PingDue,
                result = &mut read => Step::Read(result),
            },
        }
    };
    tokio::select! {
        biased;
        () = wait_until(deadline) => Step::Expired(expiry),
        result = io => result,
    }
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
    last_index: Option<u32>,
}

impl ReceiptQueue {
    fn push(&mut self, index: u32) {
        self.indices.push_back(index);
    }

    fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    async fn write_one(&mut self, tx: &mut FrameWriter<impl AsyncWrite + Unpin>) -> io::Result<()> {
        if tx.is_ping() {
            tx.flush_frame().await?;
        }
        if tx.is_idle() {
            let index = self.indices[0];
            let frame = PendingFrame::control(&Control::ItemReceived { index })?;
            if self.last_index == Some(index) {
                tx.begin_terminal(frame);
            } else {
                tx.begin(frame);
            }
        }
        tx.flush_frame().await?;
        self.indices.pop_front();
        Ok(())
    }

    /// 读流或落地端挂起时继续写回执。切换方向不会重启读写操作。
    async fn drive<T>(
        &mut self,
        tx: &mut FrameWriter<impl AsyncWrite + Unpin>,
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

/// 一条连接始终只有一个读游标和一个写者。
pub(super) struct DataSession<R, W> {
    frames: FrameReader,
    rx: R,
    tx: FrameWriter<W>,
    receipts: Receipts,
    queue: ReceiptQueue,
    next_data: Option<(u32, u64)>,
    buffered: Option<Vec<u8>>,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> DataSession<R, W> {
    #[cfg(test)]
    pub(super) fn new(frames: FrameReader, rx: R, tx: W) -> Self {
        Self::with_writer(frames, rx, FrameWriter::new(tx))
    }

    fn at(frames: FrameReader, rx: R, tx: W, established: Instant) -> Self {
        Self::with_writer(frames, rx, FrameWriter::at(tx, established))
    }

    fn with_writer(frames: FrameReader, rx: R, tx: FrameWriter<W>) -> Self {
        Self {
            frames,
            rx,
            tx,
            receipts: Receipts::default(),
            queue: ReceiptQueue::default(),
            next_data: None,
            buffered: None,
        }
    }

    pub(super) async fn close(self) {
        self.end(None).await;
    }

    async fn end(mut self, notice: Option<CancelReason>) {
        if self.tx.waits_for_peer() {
            // 丢弃拒绝后仍在途的心跳，避免 TCP 复位冲掉已刷新的拒绝帧。
            self.tx
                .end_with(notice, async move {
                    let mut bytes = [0; 4096];
                    while matches!(self.rx.read(&mut bytes).await, Ok(n) if n != 0) {}
                })
                .await;
        } else {
            drop(self.rx);
            self.tx.end(notice).await;
        }
    }

    async fn write_offer(
        &mut self,
        lease: &mut Lease,
        frame: PendingFrame,
    ) -> Result<io::Result<()>, Stop> {
        self.tx.begin(frame);
        let result = lease.race(self.tx.flush_with_timeout()).await;
        if !matches!(&result, Ok(Ok(()))) {
            // 首帧未刷新时，对端还没有可以取消的会话。
            self.tx.abort();
        }
        result
    }

    fn defer_reject(&mut self, reason: RejectReason) -> Result<(), Failure> {
        self.tx.defer_notice(
            PendingFrame::control(&Control::Reject { reason }).map_err(Failure::Io)?,
            reason == RejectReason::Timeout,
        );
        Ok(())
    }

    fn received(&mut self) {
        self.tx.timing.rx = Instant::now();
    }

    fn received_ping(&mut self) {
        self.received();
        #[cfg(test)]
        wait_tests::decoded_ping();
    }

    fn timed_out(&mut self) -> SessionError {
        self.tx.abort();
        Failure::Io(io::ErrorKind::TimedOut.into()).into()
    }

    async fn read_first(&mut self) -> Option<Offer> {
        let established = self.tx.timing.rx;
        let (deadline, _) = self.tx.timing.deadline(Phase::First(established), None);
        tokio::select! {
            biased;
            () = wait_until(deadline) => {
                self.tx.abort();
                None
            }
            message = read_control(&mut self.frames, &mut self.rx) => match message {
                Ok(Control::Offer(offer)) => {
                    self.received();
                    Some(offer)
                }
                other => {
                    self.unexpected(other).await;
                    None
                }
            },
        }
    }

    async fn wait_local(
        &mut self,
        since: Instant,
        mut decision: oneshot::Receiver<Decision>,
    ) -> Result<Option<Decision>, SessionError> {
        let mut priority = Priority::Read;
        loop {
            match step(
                &mut self.tx,
                Phase::Local(since),
                read_control(&mut self.frames, &mut self.rx),
                &mut decision,
                priority,
            )
            .await
            {
                Step::Read(Ok(Control::Ping)) => {
                    self.received_ping();
                    priority = Priority::Work;
                }
                Step::Read(other) => return Err(self.unexpected(other).await),
                Step::Work(result) => {
                    return result
                        .map(Some)
                        .map_err(|_| Failure::DecisionDropped.into());
                }
                Step::Flushed(result) => result.map_err(Failure::Io)?,
                Step::PingDue => self.tx.begin_ping().map_err(Failure::Io)?,
                Step::Expired(Expiry::Reject) => return Ok(None),
                Step::Expired(_) => return Err(self.timed_out()),
            }
        }
    }

    async fn wait_remote(&mut self, since: Instant) -> Result<Control, SessionError> {
        self.read_response(Phase::Remote(since)).await
    }

    async fn read_response(&mut self, phase: Phase) -> Result<Control, SessionError> {
        let mut priority = Priority::Read;
        loop {
            match step(
                &mut self.tx,
                phase,
                read_control(&mut self.frames, &mut self.rx),
                pending::<()>(),
                priority,
            )
            .await
            {
                Step::Read(Ok(Control::Ping)) => {
                    self.received_ping();
                    priority = Priority::Work;
                    if matches!(phase, Phase::Active) {
                        // 进入新阶段时只消化原阶段已经读到的半帧。
                        return Ok(Control::Ping);
                    }
                }
                Step::Read(Ok(message @ (Control::Accept { .. } | Control::Reject { .. })))
                    if matches!(phase, Phase::Remote(_)) =>
                {
                    self.received();
                    return Ok(message);
                }
                Step::Read(other) => return Err(self.unexpected(other).await),
                Step::Flushed(result) => result.map_err(Failure::Io)?,
                Step::PingDue => self.tx.begin_ping().map_err(Failure::Io)?,
                Step::Expired(Expiry::GiveUp) => {
                    self.tx.abort();
                    return Err(Failure::DecisionTimeout.into());
                }
                Step::Expired(_) => return Err(self.timed_out()),
                Step::Work(()) => unreachable!(),
            }
        }
    }

    async fn fail(&mut self, failure: Failure) -> SessionError {
        let reason = match failure {
            Failure::Storage(_) => CancelReason::Storage,
            Failure::Protocol => CancelReason::Protocol,
            _ => return failure.into(),
        };
        self.tx.try_notice(reason).await;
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

    async fn write_guarded(&mut self, frame: PendingFrame) -> Result<(), SessionError> {
        if self.tx.is_ping() {
            self.flush_guarded().await?;
        }
        self.tx.begin(frame);
        self.flush_guarded().await
    }

    async fn flush_guarded(&mut self) -> Result<(), SessionError> {
        tokio::select! {
            biased;
            message = self.receipts.read_until(&mut self.frames, &mut self.rx, None) => {
                Err(self.unexpected(message).await)
            }
            result = self.tx.flush_with_timeout() => Ok(result.map_err(Failure::Io)?),
        }
    }

    // 已在前一阶段开头的消息不能被下一阶段当作合法输入。
    async fn check_partial(&mut self) -> Result<(), SessionError> {
        if self.frames.has_partial() {
            self.read_response(Phase::Active).await?;
        }
        Ok(())
    }

    pub(super) async fn send_items(
        &mut self,
        items: Vec<(u32, OutgoingItem)>,
    ) -> Result<(), SessionError> {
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
        tokio::pin!(operation);
        loop {
            tokio::select! {
                biased;
                started = self.queue.drive(&mut self.tx, self.frames.wait_start(&mut self.rx)) => {
                    if let Err(e) = started? {
                        return Err(self.unexpected(Err(e)).await);
                    }
                    self.check_partial().await?;
                }
                result = &mut operation => return match result {
                    Ok(()) => Ok(()),
                    Err(e) => Err(self.fail(e).await),
                }
            }
        }
    }

    pub(super) async fn send_accept(&mut self, items: Vec<Accepted>) -> Result<(), SessionError> {
        self.write_response(Control::Accept { items }).await
    }

    async fn write_response(&mut self, message: Control) -> Result<(), SessionError> {
        let terminal = matches!(message, Control::Reject { .. });
        let frame = PendingFrame::control(&message).map_err(Failure::Io)?;
        self.guard_boundary(ready(Ok(()))).await?;
        if self.tx.is_ping() {
            self.flush_response().await?;
        }
        if terminal {
            self.tx.begin_terminal(frame);
        } else {
            self.tx.begin(frame);
        }
        self.flush_response().await?;
        if !terminal {
            self.check_partial().await?;
        }
        Ok(())
    }

    async fn flush_response(&mut self) -> Result<(), SessionError> {
        loop {
            match step(
                &mut self.tx,
                Phase::Active,
                read_control(&mut self.frames, &mut self.rx),
                pending::<()>(),
                Priority::Read,
            )
            .await
            {
                Step::Read(Ok(Control::Ping)) => self.received_ping(),
                Step::Read(other) => return Err(self.unexpected(other).await),
                Step::Flushed(result) => return Ok(result.map_err(Failure::Io)?),
                Step::Expired(_) => return Err(self.timed_out()),
                Step::PingDue | Step::Work(()) => unreachable!(),
            }
        }
    }

    pub(super) async fn receive_items(
        &mut self,
        items: Vec<(IncomingItem, u64)>,
    ) -> Result<(), SessionError> {
        self.queue.last_index = items.last().map(|(item, _)| item.index);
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
    let Job {
        mut lease,
        target_id,
        candidates,
        offer,
        frame,
        sources,
    } = job;
    let transfer_id = offer.transfer_id;
    let report = |state| emit(TransferEvent::State { transfer_id, state });
    report(TransferState::Connecting);
    let mut session = None;
    let result = async {
        let connection = lease
            .race(candidates::connect_first(&candidates, |addr| {
                ep.connect(&target_id, addr)
            }))
            .await;
        drop(ep);
        let conn = match connection? {
            Ok(conn) => conn,
            Err(e) => return Ok(Err(Failure::Connect(e).into())),
        };
        let established = Instant::now();
        let (rx, tx) = split(conn.into_parts().1);
        let session = session.insert(DataSession::at(FrameReader::default(), rx, tx, established));
        if let Err(e) = session.write_offer(&mut lease, frame).await? {
            return Ok(Err(Failure::Io(e).into()));
        }
        lease
            .race(send_after_offer(session, offer, sources, &report))
            .await
    }
    .await;
    finish(
        lease,
        result,
        TransferSide::Sender,
        report,
        async move |notice| {
            if let Some(session) = session {
                session.end(notice).await;
            }
        },
    )
    .await;
}

async fn send_after_offer(
    session: &mut DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    offer: Offer,
    sources: Sources,
    report: impl Fn(TransferState),
) -> Outcome {
    let since = session.tx.timing.tx;
    report(TransferState::Waiting);
    let items = match session.wait_remote(since).await? {
        Control::Reject { reason } => return Ok(TransferState::Rejected(reason)),
        Control::Accept { items } => items,
        _ => unreachable!("只返回接收方的决定"),
    };
    if items.is_empty() {
        return Ok(TransferState::Rejected(RejectReason::Declined));
    }
    let selected = match select_sources(offer, sources, items) {
        Ok(items) => items,
        Err(e) => return Err(session.fail(e).await),
    };
    report(TransferState::Sending);
    session.send_items(selected).await?;
    Ok(TransferState::Completed)
}

pub(super) async fn inbound(conn: Connection, emit: Emit, active: Active, established: Instant) {
    let (peer_id, stream) = conn.into_parts();
    let (rx, tx) = split(stream);
    let mut session = DataSession::at(FrameReader::default(), rx, tx, established);
    let (mut lease, request, decision) = tokio::select! {
        biased;
        () = active.stopped() => return,
        registration = register_offer(&mut session, peer_id, &active) => match registration {
            Some(registration) => registration,
            None => {
                tokio::select! {
                    biased;
                    () = active.stopped() => {}
                    () = session.close() => {}
                }
                return;
            }
        },
    };
    let transfer_id = request.offer.transfer_id;
    let report = |state| emit(TransferEvent::State { transfer_id, state });
    let result = lease
        .race(async {
            let since = Instant::now();
            report(TransferState::Waiting);
            emit(TransferEvent::Incoming(request));
            receive(&mut session, since, decision, &report).await
        })
        .await;
    finish(
        lease,
        result,
        TransferSide::Receiver,
        report,
        async move |notice| {
            session.end(notice).await;
        },
    )
    .await;
}

async fn register_offer(
    session: &mut DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    peer_id: String,
    active: &Active,
) -> Option<(Lease, Incoming, oneshot::Receiver<Decision>)> {
    let offer = session.read_first().await?;
    let (reply, decision) = oneshot::channel();
    let request = match Incoming::new(peer_id, offer, reply) {
        Ok(request) => request,
        Err(WireError::Invalid) => {
            if !active.is_stopped() {
                let _ = session.defer_reject(RejectReason::Invalid);
            }
            return None;
        }
        Err(e) => {
            session.unexpected(Err(e)).await;
            return None;
        }
    };
    let id = request.offer.transfer_id;
    if let Some(lease) = active.register(id) {
        return Some((lease, request, decision));
    }
    drop((request, decision));
    if !active.is_stopped() {
        let _ = session.defer_reject(RejectReason::Invalid);
    }
    None
}

async fn receive(
    session: &mut DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    since: Instant,
    decision: oneshot::Receiver<Decision>,
    report: impl Fn(TransferState),
) -> Outcome {
    match session.wait_local(since, decision).await? {
        Some(Decision::Decline) => {
            let reason = RejectReason::Declined;
            session.write_response(Control::Reject { reason }).await?;
            Ok(TransferState::Rejected(reason))
        }
        Some(Decision::Accept(items)) => {
            let accepted = items
                .iter()
                .map(|(item, _)| Accepted {
                    index: item.index,
                    offset: 0,
                })
                .collect();
            session.send_accept(accepted).await?;
            report(TransferState::Receiving);
            session.receive_items(items).await?;
            Ok(TransferState::Completed)
        }
        None => {
            let reason = RejectReason::Timeout;
            session.defer_reject(reason)?;
            Ok(TransferState::Rejected(reason))
        }
    }
}

async fn finish(
    mut lease: Lease,
    result: Result<Outcome, Stop>,
    side: TransferSide,
    report: impl FnOnce(TransferState),
    end: impl AsyncFnOnce(Option<CancelReason>),
) {
    lease.seal();
    let peer = match side {
        TransferSide::Sender => TransferSide::Receiver,
        TransferSide::Receiver => TransferSide::Sender,
    };
    let (state, notice, ack) = match result {
        Ok(result) => (result.unwrap_or_else(|e| e.into_state(peer)), None, None),
        Err(stop) => {
            let (reason, ack) = match stop {
                Stop::User(ack) => (CancelReason::User, Some(ack)),
                Stop::Shutdown => (CancelReason::Shutdown, None),
            };
            (
                TransferState::Cancelled { by: side, reason },
                Some(reason),
                ack,
            )
        }
    };
    report(state);
    end(notice).await;
    drop(lease);
    if let Some(ack) = ack {
        let _ = ack.send(());
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cancel_local;

#[cfg(test)]
mod wait_tests;
