use super::*;
use crate::transfer::admission::Admission;
use crate::transfer::loopback_tests::read_until_closed;
use crate::transfer::{Endpoint, Incoming, TransferEvent};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::{task::yield_now, time};

#[derive(Default)]
struct Trace {
    states: Vec<TransferState>,
    request: Option<Incoming>,
    incoming_count: usize,
    progress_count: usize,
}

fn is_terminal(state: &TransferState) -> bool {
    matches!(
        state,
        Completed | Rejected(_) | Cancelled { .. } | Failed(_)
    )
}

struct Traces<'a> {
    events: &'a mut Events,
    by_id: HashMap<Uuid, Trace>,
}

impl<'a> Traces<'a> {
    fn new(events: &'a mut Events, ids: impl IntoIterator<Item = Uuid>) -> Self {
        Self {
            events,
            by_id: ids.into_iter().map(|id| (id, Trace::default())).collect(),
        }
    }

    fn record(&mut self, event: TransferEvent) {
        match event {
            TransferEvent::State { transfer_id, state } => {
                self.by_id.get_mut(&transfer_id).unwrap().states.push(state);
            }
            TransferEvent::Progress {
                transfer_id,
                transferred_bytes,
                total_bytes,
            } => {
                let trace = self.by_id.get_mut(&transfer_id).unwrap();
                assert!(matches!(trace.states.last(), Some(Sending | Receiving)));
                assert_eq!((transferred_bytes, total_bytes), (3, 3));
                trace.progress_count += 1;
            }
            TransferEvent::Incoming(req) => {
                let trace = self.by_id.get_mut(&req.offer.transfer_id).unwrap();
                assert!(matches!(trace.states.last(), Some(Waiting)));
                trace.incoming_count += 1;
                assert_eq!(trace.incoming_count, 1);
                trace.request = Some(req);
            }
        }
    }

    async fn next(&mut self) {
        let event = self.events.recv().await.unwrap();
        self.record(event);
    }

    async fn request(&mut self, id: Uuid) -> Incoming {
        while self.by_id[&id].request.is_none() {
            self.next().await;
        }
        self.by_id.get_mut(&id).unwrap().request.take().unwrap()
    }

    async fn terminal(&mut self, id: Uuid) {
        while !self.states(id).last().is_some_and(is_terminal) {
            self.next().await;
        }
    }

    fn drain(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.record(event);
        }
    }

    fn states(&self, id: Uuid) -> &[TransferState] {
        &self.by_id[&id].states
    }
}

