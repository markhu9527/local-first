use super::*;
use crate::transfer::admission::Admission;
use crate::transfer::request_tests::*;
use crate::transfer::single_tests::{assert_pending, assert_quiet, data_body, receipt, sink};
use crate::transfer::{ItemKind, TransferState::*};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::VecDeque;
use std::io::ErrorKind;
use std::time::{Duration, Instant as WallClock};
use tokio::io::{
    AsyncReadExt, AsyncWriteExt, BufWriter, DuplexStream, ReadHalf, WriteHalf, duplex,
};
use tokio::sync::mpsc;
use tokio::task::yield_now;
use tokio::time::{Instant, advance, pause, resume, timeout};
use uuid::Uuid;

const MS: Duration = Duration::from_millis(1);

const fn s(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn ping() -> Value {
    json!({"type":"ping"})
}

fn timeout_reject() -> Value {
    json!({"type":"reject","reason":"timeout"})
}

fn memory() -> (
    DataSession<ReadHalf<DuplexStream>, WriteHalf<DuplexStream>>,
    DuplexStream,
) {
    let (sock, peer) = duplex(1024);
    let (rx, tx) = split(sock);
    (DataSession::new(FrameReader::default(), rx, tx), peer)
}

async fn receive_offer(
    session: DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    events: mpsc::UnboundedSender<TransferEvent>,
    limits: &Admission,
) {
    let slot = limits.try_connection().unwrap();
    let emit: Emit = Arc::new(state_notifier(events));
    receive(session, "peer".into(), &emit, Active::new(), slot).await;
}

async fn send_offer(
    mut session: DataSession<impl AsyncRead + Unpin, impl AsyncWrite + Unpin>,
    id: Uuid,
    item: OutgoingItem,
    events: mpsc::UnboundedSender<TransferEvent>,
) {
    let message = Control::decode(&packet(&offer(id))[4..]).unwrap();
    let frame = PendingFrame::control(&message).unwrap();
    let Control::Offer(offer) = message else {
        unreachable!();
    };
    let emit: Emit = Arc::new(state_notifier(events));
    let report = |state| {
        emit(TransferEvent::State {
            transfer_id: id,
            state,
        })
    };
    let mut lease = Active::new().register(id).unwrap();
    report(Connecting);
    let result = match session.write_offer(&mut lease, frame).await {
        Ok(Ok(())) => {
            Ok(send_after_offer(&mut session, offer, vec![item.source], &report, &emit).await)
        }
        Ok(Err(e)) => Ok(Err(Failure::Io(e).into())),
        Err(stop) => Err(stop),
    };
    finish(
        lease,
        result,
        TransferSide::Sender,
        report,
        async |notice| {
            session.end(notice).await;
        },
    )
    .await;
}

async fn terminal(events: &mut Events, id: Uuid) -> TransferState {
    let last = state(events, id).await;
    assert!(matches!(
        last,
        Completed | Rejected(_) | Failed(_) | Cancelled { .. }
    ));
    assert!(events.try_recv().is_err(), "每个 ID 只报告一次终态");
    last
}

fn data() -> Vec<u8> {
    let body = data_body(0, b"abc");
    [&(body.len() as u32).to_be_bytes()[..], &body].concat()
}

#[tokio::test(start_paused = true)]
async fn first_frame() {
    let id = Uuid::new_v4();
    let offer = packet(&offer(id));
    let limits = Admission::new();
    for cut in [0, 2, offer.len() - 1] {
        let (session, mut peer) = memory();
        let (events, mut observed) = mpsc::unbounded_channel();
        let start = Instant::now();
        let flow = receive_offer(session, events, &limits);
        tokio::pin!(flow);
        advance(s(4)).await;
        write_bytes(&mut peer, &offer[..cut]).await;
        assert_pending(&mut flow).await;
        advance(s(6) - MS).await;
        assert_pending(&mut flow).await;
        assert_eq!(limits.free_decisions(), 8);
        assert_quiet(&mut peer).await;
        advance(MS).await;
        flow.await;
        assert_eq!(start.elapsed(), s(10));
        assert_eq!(limits.free_decisions(), 8);
        assert_closed(&mut peer).await;
        assert!(observed.recv().await.is_none());
    }

    let (session, mut peer) = memory();
    let (events, mut observed) = mpsc::unbounded_channel();
    write_bytes(&mut peer, &packet(&ping())).await;
    receive_offer(session, events, &limits).await;
    assert_eq!(
        read_json(&mut peer).await,
        json!({"type":"cancel","reason":"protocol"})
    );
    assert_closed(&mut peer).await;
    assert!(observed.recv().await.is_none());

    let (session, mut peer) = memory();
    let (events, mut observed) = mpsc::unbounded_channel();
    let flow = receive_offer(session, events, &limits);
    tokio::pin!(flow);
    assert_pending(&mut flow).await;
    advance(s(9)).await;
    assert_pending(&mut flow).await;
    assert_quiet(&mut peer).await;
    write_bytes(&mut peer, &offer).await;
    assert_pending(&mut flow).await;
    drop(incoming(&mut observed, id).await);
    assert_eq!(read_json(&mut peer).await, ping());
    flow.await;
    assert!(matches!(
        terminal(&mut observed, id).await,
        Failed(Failure::DecisionDropped)
    ));
}

async fn expect_pings(
    mut flow: std::pin::Pin<&mut impl Future<Output = ()>>,
    peer: &mut DuplexStream,
    times: impl Iterator<Item = u64>,
) {
    let start = Instant::now();
    let mut ping_seconds = Vec::new();
    let times: Vec<_> = times.collect();
    for &second in &times {
        advance(start + s(second - 1) - Instant::now()).await;
        write_bytes(peer, &packet(&ping())).await;
        assert_pending(flow.as_mut()).await;
        advance(s(1) - MS).await;
        assert_pending(flow.as_mut()).await;
        assert_quiet(peer).await;
        advance(MS).await;
        assert_pending(flow.as_mut()).await;
        assert_eq!(read_json(peer).await, ping());
        ping_seconds.push(start.elapsed().as_secs());
    }
    assert_eq!(ping_seconds, times);
}

#[tokio::test(start_paused = true)]
async fn waiting_limits() {
    let id = Uuid::new_v4();
    let (session, mut peer) = memory();
    let (events, mut observed) = mpsc::unbounded_channel();
    let start = Instant::now();
    let limits = Admission::new();
    let flow = receive_offer(session, events, &limits);
    tokio::pin!(flow);
    write_bytes(&mut peer, &packet(&offer(id))).await;
    assert_pending(&mut flow).await;
    let req = incoming(&mut observed, id).await;
    expect_pings(flow.as_mut(), &mut peer, [5].into_iter()).await;
    assert_eq!(limits.free_decisions(), 7);
    expect_pings(flow.as_mut(), &mut peer, (5..55).step_by(5)).await;
    advance(s(5) - MS).await;
    assert_pending(&mut flow).await;
    advance(MS).await;
    assert_pending(&mut flow).await;
    assert_eq!(start.elapsed(), s(60));
    assert_eq!(limits.free_decisions(), 8);
    assert_eq!(read_json(&mut peer).await, timeout_reject());
    assert_closed(&mut peer).await;
    assert!(!req.reject());
    assert!(matches!(
        terminal(&mut observed, id).await,
        Rejected(RejectReason::Timeout)
    ));
    peer.shutdown().await.unwrap();
    flow.await;

    for rejected in [true, false] {
        let (session, mut peer) = memory();
        let (events, mut observed) = mpsc::unbounded_channel();
        let (item, counts) = tracked(ItemKind::Text);
        let start = Instant::now();
        let flow = send_offer(session, id, item, events);
        tokio::pin!(flow);
        assert_pending(&mut flow).await;
        assert!(matches!(state(&mut observed, id).await, Connecting));
        assert!(matches!(state(&mut observed, id).await, Waiting));
        assert_eq!(read_json(&mut peer).await, offer(id));
        expect_pings(
            flow.as_mut(),
            &mut peer,
            (5..if rejected { 60 } else { 65 }).step_by(5),
        )
        .await;
        advance(s(5) - MS).await;
        assert_pending(&mut flow).await;
        if rejected {
            write_bytes(&mut peer, &packet(&timeout_reject())).await;
        } else {
            advance(MS).await;
        }
        flow.await;
        let last = terminal(&mut observed, id).await;
        if rejected {
            assert!(matches!(last, Rejected(RejectReason::Timeout)));
        } else {
            assert_eq!(start.elapsed(), s(65));
            assert!(matches!(last, Failed(Failure::DecisionTimeout)));
        }
        assert_closed(&mut peer).await;
        assert_eq!(counts.snapshot(), (0, 1));
    }
}

#[tokio::test(start_paused = true)]
async fn silence_wins() {
    let id = Uuid::new_v4();
    let limits = Admission::new();
    for (local, last_ping, limit) in [(true, 0, 15), (true, 45, 60), (false, 50, 65)] {
        let (session, mut peer) = memory();
        let (events, mut observed) = mpsc::unbounded_channel();
        let start = Instant::now();
        let flow = async {
            if local {
                receive_offer(session, events, &limits).await;
            } else {
                let (item, _) = tracked(ItemKind::Text);
                send_offer(session, id, item, events).await;
            }
        };
        tokio::pin!(flow);
        if local {
            write_bytes(&mut peer, &packet(&offer(id))).await;
        }
        assert_pending(&mut flow).await;
        let _req = if local {
            let req = incoming(&mut observed, id).await;
            assert_eq!(limits.free_decisions(), 7);
            Some(req)
        } else {
            assert!(matches!(state(&mut observed, id).await, Connecting));
            assert!(matches!(state(&mut observed, id).await, Waiting));
            assert_eq!(read_json(&mut peer).await, offer(id));
            None
        };
        for now in (5..limit).step_by(5) {
            advance(s(5)).await;
            if now <= last_ping {
                write_bytes(&mut peer, &packet(&ping())).await;
            }
            assert_pending(&mut flow).await;
            assert_eq!(read_json(&mut peer).await, ping());
        }
        advance(s(5) - MS).await;
        assert_pending(&mut flow).await;
        advance(MS).await;
        flow.await;
        assert_eq!(start.elapsed(), s(limit));
        assert_eq!(limits.free_decisions(), 8);
        assert!(
            matches!(terminal(&mut observed, id).await, Failed(Failure::Io(e)) if e.kind() == ErrorKind::TimedOut)
        );
        assert_closed(&mut peer).await;
    }

    let (session, mut peer) = memory();
    let (events, mut observed) = mpsc::unbounded_channel();
    let start = Instant::now();
    let flow = receive_offer(session, events, &limits);
    tokio::pin!(flow);
    write_bytes(&mut peer, &packet(&offer(id))).await;
    assert_pending(&mut flow).await;
    let req = incoming(&mut observed, id).await;
    expect_pings(flow.as_mut(), &mut peer, (5..60).step_by(5)).await;
    advance(s(5) - MS).await;
    let (item, counts) = sink(0, None, VecDeque::new());
    assert!(req.accept(vec![item]));
    assert_pending(&mut flow).await;
    assert_eq!(read_json(&mut peer).await["type"], "accept");
    assert!(matches!(state(&mut observed, id).await, Receiving));
    advance(start + s(65) + MS - Instant::now()).await;
    assert_pending(&mut flow).await;
    assert_no_events(&mut observed);
    write_bytes(&mut peer, &data()).await;
    flow.await;
    let response = read_json(&mut peer).await;
    if response == ping() {
        assert_eq!(read_json(&mut peer).await, receipt(0));
    } else {
        assert_eq!(response, receipt(0));
    }
    assert_eq!(counts.lock().unwrap().published, b"abc");
    assert!(matches!(terminal(&mut observed, id).await, Completed));
    assert_closed(&mut peer).await;
}

#[tokio::test(start_paused = true)]
async fn ping_at_boundary() {
    let id = Uuid::new_v4();
    let heartbeat = packet(&ping());
    let limits = Admission::new();
    for cut in [2, 6] {
        for early_data in [false, true] {
            let (session, mut peer) = memory();
            let (events, mut observed) = mpsc::unbounded_channel();
            let flow = receive_offer(session, events, &limits);
            tokio::pin!(flow);
            write_bytes(&mut peer, &packet(&offer(id))).await;
            assert_pending(&mut flow).await;
            let req = incoming(&mut observed, id).await;
            let (item, counts) = sink(0, None, VecDeque::new());
            let early = data();
            let first = if !early_data {
                heartbeat[..cut].to_vec()
            } else {
                [heartbeat.as_slice(), &early[..cut]].concat()
            };
            write_bytes(&mut peer, &first).await;
            assert_pending(&mut flow).await;
            assert!(req.accept(vec![item]));
            assert_pending(&mut flow).await;
            assert_quiet(&mut peer).await;
            if early_data {
                write_bytes(&mut peer, &early[cut..]).await;
                flow.await;
                assert_eq!(read_json(&mut peer).await["reason"], "protocol");
                assert_eq!(counts.lock().unwrap().written, 0);
                assert!(matches!(
                    terminal(&mut observed, id).await,
                    Failed(Failure::Protocol)
                ));
            } else {
                write_bytes(&mut peer, &heartbeat[cut..]).await;
                assert_pending(&mut flow).await;
                assert_eq!(read_json(&mut peer).await["type"], "accept");
                assert!(matches!(state(&mut observed, id).await, Receiving));
                write_bytes(&mut peer, &early).await;
                flow.await;
                assert_eq!(read_json(&mut peer).await, receipt(0));
                assert_eq!(counts.lock().unwrap().published, b"abc");
                assert!(matches!(terminal(&mut observed, id).await, Completed));
            }
            assert_closed(&mut peer).await;
        }
    }

    let (session, mut peer) = memory();
    let (events, mut observed) = mpsc::unbounded_channel();
    let flow = receive_offer(session, events, &limits);
    tokio::pin!(flow);
    write_bytes(&mut peer, &packet(&offer(id))).await;
    assert_pending(&mut flow).await;
    let req = incoming(&mut observed, id).await;
    let (item, counts) = sink(0, None, VecDeque::new());
    write_bytes(&mut peer, &[heartbeat.clone(), data()].concat()).await;
    assert!(req.accept(vec![item]));
    flow.await;
    assert_eq!(read_json(&mut peer).await["reason"], "protocol");
    assert_eq!(counts.lock().unwrap().written, 0);
    assert!(matches!(
        terminal(&mut observed, id).await,
        Failed(Failure::Protocol)
    ));
    assert_closed(&mut peer).await;

    for cut in [2, 6] {
        let (mut feed, rx) = duplex(1024);
        let (tx, mut read) = duplex(2);
        let session = DataSession::new(
            FrameReader::default(),
            rx,
            BufWriter::with_capacity(128, tx),
        );
        let (events, mut observed) = mpsc::unbounded_channel();
        let flow = receive_offer(session, events, &limits);
        tokio::pin!(flow);
        write_bytes(&mut feed, &packet(&offer(id))).await;
        assert_pending(&mut flow).await;
        let req = incoming(&mut observed, id).await;
        let (item, counts) = sink(0, None, VecDeque::new());
        assert!(req.accept(vec![item]));
        assert_pending(&mut flow).await;
        write_bytes(&mut feed, &heartbeat[..cut]).await;
        assert_pending(&mut flow).await;
        tokio::select! {
            _ = &mut flow => panic!("还未补齐心跳"),
            message = read_json(&mut read) => assert_eq!(message["type"], "accept"),
        }
        assert_pending(&mut flow).await;
        assert_no_events(&mut observed);
        write_bytes(&mut feed, &heartbeat[cut..]).await;
        assert_pending(&mut flow).await;
        assert!(matches!(state(&mut observed, id).await, Receiving));
        write_bytes(&mut feed, &data()).await;
        tokio::join!(flow, async {
            assert_eq!(read_json(&mut read).await, receipt(0));
            assert_closed(&mut read).await;
        });
        assert_eq!(counts.lock().unwrap().published, b"abc");
        assert!(matches!(terminal(&mut observed, id).await, Completed));
    }
}

#[tokio::test(start_paused = true)]
async fn blocked_notices() {
    let id = Uuid::new_v4();
    let (_feed, rx) = duplex(1024);
    let (tx, mut read) = duplex(2);
    let session = DataSession::new(FrameReader::default(), rx, tx);
    let (events, mut observed) = mpsc::unbounded_channel();
    let (item, counts) = tracked(ItemKind::Text);
    let start = Instant::now();
    send_offer(session, id, item, events).await;
    assert_eq!(start.elapsed(), s(15));
    assert!(matches!(state(&mut observed, id).await, Connecting));
    assert!(
        matches!(terminal(&mut observed, id).await, Failed(Failure::Io(e)) if e.kind() == ErrorKind::TimedOut)
    );
    let mut wire = Vec::new();
    read.read_to_end(&mut wire).await.unwrap();
    assert_eq!(wire, &packet(&offer(id))[..2]);
    assert_eq!(counts.snapshot(), (0, 1));

    let (mut feed, rx) = duplex(1024);
    let (tx, mut read) = duplex(2);
    let session = DataSession::new(
        FrameReader::default(),
        rx,
        BufWriter::with_capacity(128, tx),
    );
    let (events, mut observed) = mpsc::unbounded_channel();
    let start = Instant::now();
    let limits = Admission::new();
    let flow = receive_offer(session, events, &limits);
    tokio::pin!(flow);
    write_bytes(&mut feed, &packet(&offer(id))).await;
    assert_pending(&mut flow).await;
    let req = incoming(&mut observed, id).await;
    for _ in 1..12 {
        advance(s(4)).await;
        write_bytes(&mut feed, &packet(&ping())).await;
        assert_pending(&mut flow).await;
        advance(s(1)).await;
        tokio::select! {
            _ = &mut flow => panic!("等待确认应继续"),
            message = read_json(&mut read) => assert_eq!(message, ping()),
        }
        assert_pending(&mut flow).await;
    }
    advance(s(5)).await;
    assert_pending(&mut flow).await;
    let terminal_at = start.elapsed();
    assert_eq!(limits.free_decisions(), 8);
    assert_eq!(limits.free_connections(), 15);
    assert!(matches!(
        terminal(&mut observed, id).await,
        Rejected(RejectReason::Timeout)
    ));
    assert!(!req.reject());
    flow.await;
    assert_eq!(limits.free_connections(), 16);
    assert_eq!((terminal_at, start.elapsed()), (s(60), s(61)));
    let mut wire = Vec::new();
    read.read_to_end(&mut wire).await.unwrap();
    assert_eq!(wire, &packet(&timeout_reject())[..2]);
}

thread_local! {
    static DECODED_PINGS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn decoded_ping() {
    DECODED_PINGS.set(DECODED_PINGS.get() + 1);
}

#[tokio::test]
async fn timeout_roundtrip() {
    let (_da, a) = identity();
    let (_db, b) = identity();
    let (tx, mut sending) = service(&a);
    let (rx, mut receiving) = service(&b);
    let (item, counts) = tracked(ItemKind::Text);
    let (id, req) = timeout(s(5), async {
        let id = tx
            .send(b.device_id(), addr(rx.port()), vec![item])
            .await
            .unwrap();
        assert!(matches!(state(&mut sending, id).await, Connecting));
        assert!(matches!(state(&mut sending, id).await, Waiting));
        (id, incoming(&mut receiving, id).await)
    })
    .await
    .unwrap();
    DECODED_PINGS.set(0);
    pause();
    for n in 1..=11 {
        advance(Duration::from_millis(5001)).await;
        let start = WallClock::now();
        while DECODED_PINGS.get() < 2 * n {
            assert!(start.elapsed() < s(5), "双方应各解码一个 ping");
            yield_now().await;
        }
        assert_eq!(DECODED_PINGS.get(), 2 * n);
        assert_no_events(&mut sending);
        assert_no_events(&mut receiving);
    }
    advance(Duration::from_millis(5001)).await;
    resume();
    timeout(s(5), async {
        assert!(matches!(
            terminal(&mut receiving, id).await,
            Rejected(RejectReason::Timeout)
        ));
        let last = terminal(&mut sending, id).await;
        assert!(matches!(last, Rejected(RejectReason::Timeout)), "{last:?}");
    })
    .await
    .unwrap();
    assert!(!req.reject());
    assert_eq!(counts.snapshot(), (0, 1));
}
