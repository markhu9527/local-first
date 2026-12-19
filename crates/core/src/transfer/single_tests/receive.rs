use super::*;
use crate::transfer::protocol::Accepted;
use crate::transfer::{Incoming, TransferEvent};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

fn offer(id: Uuid, size: u64) -> Vec<u8> {
    packet(&json!({
        "type":"offer","transferId":id,"senderName":"甲","senderPlatform":"linux",
        "items":[{"index":7,"kind":"text","size":size}]
    }))
}

fn data(index: u32, payload: &[u8]) -> Vec<u8> {
    let mut wire = ((payload.len() + 5) as u32).to_be_bytes().to_vec();
    wire.extend(data_body(index, payload));
    wire
}

async fn pending_offer(
    size: u64,
) -> (
    TransferService,
    Events,
    impl AsyncRead + AsyncWrite + Unpin,
    Incoming,
) {
    let (_da, a) = identity();
    let (_db, b) = identity();
    let (rx, mut events) = service(&b);
    let ep = endpoint(&a);
    let mut peer = connect(&ep, &b, &rx).await;
    let id = Uuid::new_v4();
    write_bytes(&mut peer, &offer(id, size)).await;
    let req = incoming(&mut events, id).await;
    assert_eq!(req.peer_id, a.device_id());
    (rx, events, peer, req)
}

async fn accepted(
    size: u64,
    item: IncomingItem,
) -> (
    TransferService,
    Events,
    impl AsyncRead + AsyncWrite + Unpin,
    Uuid,
) {
    let (rx, mut events, mut peer, req) = pending_offer(size).await;
    let id = req.offer.transfer_id;
    assert!(req.accept(vec![item]));
    assert_eq!(read_json(&mut peer).await, accept(7, 0));
    assert!(matches!(state(&mut events, id).await, Receiving));
    (rx, events, peer, id)
}

fn assert_discarded(counts: &Mutex<Writes>, written: usize) {
    let writes = counts.lock().unwrap();
    assert_eq!(writes.written, written);
    assert_eq!(writes.discarded, 1);
    assert!(writes.published.is_empty());
}

#[tokio::test]
async fn text_and_named_file() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut sending) = service(&a);
        let (rx, mut receiving) = service(&b);
        for (kind, input) in [
            (ItemKind::Text, "你好，Local First".as_bytes().to_vec()),
            (
                ItemKind::File {
                    name: "样本.bin".into(),
                },
                sample(),
            ),
        ] {
            let size = input.len() as u64;
            let item = OutgoingItem {
                kind: kind.clone(),
                size,
                source: Box::new(io::Cursor::new(input.clone())),
            };
            let id = tx
                .send(b.device_id(), addr(rx.port()), vec![item])
                .await
                .unwrap();
            let request = incoming(&mut receiving, id).await;
            assert_eq!(request.peer_id, a.device_id());
            let [entry] = request.offer.items.as_slice() else {
                panic!("应只有一项")
            };
            assert_eq!(entry.kind, kind);
            assert_eq!(entry.size, size);
            let (item, counts) = sink(entry.index, None, VecDeque::new());
            assert!(request.accept(vec![item]));
            assert!(matches!(
                states(&mut receiving, id, 2).await.as_slice(),
                [Receiving, Completed]
            ));
            assert_eq!(counts.lock().unwrap().published, input);
            assert!(matches!(
                states(&mut sending, id, 4).await.as_slice(),
                [Connecting, Waiting, Sending, Completed]
            ));
        }
    })
    .await;
}

