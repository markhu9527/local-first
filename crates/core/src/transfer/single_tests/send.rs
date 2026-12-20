use super::*;
use crate::transfer::CancelReason;
use crate::transfer::ConnectError;
use crate::transfer::session::SessionError;

pub(super) async fn offered(
    item: OutgoingItem,
) -> (
    TransferService,
    Events,
    impl AsyncRead + AsyncWrite + Unpin,
    Uuid,
    u32,
) {
    let (_da, a) = identity();
    let (_db, b) = identity();
    let (tx, events) = state_service(&a);
    let ep = endpoint(&b);
    let id = tx
        .send(b.device_id(), addr(ep.port()), vec![item])
        .await
        .unwrap();
    let (peer, mut stream) = ep.accept().await.unwrap().into_parts();
    assert_eq!(peer, a.device_id());
    let offer = read_json(&mut stream).await;
    assert_eq!(offer["type"], "offer");
    assert_eq!(offer["transferId"], id.to_string());
    let index = offer["items"][0]["index"].as_u64().unwrap() as u32;
    (tx, events, stream, id, index)
}

pub(super) async fn read_data(
    peer: &mut (impl AsyncRead + Unpin),
    index: u32,
    len: usize,
) -> Vec<u8> {
    assert_eq!(peer.read_u32().await.unwrap() as usize, 5 + len);
    assert_eq!(peer.read_u8().await.unwrap(), 1);
    assert_eq!(peer.read_u32().await.unwrap(), index);
    let mut bytes = vec![0; len];
    peer.read_exact(&mut bytes).await.unwrap();
    bytes
}

#[tokio::test]
async fn waits_for_accept_and_receipt() {
    within_limit(async {
        let input = sample();
        let (item, reads) = source(io::Cursor::new(input.clone()), 65_539, None);
        let (_tx, mut events, mut peer, id, i) = offered(item).await;
        let mut seen = states(&mut events, id, 2).await;
        assert!(matches!(seen.as_slice(), [Connecting, Waiting]));
        assert_quiet(&mut peer).await;
        assert_eq!(reads.polls.load(Ordering::SeqCst), 0);
        write_bytes(&mut peer, &packet(&accept(i, 0))).await;
        let mut bytes = read_data(&mut peer, i, 65_536).await;
        bytes.extend(read_data(&mut peer, i, 3).await);
        assert_eq!(bytes, input);
        assert_quiet(&mut peer).await;
        seen.extend(states(&mut events, id, 1).await);
        assert!(matches!(
            seen.as_slice(),
            [Connecting, Waiting, Sending { .. }]
        ));

        let ack = packet(&receipt(i));
        write_bytes(&mut peer, &ack[..8]).await;
        assert_quiet(&mut peer).await;
        assert_no_events(&mut events);
        write_bytes(&mut peer, &ack[8..]).await;
        seen.extend(states(&mut events, id, 1).await);
        assert!(matches!(
            seen.as_slice(),
            [Connecting, Waiting, Sending { .. }, Completed]
        ));
        assert_closed(&mut peer).await;
        assert_no_events(&mut events);
    })
    .await;
}

#[tokio::test]
async fn bad_accept_never_reads_source() {
    within_limit(async {
        for case in 0..4 {
            let (item, reads) = source(io::repeat(0), 3, None);
            let (_tx, mut events, mut peer, id, i) = offered(item).await;
            let reply = match case {
                0 => accept(i, 1),
                1 => accept(i + 1, 0),
                2 => {
                    json!({"type":"accept","items":[{"index":i,"offset":0},{"index":i,"offset":0}]})
                }
                _ => receipt(i),
            };
            write_bytes(&mut peer, &packet(&reply)).await;
            assert_cancel(&mut peer, "protocol").await;
            assert_eq!(reads.polls.load(Ordering::SeqCst), 0);
            assert!(matches!(
                states(&mut events, id, 3).await.as_slice(),
                [Connecting, Waiting, Failed(Failure::Protocol)]
            ));
        }
    })
    .await;
}

