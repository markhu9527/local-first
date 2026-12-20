use super::admission::Inbound;
use super::cancel::{Active, Lease, Stop};
use super::candidates;
use super::frame::{FrameKind, FrameReader, PendingFrame, WireError, data_parts};
use super::item::{ItemSink, ItemSource};
use super::progress::Progress;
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
use tokio::sync::{SemaphorePermit, oneshot};
use tokio::time::Instant;
use uuid::Uuid;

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
    Wire,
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
            Priority::Wire => tokio::select! {
                biased;
                result = &mut write, if writing_since.is_some() => Step::Flushed(result),
                () = &mut ping, if writing_since.is_none() => Step::PingDue,
                result = &mut read => Step::Read(result),
                result = &mut work => Step::Work(result),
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
    async fn read(
        &mut self,
        frames: &mut FrameReader,
        rx: &mut (impl AsyncRead + Unpin),
    ) -> Result<Control, WireError> {
        // 半帧可能跨过多次短写甚至多个条目，保留首字节到达时的上限。
        if !frames.has_partial() {
            self.at_frame_start = self.sent_through;
        }
        read_control(frames, rx).await
    }

    fn record(&mut self, index: u32) -> Result<(), Failure> {
        let zero = self.pending.remove(&index).ok_or(Failure::Protocol)?;
        if !zero && self.at_frame_start < Some(index) {
            return Err(Failure::Protocol);
        }
        Ok(())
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

    fn begin_next(&self, tx: &mut FrameWriter<impl AsyncWrite + Unpin>) -> io::Result<()> {
        if tx.is_idle()
            && let Some(&index) = self.indices.front()
        {
            let frame = PendingFrame::control(&Control::ItemReceived { index })?;
            if self.last_index == Some(index) {
                tx.begin_terminal(frame);
            } else {
                tx.begin(frame);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SendUntil {
    Source,
    Flush,
    Receipt(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReceiveUntil {
    Data,
    Write,
    Publish,
    Receipts,
}

enum Arrival {
    Started,
    Kind(FrameKind),
    Body(Vec<u8>),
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
    progress: Option<Progress>,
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
            progress: None,
        }
    }

    pub(super) async fn close(self) {
        self.end(None).await;
    }

    async fn end(mut self, notice: Option<CancelReason>) {
        if notice.is_some() || self.tx.waits_for_peer() {
            // 丢弃在途输入，避免 TCP 复位冲掉已刷新的终态控制帧。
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
        deciding: SemaphorePermit<'_>,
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
                Step::Read(other) => {
                    drop(decision);
                    drop(deciding);
                    return Err(self.unexpected(other).await);
                }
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
            self.drive_sender(SendUntil::Flush, pending::<()>()).await?;
        }
        self.tx.begin(frame);
        self.drive_sender(SendUntil::Flush, pending::<()>()).await?;
        Ok(())
    }

    async fn drive_sender<T>(
        &mut self,
        until: SendUntil,
        work: impl Future<Output = T>,
    ) -> Result<Option<T>, SessionError> {
        tokio::pin!(work);
        let mut priority = Priority::Read;
        loop {
            match step(
                &mut self.tx,
                Phase::Active,
                self.receipts.read(&mut self.frames, &mut self.rx),
                &mut work,
                priority,
            )
            .await
            {
                Step::Read(Ok(Control::ItemReceived { index })) => {
                    if let Err(e) = self.receipts.record(index) {
                        return Err(self.fail(e).await);
                    }
                    self.received();
                    if until == SendUntil::Receipt(index) {
                        return Ok(None);
                    }
                }
                Step::Read(Ok(Control::Ping)) => self.received_ping(),
                Step::Read(other) => return Err(self.unexpected(other).await),
                Step::Work(result) => return Ok(Some(result)),
                Step::Flushed(result) => {
                    result.map_err(Failure::Io)?;
                    if until == SendUntil::Flush {
                        return Ok(None);
                    }
                    priority = Priority::Read;
                    continue;
                }
                Step::PingDue => {
                    self.tx.begin_ping().map_err(Failure::Io)?;
                    continue;
                }
                Step::Expired(_) => return Err(self.timed_out()),
            }
            // 发业务帧时先检查已到达的回执，再允许该帧改变已发序号。
            priority = if until == SendUntil::Flush && !self.tx.is_ping() {
                Priority::Read
            } else {
                Priority::Work
            };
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
        self.tx.finish_started_ping_at_close();
        Ok(())
    }

    pub(super) async fn send_body(&mut self, mut source: ItemSource) -> Result<(), SessionError> {
        while source.remaining() != 0 {
            let next = self
                .drive_sender(SendUntil::Source, source.next_frame())
                .await?
                .expect("取块操作只有一个结果");
            match next {
                Ok(Some((frame, n))) => {
                    self.write_guarded(frame).await?;
                    if let Some(progress) = &mut self.progress {
                        progress.record(n);
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(self.fail(Failure::Storage(e)).await),
            }
        }
        Ok(())
    }

    pub(super) async fn expect_receipt(&mut self, index: u32) -> Result<(), SessionError> {
        self.drive_sender(SendUntil::Receipt(index), pending::<()>())
            .await?;
        Ok(())
    }

    /// 确认前，即使只到了一个字节也要先按原阶段处理整帧。
    async fn guard_boundary(&mut self) -> Result<(), SessionError> {
        loop {
            tokio::select! {
                biased;
                started = self.frames.wait_start(&mut self.rx) => {
                    if let Err(e) = started {
                        return Err(self.unexpected(Err(e)).await);
                    }
                    self.check_partial().await?;
                }
                () = ready(()) => return Ok(()),
            }
        }
    }

    pub(super) async fn send_accept(&mut self, items: Vec<Accepted>) -> Result<(), SessionError> {
        self.write_response(Control::Accept { items }).await
    }

    async fn write_response(&mut self, message: Control) -> Result<(), SessionError> {
        let terminal = matches!(message, Control::Reject { .. });
        let frame = PendingFrame::control(&message).map_err(Failure::Io)?;
        self.guard_boundary().await?;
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
        self.drive_receiver(
            ReceiveUntil::Receipts,
            None,
            pending::<Result<(), Failure>>(),
        )
        .await?;
        self.check_partial().await?;
        self.tx.finish_started_ping_at_close();
        Ok(())
    }

    pub(super) async fn receive_body(&mut self, mut sink: ItemSink) -> Result<(), SessionError> {
        while sink.remaining() != 0 {
            if self.buffered.is_none() {
                self.drive_receiver(
                    ReceiveUntil::Data,
                    Some((sink.index(), sink.remaining())),
                    pending::<Result<(), Failure>>(),
                )
                .await?;
            }
            let body = self.buffered.take().expect("读取已交付一帧");
            let (index, bytes) = data_parts(&body).map_err(|_| Failure::Protocol)?;
            let after = sink.remaining() - bytes.len() as u64;
            let next = if after != 0 {
                Some((index, after))
            } else {
                self.next_data
            };
            let n = self
                .drive_receiver(ReceiveUntil::Write, next, sink.write_frame(&body))
                .await?
                .expect("写入操作只有一个结果");
            if let Some(progress) = &mut self.progress {
                progress.record(n);
            }
        }
        self.drive_receiver(ReceiveUntil::Publish, self.next_data, sink.finish())
            .await?;
        Ok(())
    }

    async fn drive_receiver<T>(
        &mut self,
        until: ReceiveUntil,
        next: Option<(u32, u64)>,
        work: impl Future<Output = Result<T, Failure>>,
    ) -> Result<Option<T>, SessionError> {
        tokio::pin!(work);
        let mut kind = None;
        let mut priority = match until {
            ReceiveUntil::Write => Priority::Work,
            ReceiveUntil::Data => Priority::Wire,
            ReceiveUntil::Publish | ReceiveUntil::Receipts => Priority::Read,
        };
        loop {
            if until == ReceiveUntil::Receipts && self.queue.is_empty() {
                return Ok(None);
            }
            self.queue.begin_next(&mut self.tx).map_err(Failure::Io)?;
            let writing_receipt = !self.tx.is_ping();
            let has_buffer = self.buffered.is_some();
            let guarded = until == ReceiveUntil::Publish;
            let has_partial = self.frames.has_partial();
            let wait_start = guarded && next.is_none() && !has_partial;
            let wait_control = guarded
                && (matches!(kind, Some(FrameKind::Control)) || (next.is_none() && has_partial));
            let read = async {
                // 一帧预读后停读 TCP，直到当前落地端允许推进。
                if has_buffer {
                    pending().await
                } else if wait_start {
                    self.frames
                        .wait_start(&mut self.rx)
                        .await
                        .map(|()| Arrival::Started)
                } else if kind.is_none() {
                    self.frames.read_kind(&mut self.rx).await.map(Arrival::Kind)
                } else {
                    self.frames.read(&mut self.rx).await.map(Arrival::Body)
                }
            };
            let operation = async {
                if wait_control {
                    pending().await
                } else {
                    (&mut work).await
                }
            };
            match step(&mut self.tx, Phase::Active, read, operation, priority).await {
                Step::Read(Ok(Arrival::Started)) => {}
                Step::Read(Ok(Arrival::Kind(new_kind))) => {
                    if let FrameKind::Data { payload_len } = new_kind
                        && !(guarded && next.is_none())
                        && next.is_none_or(|(_, size)| payload_len as u64 > size)
                    {
                        return Err(self.fail(Failure::Protocol).await);
                    }
                    kind = Some(new_kind);
                }
                Step::Read(Ok(Arrival::Body(body))) => {
                    kind = None;
                    if body[0] == 0 {
                        match Control::decode(&body) {
                            Ok(Control::Ping) => self.received_ping(),
                            other => return Err(self.unexpected(other).await),
                        }
                    } else {
                        if !next.is_some_and(|(index, size)| {
                            data_parts(&body)
                                .is_ok_and(|(i, data)| i == index && data.len() as u64 <= size)
                        }) {
                            return Err(self.fail(Failure::Protocol).await);
                        }
                        self.received();
                        self.buffered = Some(body);
                        if until == ReceiveUntil::Data {
                            return Ok(None);
                        }
                    }
                    priority = if guarded {
                        Priority::Wire
                    } else {
                        Priority::Work
                    };
                }
                Step::Read(Err(e)) => return Err(self.unexpected(Err(e)).await),
                Step::Work(Ok(result)) => return Ok(Some(result)),
                Step::Work(Err(e)) => return Err(self.fail(e).await),
                Step::Flushed(result) => {
                    result.map_err(Failure::Io)?;
                    if writing_receipt {
                        self.queue.indices.pop_front();
                    }
                    priority = Priority::Read;
                }
                Step::PingDue => {
                    self.tx.begin_ping().map_err(Failure::Io)?;
                    priority = Priority::Wire;
                }
                Step::Expired(_) => return Err(self.timed_out()),
            }
        }
    }

    pub(super) async fn send_receipt(&mut self, index: u32) -> Result<(), SessionError> {
        self.queue.push(index);
        self.queue.begin_next(&mut self.tx).map_err(Failure::Io)?;
        let writing_receipt = !self.tx.is_ping();
        let (deadline, _) = self
            .tx
            .timing
            .deadline(Phase::Active, self.tx.writing_since());
        tokio::select! {
            biased;
            () = wait_until(deadline) => Err(self.timed_out()),
            result = self.tx.flush_frame() => {
                result.map_err(Failure::Io)?;
                if writing_receipt {
                    self.queue.indices.pop_front();
                }
                Ok(())
            }
            () = ready(()) => Ok(()),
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
            .race(send_after_offer(session, offer, sources, &report, &emit))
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
    emit: &Emit,
) -> Outcome {
    let transfer_id = offer.transfer_id;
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
    let progress = Progress::new(
        transfer_id,
        selected.iter().map(|(_, item)| item.size),
        emit.clone(),
    );
    report(TransferState::Sending {
        accepted_indices: selected.iter().map(|(index, _)| *index).collect(),
        total_bytes: progress.total_bytes(),
    });
    session.progress = Some(progress);
    session.send_items(selected).await?;
    Ok(TransferState::Completed)
}

pub(super) async fn inbound(
    conn: Connection,
    emit: Emit,
    active: Active,
    established: Instant,
    slot: Inbound,
) {
    let (peer_id, stream) = conn.into_parts();
    let (rx, tx) = split(stream);
    let session = DataSession::at(FrameReader::default(), rx, tx, established);
    receive(session, peer_id, &emit, active, slot).await;
}

async fn receive(
    mut session: DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    peer_id: String,
    emit: &Emit,
    active: Active,
    slot: Inbound,
) {
    let (mut lease, request, decision, deciding) = tokio::select! {
        biased;
        () = active.stopped() => return,
        registration = register_offer(&mut session, peer_id, &active, &slot) => match registration {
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
            receive_after_offer(
                &mut session,
                since,
                decision,
                &report,
                deciding,
                transfer_id,
                emit,
            )
            .await
        })
        .await;
    finish(
        lease,
        result,
        TransferSide::Receiver,
        report,
        async move |notice| {
            session.end(notice).await;
            drop(slot);
        },
    )
    .await;
}

async fn register_offer<'a>(
    session: &mut DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    peer_id: String,
    active: &Active,
    slot: &'a Inbound,
) -> Option<(
    Lease,
    Incoming,
    oneshot::Receiver<Decision>,
    SemaphorePermit<'a>,
)> {
    let offer = session.read_first().await?;
    let sizes = match offer.checked_sizes() {
        Ok(sizes) => sizes,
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
    let Some(lease) = active.register(offer.transfer_id) else {
        if !active.is_stopped() {
            let _ = session.defer_reject(RejectReason::Invalid);
        }
        return None;
    };
    let Some(deciding) = slot.try_decision() else {
        drop(lease);
        let _ = session.defer_reject(RejectReason::Busy);
        return None;
    };
    let (reply, decision) = oneshot::channel();
    let request = Incoming::new(peer_id, offer, sizes, reply);
    Some((lease, request, decision, deciding))
}

async fn receive_after_offer(
    session: &mut DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    since: Instant,
    decision: oneshot::Receiver<Decision>,
    report: impl Fn(TransferState),
    deciding: SemaphorePermit<'_>,
    transfer_id: Uuid,
    emit: &Emit,
) -> Outcome {
    match session.wait_local(since, decision, deciding).await? {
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
            session.progress = Some(Progress::new(
                transfer_id,
                items.iter().map(|(_, size)| *size),
                emit.clone(),
            ));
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
mod progress_tests;

#[cfg(test)]
mod wait_tests;