#[tokio::test]
async fn early_frame_stays_early() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let ep = endpoint(&a);
        let frame = data(7, b"abc");
        for immediate in [false, true] {
            let (item, counts) = sink(7, None, VecDeque::new());
            let slot = Arc::new(Mutex::new(Some(item)));
            let copy = slot.clone();
            let (tx, mut events) = mpsc::unbounded_channel();
            let rx =
                TransferService::start(
                    &Handle::current(),
                    &b,
                    LOOPBACK,
                    move |event| match event {
                        TransferEvent::Incoming(req) if immediate => {
                            assert!(req.accept(vec![copy.lock().unwrap().take().unwrap()]));
                        }
                        other => tx.send(other).unwrap(),
                    },
                )
                .unwrap();
            let mut peer = connect(&ep, &b, &rx).await;
            let id = Uuid::new_v4();
            write_bytes(&mut peer, &[offer(id, 3), frame.clone()].concat()).await;
            assert_cancel(&mut peer, "protocol").await;
            if immediate {
                assert!(matches!(state(&mut events, id).await, Waiting));
            } else {
                let late = incoming(&mut events, id).await;
                assert!(!late.accept(vec![slot.lock().unwrap().take().unwrap()]));
            }
            assert!(matches!(
                states(&mut events, id, 1).await.as_slice(),
                [Failed(Failure::Protocol)]
            ));
            assert_discarded(&counts, 0);
        }

        for (cut, already_read) in [(2, true), (4, true), (10, true), (2, false), (10, false)] {
            let (sock, mut peer) = duplex(256);
            let (mut rx, tx) = split(sock);
            let mut frames = FrameReader::default();
            write_bytes(&mut peer, &frame[..cut]).await;
            if already_read {
                assert_pending(frames.read(&mut rx)).await;
                assert!(frames.has_partial());
            }
            let mut session = DataSession::new(frames, rx, tx);
            let (item, counts) = sink(7, None, VecDeque::new());
            let result = {
                let receive = async {
                    session
                        .send_accept(vec![Accepted {
                            index: 7,
                            offset: 0,
                        }])
                        .await?;
                    session.receive_body(ItemSink::new(item, 3)).await
                };
                tokio::pin!(receive);
                assert_pending(&mut receive).await;
                assert_quiet(&mut peer).await;
                write_bytes(&mut peer, &frame[cut..]).await;
                receive.await
            };
            assert!(matches!(result, Err(Failure::Protocol)));
            session.close().await;
            assert_cancel(&mut peer, "protocol").await;
            assert_discarded(&counts, 0);
        }
    })
    .await;
}

#[tokio::test]
async fn partial_cancel_during_accept_flush() {
    within_limit(async {
        let (sock, mut peer) = duplex(16);
        let (rx, tx) = split(sock);
        let consumed = Arc::new(AtomicUsize::new(0));
        let mut session = DataSession::new(
            FrameReader::default(),
            ReadProbe(rx, consumed.clone()),
            tokio::io::BufWriter::new(tx),
        );
        let bytes = packet(&cancel("storage"));
        let result = {
            let accepting = session.send_accept(vec![Accepted {
                index: 7,
                offset: 0,
            }]);
            tokio::pin!(accepting);
            assert_pending(&mut accepting).await;
            write_bytes(&mut peer, &bytes[..2]).await;
            assert_pending(&mut accepting).await;
            assert_eq!(consumed.load(Ordering::SeqCst), 2);
            let (result, ()) = tokio::join!(accepting, async {
                assert_eq!(read_json(&mut peer).await, accept(7, 0));
                write_bytes(&mut peer, &bytes[2..]).await;
            });
            result
        };
        assert!(matches!(result, Err(Failure::PeerStorage)));
        session.close().await;
        assert_closed(&mut peer).await;
    })
    .await;
}

#[tokio::test]
async fn wrong_index_or_overrun() {
    within_limit(async {
        for bad in [data(8, b"de"), data(7, b"def")] {
            let (item, counts) = sink(7, None, VecDeque::new());
            let (_rx, mut events, mut peer, id) = accepted(5, item).await;
            write_bytes(&mut peer, &[data(7, b"abc"), bad].concat()).await;
            assert_cancel(&mut peer, "protocol").await;
            assert!(matches!(
                states(&mut events, id, 1).await.as_slice(),
                [Failed(Failure::Protocol)]
            ));
            assert_discarded(&counts, 3);
        }
    })
    .await;
}

#[tokio::test]
async fn extra_frame_before_receipt() {
    within_limit(async {
        let extra = data(7, b"!");
        for cut in [extra.len(), 2, 8] {
            let (sock, mut peer) = duplex(256);
            let (rx, tx) = split(sock);
            let mut session = DataSession::new(FrameReader::default(), rx, tx);
            let (item, counts) = sink(7, None, VecDeque::new());
            write_bytes(
                &mut peer,
                &[data(7, b"abcde"), extra[..cut].to_vec()].concat(),
            )
            .await;
            let result = {
                let receive = session.receive_body(ItemSink::new(item, 5));
                tokio::pin!(receive);
                if cut < extra.len() {
                    assert_pending(&mut receive).await;
                    assert!(counts.lock().unwrap().published.is_empty());
                    write_bytes(&mut peer, &extra[cut..]).await;
                }
                receive.await
            };
            assert!(matches!(result, Err(Failure::Protocol)));
            session.close().await;
            assert_cancel(&mut peer, "protocol").await;
            assert_discarded(&counts, 5);
        }
    })
    .await;
}

