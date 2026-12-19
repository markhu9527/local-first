use super::*;
use crate::transfer::session::SessionError;
use crate::transfer::{CancelReason, TransferSide, TransferSide::*};

#[tokio::test]
async fn peer_wire() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let ep = endpoint(&a);
        let (rx, mut events) = service(&b);
        for reason in ["user", "shutdown", "storage", "protocol"] {
            let (item, _) = source(&b"abc"[..], 3, None);
            let (_tx, mut sending, mut peer, id, _) = send::offered(item).await;
            assert!(matches!(
                states(&mut sending, id, 2).await.as_slice(),
                [Connecting, Waiting]
            ));
            send_in_parts(&mut peer, reason).await;
            assert_end(state(&mut sending, id).await, Receiver, reason);
            assert_closed(&mut peer).await;
            assert_no_events(&mut sending);

            let mut peer = connect(&ep, &b, &rx).await;
            let id = Uuid::new_v4();
            write_bytes(&mut peer, &packet(&offer(id))).await;
            let req = incoming(&mut events, id).await;
            send_in_parts(&mut peer, reason).await;
            assert_end(state(&mut events, id).await, Sender, reason);
            assert_closed(&mut peer).await;
            assert!(!req.reject());
            assert_no_events(&mut events);
        }

        let mut peer = connect(&ep, &b, &rx).await;
        send_in_parts(&mut peer, "user").await;
        assert_closed(&mut peer).await;
        assert_no_events(&mut events);
    })
    .await;
}

async fn send_in_parts(peer: &mut (impl AsyncWrite + Unpin), reason: &str) {
    let wire = packet(&cancel(reason));
    write_bytes(peer, &wire[..6]).await;
    write_bytes(peer, &wire[6..]).await;
}

fn assert_end(state: TransferState, peer: TransferSide, reason: &str) {
    match reason {
        "user" => {
            assert!(matches!(state, Cancelled { by, reason: CancelReason::User } if by == peer))
        }
        "shutdown" => {
            assert!(matches!(state, Cancelled { by, reason: CancelReason::Shutdown } if by == peer))
        }
        "storage" => assert!(matches!(state, Failed(Failure::PeerStorage))),
        "protocol" => assert!(matches!(state, Failed(Failure::Protocol))),
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn peer_during_io() {
    within_limit(async {
        // 分别停在源、网络短写和末条回执等待。
        for (size, gate_source) in [(3, true), (65_536, false), (3, false)] {
            let (sock, mut peer) = duplex(64);
            let (rx, tx) = split(sock);
            let mut session = DataSession::new(FrameReader::default(), rx, tx);
            let (pause, reached, _release) = gate();
            let (item, _) = source(io::repeat(9), size, gate_source.then_some(pause));
            let result = {
                let sending = session.send_items(vec![(0, item)]);
                tokio::pin!(sending);
                assert_pending(&mut sending).await;
                if gate_source {
                    reached.await.unwrap();
                } else if size == 3 {
                    assert_eq!(send::read_data(&mut peer, 0, 3).await, [9; 3]);
                }
                send_in_parts(&mut peer, "user").await;
                sending.await
            };
            assert!(matches!(
                result,
                Err(SessionError::Peer(CancelReason::User))
            ));
            session.close().await;
            let mut tail = Vec::new();
            peer.read_to_end(&mut tail).await.unwrap();
            if size == 65_536 {
                assert_eq!(tail, data(0, &[9; 65_536])[..64]);
            } else {
                assert!(tail.is_empty());
            }
        }

        for stage in [Stage::Write, Stage::Flush, Stage::Shutdown] {
            let (sock, mut peer) = duplex(256);
            let (rx, tx) = split(sock);
            let mut session = DataSession::new(FrameReader::default(), rx, tx);
            let (pause, reached, _release) = gate();
            let (item, counts) = sink(0, None, VecDeque::from([(stage, pause)]));
            let result = {
                let receive = session.receive_items(vec![(item, 3)]);
                tokio::pin!(receive);
                write_bytes(&mut peer, &data(0, b"abc")).await;
                assert_pending(&mut receive).await;
                reached.await.unwrap();
                send_in_parts(&mut peer, "user").await;
                receive.await
            };
            assert!(matches!(
                result,
                Err(SessionError::Peer(CancelReason::User))
            ));
            let expected = if stage == Stage::Write { 2 } else { 3 };
            receive::assert_discarded(&counts, expected);
            session.close().await;
            assert_closed(&mut peer).await;
        }
    })
    .await;
}

#[tokio::test]
async fn one_frame_ahead() {
    within_limit(async {
        let (sock, mut peer) = duplex(256);
        let (rx, tx) = split(sock);
        let consumed = Arc::new(AtomicUsize::new(0));
        let mut session =
            DataSession::new(FrameReader::default(), ReadProbe(rx, consumed.clone()), tx);
        let (pause, reached, release) = gate();
        let (item, counts) = sink(0, None, VecDeque::from([(Stage::Write, pause)]));
        let wire = [data(0, b"abc"), data(0, b"d"), data(0, b"e")].concat();
        write_bytes(&mut peer, &wire).await;
        let receiving = session.receive_items(vec![(item, 5)]);
        tokio::pin!(receiving);
        assert_pending(&mut receiving).await;
        reached.await.unwrap();
        assert_pending(&mut receiving).await;
        assert_eq!(consumed.load(Ordering::SeqCst), 22);
        assert_eq!(counts.lock().unwrap().written, 2);
        assert_quiet(&mut peer).await;
        release.send(()).unwrap();
        receiving.await.unwrap();
        assert_eq!(counts.lock().unwrap().published, b"abcde");
        assert_eq!(read_json(&mut peer).await, receipt(0));
        assert_quiet(&mut peer).await;
    })
    .await;
}

#[tokio::test]
async fn cancel_after_buffered_data() {
    within_limit(async {
        let (sock, mut peer) = duplex(256);
        let (rx, tx) = split(sock);
        let consumed = Arc::new(AtomicUsize::new(0));
        let mut session =
            DataSession::new(FrameReader::default(), ReadProbe(rx, consumed.clone()), tx);
        let (pause, reached, release) = gate();
        let (item, counts) = sink(0, None, VecDeque::from([(Stage::Write, pause)]));
        let wire = [data(0, b"abc"), data(0, b"d"), packet(&cancel("user"))].concat();
        write_bytes(&mut peer, &wire).await;
        let result = {
            let receiving = session.receive_items(vec![(item, 5)]);
            tokio::pin!(receiving);
            assert_pending(&mut receiving).await;
            reached.await.unwrap();
            assert_pending(&mut receiving).await;
            assert_eq!(consumed.load(Ordering::SeqCst), 22);
            release.send(()).unwrap();
            receiving.await
        };
        assert!(matches!(
            result,
            Err(SessionError::Peer(CancelReason::User))
        ));
        receive::assert_discarded(&counts, 4);
        session.close().await;
        assert_closed(&mut peer).await;
    })
    .await;
}

fn data(index: u32, payload: &[u8]) -> Vec<u8> {
    let body = data_body(index, payload);
    [&(body.len() as u32).to_be_bytes()[..], &body].concat()
}
