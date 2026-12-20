use super::*;
use crate::transfer::{
    ConnectError, Failure, IncomingItem, RejectReason::Declined, TransferState::*,
};
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener as StdListener};
use tokio::io::duplex;
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::time;

async fn run_case(test: impl Future<Output = ()>) {
    timeout(Duration::from_secs(25), test).await.unwrap();
}

fn v4(addr: SocketAddr) -> SocketAddrV4 {
    let SocketAddr::V4(addr) = addr else {
        panic!("预期 IPv4 回环地址")
    };
    addr
}

fn spare_listener() -> (StdListener, SocketAddrV4) {
    let listener = StdListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = v4(listener.local_addr().unwrap());
    (listener, addr)
}

fn assert_unused(spare: &StdListener) {
    assert_eq!(spare.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
}

fn refused_port() -> (TcpSocket, SocketAddrV4) {
    let socket = TcpSocket::new_v4().unwrap();
    socket.bind((Ipv4Addr::LOCALHOST, 0).into()).unwrap();
    let addr = v4(socket.local_addr().unwrap());
    (socket, addr)
}

// 读到 ClientHello 才推进时间，保留连接，避免主动断开掩盖握手超时。
async fn stall_handshake(listener: &TcpListener) -> TcpStream {
    let (mut peer, _) = listener.accept().await.unwrap();
    assert_eq!(peer.read_u8().await.unwrap(), 0x16);
    time::pause();
    time::advance(Duration::from_secs(10)).await;
    time::resume();
    peer
}

async fn until_terminal(events: &mut Events, id: Uuid) -> Vec<TransferState> {
    let mut states = Vec::new();
    loop {
        let next = state(events, id).await;
        let done = matches!(next, Completed | Rejected(_) | Failed(_));
        states.push(next);
        if done {
            assert_no_events(events);
            return states;
        }
    }
}

#[tokio::test]
async fn empty_candidates() {
    let (_a, sender) = identity();
    let (_b, target) = identity();
    let (out, mut events) = service(&sender);
    let (spare, last) = spare_listener();
    for (candidates, kind) in [
        (vec![], ItemKind::Text),
        (
            vec![last],
            ItemKind::File {
                name: "../x".into(),
            },
        ),
    ] {
        run_case(async {
            let (item, counts) = tracked(kind);
            let err = out
                .send_candidates(target.device_id(), candidates, vec![item])
                .await
                .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput);
            assert_eq!(counts.snapshot(), (0, 1));
            assert_no_events(&mut events);
            assert_unused(&spare);
        })
        .await;
    }
}

#[tokio::test]
async fn failed_job() {
    let (_a, sender) = identity();
    let (_b, target) = identity();
    let (_c, other) = identity();
    let (out, mut events) = service(&sender);
    let wrong = endpoint(&other);
    let (_bound, refused) = refused_port();
    let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let last = v4(silent.local_addr().unwrap());
    for first in [refused, addr(wrong.port())] {
        run_case(async {
            let (item, counts) = tracked(ItemKind::Text);
            let id = out
                .send_candidates(target.device_id(), vec![first, last], vec![item])
                .await
                .unwrap();
            if first != refused {
                assert!(wrong.accept().await.is_err());
            }
            let _peer = stall_handshake(&silent).await;
            let states = until_terminal(&mut events, id).await;
            if first == refused {
                assert!(matches!(
                    states.as_slice(),
                    [Connecting, Failed(Failure::Connect(ConnectError::Timeout))]
                ));
            } else {
                assert!(matches!(
                    states.as_slice(),
                    [
                        Connecting,
                        Failed(Failure::Connect(ConnectError::IdentityMismatch))
                    ]
                ));
            }
            assert_eq!(counts.snapshot(), (0, 1));
        })
        .await;
    }
}

