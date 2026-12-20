use super::*;

async fn offered(
    items: Value,
) -> (
    TransferService,
    Events,
    impl AsyncRead + AsyncWrite + Unpin,
    Uuid,
) {
    let (_da, a) = identity();
    let (_db, b) = identity();
    let (rx, events) = state_service(&b);
    let mut peer = connect(&endpoint(&a), &b, &rx).await;
    let id = Uuid::new_v4();
    let offer = json!({
        "type":"offer", "transferId":id, "senderName":"甲", "senderPlatform":"linux", "items":items
    });
    write_bytes(&mut peer, &packet(&offer)).await;
    (rx, events, peer, id)
}

#[tokio::test]
async fn mixed_roundtrip() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut sending) = state_service(&a);
        let (rx, mut receiving) = state_service(&b);
        for indices in [&[4, 3, 2, 1, 0][..], &[4, 3, 2, 0], &[3], &[]] {
            let (items, reads) = sources(None);
            let id = tx
                .send(b.device_id(), addr(rx.port()), items)
                .await
                .unwrap();
            let req = incoming(&mut receiving, id).await;
            assert_eq!(req.peer_id, a.device_id());
            assert_eq!(serde_json::to_value(&req.offer.items).unwrap(), manifest());
            let (targets, records) = sinks(indices, None);
            assert!(req.accept(targets));
            let expected: Vec<_> = indices.iter().rev().copied().collect();
            if indices.is_empty() {
                assert!(matches!(
                    states(&mut receiving, id, 1).await.as_slice(),
                    [Rejected(Declined)]
                ));
                assert!(matches!(
                    states(&mut sending, id, 3).await.as_slice(),
                    [Connecting, Waiting, Rejected(Declined)]
                ));
            } else {
                assert!(matches!(
                    states(&mut receiving, id, 2).await.as_slice(),
                    [Receiving, Completed]
                ));
                let total = match expected.len() {
                    5 => 65_550,
                    4 => 65_546,
                    1 => 0,
                    _ => unreachable!(),
                };
                assert!(matches!(
                    states(&mut sending, id, 4).await.as_slice(),
                    [Connecting, Waiting, Sending { accepted_indices, total_bytes }, Completed]
                    if accepted_indices == &expected && *total_bytes == total
                ));
            }
            check_outputs(&records, &expected, &[]);
            for (i, r) in reads.iter().enumerate() {
                if i == 3 || !indices.contains(&(i as u32)) {
                    assert_eq!(r.polls.load(SeqCst), 0);
                    assert_eq!(
                        records
                            .get(&(i as u32))
                            .map_or(0, |w| w.lock().unwrap().written),
                        0
                    );
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn sparse_indices() {
    within_limit(async {
        let items = json!([
            {"index":u32::MAX,"kind":"text","size":2},
            {"index":7,"kind":"text","size":1},
            {"index":90,"kind":"text","size":3}
        ]);
        let (_rx, mut events, mut peer, id) = offered(items.clone()).await;
        let req = incoming(&mut events, id).await;
        let (targets, records) = sinks(&[u32::MAX, 7], None);
        assert!(req.accept(targets));
        assert_eq!(read_json(&mut peer).await, selection(&[7, u32::MAX]));
        write_bytes(&mut peer, &[data(7, b"a"), data(u32::MAX, b"bc")].concat()).await;
        receipts(&mut peer, &[7, u32::MAX]).await;
        assert_closed(&mut peer).await;
        assert!(matches!(
            states(&mut events, id, 2).await.as_slice(),
            [Receiving, Completed]
        ));
        assert_eq!(records[&7].lock().unwrap().published, b"a");
        assert_eq!(records[&u32::MAX].lock().unwrap().published, b"bc");
        let (_rx, mut events, mut peer, id) = offered(items).await;
        assert!(incoming(&mut events, id).await.accept(vec![]));
        assert_eq!(
            read_json(&mut peer).await,
            json!({"type":"reject","reason":"declined"})
        );
        assert_closed(&mut peer).await;
        assert!(matches!(
            states(&mut events, id, 1).await.as_slice(),
            [Rejected(Declined)]
        ));
    })
    .await;
}

#[tokio::test]
async fn invalid_indices() {
    within_limit(async {
        let mut duplicate = manifest();
        duplicate[4]["index"] = json!(0);
        let (_rx, mut events, mut peer, _) = offered(duplicate).await;
        tokio::select! {
            event = events.recv() => panic!("重复序号不应派发: {event:?}"),
            () = assert_cancel(&mut peer, "protocol") => {}
        }
        assert_no_events(&mut events);
        for indices in [[0, 0], [0, 99]] {
            let (_rx, mut events, mut peer, id) = offered(manifest()).await;
            let req = incoming(&mut events, id).await;
            let (targets, records): (Vec<_>, Vec<_>) = indices
                .into_iter()
                .map(|i| sink(i, None, VecDeque::new()))
                .unzip();
            assert!(!req.accept(targets));
            assert_closed(&mut peer).await;
            assert!(matches!(
                states(&mut events, id, 1).await.as_slice(),
                [Failed(Failure::DecisionDropped)]
            ));
            for record in records {
                let writes = record.lock().unwrap();
                assert_eq!((writes.written, writes.discarded), (0, 1));
            }
        }
    })
    .await;
}

#[tokio::test]
async fn zero_only() {
    within_limit(async {
        for fail in [false, true] {
            let items = json!([
                {"index":0,"kind":"text","size":0},
                {"index":1,"kind":"file","name":"空.bin","size":0}
            ]);
            let (_rx, mut events, mut peer, id) = offered(items).await;
            let req = incoming(&mut events, id).await;
            let (pause, reached, release) = gate();
            let (first, a) = sink(0, None, VecDeque::new());
            let (second, b) = sink(
                1,
                fail.then_some(Stage::Shutdown),
                VecDeque::from([(Stage::Shutdown, pause)]),
            );
            assert!(req.accept(vec![second, first]));
            assert_eq!(read_json(&mut peer).await, selection(&[0, 1]));
            assert!(matches!(state(&mut events, id).await, Receiving));
            reached.await.unwrap();
            receipts(&mut peer, &[0]).await;
            assert_quiet(&mut peer).await;
            assert_no_events(&mut events);
            release.send(()).unwrap();
            if fail {
                assert_cancel(&mut peer, "storage").await;
                assert!(matches!(
                    states(&mut events, id, 1).await.as_slice(),
                    [Failed(Failure::Storage(_))]
                ));
                assert_eq!(b.lock().unwrap().discarded, 1);
            } else {
                receipts(&mut peer, &[1]).await;
                assert_closed(&mut peer).await;
                assert!(matches!(
                    states(&mut events, id, 1).await.as_slice(),
                    [Completed]
                ));
                assert_eq!(b.lock().unwrap().ends, ["flush", "shutdown"]);
            }
            assert_eq!(a.lock().unwrap().ends, ["flush", "shutdown"]);
            assert_eq!(a.lock().unwrap().written, 0);
            assert_eq!(b.lock().unwrap().written, 0);
        }
    })
    .await;
}

#[tokio::test]
async fn next_during_finish() {
    within_limit(async {
        let last = data(4, &input(4));
        for cut in [last.len(), 2] {
            let (sock, mut peer) = duplex(128 * 1024);
            let (rx, tx) = split(sock);
            let consumed = Arc::new(AtomicUsize::new(0));
            let mut session =
                DataSession::new(FrameReader::default(), ReadProbe(rx, consumed.clone()), tx);
            let (pause, reached, release) = gate();
            let (targets, records) = sinks(&PARTIAL, Some(pause));
            let targets = targets.into_iter().zip([3, 65_539, 0, 4]).collect();
            let receiving = session.receive_items(targets);
            tokio::pin!(receiving);
            let first = [data(0, &input(0)), data(2, &input(2))].concat();
            write_bytes(&mut peer, &first).await;
            assert_pending(&mut receiving).await;
            reached.await.unwrap();
            write_bytes(&mut peer, &last[..cut]).await;
            assert_pending(&mut receiving).await;
            assert_eq!(consumed.load(SeqCst), first.len() + cut);
            assert_eq!(records[&4].lock().unwrap().written, 0);
            receipts(&mut peer, &[0]).await;
            assert_quiet(&mut peer).await;
            release.send(()).unwrap();
            let (result, ()) = tokio::join!(receiving, async {
                receipts(&mut peer, &[2, 3]).await;
                if cut < last.len() {
                    write_bytes(&mut peer, &last[cut..]).await;
                }
                receipts(&mut peer, &[4]).await;
            });
            result.unwrap();
            check_outputs(&records, &PARTIAL, &[]);
        }
    })
    .await;
}

#[tokio::test]
async fn bad_data() {
    within_limit(async {
        for (prefix, bad, written) in [
            (vec![], data(1, b"s"), 0),
            (vec![], data(2, b"f"), 0),
            (vec![], data(3, b"!"), 0),
            (vec![], data(99, b"?"), 0),
            (data(0, b"a"), data(2, b"x"), 1),
            (data(0, b"a"), data(0, b"bcd"), 1),
            (data(2, b"f"), data(0, b"!"), 4),
        ] {
            let (_rx, mut events, mut peer, id) = offered(manifest()).await;
            let req = incoming(&mut events, id).await;
            let (targets, records) = sinks(&PARTIAL, None);
            assert!(req.accept(targets));
            assert_eq!(read_json(&mut peer).await, selection(&PARTIAL));
            let completed_first = written == 4;
            if completed_first {
                write_bytes(&mut peer, &data(0, &input(0))).await;
                receipts(&mut peer, &[0]).await;
            }
            write_bytes(&mut peer, &[prefix, bad].concat()).await;
            assert_cancel(&mut peer, "protocol").await;
            assert!(matches!(
                states(&mut events, id, 2).await.as_slice(),
                [Receiving, Failed(Failure::Protocol)]
            ));
            let n = usize::from(completed_first);
            assert_eq!(
                check_outputs(&records, &PARTIAL[..n], &PARTIAL[n..]),
                written
            );
        }
    })
    .await;
}
