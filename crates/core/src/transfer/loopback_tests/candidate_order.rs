use super::*;
use crate::transfer::{ConnectError::*, candidates::connect_first};
use std::future::ready;
use std::io::{
    self,
    ErrorKind::{ConnectionRefused, InvalidData},
};

fn addresses() -> [SocketAddrV4; 3] {
    ["127.0.0.3:41002", "127.0.0.1:41003", "127.0.0.2:41001"].map(|s| s.parse().unwrap())
}

#[tokio::test]
async fn first_success() {
    let [a, b, c] = addresses();
    for mut first in [
        Some(Io(ConnectionRefused.into())),
        Some(Handshake(InvalidData.into())),
        Some(IncompatibleVersion),
        Some(Timeout),
        Some(IdentityMismatch),
        None,
    ] {
        let fail_first = first.is_some();
        let mut calls = Vec::new();
        let result = connect_first(&[a, b, c], |addr| {
            calls.push(addr);
            ready(first.take().map_or(Ok(addr), Err))
        })
        .await;
        if fail_first {
            assert_eq!(result.unwrap(), b);
            assert_eq!(calls, [a, b]);
        } else {
            assert_eq!(result.unwrap(), a);
            assert_eq!(calls, [a]);
        }
    }
}

#[tokio::test]
async fn error_priority() {
    let [a, b, c] = addresses();
    for mismatch in [None, Some(a), Some(b)] {
        let mut calls = Vec::new();
        let result = connect_first(&[a, b, c], |addr| {
            calls.push(addr);
            let error = if Some(addr) == mismatch {
                IdentityMismatch
            } else if addr == a {
                Timeout
            } else if addr == b {
                IncompatibleVersion
            } else {
                Io(io::Error::from_raw_os_error(123))
            };
            ready(Err::<(), _>(error))
        })
        .await;
        assert_eq!(calls, [a, b, c]);
        if mismatch.is_some() {
            assert!(matches!(result, Err(IdentityMismatch)));
        } else {
            assert!(matches!(result, Err(Io(e)) if e.raw_os_error() == Some(123)));
        }
    }

    let mut calls = Vec::new();
    let result = connect_first(&[], |addr| {
        calls.push(addr);
        ready(Ok(addr))
    })
    .await;
    assert!(matches!(result, Err(Io(e)) if e.kind() == ErrorKind::InvalidInput));
    assert!(calls.is_empty());
}

#[tokio::test]
async fn drop_stops_dialing() {
    let addresses @ [a, _, _] = addresses();
    let (tx, rx) = oneshot::channel::<()>();
    let mut calls = Vec::new();
    {
        let mut receiver = Some(rx);
        let dialing = connect_first(&addresses, |addr| {
            calls.push(addr);
            let rx = receiver.take().expect("首个地址仍在等待，不能继续拨号");
            async move {
                rx.await.unwrap();
                Ok(addr)
            }
        });
        tokio::select! {
            biased;
            _ = dialing => panic!("拨号应当挂起"),
            _ = ready(()) => {}
        }
    }
    assert!(tx.is_closed());
    assert_eq!(calls, [a]);
}

#[tokio::test]
async fn two_deadlines() {
    let addresses @ [_, _, c] = addresses();
    let (_dir, identity) = identity();
    let ep = Endpoint::start(&Handle::current(), &identity, loopback(0)).unwrap();
    let (tcp, peer) = tcp_pair(&ep).await;
    let (tx, rx) = oneshot::channel::<TcpStream>();
    let (ready_tx, ready_rx) = oneshot::channel();
    ready_tx.send(tcp).unwrap();
    let mut attempts = [rx, ready_rx].into_iter();
    let ep = &ep;
    let target = identity.device_id();
    let mut starts = Vec::new();
    time::pause();
    let start = Instant::now();
    let dialing = connect_first(&addresses, |addr| {
        starts.push(start.elapsed().as_secs());
        let attempt = attempts.next();
        async move {
            let Some(dial) = attempt else { return Ok(addr) };
            let result = ep
                .connect_with(target, addr, async { Ok(dial.await.unwrap()) })
                .await;
            assert!(matches!(result, Err(Timeout)));
            result.map(|_| addr)
        }
    });
    let result = timeout(Duration::from_secs(21), dialing).await.unwrap();
    assert_eq!(starts, [0, 10, 20]);
    assert_eq!(result.unwrap(), c);
    assert!(tx.is_closed());
    time::resume();
    assert!(!read_until_closed(peer).await.is_empty());
}
