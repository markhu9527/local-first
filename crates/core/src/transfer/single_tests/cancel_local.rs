use super::*;
use crate::identity::DeviceIdentity;
use crate::transfer::{CancelReason, Endpoint, TransferSide, TransferSide::*};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};

async fn cancel_once(service: &TransferService, id: Uuid) {
    assert!(service.cancel(id).await);
    assert!(!service.cancel(id).await);
}

fn assert_user(state: TransferState, initiator: TransferSide) {
    assert!(
        matches!(state, Cancelled { by, reason: CancelReason::User } if by == initiator),
        "{state:?}"
    );
}

#[tokio::test]
async fn isolated_ids() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut sending) = state_service(&a);
        let (rx, mut receiving) = state_service(&b);
        let (item, counts) = tracked(ItemKind::Text);
        let first = tx
            .send(b.device_id(), addr(rx.port()), vec![item])
            .await
            .unwrap();
        let req_a = incoming(&mut receiving, first).await;
        assert!(matches!(
            states(&mut sending, first, 2).await.as_slice(),
            [Connecting, Waiting]
        ));

        let (item, _) = tracked(ItemKind::Text);
        let second = tx
            .send(b.device_id(), addr(rx.port()), vec![item])
            .await
            .unwrap();
        let req_b = incoming(&mut receiving, second).await;
        assert!(matches!(
            states(&mut sending, second, 2).await.as_slice(),
            [Connecting, Waiting]
        ));

        assert!(!tx.cancel(Uuid::new_v4()).await);
        cancel_once(&tx, first).await;
        assert_user(state(&mut sending, first).await, Sender);
        assert_user(state(&mut receiving, first).await, Sender);
        assert!(!req_a.reject());
        assert_eq!(counts.snapshot(), (0, 1));
        assert_no_events(&mut sending);
        assert_no_events(&mut receiving);

        let (item, counts) = sink(0, None, VecDeque::new());
        assert!(req_b.accept(vec![item]));
        assert!(matches!(
            states(&mut receiving, second, 2).await.as_slice(),
            [Receiving, Completed]
        ));
        assert!(matches!(
            states(&mut sending, second, 2).await.as_slice(),
            [Sending { .. }, Completed]
        ));
        assert_eq!(counts.lock().unwrap().published, b"abc");
    })
    .await;
}

#[tokio::test]
async fn duplicate_id() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (svc, mut events) = service(&a);
        let ep = endpoint(&b);

        let id = Uuid::new_v4();
        let mut inbound = connect(&ep, &a, &svc).await;
        write_bytes(&mut inbound, &packet(&offer(id))).await;
        let old = incoming(&mut events, id).await;
        reject_duplicate(&svc, &ep, &a, id).await;
        assert_no_events(&mut events);
        cancel_once(&svc, id).await;
        assert_cancel(&mut inbound, "user").await;
        assert_user(state(&mut events, id).await, Receiver);
        assert!(!old.reject());
        reuse_id(&svc, &ep, &a, &mut events, id).await;

        let (item, counts) = tracked(ItemKind::Text);
        let id = svc
            .send(b.device_id(), addr(ep.port()), vec![item])
            .await
            .unwrap();
        let (_, mut outbound) = ep.accept().await.unwrap().into_parts();
        assert_eq!(read_json(&mut outbound).await["transferId"], id.to_string());
        assert!(matches!(
            states(&mut events, id, 2).await.as_slice(),
            [Connecting, Waiting]
        ));
        reject_duplicate(&svc, &ep, &a, id).await;
        assert_no_events(&mut events);
        cancel_once(&svc, id).await;
        assert_cancel(&mut outbound, "user").await;
        assert_user(state(&mut events, id).await, Sender);
        assert_eq!(counts.snapshot(), (0, 1));
        reuse_id(&svc, &ep, &a, &mut events, id).await;
    })
    .await;
}

async fn reject_duplicate(
    svc: &TransferService,
    ep: &Endpoint,
    receiver: &DeviceIdentity,
    id: Uuid,
) {
    let mut duplicate = connect(ep, receiver, svc).await;
    write_bytes(&mut duplicate, &packet(&offer(id))).await;
    assert_eq!(
        read_json(&mut duplicate).await,
        json!({"type":"reject","reason":"invalid"})
    );
    assert_closed(&mut duplicate).await;
}

async fn reuse_id(
    svc: &TransferService,
    ep: &Endpoint,
    receiver: &DeviceIdentity,
    events: &mut Events,
    id: Uuid,
) {
    let mut stream = connect(ep, receiver, svc).await;
    write_bytes(&mut stream, &packet(&offer(id))).await;
    assert!(incoming(events, id).await.reject());
    assert_eq!(
        read_json(&mut stream).await,
        json!({"type":"reject","reason":"declined"})
    );
    assert_closed(&mut stream).await;
    assert!(matches!(
        states(events, id, 1).await.as_slice(),
        [Rejected(crate::transfer::RejectReason::Declined)]
    ));
}