#[tokio::test]
async fn receipt_must_match_and_follow_data() {
    within_limit(async {
        for cut in [2, 8] {
            let (sock, mut peer) = duplex(256);
            let (rx, tx) = split(sock);
            let count = Arc::new(AtomicUsize::new(0));
            let mut session =
                DataSession::new(FrameReader::default(), ReadProbe(rx, count.clone()), tx);
            let (pause, reached, release) = gate();
            let (item, _) = source(&b"abc"[..], 3, Some(pause));
            let transfer = async {
                session.send_body(ItemSource::new(7, item)).await?;
                session.expect_receipt(7).await
            };
            tokio::pin!(transfer);
            assert_pending(&mut transfer).await;
            reached.await.unwrap();
            let ack = packet(&receipt(7));
            write_bytes(&mut peer, &ack[..cut]).await;
            assert_pending(&mut transfer).await;
            assert_eq!(count.load(Ordering::SeqCst), cut);
            release.send(()).unwrap();
            assert_pending(&mut transfer).await;
            assert_eq!(read_data(&mut peer, 7, 3).await, b"abc");
            write_bytes(&mut peer, &ack[cut..]).await;
            assert!(matches!(
                transfer.await,
                Err(SessionError::Local(Failure::Protocol))
            ));
            assert_eq!(read_json(&mut peer).await, cancel("protocol"));
        }

        for disconnect in [false, true] {
            let (item, _) = source(&b"abc"[..], 3, None);
            let (_tx, mut events, mut peer, id, i) = offered(item).await;
            write_bytes(&mut peer, &packet(&accept(i, 0))).await;
            assert_eq!(read_data(&mut peer, i, 3).await, b"abc");
            if disconnect {
                peer.shutdown().await.unwrap();
                assert_closed(&mut peer).await;
                assert!(matches!(
                    states(&mut events, id, 4).await.as_slice(),
                    [Connecting, Waiting, Sending { .. }, Failed(Failure::Io(_))]
                ));
            } else {
                write_bytes(&mut peer, &packet(&receipt(i + 1))).await;
                assert_cancel(&mut peer, "protocol").await;
                assert!(matches!(
                    states(&mut events, id, 4).await.as_slice(),
                    [
                        Connecting,
                        Waiting,
                        Sending { .. },
                        Failed(Failure::Protocol)
                    ]
                ));
            }
        }
    })
    .await;
}

#[tokio::test]
async fn partial_receipt_during_last_short_write() {
    within_limit(async {
        let (sock, mut peer) = duplex(16);
        let (rx, tx) = split(sock);
        let consumed = Arc::new(AtomicUsize::new(0));
        let mut session =
            DataSession::new(FrameReader::default(), ReadProbe(rx, consumed.clone()), tx);
        let (item, _) = source(io::repeat(42), 32, None);
        let ack = packet(&receipt(7));
        let result = {
            let transfer = async {
                session.send_body(ItemSource::new(7, item)).await?;
                session.expect_receipt(7).await
            };
            tokio::pin!(transfer);
            assert_pending(&mut transfer).await;
            write_bytes(&mut peer, &ack[..8]).await;
            assert_pending(&mut transfer).await;
            assert_eq!(consumed.load(Ordering::SeqCst), 8);
            let (result, ()) = tokio::join!(transfer, async {
                assert_eq!(read_data(&mut peer, 7, 32).await, vec![42; 32]);
                write_bytes(&mut peer, &ack[8..]).await;
            });
            result
        };
        assert!(matches!(
            result,
            Err(SessionError::Local(Failure::Protocol))
        ));
        tokio::join!(session.close(), assert_cancel(&mut peer, "protocol"));
    })
    .await;
}

