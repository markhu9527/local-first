use super::*;
use crate::transfer::session::SessionError;

async fn offered(
    items: Vec<OutgoingItem>,
) -> (
    TransferService,
    Events,
    impl AsyncRead + AsyncWrite + Unpin,
    Uuid,
) {
    let (_da, a) = identity();
    let (_db, b) = identity();
    let (tx, events) = state_service(&a);
    let ep = endpoint(&b);
    let id = tx
        .send(b.device_id(), addr(ep.port()), items)
        .await
        .unwrap();
    let (peer_id, mut peer) = ep.accept().await.unwrap().into_parts();
    assert_eq!(peer_id, a.device_id());
    let offer = read_json(&mut peer).await;
    assert_eq!(offer["type"], "offer");
    assert_eq!(offer["transferId"], id.to_string());
    assert_eq!(offer["items"], manifest());
    (tx, events, peer, id)
}

async fn read_chunk(peer: &mut (impl AsyncRead + Unpin), index: u32, len: usize) -> Vec<u8> {
    assert_eq!(peer.read_u32().await.unwrap() as usize, 5 + len);
    assert_eq!(peer.read_u8().await.unwrap(), 1);
    assert_eq!(peer.read_u32().await.unwrap(), index);
    let mut bytes = vec![0; len];
    peer.read_exact(&mut bytes).await.unwrap();
    bytes
}

async fn read_file(peer: &mut (impl AsyncRead + Unpin)) {
    let mut bytes = read_chunk(peer, 2, 65_536).await;
    bytes.extend(read_chunk(peer, 2, 3).await);
    assert_eq!(bytes, input(2));
}

async fn read_selected(peer: &mut (impl AsyncRead + Unpin)) {
    assert_eq!(read_chunk(peer, 0, 3).await, input(0));
    read_file(peer).await;
    assert_eq!(read_chunk(peer, 4, 4).await, input(4));
    assert_quiet(peer).await;
}

async fn acknowledge(peer: &mut (impl AsyncWrite + Unpin), indices: &[u32]) {
    for &i in indices {
        write_bytes(peer, &packet(&receipt(i))).await;
    }
}

