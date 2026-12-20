use super::*;
use crate::identity::DeviceIdentity;
use crate::transfer::{CancelReason, Endpoint, TransferEvent, TransferSide, TransferSide::*};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr, TcpListener as StdListener};
use tokio::net::{TcpListener, TcpStream};

#[tokio::test]
async fn shutdown_active() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (svc, mut local) = state_service(&a);
        let (peer, mut remote) = state_service(&b);
        let (item, source) = tracked(ItemKind::Text);
        let outgoing = svc
            .send(b.device_id(), addr(peer.port()), vec![item])
            .await
            .unwrap();
        let remote_req = incoming(&mut remote, outgoing).await;
        assert!(matches!(
            states(&mut local, outgoing, 2).await.as_slice(),
            [Connecting, Waiting]
        ));

        let (item, _) = tracked(ItemKind::Text);
        let receiving = peer
            .send(a.device_id(), addr(svc.port()), vec![item])
            .await
            .unwrap();
        let req = incoming(&mut local, receiving).await;
        let (pause, reached, _release) = gate();
        let (item, counts) = sink(0, None, VecDeque::from([(Stage::Write, pause)]));
        assert!(req.accept(vec![item]));
        assert!(matches!(state(&mut local, receiving).await, Receiving));
        assert!(matches!(
            states(&mut remote, receiving, 3).await.as_slice(),
            [Connecting, Waiting, Sending { .. }]
        ));
        reached.await.unwrap();

        let (_dc, c) = identity();
        let ep = endpoint(&c);
        let mut stream = connect(&ep, &a, &svc).await;
        let waiting = Uuid::new_v4();
        write_bytes(&mut stream, &packet(&offer(waiting))).await;
        let local_req = incoming(&mut local, waiting).await;

        svc.shutdown().await.unwrap();
        assert_eq!(source.snapshot(), (0, 1));
        receive::assert_discarded(&counts, 2);
        assert!(!local_req.reject());
        assert_shutdowns(
            drain_after_shutdown(&mut local),
            [
                (outgoing, Sender),
                (receiving, Receiver),
                (waiting, Receiver),
            ],
        );

        assert_cancel(&mut stream, "shutdown").await;
        let mut peer_states = Vec::new();
        for _ in 0..2 {
            peer_states.push(state_event(remote.recv().await.unwrap()));
        }
        assert_shutdowns(peer_states, [(outgoing, Sender), (receiving, Receiver)]);
        assert_no_events(&mut remote);
        assert!(!remote_req.reject());
    })
    .await;
}

#[tokio::test]
async fn shutdown_pending() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let spare = StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        spare.set_nonblocking(true).unwrap();
        let SocketAddr::V4(spare_addr) = spare.local_addr().unwrap() else {
            unreachable!()
        };

        for user_first in [false, true] {
            let (svc, mut events) = service(&a);
            let (item, counts) = tracked(ItemKind::Text);
            let id = svc
                .send(b.device_id(), spare_addr, vec![item])
                .await
                .unwrap();
            if user_first {
                assert_pending(svc.cancel(id)).await;
            }
            svc.shutdown().await.unwrap();
            assert_eq!(counts.snapshot(), (0, 1));
            assert_eq!(spare.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
            let reason = if user_first {
                CancelReason::User
            } else {
                CancelReason::Shutdown
            };
            assert_outbound_stopped(&mut events, id, reason);
        }

        let (svc, mut events) = service(&a);
        let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let SocketAddr::V4(silent_addr) = silent.local_addr().unwrap() else {
            unreachable!()
        };
        let (item, counts) = tracked(ItemKind::Text);
        let id = svc
            .send_candidates(b.device_id(), vec![silent_addr, spare_addr], vec![item])
            .await
            .unwrap();
        let (mut outgoing, _) = silent.accept().await.unwrap();
        assert_eq!(read_hello(&mut outgoing).await[5], 1);
        svc.shutdown().await.unwrap();
        assert_eq!(counts.snapshot(), (0, 1));
        assert_outbound_stopped(&mut events, id, CancelReason::Shutdown);
        assert_eq!(spare.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        assert!(read_until_closed(&mut outgoing).await.is_empty());

        let ep = endpoint(&a);
        let (svc, mut events) = service(&b);
        let mut incoming = stalled_handshake(&svc, &b, &ep).await;
        svc.shutdown().await.unwrap();
        assert!(drain_after_shutdown(&mut events).is_empty());
        // 除已发出的握手记录外，连接必须结束。
        read_until_closed(&mut incoming).await;

        for cut in [0, 2] {
            let (svc, mut events) = service(&b);
            let mut stream = connect(&ep, &b, &svc).await;
            write_bytes(&mut stream, &packet(&offer(Uuid::new_v4()))[..cut]).await;
            // 下一次握手成功，说明前一条连接已交给首帧读取任务。
            let mut barrier = connect(&ep, &b, &svc).await;
            svc.shutdown().await.unwrap();
            assert!(drain_after_shutdown(&mut events).is_empty());
            assert!(read_until_closed(&mut stream).await.is_empty());
            assert!(read_until_closed(&mut barrier).await.is_empty());
        }
    })
    .await;
}

