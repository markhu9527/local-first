use super::ConnectError;
use std::io;
use std::net::SocketAddrV4;

/// 按快照顺序尝试，首次认证成功即返回。仅在全部失败时优先报告身份不符。
pub(super) async fn connect_first<T, F>(
    addresses: &[SocketAddrV4],
    mut attempt: impl FnMut(SocketAddrV4) -> F,
) -> Result<T, ConnectError>
where
    F: Future<Output = Result<T, ConnectError>>,
{
    let mut error = ConnectError::Io(io::ErrorKind::InvalidInput.into());
    for &addr in addresses {
        match attempt(addr).await {
            Ok(connection) => return Ok(connection),
            Err(_) if matches!(error, ConnectError::IdentityMismatch) => {}
            Err(e) => error = e,
        }
    }
    Err(error)
}
