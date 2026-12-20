use super::connections::{accept_text, finish_text, offer_text, wait_connections, write_text};
use super::*;
use crate::transfer::TransferSide::Receiver;
use crate::transfer::admission::Admission;
use crate::transfer::{
    CancelReason, DeviceIdentity, Endpoint, Incoming, RejectReason, TransferEvent,
};
use std::collections::HashSet;

fn available(limits: &Admission) -> (usize, usize) {
    (limits.free_connections(), limits.free_decisions())
}

async fn pending_offers(
    ep: &Endpoint,
    receiver: &DeviceIdentity,
    rx: &TransferService,
    events: &mut Events,
    count: usize,
) -> Vec<(impl AsyncRead + AsyncWrite + Unpin + use<>, Incoming)> {
    let mut pending = Vec::new();
    for _ in 0..count {
        let mut peer = connect(ep, receiver, rx).await;
        let req = offer_text(&mut peer, events, 0).await;
        pending.push((peer, req));
    }
    pending
}

async fn rejected(peer: &mut (impl AsyncRead + Unpin), reason: &str) {
    assert_eq!(
        read_json(peer).await,
        json!({"type":"reject","reason":reason})
    );
    assert_closed(peer).await;
}

#[tokio::test]
async fn busy_wire() {
    within_limit(async {
        let (_dir_a, a) = identity();
        let (_dir_b, b) = identity();
        let (_dir_c, c) = identity();
        let ep = endpoint(&a);
        let (rx, mut events) = service(&b);
        let mut pending = pending_offers(&ep, &b, &rx, &mut events, 8)
            .await
            .into_iter();

        let mut peer = connect(&ep, &b, &rx).await;
        write_bytes(&mut peer, &packet(&offer(Uuid::new_v4()))).await;
        rejected(&mut peer, "busy").await;
        assert_no_events(&mut events);

        let (mut first, req) = pending.next().unwrap();
        let first_id = req.offer.transfer_id;
        let mut invalid = offer(Uuid::new_v4());
        invalid["items"][0]["size"] = json!(1_048_577);
        for invalid in [invalid, offer(first_id)] {
            let mut peer = connect(&ep, &b, &rx).await;
            write_bytes(&mut peer, &packet(&invalid)).await;
            rejected(&mut peer, "invalid").await;
            assert_no_events(&mut events);
        }

        let (tx, mut sending) = service(&c);
        let (item, reads) = source(&b"abc"[..], 3, None);
        let id = tx
            .send(b.device_id(), addr(rx.port()), vec![item])
            .await
            .unwrap();
        let sent = states(&mut sending, id, 3).await;
        assert!(matches!(
            sent.as_slice(),
            [Connecting, Waiting, Rejected(RejectReason::Busy)]
        ));
        assert_eq!(reads.polls.load(Ordering::SeqCst), 0);
        assert_no_events(&mut events);

        let writes = accept_text(&mut first, &mut events, req, 0).await;
        finish_text(&mut first, &mut events, first_id, 0, b"abc", &writes).await;
        assert_no_events(&mut events);
        drop(pending);
    })
    .await;
}

#[tokio::test]
async fn last_slot() {
    within_limit(async {
        let (_dir_a, a) = identity();
        let (_dir_b, b) = identity();
        let ep = endpoint(&a);
        let (rx, mut events) = service(&b);
        let pending = pending_offers(&ep, &b, &rx, &mut events, 7).await;
        let mut left = connect(&ep, &b, &rx).await;
        let mut right = connect(&ep, &b, &rx).await;
        let ids = [Uuid::new_v4(), Uuid::new_v4()];
        let left_offer = packet(&offer(ids[0]));
        let right_offer = packet(&offer(ids[1]));
        tokio::join!(
            write_bytes(&mut left, &left_offer),
            write_bytes(&mut right, &right_offer),
        );
        let Some(TransferEvent::State {
            transfer_id: winner,
            state: Waiting,
        }) = events.recv().await
        else {
            panic!("两个请求只能有一笔进入等待");
        };
        assert!(ids.contains(&winner));
        let Some(TransferEvent::Incoming(req)) = events.recv().await else {
            panic!("等待状态之后应派发入站请求");
        };
        assert_eq!(req.offer.transfer_id, winner);
        let (winner_peer, loser_peer, loser) = if winner == ids[0] {
            (&mut left, &mut right, ids[1])
        } else {
            (&mut right, &mut left, ids[0])
        };
        rejected(loser_peer, "busy").await;
        assert_no_events(&mut events);
        assert!(req.reject());
        rejected(winner_peer, "declined").await;
        assert!(matches!(
            state(&mut events, winner).await,
            Rejected(RejectReason::Declined)
        ));

        let mut next = connect(&ep, &b, &rx).await;
        write_bytes(&mut next, &packet(&offer(loser))).await;
        let req = incoming(&mut events, loser).await;
        let writes = accept_text(&mut next, &mut events, req, 0).await;
        finish_text(&mut next, &mut events, loser, 0, b"new", &writes).await;
        assert_no_events(&mut events);
        drop(pending);
    })
    .await;
}