#[tokio::test]
async fn three_way() {
    within_limit(async {
        let (_dir_a, a) = identity();
        let (_dir_b, b) = identity();
        let (tx_a, mut events_a) = service(&a);
        let (tx_b, mut events_b) = service(&b);
        let silent = TcpStream::connect(addr(tx_b.port())).await.unwrap();
        wait_connections(&tx_b.limits, 15).await;
        let (one, reads) = source(&b"one"[..], 3, None);
        let (two, _) = source(&b"two"[..], 3, None);
        let (rev, _) = source(&b"rev"[..], 3, None);
        let (one, two, rev) = tokio::join!(
            tx_a.send(b.device_id(), addr(tx_b.port()), vec![one]),
            tx_a.send(b.device_id(), addr(tx_b.port()), vec![two]),
            tx_b.send(a.device_id(), addr(tx_a.port()), vec![rev]),
        );
        let (one, two, rev) = (one.unwrap(), two.unwrap(), rev.unwrap());
        let ids = HashSet::from([one, two, rev]);
        assert_eq!(ids.len(), 3);
        let mut at_a = Traces::new(&mut events_a, ids.iter().copied());
        let mut at_b = Traces::new(&mut events_b, ids.iter().copied());
        let (req_one, req_rev) = tokio::join!(at_b.request(one), at_a.request(rev));
        let req_two = at_b.request(two).await;
        assert_eq!(
            (
                tx_a.limits.free_connections(),
                tx_b.limits.free_connections(),
            ),
            (15, 13)
        );
        assert_eq!(req_one.peer_id, a.device_id());
        assert_eq!(req_two.peer_id, a.device_id());
        assert_eq!(req_rev.peer_id, b.device_id());

        let (two_gate, two_reached, two_release) = gate();
        let (two_sink, two_writes) = sink(0, None, [(Stage::Shutdown, two_gate)].into());
        let (rev_gate, rev_reached, rev_release) = gate();
        let (rev_sink, rev_writes) = sink(0, None, [(Stage::Shutdown, rev_gate)].into());
        assert!(req_two.accept(vec![two_sink]));
        assert!(req_rev.accept(vec![rev_sink]));
        tokio::try_join!(two_reached, rev_reached).unwrap();
        at_a.drain();
        at_b.drain();
        assert!(matches!(at_a.states(two), [Connecting, Waiting, Sending]));
        assert!(matches!(at_b.states(rev), [Connecting, Waiting, Sending]));
        assert!(two_writes.lock().unwrap().published.is_empty());
        assert!(rev_writes.lock().unwrap().published.is_empty());

        rev_release.send(()).unwrap();
        tokio::join!(at_b.terminal(rev), at_a.terminal(rev));
        at_a.drain();
        assert!(matches!(at_a.states(two).last(), Some(Sending)));
        two_release.send(()).unwrap();
        tokio::join!(at_a.terminal(two), at_b.terminal(two));
        at_b.drain();
        assert_eq!(reads.polls.load(Ordering::SeqCst), 0);
        assert!(matches!(at_b.states(one), [Waiting]));

        let (one_gate, one_reached, one_release) = gate();
        let (one_sink, one_writes) = sink(0, None, [(Stage::Shutdown, one_gate)].into());
        assert!(req_one.accept(vec![one_sink]));
        one_reached.await.unwrap();
        at_a.drain();
        assert!(matches!(at_a.states(one), [Connecting, Waiting, Sending]));
        assert!(one_writes.lock().unwrap().published.is_empty());
        one_release.send(()).unwrap();
        tokio::join!(at_a.terminal(one), at_b.terminal(one));

        let ep = endpoint(&a);
        let conn = ep
            .connect_with(b.device_id(), addr(tx_b.port()), async { Ok(silent) })
            .await
            .unwrap();
        assert_eq!(conn.into_parts().0, b.device_id());
        tx_a.shutdown().await.unwrap();
        tx_b.shutdown().await.unwrap();
        at_a.drain();
        at_b.drain();
        for (id, sender, receiver, writes, input) in [
            (one, &at_a, &at_b, one_writes, b"one"),
            (two, &at_a, &at_b, two_writes, b"two"),
            (rev, &at_b, &at_a, rev_writes, b"rev"),
        ] {
            assert_eq!(writes.lock().unwrap().published, input);
            assert!(matches!(
                sender.states(id),
                [Connecting, Waiting, Sending, Completed]
            ));
            assert!(matches!(
                receiver.states(id),
                [Waiting, Receiving, Completed]
            ));
            assert_eq!(sender.by_id[&id].incoming_count, 0);
            assert_eq!(receiver.by_id[&id].incoming_count, 1);
            assert_eq!(sender.by_id[&id].progress_count, 1);
            assert_eq!(receiver.by_id[&id].progress_count, 1);
            for trace in [sender.states(id), receiver.states(id)] {
                let terminal_count = trace.iter().filter(|state| is_terminal(state)).count();
                assert_eq!(terminal_count, 1);
            }
        }
    })
    .await;
}

pub(super) async fn wait_connections(limits: &Admission, expected: usize) {
    time::timeout(Duration::from_secs(2), async {
        while limits.free_connections() != expected {
            yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "预期空余 {expected} 条连接，实际 {}",
            limits.free_connections()
        )
    });
}

async fn assert_saturated(rx: &TransferService, events: &mut Events) {
    let excess = TcpStream::connect(addr(rx.port())).await.unwrap();
    assert!(read_until_closed(excess).await.is_empty());
    assert_no_events(events);
}

async fn handshake_on(
    ep: &Endpoint,
    rx: &TransferService,
    receiver_id: &str,
    tcp: TcpStream,
) -> impl AsyncRead + AsyncWrite + Unpin + use<> {
    let (id, stream) = ep
        .connect_with(receiver_id, addr(rx.port()), async { Ok(tcp) })
        .await
        .unwrap()
        .into_parts();
    assert_eq!(id, receiver_id);
    stream
}

pub(super) async fn offer_text(
    peer: &mut (impl AsyncWrite + Unpin),
    events: &mut Events,
    index: u32,
) -> Incoming {
    let id = Uuid::new_v4();
    let mut message = offer(id);
    message["items"][0]["index"] = json!(index);
    write_bytes(peer, &packet(&message)).await;
    incoming(events, id).await
}

pub(super) async fn accept_text(
    peer: &mut (impl AsyncRead + Unpin),
    events: &mut Events,
    req: Incoming,
    index: u32,
) -> Arc<Mutex<Writes>> {
    let id = req.offer.transfer_id;
    let (item, writes) = sink(index, None, Default::default());
    assert!(req.accept(vec![item]));
    assert_eq!(read_json(peer).await, accept(index, 0));
    assert!(matches!(state(events, id).await, Receiving));
    writes
}

pub(super) async fn write_text(peer: &mut (impl AsyncWrite + Unpin), index: u32, input: &[u8; 3]) {
    let body = data_body(index, input);
    write_bytes(peer, &[8u32.to_be_bytes().as_slice(), &body].concat()).await;
}