#[tokio::test]
async fn rebind_after_shutdown() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let ep = endpoint(&b);
        for active in [false, true] {
            let (svc, mut events) = service(&a);
            let old = addr(svc.port());
            assert_eq!(
                StdListener::bind(old).unwrap_err().kind(),
                ErrorKind::AddrInUse
            );
            let waiting = if active {
                let (item, _) = tracked(ItemKind::Text);
                let id = svc
                    .send(b.device_id(), addr(ep.port()), vec![item])
                    .await
                    .unwrap();
                let (_, mut stream) = ep.accept().await.unwrap().into_parts();
                assert_eq!(read_json(&mut stream).await["transferId"], id.to_string());
                assert!(matches!(
                    states(&mut events, id, 2).await.as_slice(),
                    [Connecting, Waiting]
                ));
                Some((id, stream))
            } else {
                None
            };
            svc.shutdown().await.unwrap();
            assert!(StdListener::bind(old).is_ok());
            let ended = drain_after_shutdown(&mut events);
            if let Some((id, mut stream)) = waiting {
                assert_shutdowns(ended, [(id, Sender)]);
                assert_cancel(&mut stream, "shutdown").await;
            } else {
                assert!(ended.is_empty());
            }
        }
    })
    .await;
}

fn state_event(event: TransferEvent) -> (Uuid, TransferState) {
    let TransferEvent::State { transfer_id, state } = event else {
        panic!("意外事件 {event:?}")
    };
    (transfer_id, state)
}

fn drain_after_shutdown(events: &mut Events) -> Vec<(Uuid, TransferState)> {
    assert!(events.is_closed());
    std::iter::from_fn(|| events.try_recv().ok().map(state_event)).collect()
}

fn assert_shutdowns(
    ended: Vec<(Uuid, TransferState)>,
    expected: impl IntoIterator<Item = (Uuid, TransferSide)>,
) {
    let mut expected: HashMap<_, _> = expected.into_iter().collect();
    for (id, state) in ended {
        let side = expected.remove(&id).expect("未知 ID 或重复终态");
        assert!(
            matches!(state, Cancelled { by, reason: CancelReason::Shutdown } if by == side),
            "{state:?}"
        );
    }
    assert!(expected.is_empty());
}

fn assert_outbound_stopped(events: &mut Events, id: Uuid, expected: CancelReason) {
    let states = drain_after_shutdown(events);
    assert!(
        matches!(states.as_slice(), [(first, Connecting), (last, Cancelled { by: Sender, reason })] if *first == id && *last == id && *reason == expected),
        "{states:?}"
    );
}

async fn read_hello(stream: &mut TcpStream) -> Vec<u8> {
    let mut header = [0; 5];
    stream.read_exact(&mut header).await.unwrap();
    assert_eq!(header[0], 0x16);
    let len = u16::from_be_bytes([header[3], header[4]]) as usize;
    let mut record = Vec::from(header);
    record.resize(5 + len, 0);
    stream.read_exact(&mut record[5..]).await.unwrap();
    record
}

async fn stalled_handshake(
    svc: &TransferService,
    receiver: &DeviceIdentity,
    ep: &Endpoint,
) -> TcpStream {
    let relay = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let SocketAddr::V4(relay_addr) = relay.local_addr().unwrap() else {
        unreachable!()
    };
    tokio::select! {
        connection = ep.connect(receiver.device_id(), relay_addr) => {
            assert!(connection.is_err(), "中继未转发 ServerHello");
            panic!("客户端提前结束握手");
        }
        socket = async {
            let (mut client, _) = relay.accept().await.unwrap();
            let mut server = TcpStream::connect(addr(svc.port())).await.unwrap();
            write_bytes(&mut server, &read_hello(&mut client).await).await;
            assert_eq!(read_hello(&mut server).await[5], 2);
            server
        } => socket,
    }
}

async fn read_until_closed(stream: &mut (impl AsyncRead + Unpin)) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Err(e) = stream.read_to_end(&mut bytes).await {
        assert!(
            matches!(
                e.kind(),
                ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
            ),
            "{e}"
        );
    }
    bytes
}