async fn service_offer(
    tx: &TransferService,
    rx: &TransferService,
    receiver: &DeviceIdentity,
    sending: &mut Events,
    receiving: &mut Events,
    input: &'static [u8; 3],
) -> (Uuid, Incoming) {
    let (item, _) = source(&input[..], 3, None);
    let id = tx
        .send(receiver.device_id(), addr(rx.port()), vec![item])
        .await
        .unwrap();
    assert!(matches!(
        states(sending, id, 2).await.as_slice(),
        [Connecting, Waiting]
    ));
    (id, incoming(receiving, id).await)
}

async fn service_complete(
    sending: &mut Events,
    receiving: &mut Events,
    id: Uuid,
    writes: &Mutex<Writes>,
    input: &[u8; 3],
) {
    assert!(matches!(
        states(sending, id, 2).await.as_slice(),
        [Sending { .. }, Completed]
    ));
    assert!(matches!(
        states(receiving, id, 2).await.as_slice(),
        [Receiving, Completed]
    ));
    assert_eq!(writes.lock().unwrap().published, input);
}

#[tokio::test]
async fn decision_reuse() {
    within_limit(async {
        let (_dir_a, a) = identity();
        let (_dir_b, b) = identity();
        let (tx, mut sending) = state_service(&a);
        let (rx, mut receiving) = state_service(&b);
        let (first, req) = service_offer(&tx, &rx, &b, &mut sending, &mut receiving, b"one").await;
        let mut waiting = Vec::new();
        for _ in 1..8 {
            waiting.push(service_offer(&tx, &rx, &b, &mut sending, &mut receiving, b"abc").await);
        }
        assert_eq!(available(&rx.limits), (8, 0));

        let (gate, reached, release) = gate();
        let (item, first_writes) = sink(0, None, [(Stage::Shutdown, gate)].into());
        assert!(req.accept(vec![item]));
        reached.await.unwrap();
        assert!(matches!(state(&mut sending, first).await, Sending { .. }));
        assert!(matches!(state(&mut receiving, first).await, Receiving));
        assert!(first_writes.lock().unwrap().published.is_empty());
        assert_eq!(available(&rx.limits), (8, 1));

        let (next, req) = service_offer(&tx, &rx, &b, &mut sending, &mut receiving, b"new").await;
        assert_eq!(available(&rx.limits), (7, 0));
        let (item, writes) = sink(0, None, Default::default());
        assert!(req.accept(vec![item]));
        service_complete(&mut sending, &mut receiving, next, &writes, b"new").await;
        assert!(first_writes.lock().unwrap().published.is_empty());
        assert_no_events(&mut sending);
        assert_no_events(&mut receiving);

        release.send(()).unwrap();
        for events in [&mut sending, &mut receiving] {
            assert!(matches!(
                states(events, first, 1).await.as_slice(),
                [Completed]
            ));
        }
        assert_eq!(first_writes.lock().unwrap().published, b"one");
        for (id, req) in waiting {
            assert!(req.reject());
            for events in [&mut sending, &mut receiving] {
                let last = state(events, id).await;
                assert!(matches!(last, Rejected(RejectReason::Declined)));
            }
        }
        wait_connections(&rx.limits, 16).await;
        assert_eq!(available(&rx.limits), (16, 8));
        assert_no_events(&mut sending);
        assert_no_events(&mut receiving);
    })
    .await;
}

