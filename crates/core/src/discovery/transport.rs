use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::Duration;

use socket2::{Domain, Protocol, SockRef, Socket, Type};

use super::{DiscoveryConfig, DiscoveryFailure};

pub(super) const MULTICAST_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 42, 99);
pub(super) const SOCKET_TIMEOUT: Duration = Duration::from_millis(200);

pub(super) struct DiscoverySocket {
    pub(super) socket: UdpSocket,
    config: DiscoveryConfig,
    interfaces: Vec<Ipv4Addr>,
}

impl DiscoverySocket {
    pub(super) fn announce(&self, packet: &[u8]) -> io::Result<()> {
        #[cfg(debug_assertions)]
        check_loopback_fault(self.config, "send", ErrorKind::PermissionDenied)?;
        self.send(packet)
    }

    pub(super) fn send(&self, packet: &[u8]) -> io::Result<()> {
        let socket = SockRef::from(&self.socket);
        let destination = SocketAddrV4::new(MULTICAST_GROUP, self.config.port);
        let mut sent = false;
        let mut last_error = None;
        for interface in &self.interfaces {
            match socket
                .set_multicast_if_v4(interface)
                .and_then(|()| self.socket.send_to(packet, destination))
            {
                Ok(_) => sent = true,
                Err(error) => last_error = Some(error),
            }
        }
        if sent {
            Ok(())
        } else {
            Err(last_error.unwrap_or_else(|| ErrorKind::NetworkUnreachable.into()))
        }
    }
}

pub(super) fn receive_datagram(
    socket: &UdpSocket,
    buffer: &mut [u8],
) -> io::Result<(usize, SocketAddr)> {
    // Windows 上到包与接收超时重合时，recv_from 可能已取走报文却返回超时。
    // 先用 MSG_PEEK 等待可读。每个套接字只有一个读者，超时也不会消耗报文。
    #[cfg(windows)]
    SockRef::from(socket).peek_sender()?;
    socket.recv_from(buffer)
}

pub(super) fn open_socket(
    config: DiscoveryConfig,
    interfaces: &[Ipv4Addr],
) -> Result<DiscoverySocket, (DiscoveryFailure, io::Error)> {
    let socket_error = |error| {
        (
            DiscoveryFailure::Socket,
            operation_error("无法打开设备发现套接字", error),
        )
    };
    let socket =
        Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)).map_err(socket_error)?;
    socket.set_reuse_address(true).map_err(socket_error)?;
    // macOS 上同机多个实例需要在绑定通配地址前都声明端口复用。
    #[cfg(target_os = "macos")]
    socket.set_reuse_port(true).map_err(socket_error)?;
    bind_socket(&socket, config).map_err(|error| {
        (
            DiscoveryFailure::Bind { port: config.port },
            operation_error(&format!("无法绑定设备发现端口 {}", config.port), error),
        )
    })?;
    #[cfg(debug_assertions)]
    check_loopback_fault(config, "network", ErrorKind::NetworkUnreachable)
        .map_err(multicast_error)?;
    let interfaces = join_multicast(&socket, interfaces).map_err(multicast_error)?;
    socket.set_multicast_loop_v4(true).map_err(socket_error)?;
    socket.set_multicast_ttl_v4(1).map_err(socket_error)?;

    let socket: UdpSocket = socket.into();
    socket
        .set_read_timeout(Some(SOCKET_TIMEOUT))
        .map_err(socket_error)?;
    socket
        .set_write_timeout(Some(SOCKET_TIMEOUT))
        .map_err(socket_error)?;
    Ok(DiscoverySocket {
        socket,
        config,
        interfaces,
    })
}

fn operation_error(context: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{context}：{error}"))
}

fn multicast_error(error: io::Error) -> (DiscoveryFailure, io::Error) {
    match error.kind() {
        ErrorKind::NetworkDown | ErrorKind::NetworkUnreachable | ErrorKind::AddrNotAvailable => (
            DiscoveryFailure::NoNetwork,
            operation_error("无可用网络", error),
        ),
        _ => (
            DiscoveryFailure::Multicast,
            operation_error("无法配置设备发现组播", error),
        ),
    }
}

fn bind_socket(socket: &Socket, config: DiscoveryConfig) -> io::Result<()> {
    #[cfg(debug_assertions)]
    check_loopback_fault(config, "bind", ErrorKind::AddrInUse)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, config.port).into())
}

fn join_multicast(socket: &Socket, interfaces: &[Ipv4Addr]) -> io::Result<Vec<Ipv4Addr>> {
    let mut joined = Vec::with_capacity(interfaces.len());
    let mut last_error = None;
    for &interface in interfaces {
        if joined.contains(&interface) {
            continue;
        }
        match socket.join_multicast_v4(&MULTICAST_GROUP, &interface) {
            Ok(()) => joined.push(interface),
            Err(error) => last_error = Some(error),
        }
    }
    if joined.is_empty() {
        Err(last_error.unwrap_or_else(|| ErrorKind::NetworkUnreachable.into()))
    } else {
        Ok(joined)
    }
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