#[tokio::test]
async fn early_cancel() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (svc, mut events) = service(&a);
        for connecting in [false, true] {
            let first = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let spare = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let address = |listener: &TcpListener| -> SocketAddrV4 {
                let std::net::SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
                    unreachable!()
                };
                addr
            };
            first.set_nonblocking(true).unwrap();
            spare.set_nonblocking(true).unwrap();
            let (item, counts) = tracked(ItemKind::Text);
            let id = svc
                .send_candidates(
                    b.device_id(),
                    vec![address(&first), address(&spare)],
                    vec![item],
                )
                .await
                .unwrap();
            if connecting {
                let first = tokio::net::TcpListener::from_std(first).unwrap();
                let (mut socket, _) = first.accept().await.unwrap();
                assert_eq!(socket.read_u8().await.unwrap(), 0x16);
                cancel_once(&svc, id).await;
                let mut records = Vec::new();
                if let Err(e) = socket.read_to_end(&mut records).await {
                    assert_eq!(e.kind(), io::ErrorKind::ConnectionReset);
                }
            } else {
                cancel_once(&svc, id).await;
                assert_eq!(
                    first.accept().unwrap_err().kind(),
                    io::ErrorKind::WouldBlock
                );
            }
            assert_eq!(
                spare.accept().unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            let mut seen = states(&mut events, id, 2).await.into_iter();
            assert!(matches!(seen.next(), Some(Connecting)));
            assert_user(seen.next().unwrap(), Sender);
            assert_eq!(counts.snapshot(), (0, 1));
        }
    })
    .await;
}

#[tokio::test]
async fn cancel_in_flight() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut sending) = state_service(&a);
        let (rx, mut receiving) = state_service(&b);

        for (initiator, stage) in [
            (Sender, Stage::Write),
            (Receiver, Stage::Write),
            (Receiver, Stage::Flush),
            (Receiver, Stage::Shutdown),
        ] {
            let (input, size) = if stage == Stage::Write {
                (vec![7; 65_536], 65_539)
            } else {
                (b"abc".to_vec(), 3)
            };
            let (mut feed, source) = duplex(65_536);
            write_bytes(&mut feed, &input).await;
            let item = OutgoingItem {
                kind: ItemKind::Text,
                size,
                source: Box::new(source),
            };
            let id = tx
                .send(b.device_id(), addr(rx.port()), vec![item])
                .await
                .unwrap();
            let req = incoming(&mut receiving, id).await;
            let (pause, reached, _release) = gate();
            let (item, counts) = sink(0, None, VecDeque::from([(stage, pause)]));
            assert!(req.accept(vec![item]));
            assert!(matches!(
                states(&mut sending, id, 3).await.as_slice(),
                [Connecting, Waiting, Sending { .. }]
            ));
            assert!(matches!(state(&mut receiving, id).await, Receiving));
            reached.await.unwrap();
            cancel_once(if initiator == Sender { &tx } else { &rx }, id).await;
            assert_user(state(&mut sending, id).await, initiator);
            assert_user(state(&mut receiving, id).await, initiator);
            assert_no_events(&mut sending);
            assert_no_events(&mut receiving);
            receive::assert_discarded(&counts, if stage == Stage::Write { 2 } else { 3 });
            assert!(feed.write_u8(1).await.is_err());
        }

        let items = (0..3).map(|_| tracked(ItemKind::Text).0).collect();
        let id = tx
            .send(b.device_id(), addr(rx.port()), items)
            .await
            .unwrap();
        let req = incoming(&mut receiving, id).await;
        let (pause, reached, _release) = gate();
        let (first, a) = sink(0, None, VecDeque::new());
        let (second, b) = sink(1, None, VecDeque::from([(Stage::Write, pause)]));
        let (third, c) = sink(2, None, VecDeque::new());
        assert!(req.accept(vec![first, second, third]));
        assert!(matches!(
            states(&mut sending, id, 3).await.as_slice(),
            [Connecting, Waiting, Sending { .. }]
        ));
        assert!(matches!(state(&mut receiving, id).await, Receiving));
        reached.await.unwrap();
        cancel_once(&rx, id).await;
        assert_user(state(&mut sending, id).await, Receiver);
        assert_user(state(&mut receiving, id).await, Receiver);
        assert_no_events(&mut sending);
        assert_no_events(&mut receiving);
        assert_eq!(a.lock().unwrap().published, b"abc");
        assert_eq!(a.lock().unwrap().discarded, 0);
        receive::assert_discarded(&b, 2);
        receive::assert_discarded(&c, 0);
    })
    .await;
}