#[tokio::test]
async fn receipt_follows_finish() {
    within_limit(async {
        let mut gates = VecDeque::new();
        let mut controls = Vec::new();
        for stage in [Stage::Write, Stage::Flush, Stage::Shutdown] {
            let (pause, reached, release) = gate();
            gates.push_back((stage, pause));
            controls.push((stage, reached, release));
        }
        let (item, counts) = sink(7, None, gates);
        let (_rx, mut events, mut peer, id) = accepted(3, item).await;
        write_bytes(&mut peer, &data(7, b"abc")).await;
        for (stage, reached, release) in controls {
            reached.await.unwrap();
            assert_quiet(&mut peer).await;
            assert_no_events(&mut events);
            let expected = if stage == Stage::Write { 2 } else { 3 };
            assert_eq!(counts.lock().unwrap().written, expected);
            assert!(counts.lock().unwrap().published.is_empty());
            release.send(()).unwrap();
        }
        assert_eq!(read_json(&mut peer).await, receipt(7));
        assert_eq!(counts.lock().unwrap().published, b"abc");
        assert_closed(&mut peer).await;
        assert!(matches!(
            states(&mut events, id, 1).await.as_slice(),
            [Completed]
        ));
    })
    .await;
}

#[tokio::test]
async fn storage_failure_discards_prefix() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut sending) = service(&a);
        let (rx, mut receiving) = service(&b);
        for stage in [Stage::Write, Stage::Flush, Stage::Shutdown] {
            let written = if stage == Stage::Write { 2 } else { 3 };
            let (item, counts) = sink(7, Some(stage), VecDeque::new());
            let (_rx, mut events, mut peer, id) = accepted(3, item).await;
            write_bytes(&mut peer, &data(7, b"abc")).await;
            assert_cancel(&mut peer, "storage").await;
            assert!(matches!(
                states(&mut events, id, 1).await.as_slice(),
                [Failed(Failure::Storage(_))]
            ));
            assert_discarded(&counts, written);

            // 首块短写失败时，发送方还可能有后续数据在途。
            let size = if stage == Stage::Write { 65_539 } else { 3 };
            let (out, _) = source(io::repeat(9), size, None);
            let id = tx
                .send(b.device_id(), addr(rx.port()), vec![out])
                .await
                .unwrap();
            let req = incoming(&mut receiving, id).await;
            let (item, counts) = sink(req.offer.items[0].index, Some(stage), VecDeque::new());
            assert!(req.accept(vec![item]));
            assert!(matches!(
                states(&mut receiving, id, 2).await.as_slice(),
                [Receiving, Failed(Failure::Storage(_))]
            ));
            let sent = states(&mut sending, id, 4).await;
            assert!(
                matches!(
                    sent.as_slice(),
                    [Connecting, Waiting, Sending, Failed(Failure::PeerStorage)]
                ),
                "{sent:?}"
            );
            assert_discarded(&counts, written);
        }
    })
    .await;
}

#[tokio::test]
async fn invalid_decision_releases_sinks() {
    within_limit(async {
        let (_rx, mut events, mut peer, req) = pending_offer(3).await;
        let id = req.offer.transfer_id;
        assert!(req.accept(vec![]));
        assert_eq!(
            read_json(&mut peer).await,
            json!({"type":"reject","reason":"declined"})
        );
        assert_closed(&mut peer).await;
        assert!(matches!(
            states(&mut events, id, 1).await.as_slice(),
            [Rejected(crate::transfer::RejectReason::Declined)]
        ));

        for indices in [vec![8], vec![7, 7]] {
            let (_rx, mut events, mut peer, req) = pending_offer(3).await;
            let id = req.offer.transfer_id;
            let (items, counts): (Vec<_>, Vec<_>) = indices
                .into_iter()
                .map(|i| sink(i, None, VecDeque::new()))
                .unzip();
            assert!(!req.accept(items));
            assert_closed(&mut peer).await;
            assert!(matches!(
                states(&mut events, id, 1).await.as_slice(),
                [Failed(Failure::DecisionDropped)]
            ));
            for count in counts {
                assert_discarded(&count, 0);
            }
        }
    })
    .await;
}

