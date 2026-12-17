use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

use super::DiscoveryConfig;

pub(super) const MULTICAST_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 42, 99);
pub(super) const SOCKET_TIMEOUT: Duration = Duration::from_millis(200);

pub(super) fn open_socket(config: DiscoveryConfig) -> io::Result<UdpSocket> {
    let socket_error = |error| operation_error("无法打开设备发现套接字", error);
    let socket =
        Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).map_err(socket_error)?;
    socket.set_reuse_address(true).map_err(socket_error)?;
    bind_socket(&socket, config).map_err(|error| {
        operation_error(&format!("无法绑定设备发现端口 {}", config.port), error)
    })?;
    join_multicast(&socket, config).map_err(|error| {
        let context = match error.kind() {
            ErrorKind::NetworkDown
            | ErrorKind::NetworkUnreachable
            | ErrorKind::AddrNotAvailable => "无可用网络",
            _ => "无法配置设备发现组播",
        };
        operation_error(context, error)
    })?;
    socket.set_multicast_loop_v4(true).map_err(socket_error)?;
    socket.set_multicast_ttl_v4(1).map_err(socket_error)?;

    let socket: UdpSocket = socket.into();
    socket
        .set_read_timeout(Some(SOCKET_TIMEOUT))
        .map_err(socket_error)?;
    socket
        .set_write_timeout(Some(SOCKET_TIMEOUT))
        .map_err(socket_error)?;
    Ok(socket)
}

fn operation_error(context: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{context}：{error}"))
}

fn bind_socket(socket: &Socket, config: DiscoveryConfig) -> io::Result<()> {
    #[cfg(debug_assertions)]
    check_loopback_fault(config, "bind", ErrorKind::AddrInUse)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, config.port).into())
}

fn join_multicast(socket: &Socket, config: DiscoveryConfig) -> io::Result<()> {
    #[cfg(debug_assertions)]
    check_loopback_fault(config, "network", ErrorKind::NetworkUnreachable)?;
    socket.join_multicast_v4(&MULTICAST_GROUP, &config.interface)?;
    socket.set_multicast_if_v4(&config.interface)
}

pub(super) fn send_announcement(
    socket: &UdpSocket,
    packet: &[u8],
    config: DiscoveryConfig,
) -> io::Result<usize> {
    #[cfg(debug_assertions)]
    check_loopback_fault(config, "send", ErrorKind::PermissionDenied)?;
    socket.send_to(packet, SocketAddrV4::new(MULTICAST_GROUP, config.port))
}

#[cfg(debug_assertions)]
fn check_loopback_fault(config: DiscoveryConfig, marker: &str, kind: ErrorKind) -> io::Result<()> {
    if config.interface != Ipv4Addr::LOCALHOST {
        return Ok(());
    }
    if let Some(directory) = std::env::var_os("LOCAL_FIRST_DISCOVERY_FAULT_DIR")
        && std::path::Path::new(&directory).join(marker).is_file()
    {
        return Err(io::Error::new(
            kind,
            format!("T05 注入 {marker} ({kind:?})"),
        ));
    }
    Ok(())
}
