//! 基于设备身份的双向认证连接，支持逐笔确认和按条目选择接收。

use crate::identity::DeviceIdentity;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;
use std::{fmt, io};
use tls::Tls;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Handle;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_rustls::TlsStream;

mod admission;
mod cancel;
mod candidates;
mod frame;
mod item;
mod progress;
mod protocol;
mod service;
mod session;
mod tls;

pub use item::IncomingItem;
pub use protocol::{CancelReason, Item, ItemKind, Offer, RejectReason};
pub use service::{
    Failure, Incoming, OutgoingItem, TransferEvent, TransferService, TransferSide, TransferState,
};

#[cfg(test)]
mod load_tests;
#[cfg(test)]
mod loopback_tests;
#[cfg(test)]
mod multi_tests;
#[cfg(test)]
mod request_tests;
#[cfg(test)]
mod single_tests;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
pub struct ListenConfig {
    pub interface: Ipv4Addr,
    /// 首选端口。设为 0 或端口已被占用时由系统分配。
    pub port: u16,
}

impl Default for ListenConfig {
    fn default() -> Self {
        Self {
            interface: Ipv4Addr::UNSPECIFIED,
            port: 45679,
        }
    }
}

/// 每个端点持有一个 IPv4 监听套接字，收发共用启动时生成的证书。
pub struct Endpoint {
    listener: TcpListener,
    port: NonZeroU16,
    tls: Arc<Tls>,
}

impl Endpoint {
    /// 在调用方启用了网络和时间驱动的 Tokio 运行时上注册监听。
    /// 启动不创建后台任务，调用方在该运行时上驱动 connect 和 accept。
    pub fn start(
        runtime: &Handle,
        identity: &DeviceIdentity,
        config: ListenConfig,
    ) -> io::Result<Self> {
        let tls = Arc::new(Tls::new(identity)?);
        let ListenConfig { interface, port } = config;
        let socket = match std::net::TcpListener::bind((interface, port)) {
            Err(err) if port != 0 && err.kind() == io::ErrorKind::AddrInUse => {
                std::net::TcpListener::bind((interface, 0))?
            }
            result => result?,
        };
        let port = NonZeroU16::new(socket.local_addr()?.port())
            .ok_or_else(|| io::Error::other("未获得有效的 TCP 监听端口"))?;
        socket.set_nonblocking(true)?;
        let listener = {
            let _guard = runtime.enter();
            TcpListener::from_std(socket)?
        };
        Ok(Self {
            listener,
            port,
            tls,
        })
    }

    /// 返回实际监听端口，供设备发现公告使用。
    pub fn port(&self) -> NonZeroU16 {
        self.port
    }

    /// 连接单个地址并核对完整设备 ID。TCP 建连与 TLS 握手共用十秒。
    pub async fn connect(
        &self,
        target_id: &str,
        addr: SocketAddrV4,
    ) -> Result<Connection, ConnectError> {
        self.connect_with(target_id, addr, TcpStream::connect(addr))
            .await
    }

    async fn connect_with(
        &self,
        target_id: &str,
        addr: SocketAddrV4,
        dial: impl Future<Output = io::Result<TcpStream>>,
    ) -> Result<Connection, ConnectError> {
        timeout(CONNECT_TIMEOUT, async {
            let tcp = dial.await.map_err(ConnectError::Io)?;
            tcp.set_nodelay(true).map_err(ConnectError::Io)?;
            self.tls.connect(tcp, *addr.ip(), target_id).await
        })
        .await
        .map_err(|_| ConnectError::Timeout)?
    }

    /// 收到 TCP 连接后开始计时。握手失败后仍可继续接收下一条连接。
    pub async fn accept(&self) -> Result<Connection, ConnectError> {
        let (tcp, _) = self.listener.accept().await.map_err(ConnectError::Io)?;
        self.accept_tcp(tcp).await
    }

    fn accept_tcp(
        &self,
        tcp: TcpStream,
    ) -> impl Future<Output = Result<Connection, ConnectError>> + Send + 'static + use<> {
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let tls = self.tls.clone();
        async move {
            timeout_at(deadline, async {
                tcp.set_nodelay(true).map_err(ConnectError::Io)?;
                tls.accept(tcp).await
            })
            .await
            .map_err(|_| ConnectError::Timeout)?
        }
    }

    /// 释放监听。已交付的连接由各会话独立持有。
    pub fn stop(self) {
        drop(self);
    }
}

#[derive(Debug)]
pub enum ConnectError {
    IdentityMismatch,
    IncompatibleVersion,
    Timeout,
    Handshake(io::Error),
    Io(io::Error),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IdentityMismatch => f.write_str("对端公钥与目标设备 ID 不符"),
            Self::IncompatibleVersion => f.write_str("连接协议版本不兼容"),
            Self::Timeout => f.write_str("建立连接超时"),
            Self::Handshake(err) => write!(f, "TLS 握手失败（{err}）"),
            Self::Io(err) => write!(f, "TCP 连接失败（{err}）"),
        }
    }
}

impl std::error::Error for ConnectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Handshake(err) | Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

/// 通过本地握手和协议检查的单次传输连接。
pub struct Connection {
    peer_id: String,
    stream: TlsStream<TcpStream>,
}

impl Connection {
    /// 返回由本次握手的对端公钥派生的完整设备 ID 和独占的双向流。
    pub fn into_parts(self) -> (String, impl AsyncRead + AsyncWrite + Unpin + Send + 'static) {
        (self.peer_id, self.stream)
    }
}