#[tokio::test]
async fn fallback_once() {
    let (_a, sender) = identity();
    let (_b, target) = identity();
    let (_c, other) = identity();
    let (out, mut sending) = state_service(&sender);
    let (correct, mut receiving) = service(&target);
    let (wrong, mut wrong_events) = service(&other);
    let (_bound, refused) = refused_port();
    let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let stalled = v4(silent.local_addr().unwrap());
    let (spare, last) = spare_listener();

    for first in [refused, stalled, addr(wrong.port())] {
        run_case(async {
            let (item, counts) = tracked(ItemKind::Text);
            let candidates = vec![first, addr(correct.port()), last];
            let id = out
                .send_candidates(target.device_id(), candidates, vec![item])
                .await
                .unwrap();
            assert_eq!(id.get_version_num(), 4);
            let _peer = if first == stalled {
                Some(stall_handshake(&silent).await)
            } else {
                None
            };

            let mut incoming_ids = Vec::new();
            let mut rx = Vec::new();
            let mut received = Vec::new();
            loop {
                match receiving.recv().await.unwrap() {
                    TransferEvent::State { transfer_id, state } => {
                        assert_eq!(transfer_id, id);
                        let done = matches!(state, Completed | Rejected(_) | Failed(_));
                        rx.push(state);
                        if done {
                            break;
                        }
                    }
                    TransferEvent::Progress { transfer_id, .. } => {
                        assert_eq!(transfer_id, id);
                        assert!(matches!(rx.as_slice(), [Waiting, Receiving]));
                    }
                    TransferEvent::Incoming(req) => {
                        assert!(matches!(rx.as_slice(), [Waiting]));
                        assert_eq!(req.offer.transfer_id, id);
                        assert_eq!(req.peer_id, sender.device_id());
                        incoming_ids.push(req.offer.transfer_id);
                        assert_no_events(&mut wrong_events);
                        assert_eq!(counts.snapshot(), (0, 0));
                        let (mut reader, writer) = duplex(16);
                        assert!(req.accept(vec![IncomingItem {
                            index: 0,
                            sink: Box::new(writer)
                        }]));
                        reader.read_to_end(&mut received).await.unwrap();
                    }
                }
            }
            let tx = until_terminal(&mut sending, id).await;
            assert_eq!(received, b"abc");
            assert_eq!(incoming_ids, [id]);
            assert!(matches!(
                tx.as_slice(),
                [Connecting, Waiting, Sending { .. }, Completed]
            ));
            assert!(matches!(rx.as_slice(), [Waiting, Receiving, Completed]));
            assert_eq!(counts.snapshot().1, 1);
            assert_no_events(&mut receiving);
            assert_no_events(&mut wrong_events);
            assert_unused(&spare);
        })
        .await;
    }
}

#[tokio::test]
async fn no_replay_after_connect() {
    enum Reply {
        DropAfterByte,
        Reject,
        NoReceipt,
        Receipt,
    }
    use Reply::*;

    let (_a, sender) = identity();
    let (_b, target) = identity();
    let (out, mut events) = state_service(&sender);
    let correct = endpoint(&target);
    let (spare, last) = spare_listener();
    for reply in [DropAfterByte, Reject, NoReceipt, Receipt] {
        run_case(async {
            let (item, counts) = tracked(ItemKind::Text);
            let candidates = vec![addr(correct.port()), last];
            let id = out
                .send_candidates(target.device_id(), candidates, vec![item])
                .await
                .unwrap();
            let (peer, mut stream) = correct.accept().await.unwrap().into_parts();
            assert_eq!(peer, sender.device_id());
            if matches!(reply, DropAfterByte) {
                assert_eq!(stream.read_u8().await.unwrap(), 0);
                drop(stream);
            } else {
                let msg = read_json(&mut stream).await;
                assert_eq!(msg["type"], "offer");
                assert_eq!(msg["transferId"], id.to_string());
                assert_eq!(counts.snapshot(), (0, 0));
                if matches!(reply, Reject) {
                    let reject = json!({"type":"reject","reason":"declined"});
                    write_bytes(&mut stream, &packet(&reject)).await;
                } else {
                    let accept = json!({"type":"accept","items":[{"index":0,"offset":0}]});
                    write_bytes(&mut stream, &packet(&accept)).await;
                    assert_eq!(stream.read_u32().await.unwrap(), 8);
                    let mut body = [0; 8];
                    stream.read_exact(&mut body).await.unwrap();
                    assert_eq!(&body, b"\x01\0\0\0\0abc");
                    if matches!(reply, NoReceipt) {
                        stream.shutdown().await.unwrap();
                    } else {
                        let receipt = json!({"type":"itemReceived","index":0});
                        write_bytes(&mut stream, &packet(&receipt)).await;
                    }
                }
                assert_closed(&mut stream).await;
            }

            let states = until_terminal(&mut events, id).await;
            let connecting_count = states.iter().filter(|s| matches!(s, Connecting)).count();
            let terminal_count = states
                .iter()
                .filter(|s| matches!(s, Completed | Rejected(_) | Failed(_)))
                .count();
            assert_eq!(connecting_count, 1);
            assert_eq!(terminal_count, 1);
            match reply {
                DropAfterByte => assert!(matches!(
                    states.as_slice(),
                    [Connecting, Failed(Failure::Io(_))]
                        | [Connecting, Waiting, Failed(Failure::Io(_))]
                )),
                Reject => assert!(matches!(
                    states.as_slice(),
                    [Connecting, Waiting, Rejected(Declined)]
                )),
                NoReceipt => assert!(matches!(
                    states.as_slice(),
                    [Connecting, Waiting, Sending { .. }, Failed(Failure::Io(_))]
                )),
                Receipt => assert!(matches!(
                    states.as_slice(),
                    [Connecting, Waiting, Sending { .. }, Completed]
                )),
            }
            if matches!(reply, DropAfterByte | Reject) {
                assert_eq!(counts.snapshot(), (0, 1));
            }
            assert_unused(&spare);
        })
        .await;
    }
}