#[tokio::test]
async fn disconnect_or_cancel_interrupts_blocked_sink() {
    within_limit(async {
        for stage in [Stage::Write, Stage::Flush, Stage::Shutdown] {
            for disconnect in [true, false] {
                let (pause, reached, _release) = gate();
                let (item, counts) = sink(7, None, VecDeque::from([(stage, pause)]));
                let size = if stage == Stage::Write { 5 } else { 3 };
                let (_rx, mut events, mut peer, id) = accepted(size, item).await;
                write_bytes(&mut peer, &data(7, b"abc")).await;
                reached.await.unwrap();
                if disconnect {
                    peer.shutdown().await.unwrap();
                    assert!(matches!(
                        state(&mut events, id).await,
                        Failed(Failure::Io(_))
                    ));
                } else {
                    write_bytes(&mut peer, &packet(&cancel("storage"))).await;
                    assert!(matches!(
                        state(&mut events, id).await,
                        Failed(Failure::PeerStorage)
                    ));
                }
                assert_closed(&mut peer).await;
                assert_no_events(&mut events);
                assert_discarded(&counts, if stage == Stage::Write { 2 } else { 3 });
            }
        }
    })
    .await;
}

#[tokio::test]
async fn truncated_data_discards_prefix() {
    within_limit(async {
        for cut in [0, 2, 10] {
            let (item, counts) = sink(7, None, VecDeque::new());
            let (_rx, mut events, mut peer, id) = accepted(5, item).await;
            let mut wire = data(7, b"abc");
            wire.extend_from_slice(&data(7, b"de")[..cut]);
            write_bytes(&mut peer, &wire).await;
            peer.shutdown().await.unwrap();
            if cut == 0 {
                assert!(matches!(
                    state(&mut events, id).await,
                    Failed(Failure::Io(_))
                ));
            } else {
                assert!(matches!(
                    state(&mut events, id).await,
                    Failed(Failure::Protocol)
                ));
                assert_eq!(read_json(&mut peer).await, cancel("protocol"));
            }
            assert_closed(&mut peer).await;
            assert_no_events(&mut events);
            assert_discarded(&counts, 3);
        }
    })
    .await;
}

#[tokio::test]
async fn overrun_interrupts_a_blocked_last_write() {
    within_limit(async {
        let (pause, reached, _release) = gate();
        let (item, counts) = sink(7, None, VecDeque::from([(Stage::Write, pause)]));
        let (_rx, mut events, mut peer, id) = accepted(3, item).await;
        write_bytes(&mut peer, &data(7, b"abc")).await;
        reached.await.unwrap();
        write_bytes(&mut peer, &data(7, b"!")).await;
        assert_cancel(&mut peer, "protocol").await;
        assert!(matches!(
            states(&mut events, id, 1).await.as_slice(),
            [Failed(Failure::Protocol)]
        ));
        assert_discarded(&counts, 2);
    })
    .await;
}

#[tokio::test]
async fn blocked_sink_does_not_prefetch_next_payload() {
    within_limit(async {
        let (sock, mut peer) = duplex(256);
        let (rx, tx) = split(sock);
        let consumed = Arc::new(AtomicUsize::new(0));
        let mut session =
            DataSession::new(FrameReader::default(), ReadProbe(rx, consumed.clone()), tx);
        let (pause, reached, release) = gate();
        let (item, counts) = sink(7, None, VecDeque::from([(Stage::Write, pause)]));
        let first = data(7, b"abc");
        write_bytes(&mut peer, &[first.clone(), data(7, b"def")].concat()).await;
        let receive = session.receive_body(ItemSink::new(item, 6));
        tokio::pin!(receive);
        assert_pending(&mut receive).await;
        reached.await.unwrap();
        // 至多探测下一帧的长度与类型，用于辨别断开或反向取消。
        assert!(consumed.load(Ordering::SeqCst) <= first.len() + 5);
        assert_eq!(counts.lock().unwrap().written, 2);
        release.send(()).unwrap();
        receive.await.unwrap();
        assert_eq!(counts.lock().unwrap().published, b"abcdef");
    })
    .await;
}
