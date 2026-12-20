use super::admission::Admission;
use super::cancel::{Active, Lease};
use super::frame::PendingFrame;
use super::protocol::{Accepted, CancelReason, Control};
use super::{
    ConnectError, Endpoint, IncomingItem, Item, ItemKind, ListenConfig, Offer, RejectReason,
    session,
};
use crate::identity::{DeviceIdentity, Platform};
use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddrV4;
use std::num::NonZeroU16;
use std::sync::Arc;
use tokio::io::AsyncRead;
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use uuid::Uuid;

/// 数据源随请求移交给服务，等待确认期间不读取。
pub struct OutgoingItem {
    pub kind: ItemKind,
    pub size: u64,
    pub source: Box<dyn AsyncRead + Unpin + Send>,
}

/// 一次性答复句柄，只能回应本次握手对应的请求。
pub struct Incoming {
    /// 由 TLS 对端公钥派生的完整设备 ID。
    pub peer_id: String,
    pub offer: Arc<Offer>,
    sizes: BTreeMap<u32, u64>,
    reply: oneshot::Sender<Decision>,
}

impl std::fmt::Debug for Incoming {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Incoming")
            .field("peer_id", &self.peer_id)
            .field("offer", &self.offer)
            .finish_non_exhaustive()
    }
}

impl Incoming {
    pub(super) fn new(
        peer_id: String,
        offer: Offer,
        sizes: BTreeMap<u32, u64>,
        reply: oneshot::Sender<Decision>,
    ) -> Self {
        Self {
            peer_id,
            sizes,
            offer: Arc::new(offer),
            reply,
        }
    }

    /// 按原序号接受全部或部分条目，空选择等同拒绝。
    /// 返回值仅表示决定是否递交，实际结果由终态事件报告。
    /// 参数不匹配会释放落地端，并按未答复处理。
    pub fn accept(mut self, mut items: Vec<IncomingItem>) -> bool {
        if items.is_empty() {
            return self.reject();
        }
        items.sort_unstable_by_key(|item| item.index);
        let mut selected = Vec::with_capacity(items.len());
        for item in items {
            let Some(size) = self.sizes.remove(&item.index) else {
                return false;
            };
            selected.push((item, size));
        }
        self.reply.send(Decision::Accept(selected)).is_ok()
    }

    /// 返回决定是否已递交给会话。实际结果由终态事件报告。
    pub fn reject(self) -> bool {
        self.reply.send(Decision::Decline).is_ok()
    }
}

pub(super) enum Decision {
    Accept(Vec<(IncomingItem, u64)>),
    Decline,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum TransferEvent {
    Incoming(Incoming),
    State {
        transfer_id: Uuid,
        state: TransferState,
    },
    /// 已刷新到连接或已写入落地端的累计净字节，总量只包含获准条目。
    /// 进度限频，成功与否以终态为准。
    Progress {
        transfer_id: Uuid,
        transferred_bytes: u128,
        total_bytes: u128,
    },
}

#[derive(Debug)]
#[non_exhaustive]
pub enum TransferState {
    Connecting,
    Waiting,
    Sending {
        accepted_indices: Vec<u32>,
        total_bytes: u128,
    },
    Receiving,
    Completed,
    Rejected(RejectReason),
    Cancelled {
        by: TransferSide,
        reason: CancelReason,
    },
    Failed(Failure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferSide {
    Sender,
    Receiver,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Failure {
    Connect(ConnectError),
    Protocol,
    /// 本地数据源或落地端读写失败。
    Storage(io::Error),
    /// 对端报告数据源或落地端失败。
    PeerStorage,
    Io(io::Error),
    /// 调用方丢弃了尚未答复的入站请求。
    DecisionDropped,
    /// 发送方等到 65 秒仍未收到接收方决定。
    DecisionTimeout,
}

pub(super) type Emit = Arc<dyn Fn(TransferEvent) + Send + Sync>;

pub(super) struct Job {
    pub(super) lease: Lease,
    pub(super) target_id: String,
    pub(super) candidates: Vec<SocketAddrV4>,
    pub(super) offer: Offer,
    pub(super) frame: PendingFrame,
    pub(super) sources: Vec<Box<dyn AsyncRead + Unpin + Send>>,
}

/// 先校验整份答复，再交出按原序号排列的数据源。取走后重复选择也会失败。
pub(super) fn select_sources(
    offer: Offer,
    sources: Vec<Box<dyn AsyncRead + Unpin + Send>>,
    mut items: Vec<Accepted>,
) -> Result<Vec<(u32, OutgoingItem)>, Failure> {
    let mut available: BTreeMap<_, _> = offer
        .items
        .into_iter()
        .zip(sources)
        .map(|(Item { index, kind, size }, source)| (index, OutgoingItem { kind, size, source }))
        .collect();
    items.sort_unstable_by_key(|item| item.index);
    items
        .into_iter()
        .map(|Accepted { index, offset }| {
            if offset != 0 {
                return Err(Failure::Protocol);
            }
            Ok((index, available.remove(&index).ok_or(Failure::Protocol)?))
        })
        .collect()
}

/// 在调用方的运行时上监听和发起传输。调用 shutdown 可等待监听和会话全部回收。
/// 直接丢弃服务会中止驱动及其会话。
pub struct TransferService {
    port: NonZeroU16,
    name: String,
    platform: Platform,
    jobs: mpsc::Sender<Job>,
    active: Active,
    driver: JoinHandle<io::Result<()>>,
    #[cfg(test)]
    pub(super) limits: Admission,
}

impl TransferService {
    /// 回调在会话任务中同步执行，可能来自多笔传输，请及时返回。
    pub fn start(
        runtime: &Handle,
        identity: &DeviceIdentity,
        config: ListenConfig,
        on_event: impl Fn(TransferEvent) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let ep = Arc::new(Endpoint::start(runtime, identity, config)?);
        let (jobs, receiver) = mpsc::channel(1);
        let active = Active::new();
        let limits = Admission::new();
        Ok(Self {
            port: ep.port(),
            name: identity.display_name(),
            platform: identity.platform(),
            jobs,
            #[cfg(test)]
            limits: limits.clone(),
            driver: runtime.spawn(run(
                ep,
                receiver,
                Arc::new(on_event),
                active.clone(),
                limits,
            )),
            active,
        })
    }

    pub fn port(&self) -> NonZeroU16 {
        self.port
    }

    /// 校验整份清单，成功入队后返回 ID。建连和远端决定通过事件报告。
    pub async fn send(
        &self,
        target_id: &str,
        addr: SocketAddrV4,
        items: Vec<OutgoingItem>,
    ) -> io::Result<Uuid> {
        self.send_candidates(target_id, vec![addr], items).await
    }

    /// 按传入顺序尝试候选地址，可直接传入 [发现结果](crate::discovery::DiscoveryService::transfer_candidates)。
    /// 只在首个通过身份校验的连接上发送一次请求。全部失败时优先报告身份不符，否则报告最后一次错误。
    /// 候选为空或清单无效时拒绝入队。入队后返回一笔传输的 ID，结果通过事件报告。
    pub async fn send_candidates(
        &self,
        target_id: &str,
        candidates: Vec<SocketAddrV4>,
        items: Vec<OutgoingItem>,
    ) -> io::Result<Uuid> {
        if candidates.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "没有可用的传输地址",
            ));
        }
        let transfer_id = Uuid::new_v4();
        let mut offer = Offer {
            transfer_id,
            sender_name: self.name.clone(),
            sender_platform: self.platform,
            items: Vec::with_capacity(items.len()),
        };
        let mut sources = Vec::with_capacity(items.len());
        for (index, item) in items.into_iter().enumerate() {
            offer.items.push(Item {
                index: u32::try_from(index).map_err(|_| io::ErrorKind::InvalidInput)?,
                kind: item.kind,
                size: item.size,
            });
            sources.push(item.source);
        }
        offer
            .validate()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "传输清单无效"))?;