pub(super) async fn finish_text(
    peer: &mut (impl AsyncRead + AsyncWrite + Unpin),
    events: &mut Events,
    id: Uuid,
    index: u32,
    input: &[u8; 3],
    writes: &Mutex<Writes>,
) {
    write_text(peer, index, input).await;
    assert_eq!(read_json(peer).await, receipt(index));
    assert_closed(peer).await;
    assert_eq!(writes.lock().unwrap().published, input);
    assert!(matches!(
        events.recv().await,
        Some(TransferEvent::Progress { transfer_id, transferred_bytes: 3, total_bytes: 3 })
            if transfer_id == id
    ));
    assert!(matches!(state(events, id).await, Completed));
}

#[tokio::test]
async fn sixteen_inbound() {
    within_limit(async {
        let (_dir_a, a) = identity();
        let (_dir_b, b) = identity();
        let ep = endpoint(&a);
        let (rx, mut events) = service(&b);
        let mut raw = Vec::new();
        for _ in 0..16 {
            raw.push(TcpStream::connect(addr(rx.port())).await.unwrap());
        }
        wait_connections(&rx.limits, 0).await;
        assert_saturated(&rx, &mut events).await;

        let idle = handshake_on(&ep, &rx, b.device_id(), raw.pop().unwrap()).await;
        let mut three = handshake_on(&ep, &rx, b.device_id(), raw.pop().unwrap()).await;
        let req = offer_text(&mut three, &mut events, 3).await;
        let three_id = req.offer.transfer_id;
        let three_writes = accept_text(&mut three, &mut events, req, 3).await;
        let mut seven = handshake_on(&ep, &rx, b.device_id(), raw.pop().unwrap()).await;
        let req = offer_text(&mut seven, &mut events, 7).await;
        let seven_id = req.offer.transfer_id;
        let seven_writes = accept_text(&mut seven, &mut events, req, 7).await;
        let mut eleven = handshake_on(&ep, &rx, b.device_id(), raw.pop().unwrap()).await;
        let req = offer_text(&mut eleven, &mut events, 11).await;
        let eleven_id = req.offer.transfer_id;
        assert_eq!(rx.limits.free_connections(), 0);
        assert_saturated(&rx, &mut events).await;

        let eleven_writes = accept_text(&mut eleven, &mut events, req, 11).await;
        finish_text(
            &mut eleven,
            &mut events,
            eleven_id,
            11,
            b"hij",
            &eleven_writes,
        )
        .await;
        wait_connections(&rx.limits, 1).await;
        let mut next = connect(&ep, &b, &rx).await;
        let req = offer_text(&mut next, &mut events, 0).await;
        let next_id = req.offer.transfer_id;
        assert_eq!(rx.limits.free_connections(), 0);
        let next_writes = accept_text(&mut next, &mut events, req, 0).await;
        finish_text(&mut next, &mut events, next_id, 0, b"new", &next_writes).await;

        finish_text(&mut seven, &mut events, seven_id, 7, b"def", &seven_writes).await;
        finish_text(&mut three, &mut events, three_id, 3, b"abc", &three_writes).await;
        drop((idle, raw));
        wait_connections(&rx.limits, 16).await;
        assert_eq!(rx.limits.free_connections(), 16);
        assert_no_events(&mut events);
    })
    .await;
}

#[tokio::test]
async fn handshake_release() {
    enum End {
        Disconnect,
        BadRecord,
        Timeout,
        DropService,
        Shutdown,
    }

    for end in [
        End::Disconnect,
        End::BadRecord,
        End::Timeout,
        End::DropService,
        End::Shutdown,
    ] {
        // 虚拟时间推进在真实 I/O 的外限之外。
        let (_dir, identity) = identity();
        let (rx, mut events) = service(&identity);
        let limits = rx.limits.clone();
        let mut tcp = time::timeout(Duration::from_secs(2), TcpStream::connect(addr(rx.port())))
            .await
            .unwrap()
            .unwrap();
        wait_connections(&limits, 15).await;
        match end {
            End::Disconnect => drop(tcp),
            End::BadRecord => {
                write_bytes(&mut tcp, &[0xff, 3, 3, 0, 1, 0]).await;
                read_until_closed(tcp).await;
            }
            End::Timeout => {
                time::pause();
                time::advance(Duration::from_secs(10)).await;
                time::resume();
                assert!(read_until_closed(tcp).await.is_empty());
            }
            End::DropService => {
                drop(rx);
                assert!(read_until_closed(tcp).await.is_empty());
            }
            End::Shutdown => {
                within_limit(async {
                    rx.shutdown().await.unwrap();
                    assert_eq!(limits.free_connections(), 16);
                })
                .await;
                assert!(read_until_closed(tcp).await.is_empty());
            }
        }
        wait_connections(&limits, 16).await;
        assert_eq!(limits.free_connections(), 16);
        let event_count = std::iter::from_fn(|| events.try_recv().ok()).count();
        assert_eq!(event_count, 0);
    }
}
