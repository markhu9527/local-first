use super::*;
use crate::transfer::{ConnectError, Failure, RejectReason::Invalid, TransferState::*};

#[tokio::test]
async fn sender_terminal() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut events) = service(&a);
        let ep = endpoint(&b);
        let cancel = json!({"type":"cancel","reason":"protocol"});
        for reply in [
            json!({"type":"reject","reason":"invalid"}),
            cancel.clone(),
            offer(Uuid::new_v4()),
        ] {
            let (text, text_counts) = tracked(ItemKind::Text);
            let (file, file_counts) = tracked(ItemKind::File {
                name: "中.txt".into(),
            });
            let id = tx
                .send(b.device_id(), addr(ep.port()), vec![text, file])
                .await
                .unwrap();
            assert!(matches!(state(&mut events, id).await, Connecting));
            let (peer, mut stream) = ep.accept().await.unwrap().into_parts();
            assert_eq!(peer, a.device_id());
            let msg = read_json(&mut stream).await;
            assert_eq!(
                msg,
                json!({
                    "type":"offer","transferId":id.to_string(),
                    "senderName":a.display_name(),"senderPlatform":a.platform(),
                    "items":[{"index":0,"kind":"text","size":3},
                             {"index":1,"kind":"file","size":3,"name":"中.txt"}]
                })
            );
            assert!(matches!(state(&mut events, id).await, Waiting));
            assert_eq!(text_counts.snapshot(), (0, 0));
            assert_eq!(file_counts.snapshot(), (0, 0));
            write_bytes(&mut stream, &packet(&reply)).await;
            if reply["type"] == "offer" {
                assert_eq!(read_json(&mut stream).await, cancel);
            }
            assert_closed(&mut stream).await;
            let end = state(&mut events, id).await;
            if reply["type"] == "reject" {
                assert!(matches!(end, Rejected(Invalid)));
            } else {
                assert!(matches!(end, Failed(Failure::Protocol)));
            }
            assert_eq!(text_counts.snapshot(), (0, 1));
            assert_eq!(file_counts.snapshot(), (0, 1));
            assert_no_events(&mut events);
        }
    })
    .await;
}

#[tokio::test]
async fn failed_handshake_keeps_reason_and_accepts_next_connection() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut sending) = service(&a);
        let (rx, mut receiving) = service(&b);
        let (item, counts) = tracked(ItemKind::Text);
        let id = tx
            .send(a.device_id(), addr(rx.port()), vec![item])
            .await
            .unwrap();
        assert!(matches!(state(&mut sending, id).await, Connecting));
        assert!(matches!(
            state(&mut sending, id).await,
            Failed(Failure::Connect(ConnectError::IdentityMismatch))
        ));
        assert_eq!(counts.snapshot(), (0, 1));
        assert_no_events(&mut receiving);

        let (item, _) = tracked(ItemKind::Text);
        let id = tx
            .send(b.device_id(), addr(rx.port()), vec![item])
            .await
            .unwrap();
        assert!(incoming(&mut receiving, id).await.reject());
        assert!(matches!(state(&mut sending, id).await, Connecting));
        assert!(matches!(state(&mut sending, id).await, Waiting));
        assert!(matches!(state(&mut sending, id).await, Rejected(_)));
        assert!(matches!(state(&mut receiving, id).await, Rejected(_)));
    })
    .await;
}

#[tokio::test]
async fn peer_closed_between_frames() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut events) = service(&a);
        let ep = endpoint(&b);
        let (item, counts) = tracked(ItemKind::Text);
        let id = tx
            .send(b.device_id(), addr(ep.port()), vec![item])
            .await
            .unwrap();
        let (_, mut stream) = ep.accept().await.unwrap().into_parts();
        assert_eq!(read_json(&mut stream).await["transferId"], id.to_string());
        stream.shutdown().await.unwrap();
        assert_closed(&mut stream).await;
        assert!(matches!(state(&mut events, id).await, Connecting));
        assert!(matches!(state(&mut events, id).await, Waiting));
        assert!(matches!(
            state(&mut events, id).await,
            Failed(Failure::Io(_))
        ));
        assert_eq!(counts.snapshot(), (0, 1));
        assert_no_events(&mut events);
    })
    .await;
}
