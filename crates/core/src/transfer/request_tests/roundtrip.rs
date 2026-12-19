use super::*;
use crate::identity::Platform;
use crate::transfer::{Item, RejectReason::Declined, TransferState::*};

#[tokio::test]
async fn decline_roundtrip() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut sending) = service(&a);
        let (rx, mut receiving) = service(&b);
        let ep = endpoint(&a);
        let _silent = connect(&ep, &b, &rx).await;

        let mut ids = Vec::new();
        for kind in [
            ItemKind::Text,
            ItemKind::File {
                name: "中.txt".into(),
            },
        ] {
            let (item, counts) = tracked(kind.clone());
            let id = tx
                .send(b.device_id(), addr(rx.port()), vec![item])
                .await
                .unwrap();
            assert_eq!(id.get_version_num(), 4);
            assert_eq!(id.get_variant(), uuid::Variant::RFC4122);
            ids.push(id);
            assert!(matches!(state(&mut sending, id).await, Connecting));
            assert!(matches!(state(&mut sending, id).await, Waiting));
            let req = incoming(&mut receiving, id).await;
            assert_eq!(req.peer_id, a.device_id());
            assert_eq!(req.offer.sender_name, a.display_name());
            assert_eq!(req.offer.sender_platform, a.platform());
            assert_eq!(
                req.offer.items,
                [Item {
                    index: 0,
                    size: 3,
                    kind
                }]
            );
            assert_eq!(counts.snapshot(), (0, 0));
            assert!(req.reject());
            assert!(matches!(
                state(&mut receiving, id).await,
                Rejected(Declined)
            ));
            assert!(matches!(state(&mut sending, id).await, Rejected(Declined)));
            assert_eq!(counts.snapshot(), (0, 1));
        }
        assert_ne!(ids[0], ids[1]);
        assert_no_events(&mut sending);
        assert_no_events(&mut receiving);
    })
    .await;
}

#[tokio::test]
async fn handshake_sender() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (rx, mut events) = service(&b);
        let ep = endpoint(&a);
        let mut stream = connect(&ep, &b, &rx).await;
        let id = Uuid::new_v4();
        let mut msg = offer(id);
        msg["deviceId"] = json!(b.device_id());
        msg["senderId"] = json!(b.device_id());
        msg["senderName"] = json!(b.display_name());
        msg["senderPlatform"] = json!("future-os");
        write_bytes(&mut stream, &packet(&msg)).await;
        let req = incoming(&mut events, id).await;
        assert_eq!(req.peer_id, a.device_id());
        assert_eq!(req.offer.sender_name, b.display_name());
        assert_eq!(req.offer.sender_platform, Platform::Unknown);
        assert!(req.reject());
        assert_eq!(
            read_json(&mut stream).await,
            json!({"type":"reject","reason":"declined"})
        );
        assert_closed(&mut stream).await;
        assert!(matches!(state(&mut events, id).await, Rejected(Declined)));
        assert_no_events(&mut events);
    })
    .await;
}
