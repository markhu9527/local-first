use super::*;
use crate::transfer::protocol::Accepted;
use crate::transfer::session::SessionError;
use crate::transfer::{CancelReason, TransferSide};
use std::io::ErrorKind;
use std::time::{Duration, Instant as WallClock};
use tokio::io::{BufWriter, DuplexStream, ReadHalf, WriteHalf};
use tokio::task::yield_now;
use tokio::time::{Instant, advance, pause, resume, timeout};

const MS: Duration = Duration::from_millis(1);

const fn s(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn ping() -> Value {
    json!({"type":"ping"})
}

fn data(index: u32, payload: &[u8]) -> Vec<u8> {
    let body = data_body(index, payload);
    [&(body.len() as u32).to_be_bytes()[..], &body].concat()
}

fn memory() -> (
    DataSession<ReadHalf<DuplexStream>, WriteHalf<DuplexStream>>,
    DuplexStream,
) {
    let (sock, peer) = duplex(1024);
    let (rx, tx) = split(sock);
    (DataSession::new(FrameReader::default(), rx, tx), peer)
}

async fn pulses(
    mut flow: Pin<&mut impl Future>,
    peer: &mut DuplexStream,
    count: usize,
) -> Vec<u64> {
    let start = Instant::now();
    let ping = ping();
    let mut seconds = Vec::new();
    for _ in 0..count {
        advance(s(4)).await;
        write_bytes(peer, &packet(&ping)).await;
        assert_pending(flow.as_mut()).await;
        advance(s(1)).await;
        assert_pending(flow.as_mut()).await;
        assert_eq!(timeout(MS, read_json(peer)).await.unwrap(), ping);
        seconds.push(start.elapsed().as_secs());
    }
    seconds
}

fn stream_source(size: u64, capacity: usize) -> (DuplexStream, OutgoingItem, Arc<AtomicUsize>) {
    let (feed, local) = duplex(capacity);
    let bytes = Arc::new(AtomicUsize::new(0));
    let item = OutgoingItem {
        kind: ItemKind::Text,
        size,
        source: Box::new(ReadProbe(local, bytes.clone())),
    };
    (feed, item, bytes)
}

#[tokio::test(start_paused = true)]
async fn source_and_receipt() {
    let (mut session, mut peer) = memory();
    let (mut feed, item, reads) = stream_source(3, 3);
    feed.write_u8(b'a').await.unwrap();
    let flow = session.send_items(vec![(7, item)]);
    tokio::pin!(flow);
    assert_pending(&mut flow).await;
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(pulses(flow.as_mut(), &mut peer, 4).await, [5, 10, 15, 20]);
    advance(s(1)).await;
    feed.write_all(b"bc").await.unwrap();
    assert_pending(&mut flow).await;
    assert_eq!(send::read_data(&mut peer, 7, 3).await, b"abc");
    advance(s(5) - MS).await;
    assert_pending(&mut flow).await;
    assert_quiet(&mut peer).await;
    advance(MS).await;
    assert_pending(&mut flow).await;
    assert_eq!(timeout(MS, read_json(&mut peer)).await.unwrap(), ping());
    write_bytes(&mut peer, &packet(&ping())).await;
    assert_pending(&mut flow).await;
    write_bytes(&mut peer, &packet(&receipt(7))).await;
    flow.await.unwrap();
    assert!(feed.write_u8(b'd').await.is_err());

    for (reason, wire) in [
        (CancelReason::Storage, "storage"),
        (CancelReason::User, "user"),
        (CancelReason::Shutdown, "shutdown"),
    ] {
        for sent in [false, true] {
            let (mut session, mut peer) = memory();
            let (mut feed, item, _) = stream_source(3, 3);
            if sent {
                feed.write_all(b"abc").await.unwrap();
            } else {
                feed.write_u8(b'a').await.unwrap();
            }
            let result = {
                let flow = session.send_items(vec![(7, item)]);
                tokio::pin!(flow);
                assert_pending(&mut flow).await;
                if sent {
                    assert_eq!(send::read_data(&mut peer, 7, 3).await, b"abc");
                }
                write_bytes(
                    &mut peer,
                    &[packet(&ping()), packet(&cancel(wire))].concat(),
                )
                .await;
                flow.await
            };
            assert!(matches!(result, Err(SessionError::Peer(actual)) if actual == reason));
            assert!(feed.write_u8(b'd').await.is_err());
            session.close().await;
            assert_closed(&mut peer).await;
        }
    }

    // 最后一条回执与心跳短写同轮到达。完成后只在收尾预算内续写该心跳。
    let (tx, mut peer) = duplex(2);
    let (mut feed, rx) = duplex(1024);
    let mut session = DataSession::new(FrameReader::default(), rx, tx);
    let (item, _) = source(&b"abc"[..], 3, None);
    {
        let flow = session.send_items(vec![(7, item)]);
        tokio::pin!(flow);
        tokio::select! {
            _ = &mut flow => panic!("还未回执"),
            body = send::read_data(&mut peer, 7, 3) => assert_eq!(body, b"abc"),
        }
        assert_pending(&mut flow).await;
        advance(s(5)).await;
        assert_pending(&mut flow).await;
        write_bytes(&mut feed, &packet(&receipt(7))).await;
        flow.await.unwrap();
    }
    let ((), wire) = tokio::join!(session.close(), async {
        let mut wire = Vec::new();
        peer.read_to_end(&mut wire).await.unwrap();
        wire
    });
    let mut observed = wire.as_slice();
    assert_eq!(read_json(&mut observed).await, ping());
    assert!(observed.is_empty());
}

#[tokio::test(start_paused = true)]
async fn sink_pending() {
    for stage in [Stage::Write, Stage::Flush, Stage::Shutdown] {
        let (mut session, mut peer) = memory();
        let (hold, reached, release) = gate();
        let (item, counts) = sink(7, None, VecDeque::from([(stage, hold)]));
        let flow = session.receive_items(vec![(item, 3)]);
        tokio::pin!(flow);
        write_bytes(&mut peer, &data(7, b"abc")).await;
        assert_pending(&mut flow).await;
        reached.await.unwrap();
        assert_eq!(
            counts.lock().unwrap().written,
            if stage == Stage::Write { 2 } else { 3 }
        );
        assert_eq!(pulses(flow.as_mut(), &mut peer, 4).await, [5, 10, 15, 20]);
        let packet = packet(&ping());
        let cut = if stage == Stage::Flush { 6 } else { 2 };
        write_bytes(&mut peer, &packet[..cut]).await;
        assert_pending(&mut flow).await;
        release.send(()).unwrap();
        assert_pending(&mut flow).await;
        assert!(counts.lock().unwrap().published.is_empty());
        assert_quiet(&mut peer).await;
        write_bytes(&mut peer, &packet[cut..]).await;
        flow.await.unwrap();
        assert_eq!(read_json(&mut peer).await, receipt(7));
        assert_quiet(&mut peer).await;
        let counts = counts.lock().unwrap();
        assert_eq!(counts.published, b"abc");
        assert_eq!(counts.ends, ["flush", "shutdown"]);
    }

    for (stage, reason, wire) in [
        (Stage::Write, CancelReason::Storage, "storage"),
        (Stage::Flush, CancelReason::User, "user"),
        (Stage::Shutdown, CancelReason::Shutdown, "shutdown"),
    ] {
        let (mut session, mut peer) = memory();
        let (hold, reached, _release) = gate();
        let (item, counts) = sink(7, None, VecDeque::from([(stage, hold)]));
        let result = {
            let flow = session.receive_items(vec![(item, 3)]);
            tokio::pin!(flow);
            write_bytes(&mut peer, &data(7, b"abc")).await;
            assert_pending(&mut flow).await;
            reached.await.unwrap();
            write_bytes(
                &mut peer,
                &[packet(&ping()), packet(&cancel(wire))].concat(),
            )
            .await;
            flow.await
        };
        assert!(matches!(result, Err(SessionError::Peer(actual)) if actual == reason));
        session.close().await;
        assert_closed(&mut peer).await;
        assert_eq!(counts.lock().unwrap().discarded, 1);
    }

    let (sock, mut peer) = duplex(1024);
    let (rx, tx) = split(sock);
    let reads = Arc::new(AtomicUsize::new(0));
    let mut session = DataSession::new(FrameReader::default(), ReadProbe(rx, reads.clone()), tx);
    let (hold, reached, release) = gate();
    let (item, counts) = sink(7, None, VecDeque::from([(Stage::Write, hold)]));
    let flow = session.receive_items(vec![(item, 5)]);
    tokio::pin!(flow);
    let first_two = [data(7, b"abc"), data(7, b"d")].concat();
    write_bytes(&mut peer, &[first_two.clone(), data(7, b"e")].concat()).await;
    assert_pending(&mut flow).await;
    reached.await.unwrap();
    for _ in 0..2 {
        advance(s(5)).await;
        assert_pending(&mut flow).await;
        assert_eq!(timeout(MS, read_json(&mut peer)).await.unwrap(), ping());
        assert_eq!(reads.load(Ordering::SeqCst), first_two.len());
    }
    release.send(()).unwrap();
    flow.await.unwrap();
    assert_eq!(read_json(&mut peer).await, receipt(7));
    assert_eq!(counts.lock().unwrap().published, b"abcde");

    // 入站数据一直可读时，收方也必须给空闲写端机会。
    let mut continuous = data(7, b"a").repeat(100);
    continuous.extend(packet(&cancel("user")));
    let mut wire = Vec::new();
    let mut session = DataSession::new(FrameReader::default(), continuous.as_slice(), &mut wire);
    let (item, counts) = sink(7, None, VecDeque::new());
    advance(s(5)).await;
    let result = session.receive_items(vec![(item, 101)]).await;
    assert!(matches!(
        result,
        Err(SessionError::Peer(CancelReason::User))
    ));
    assert_eq!(counts.lock().unwrap().discarded, 1);
    let mut observed = wire.as_slice();
    assert_eq!(read_json(&mut observed).await, ping());
    assert!(observed.is_empty());
}

#[derive(Clone, Copy, Debug)]
enum WireStage {
    Accept,
    Data,
    Receipt,
    Ping,
}

async fn write_wire(
    session: &mut DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    stage: WireStage,
) -> Result<(), SessionError> {
    match stage {
        WireStage::Accept => {
            session
                .send_accept(vec![Accepted {
                    index: 7,
                    offset: 0,
                }])
                .await
        }
        WireStage::Data => {
            let (item, _) = source(&b"abc"[..], 3, None);
            session.send_body(ItemSource::new(7, item)).await
        }
        WireStage::Receipt => {
            let (item, _) = sink(7, None, VecDeque::new());
            session.receive_items(vec![(item, 0)]).await
        }
        WireStage::Ping => {
            let (hold, _reached, _release) = gate();
            let (item, _) = source(&b"abc"[..], 3, Some(hold));
            session.send_body(ItemSource::new(7, item)).await
        }
    }
}

fn timed_out(result: Result<(), SessionError>) {
    assert!(
        matches!(result, Err(SessionError::Local(Failure::Io(ref e))) if e.kind() == ErrorKind::TimedOut),
        "{result:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn blocked_wire() {
    for stage in [
        WireStage::Accept,
        WireStage::Data,
        WireStage::Receipt,
        WireStage::Ping,
    ] {
        for buffered in [false, true] {
            let (tx, mut peer) = duplex(2);
            let tx: Box<dyn AsyncWrite + Unpin> = if buffered {
                Box::new(BufWriter::with_capacity(128, tx))
            } else {
                Box::new(tx)
            };
            let (mut feed, rx) = duplex(1024);
            let mut session = DataSession::new(FrameReader::default(), rx, tx);
            let start = Instant::now();
            let limit = if matches!(stage, WireStage::Ping) {
                20
            } else {
                15
            };
            let result = {
                let flow = write_wire(&mut session, stage);
                tokio::pin!(flow);
                assert_pending(&mut flow).await;
                for tick in (4..limit).step_by(4) {
                    advance(start + s(tick) - Instant::now()).await;
                    write_bytes(&mut feed, &packet(&ping())).await;
                    assert_pending(&mut flow).await;
                    if tick == 4 && limit == 20 {
                        advance(s(1)).await;
                        assert_pending(&mut flow).await;
                    }
                }
                advance(start + s(limit) - MS - Instant::now()).await;
                assert_pending(&mut flow).await;
                advance(MS).await;
                timeout(MS, flow).await.unwrap()
            };
            timed_out(result);
            session.close().await;
            assert_eq!(start.elapsed(), s(limit), "{stage:?}");
            let mut wire = Vec::new();
            peer.read_to_end(&mut wire).await.unwrap();
            assert_eq!(wire, b"\0\0", "{stage:?}");
        }
    }

    let original = data(7, b"abc");
    for cancelled in [true, false] {
        let (tx, mut peer) = duplex(2);
        let (mut feed, rx) = duplex(1024);
        let mut session = DataSession::new(FrameReader::default(), rx, tx);
        let (item, _) = source(&b"abc"[..], 3, None);
        let result = {
            let flow = session.send_body(ItemSource::new(7, item));
            tokio::pin!(flow);
            assert_pending(&mut flow).await;
            advance(s(4)).await;
            write_bytes(&mut feed, &packet(&ping())).await;
            assert_pending(&mut flow).await;
            if cancelled {
                write_bytes(&mut feed, &packet(&cancel("user"))).await;
                flow.await
            } else {
                advance(s(2)).await;
                let (result, bytes) = tokio::join!(flow, async {
                    let mut bytes = vec![0; original.len()];
                    peer.read_exact(&mut bytes).await.unwrap();
                    bytes
                });
                assert_eq!(bytes, original);
                result
            }
        };
        session.close().await;
        let mut tail = Vec::new();
        peer.read_to_end(&mut tail).await.unwrap();
        if cancelled {
            assert!(matches!(
                result,
                Err(SessionError::Peer(CancelReason::User))
            ));
            assert_eq!(tail, &original[..2]);
        } else {
            result.unwrap();
            assert!(tail.is_empty());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn silent_stages() {
    for stage in [
        None,
        Some(Stage::Write),
        Some(Stage::Flush),
        Some(Stage::Shutdown),
    ] {
        for partial in [false, true] {
            let (mut session, mut peer) = memory();
            let (hold, mut reached, _release) = gate();
            let (item, counts) = sink(
                7,
                None,
                stage.map(|stage| (stage, hold)).into_iter().collect(),
            );
            let flow = session.receive_items(vec![(item, 3)]);
            tokio::pin!(flow);
            if stage.is_some() {
                write_bytes(&mut peer, &data(7, b"abc")).await;
            }
            assert_pending(&mut flow).await;
            if stage.is_some() {
                reached.try_recv().unwrap();
            }
            assert_silent(flow.as_mut(), &mut peer, if partial { 3 } else { 0 }).await;
            assert!(counts.lock().unwrap().published.is_empty());
            assert_eq!(counts.lock().unwrap().discarded, 1);
        }
    }
    for size in [0, 3] {
        let (mut session, mut peer) = memory();
        let (_feed, item, _) = stream_source(size, 3);
        let flow = session.send_items(vec![(7, item)]);
        tokio::pin!(flow);
        assert_silent(flow.as_mut(), &mut peer, 3).await;
    }

    let (mut session, mut peer) = memory();
    let start = Instant::now();
    let (item, counts) = sink(7, None, VecDeque::new());
    let flow = session.receive_items(vec![(item, 4)]);
    tokio::pin!(flow);
    assert_pending(&mut flow).await;
    for tick in [5, 10, 12, 15, 20, 25] {
        advance(start + s(tick) - Instant::now()).await;
        if tick == 12 {
            write_bytes(&mut peer, &data(7, b"abc")).await;
            assert_pending(&mut flow).await;
        } else {
            assert_pending(&mut flow).await;
            assert_eq!(timeout(MS, read_json(&mut peer)).await.unwrap(), ping());
        }
    }
    advance(s(2) - MS).await;
    assert_pending(&mut flow).await;
    advance(MS).await;
    timed_out(timeout(MS, flow).await.unwrap());
    assert_eq!(start.elapsed(), s(27));
    let counts = counts.lock().unwrap();
    assert_eq!((counts.written, counts.discarded), (3, 1));
    assert!(counts.published.is_empty());
}

async fn assert_silent(
    mut flow: Pin<&mut impl Future<Output = Result<(), SessionError>>>,
    peer: &mut DuplexStream,
    partial: usize,
) {
    let start = Instant::now();
    assert_pending(flow.as_mut()).await;
    for tick in [4, 5, 8, 10, 12] {
        advance(start + s(tick) - Instant::now()).await;
        if tick % 4 == 0 && tick / 4 <= partial as u64 {
            peer.write_u8(0).await.unwrap();
        }
        assert_pending(flow.as_mut()).await;
        if tick % 5 == 0 {
            assert_eq!(timeout(MS, read_json(peer)).await.unwrap(), ping());
        }
    }
    advance(s(3) - MS).await;
    assert_pending(flow.as_mut()).await;
    advance(MS).await;
    timed_out(timeout(MS, flow).await.unwrap());
    assert_eq!(start.elapsed(), s(15));
    assert_quiet(peer).await;
}

#[tokio::test]
async fn receiver_gone() {
    for cancel_locally in [false, true] {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut sending) = state_service(&a);
        let (rx, mut receiving) = state_service(&b);
        let (mut feed, item, _) = stream_source(65_539, 65_536);
        let (id, discarded, prefix) = timeout(s(5), async {
            feed.write_all(&vec![42; 65_536]).await.unwrap();
            let id = tx
                .send(b.device_id(), addr(rx.port()), vec![item])
                .await
                .unwrap();
            let req = incoming(&mut receiving, id).await;
            let (hold, reached, _release) = gate();
            let (item, discarded) = sink(0, None, VecDeque::from([(Stage::Write, hold)]));
            assert!(req.accept(vec![item]));
            assert!(matches!(state(&mut receiving, id).await, Receiving));
            reached.await.unwrap();
            assert_eq!(discarded.lock().unwrap().written, 2);
            let prefix = states(&mut sending, id, 3).await;
            (id, discarded, (prefix, _release))
        })
        .await
        .unwrap();
        let (mut states, _release) = prefix;
        let start = Instant::now();
        if cancel_locally {
            assert!(timeout(s(5), rx.cancel(id)).await.unwrap());
            assert!(matches!(
                state(&mut receiving, id).await,
                Cancelled {
                    by: crate::transfer::TransferSide::Receiver,
                    reason: CancelReason::User
                }
            ));
            assert_no_events(&mut receiving);
        } else {
            drop(rx);
        }
        states.push(timeout(s(15), state(&mut sending, id)).await.unwrap());
        if cancel_locally {
            assert!(matches!(
                states.as_slice(),
                [
                    Connecting,
                    Waiting,
                    Sending { .. },
                    Cancelled {
                        reason: CancelReason::User,
                        ..
                    }
                ]
            ));
        } else {
            assert!(matches!(
                states.as_slice(),
                [Connecting, Waiting, Sending { .. }, Failed(Failure::Io(_))]
            ));
        }
        assert!(start.elapsed() <= s(15));
        assert!(feed.write_u8(1).await.is_err());
        assert_eq!(discarded.lock().unwrap().discarded, 1);
        assert_no_events(&mut sending);
    }

    let (mut feed, item, _) = stream_source(65_539, 65_536);
    let (_tx, mut events, _peer, id, prefix) = timeout(s(5), async {
        feed.write_all(&vec![42; 65_536]).await.unwrap();
        let (tx, mut events, mut peer, id, index) = send::offered(item).await;
        write_bytes(&mut peer, &packet(&accept(index, 0))).await;
        assert_eq!(
            send::read_data(&mut peer, index, 65_536).await,
            vec![42; 65_536]
        );
        let prefix = states(&mut events, id, 3).await;
        (tx, events, peer, id, prefix)
    })
    .await
    .unwrap();
    assert!(matches!(
        prefix.as_slice(),
        [Connecting, Waiting, Sending { .. }]
    ));
    pause();
    advance(s(15)).await;
    resume();
    let last = timeout(s(5), state(&mut events, id)).await.unwrap();
    assert!(matches!(last, Failed(Failure::Io(e)) if e.kind() == ErrorKind::TimedOut));
    assert!(feed.write_u8(1).await.is_err());
    assert_no_events(&mut events);
}

#[tokio::test]
async fn sender_cancel_during_heartbeat() {
    cancel_during_heartbeat(TransferSide::Sender).await;
}

#[tokio::test]
async fn receiver_cancel_during_heartbeat() {
    cancel_during_heartbeat(TransferSide::Receiver).await;
}

async fn cancel_during_heartbeat(by: TransferSide) {
    let (_da, a) = identity();
    let (_db, b) = identity();
    let (tx, mut sending) = state_service(&a);
    let (rx, mut receiving) = state_service(&b);
    let (mut feed, item, _) = stream_source(65_539, 65_536);
    let (id, req) = timeout(s(5), async {
        let id = tx
            .send(b.device_id(), addr(rx.port()), vec![item])
            .await
            .unwrap();
        let req = incoming(&mut receiving, id).await;
        assert!(matches!(
            states(&mut sending, id, 2).await.as_slice(),
            [Connecting, Waiting]
        ));
        (id, req)
    })
    .await
    .unwrap();

    let (hold, reached, _release) = gate();
    let (item, counts) = sink(0, None, VecDeque::from([(Stage::Write, hold)]));
    pause();
    let work = async {
        assert!(req.accept(vec![item]));
        feed.write_all(&vec![19; 65_536]).await.unwrap();
        reached.await.unwrap();
        assert_eq!(counts.lock().unwrap().written, 2);
        assert!(matches!(state(&mut receiving, id).await, Receiving));
        assert!(matches!(state(&mut sending, id).await, Sending { .. }));
        advance(s(5) + MS).await;
        let service = match by {
            TransferSide::Sender => &tx,
            TransferSide::Receiver => &rx,
        };
        assert!(service.cancel(id).await);
        for events in [&mut sending, &mut receiving] {
            let last = state(events, id).await;
            assert!(
                matches!(
                    last,
                    Cancelled { by: side, reason: CancelReason::User } if side == by
                ),
                "发起方 {by:?}，收到 {last:?}"
            );
            assert_no_events(events);
        }
        assert!(feed.write_u8(1).await.is_err());
        let counts = counts.lock().unwrap();
        assert_eq!((counts.written, counts.discarded), (2, 1));
        assert!(counts.published.is_empty() && counts.ends.is_empty());
    };
    let start = WallClock::now();
    tokio::pin!(work);
    // 停钟期间保留可运行任务，等待实际的 TCP 就绪通知。
    loop {
        tokio::select! {
            biased;
            () = &mut work => break,
            () = yield_now() => assert!(start.elapsed() < s(5), "取消回环超时，发起方 {by:?}"),
        }
    }
    resume();
}