#[tokio::test]
async fn delayed_first() {
    within_limit(async {
        let (items, reads) = sources(None);
        let (_tx, mut events, mut peer, id) = offered(items).await;
        write_bytes(&mut peer, &packet(&selection(&[4, 3, 2, 0]))).await;
        read_selected(&mut peer).await;
        assert_eq!(
            (reads[1].polls.load(SeqCst), reads[3].polls.load(SeqCst)),
            (0, 0)
        );
        acknowledge(&mut peer, &[4, 3, 2]).await;
        let mut seen = states(&mut events, id, 3).await;
        assert!(matches!(
            seen.as_slice(),
            [Connecting, Waiting, Sending { accepted_indices, total_bytes: 65_546 }]
                if accepted_indices.as_slice() == [0, 2, 3, 4]
        ));
        assert_quiet(&mut peer).await;
        acknowledge(&mut peer, &[0]).await;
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
async fn bad_selection() {
    within_limit(async {
        let mut offset = selection(&[0, 2]);
        offset["items"][1]["offset"] = json!(1);
        for reply in [
            selection(&[0, 0]),
            selection(&[0, u32::MAX]),
            offset,
            selection(&[]),
        ] {
            let (items, reads) = sources(None);
            let (_tx, mut events, mut peer, id) = offered(items).await;
            write_bytes(&mut peer, &packet(&reply)).await;
            if reply == selection(&[]) {
                assert_closed(&mut peer).await;
                assert!(matches!(
                    states(&mut events, id, 3).await.as_slice(),
                    [Connecting, Waiting, Rejected(Declined)]
                ));
            } else {
                assert_cancel(&mut peer, "protocol").await;
                assert!(matches!(
                    states(&mut events, id, 3).await.as_slice(),
                    [Connecting, Waiting, Failed(Failure::Protocol)]
                ));
            }
            assert_eq!(reads.iter().map(|r| r.polls.load(SeqCst)).sum::<usize>(), 0);
        }
    })
    .await;
}

#[tokio::test]
async fn missing_or_invalid_receipt() {
    within_limit(async {
        for missing in PARTIAL {
            let (_tx, mut events, mut peer, id) = offered(sources(None).0).await;
            write_bytes(&mut peer, &packet(&selection(&PARTIAL))).await;
            read_selected(&mut peer).await;
            for i in PARTIAL {
                if i != missing {
                    acknowledge(&mut peer, &[i]).await;
                }
            }
            assert!(matches!(
                states(&mut events, id, 3).await.as_slice(),
                [Connecting, Waiting, Sending { .. }]
            ));
            assert_quiet(&mut peer).await;
            peer.shutdown().await.unwrap();
            assert_closed(&mut peer).await;
            assert!(matches!(
                states(&mut events, id, 1).await.as_slice(),
                [Failed(Failure::Io(_))]
            ));
        }
        for acks in [&[2, 2][..], &[1], &[99], &[4]] {
            let (pause, reached, _release) = gate();
            let early = acks == [4];
            let (_tx, mut events, mut peer, id) = offered(sources(early.then_some(pause)).0).await;
            write_bytes(&mut peer, &packet(&selection(&PARTIAL))).await;
            if early {
                assert_eq!(read_chunk(&mut peer, 0, 3).await, input(0));
                reached.await.unwrap();
            } else {
                read_selected(&mut peer).await;
            }
            acknowledge(&mut peer, acks).await;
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
    })
    .await;
}

fn selected(items: Vec<OutgoingItem>, indices: &[u32]) -> Vec<(u32, OutgoingItem)> {
    (0..)
        .zip(items)
        .filter(|(i, _)| indices.contains(i))
        .collect()
}

#[tokio::test]
async fn split_receipt() {
    within_limit(async {
        for index in [0, 2] {
            let (sock, mut peer) = duplex(16);
            let (rx, tx) = split(sock);
            let consumed = Arc::new(AtomicUsize::new(0));
            let mut session =
                DataSession::new(FrameReader::default(), ReadProbe(rx, consumed.clone()), tx);
            let (pause, reached, release) = gate();
            let (items, _) = sources(Some(pause));
            let sending = session.send_items(selected(items, &PARTIAL));
            tokio::pin!(sending);
            assert_pending(&mut sending).await;
            assert_eq!(read_chunk(&mut peer, 0, 3).await, input(0));
            reached.await.unwrap();
            let ack = packet(&receipt(index));
            write_bytes(&mut peer, &ack[..2]).await;
            assert_pending(&mut sending).await;
            assert_eq!(consumed.load(SeqCst), 2);
            release.send(()).unwrap();
            let (result, ()) = tokio::join!(sending, async {
                read_file(&mut peer).await;
                assert_eq!(read_chunk(&mut peer, 4, 4).await, input(4));
                write_bytes(&mut peer, &ack[2..]).await;
                if index == 0 {
                    acknowledge(&mut peer, &[2, 3, 4]).await;
                }
            });
            if index == 0 {
                assert!(result.is_ok());
            } else {
                assert!(matches!(
                    result,
                    Err(SessionError::Local(Failure::Protocol))
                ));
            }
        }
    })
    .await;
}

#[tokio::test]
async fn send_under_pressure() {
    within_limit(async {
        let (sock, mut peer) = duplex(16);
        let (rx, tx) = split(sock);
        let mut session = DataSession::new(FrameReader::default(), rx, tx);
        let (pause, reached, release) = gate();
        let mut items = selected(sources(None).0, &[0, 2, 3]);
        // 短读后阻塞源，暴露丢弃并重建 read_exact 时丢失的前缀。
        let mut prefix = input(2);
        let tail = prefix.split_off(7);
        let (rest, _) = source(io::Cursor::new(tail), 65_532, Some(pause));
        let consumed = Arc::new(AtomicUsize::new(0));
        let file = io::Cursor::new(prefix).chain(rest.source);
        items[1].1.source = Box::new(ReadProbe(file, consumed.clone()));
        let sending = session.send_items(items);
        tokio::pin!(sending);
        assert_pending(&mut sending).await;
        assert_eq!(read_chunk(&mut peer, 0, 3).await, input(0));
        reached.await.unwrap();
        assert_eq!(consumed.load(SeqCst), 7);
        assert!(packet(&receipt(3)).len() > 16);
        tokio::select! {
            result = &mut sending => panic!("源尚未放行: {result:?}"),
            () = acknowledge(&mut peer, &[3]) => {}
        }
        release.send(()).unwrap();
        assert_pending(&mut sending).await;
        assert_eq!(consumed.load(SeqCst), 65_536);
        let (result, ()) = tokio::join!(sending, async {
            acknowledge(&mut peer, &[0]).await;
            assert_eq!(consumed.load(SeqCst), 65_536);
            read_file(&mut peer).await;
            acknowledge(&mut peer, &[2]).await;
        });
        assert!(result.is_ok());
    })
    .await;
}