#[tokio::test]
async fn abandoned() {
    enum End {
        DropHandle,
        Disconnect,
        PeerStorage,
        CancelWaiting,
        CancelReceiving,
    }

    for end in [
        End::DropHandle,
        End::Disconnect,
        End::PeerStorage,
        End::CancelWaiting,
        End::CancelReceiving,
    ] {
        within_limit(async {
            let (_dir_a, a) = identity();
            let (_dir_b, b) = identity();
            let ep = endpoint(&a);
            let (rx, mut receiving) = state_service(&b);
            let mut peer = connect(&ep, &b, &rx).await;
            let req = offer_text(&mut peer, &mut receiving, 0).await;
            let id = req.offer.transfer_id;
            assert_eq!(available(&rx.limits), (15, 7));
            match end {
                End::DropHandle => {
                    drop(req);
                    assert!(matches!(
                        state(&mut receiving, id).await,
                        Failed(Failure::DecisionDropped)
                    ));
                    assert_closed(&mut peer).await;
                }
                End::Disconnect => {
                    drop(peer);
                    assert!(matches!(
                        state(&mut receiving, id).await,
                        Failed(Failure::Io(_))
                    ));
                    wait_connections(&rx.limits, 16).await;
                    assert_eq!(available(&rx.limits), (16, 8));
                    assert!(!req.reject());
                }
                End::PeerStorage => {
                    write_bytes(&mut peer, &packet(&cancel("storage"))).await;
                    assert!(matches!(
                        state(&mut receiving, id).await,
                        Failed(Failure::PeerStorage)
                    ));
                    assert_closed(&mut peer).await;
                    wait_connections(&rx.limits, 16).await;
                    assert_eq!(available(&rx.limits), (16, 8));
                    assert!(!req.reject());
                }
                End::CancelWaiting => {
                    assert!(rx.cancel(id).await);
                    assert_eq!(available(&rx.limits), (16, 8));
                    assert_cancel(&mut peer, "user").await;
                    assert!(matches!(
                        state(&mut receiving, id).await,
                        Cancelled {
                            by: Receiver,
                            reason: CancelReason::User
                        }
                    ));
                    assert!(!req.reject());
                }
                End::CancelReceiving => {
                    let (gate, reached, _release) = gate();
                    let (item, writes) = sink(0, None, [(Stage::Shutdown, gate)].into());
                    assert!(req.accept(vec![item]));
                    assert_eq!(read_json(&mut peer).await, accept(0, 0));
                    assert!(matches!(state(&mut receiving, id).await, Receiving));
                    write_text(&mut peer, 0, b"abc").await;
                    reached.await.unwrap();
                    assert!(rx.cancel(id).await);
                    assert_eq!(available(&rx.limits), (16, 8));
                    assert_cancel(&mut peer, "user").await;
                    assert!(matches!(
                        state(&mut receiving, id).await,
                        Cancelled {
                            by: Receiver,
                            reason: CancelReason::User
                        }
                    ));
                    let writes = writes.lock().unwrap();
                    assert_eq!(writes.discarded, 1);
                    assert!(writes.published.is_empty());
                }
            }
            wait_connections(&rx.limits, 16).await;
            assert_eq!(available(&rx.limits), (16, 8));
            assert_no_events(&mut receiving);

            let (tx, mut sending) = state_service(&a);
            let (next, req) =
                service_offer(&tx, &rx, &b, &mut sending, &mut receiving, b"new").await;
            assert_ne!(next, id);
            let (item, writes) = sink(0, None, Default::default());
            assert!(req.accept(vec![item]));
            service_complete(&mut sending, &mut receiving, next, &writes, b"new").await;
        })
        .await;
    }

    within_limit(async {
        let (_dir_a, a) = identity();
        let (_dir_b, b) = identity();
        let ep = endpoint(&a);
        let (rx, mut events) = service(&b);
        let limits = rx.limits.clone();
        let pending = pending_offers(&ep, &b, &rx, &mut events, 8).await;
        let mut ids: HashSet<_> = pending
            .iter()
            .map(|(_, req)| req.offer.transfer_id)
            .collect();
        assert_eq!(ids.len(), 8);
        assert_eq!(available(&limits), (8, 0));
        rx.shutdown().await.unwrap();
        assert_eq!(available(&limits), (16, 8));
        for (mut peer, old) in pending {
            assert_cancel(&mut peer, "shutdown").await;
            assert!(!old.reject());
            let Some(TransferEvent::State {
                transfer_id,
                state:
                    Cancelled {
                        by: Receiver,
                        reason: CancelReason::Shutdown,
                    },
            }) = events.recv().await
            else {
                panic!("每个活动请求应报告退出终态");
            };
            assert!(ids.remove(&transfer_id));
        }
        assert!(ids.is_empty());
        assert!(events.recv().await.is_none());
    })
    .await;
}