#[tokio::test]
async fn backpressure_and_reverse_cancel() {
    within_limit(async {
        let (sock, mut peer) = duplex(256);
        let (rx, tx) = split(sock);
        let mut session = DataSession::new(FrameReader::default(), rx, tx);
        let (pause, reached, _release) = gate();
        let (item, _) = source(io::repeat(1), 8, Some(pause));
        let (result, ()) = tokio::join!(session.send_body(ItemSource::new(7, item)), async {
            reached.await.unwrap();
            write_bytes(&mut peer, &packet(&cancel("storage"))).await;
        });
        assert!(matches!(
            result,
            Err(SessionError::Peer(CancelReason::Storage))
        ));
        session.close().await;
        assert_closed(&mut peer).await;

        // 反向取消和非法回执均须打断短写，不能把 cancel 拼到半个数据帧后。
        for reverse in [cancel("storage"), receipt(7)] {
            let (sock, mut peer) = duplex(256);
            let (rx, tx) = split(sock);
            let mut session = DataSession::new(FrameReader::default(), rx, tx);
            let (item, reads) = source(io::repeat(9), 131_072, None);
            let result = {
                let sending = session.send_body(ItemSource::new(7, item));
                tokio::pin!(sending);
                assert_pending(&mut sending).await;
                assert_eq!(reads.bytes.load(Ordering::SeqCst), 65_536);
                write_bytes(&mut peer, &packet(&reverse)).await;
                sending.await
            };
            if reverse["type"] == "cancel" {
                assert!(matches!(
                    result,
                    Err(SessionError::Peer(CancelReason::Storage))
                ));
            } else {
                assert!(matches!(
                    result,
                    Err(SessionError::Local(Failure::Protocol))
                ));
            }
            session.close().await;
            let mut prefix = Vec::new();
            peer.read_to_end(&mut prefix).await.unwrap();
            assert_eq!(prefix.len(), 256);
            assert_eq!(&prefix[..9], &[0, 1, 0, 5, 1, 0, 0, 0, 7]);
            assert_eq!(&prefix[9..], &[9; 247]);
            assert_eq!(reads.bytes.load(Ordering::SeqCst), 65_536);
        }
    })
    .await;
}

#[tokio::test]
async fn source_eof_cancels_transfer() {
    within_limit(async {
        let (item, _) = source(&b"abcd"[..], 5, None);
        let (_tx, mut events, mut peer, id, i) = offered(item).await;
        write_bytes(&mut peer, &packet(&accept(i, 0))).await;
        assert_cancel(&mut peer, "storage").await;
        assert!(matches!(states(&mut events, id, 4).await.as_slice(),
            [Connecting, Waiting, Sending { .. }, Failed(Failure::Storage(e))] if e.kind() == io::ErrorKind::UnexpectedEof));
    }).await;
}

#[tokio::test(start_paused = true)]
async fn full_transport_does_not_delay_storage_error() {
    within_limit(async {
        // 第一帧之后只剩两个空位。取消帧写不完，调用方仍须及时获知原始错误。
        let (sock, mut peer) = duplex(65_536 + 9 + 2);
        let (rx, tx) = split(sock);
        let mut session = DataSession::new(FrameReader::default(), rx, tx);
        let (item, _) = source(io::Read::take(io::repeat(9), 65_536), 65_537, None);
        let result = session.send_body(ItemSource::new(7, item)).await;
        assert!(
            matches!(result, Err(SessionError::Local(Failure::Storage(e))) if e.kind() == io::ErrorKind::UnexpectedEof)
        );
        tokio::join!(session.close(), async {
            assert_eq!(read_data(&mut peer, 7, 65_536).await, vec![9; 65_536]);
            assert_cancel(&mut peer, "storage").await;
        });
    })
    .await;
}

#[tokio::test]
async fn wrong_target_with_real_offer() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (_dc, c) = identity();
        let (tx, mut events) = service(&a);
        let (rx, mut receiving) = service(&b);
        let ep = endpoint(&b);
        for port in [rx.port(), ep.port()] {
            let (item, reads) = source(&b"abc"[..], 3, None);
            let id = tx
                .send(c.device_id(), addr(port), vec![item])
                .await
                .unwrap();
            if port == ep.port() {
                assert!(ep.accept().await.is_err());
            }
            assert!(matches!(
                states(&mut events, id, 2).await.as_slice(),
                [
                    Connecting,
                    Failed(Failure::Connect(ConnectError::IdentityMismatch))
                ]
            ));
            assert_eq!(reads.polls.load(Ordering::SeqCst), 0);
            assert_no_events(&mut receiving);
        }
    })
    .await;
}
