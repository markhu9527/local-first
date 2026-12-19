//! 基于设备身份的双向认证连接。

use std::{fmt, io};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsStream;

mod tls;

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