        // 用统一的控制消息格式编码，再把清单移入会话，避免复制所有文件名。
        let message = Control::Offer(offer);
        let frame = PendingFrame::control(&message)?;
        let Control::Offer(offer) = message else {
            unreachable!()
        };
        let permit = self
            .jobs
            .reserve()
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        let lease = self
            .active
            .register(transfer_id)
            .ok_or(io::ErrorKind::AlreadyExists)?;
        permit.send(Job {
            lease,
            target_id: target_id.to_owned(),
            candidates,
            offer,
            frame,
            sources,
        });
        Ok(transfer_id)
    }

    /// 按 ID 请求用户取消。返回 true 表示本端已取消并完成清理。
    /// 未知 ID、重复请求或会话已有终态时，返回 false。
    /// 对端收到完整取消帧后，才会报告取消。
    pub async fn cancel(&self, transfer_id: Uuid) -> bool {
        self.active.cancel(transfer_id).await
    }

    /// 停止监听和接入，尽力通知对端，等待所有会话释放资源。
    pub async fn shutdown(mut self) -> io::Result<()> {
        self.active.stop();
        (&mut self.driver).await.map_err(io::Error::other)?
    }
}

impl Drop for TransferService {
    fn drop(&mut self) {
        if !self.driver.is_finished() {
            self.driver.abort();
        }
    }
}

async fn run(
    ep: Arc<Endpoint>,
    mut jobs: mpsc::Receiver<Job>,
    emit: Emit,
    active: Active,
    limits: Admission,
) -> io::Result<()> {
    let mut sessions = JoinSet::new();
    let mut error = None;
    {
        let stopped = active.stopped();
        tokio::pin!(stopped);
        loop {
            tokio::select! {
                biased;
                () = &mut stopped => break,
                () = async {
                    tokio::select! {
                        result = ep.listener.accept() => {
                            if let Ok((tcp, _)) = result
                                && let Some(slot) = limits.try_connection()
                            {
                                let handshake = ep.accept_tcp(tcp);
                                let active = active.clone();
                                let emit = emit.clone();
                                sessions.spawn(async move {
                                    let conn = tokio::select! {
                                        biased;
                                        () = active.stopped() => return,
                                        result = handshake => result,
                                    };
                                    if let Ok(conn) = conn {
                                        let established = Instant::now();
                                        session::inbound(conn, emit, active, established, slot).await;
                                    }
                                });
                            }
                        }
                        job = jobs.recv() => {
                            if let Some(job) = job {
                                sessions.spawn(session::outbound(ep.clone(), job, emit.clone()));
                            } else {
                                active.stop();
                            }
                        }
                        result = sessions.join_next(), if !sessions.is_empty() => {
                            if let Some(Err(e)) = result {
                                error.get_or_insert(e);
                            }
                        }
                    }
                } => {}
            }
        }
    }
    jobs.close();
    while let Some(job) = jobs.recv().await {
        sessions.spawn(session::outbound(ep.clone(), job, emit.clone()));
    }
    drop(ep);
    while let Some(result) = sessions.join_next().await {
        if let Err(e) = result {
            error.get_or_insert(e);
        }
    }
    error.map_or(Ok(()), |e| Err(io::Error::other(e)))
}
