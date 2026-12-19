use super::*;
use crate::transfer::{Failure, TransferState::Failed};
use std::io::ErrorKind;

fn empty(kind: ItemKind, size: u64) -> OutgoingItem {
    OutgoingItem {
        kind,
        size,
        source: Box::new(tokio::io::empty()),
    }
}

#[tokio::test]
async fn invalid_offer() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let ep = endpoint(&a);
        let (service, mut events) = service(&b);

        for items in [
            vec![empty(ItemKind::Text, 1_048_577)],
            vec![empty(ItemKind::File { name: "..".into() }, 0)],
            (0..4096)
                .map(|_| {
                    empty(
                        ItemKind::File {
                            name: "a".repeat(255),
                        },
                        0,
                    )
                })
                .collect(),
        ] {
            let err = service
                .send(a.device_id(), addr(ep.port()), items)
                .await
                .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput);
            assert_no_events(&mut events);
        }

        let names = [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "C:x",
            "a\0b",
            "a\nb",
            "a\x7f",
            "a\u{0085}",
            &"a".repeat(256),
            &format!("{}a", "中".repeat(85)),
        ];
        let files = names.map(|name| json!({"index":1, "kind":"file", "size":1, "name":name}));
        for bad in files
            .into_iter()
            .chain([json!({"index":1, "kind":"text", "size":1048577})])
        {
            let mut stream = connect(&ep, &b, &service).await;
            let mut msg = offer(Uuid::new_v4());
            msg["items"].as_array_mut().unwrap().push(bad);
            write_bytes(&mut stream, &packet(&msg)).await;
            assert_eq!(
                read_json(&mut stream).await,
                json!({"type":"reject","reason":"invalid"})
            );
            assert_closed(&mut stream).await;
            assert_no_events(&mut events);
        }
    })
    .await;
}

#[tokio::test]
async fn protocol_end() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let ep = endpoint(&a);
        let (rx, mut events) = service(&b);
        let cancel = json!({"type":"cancel","reason":"protocol"});
        let mut no_name = offer(Uuid::new_v4());
        no_name["items"][0]["kind"] = json!("file");
        for bytes in [
            packet(&json!({"type":"reject","reason":"declined"})),
            vec![0, 0, 0, 6, 1, 0, 0, 0, 0, b'x'],
            1_048_577u32.to_be_bytes().to_vec(),
            b"\0\0\0\x02\0{".to_vec(),
            packet(&no_name),
            packet(&offer(Uuid::nil())),
        ] {
            let mut stream = connect(&ep, &b, &rx).await;
            write_bytes(&mut stream, &bytes).await;
            assert_eq!(read_json(&mut stream).await, cancel);
            assert_closed(&mut stream).await;
            assert_no_events(&mut events);
        }
        let mut stream = connect(&ep, &b, &rx).await;
        write_bytes(&mut stream, &packet(&cancel)).await;
        assert_closed(&mut stream).await;
        assert_no_events(&mut events);

        for repeat in [true, false] {
            let mut stream = connect(&ep, &b, &rx).await;
            let id = Uuid::new_v4();
            let first = packet(&offer(id));
            write_bytes(&mut stream, &first).await;
            let req = incoming(&mut events, id).await;
            if repeat {
                write_bytes(&mut stream, &first).await;
                assert_eq!(read_json(&mut stream).await, cancel);
            } else {
                write_bytes(&mut stream, &packet(&cancel)).await;
            }
            assert_closed(&mut stream).await;
            assert!(matches!(
                state(&mut events, id).await,
                Failed(Failure::Protocol)
            ));
            assert!(!req.reject());
            assert_no_events(&mut events);
        }
    })
    .await;
}

#[tokio::test]
async fn lost_decision_and_lost_peer_are_distinct() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let ep = endpoint(&a);
        let (rx, mut events) = service(&b);
        let mut stream = connect(&ep, &b, &rx).await;
        let id = Uuid::new_v4();
        write_bytes(&mut stream, &packet(&offer(id))).await;
        drop(incoming(&mut events, id).await);
        assert!(matches!(
            state(&mut events, id).await,
            Failed(Failure::DecisionDropped)
        ));
        assert_closed(&mut stream).await;

        let mut stream = connect(&ep, &b, &rx).await;
        let id = Uuid::new_v4();
        write_bytes(&mut stream, &packet(&offer(id))).await;
        let req = incoming(&mut events, id).await;
        stream.shutdown().await.unwrap();
        assert!(matches!(
            state(&mut events, id).await,
            Failed(Failure::Io(_))
        ));
        assert!(!req.reject());
        assert_closed(&mut stream).await;
        assert_no_events(&mut events);
    })
    .await;
}

#[tokio::test]
async fn ready_violation_precedes_local_decline() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let ep = endpoint(&a);
        let (tx, mut events) = mpsc::unbounded_channel();
        let rx =
            TransferService::start(&Handle::current(), &b, LOOPBACK, move |event| match event {
                TransferEvent::Incoming(req) => assert!(req.reject()),
                state => tx.send(state).unwrap(),
            })
            .unwrap();
        let mut stream = connect(&ep, &b, &rx).await;
        let id = Uuid::new_v4();
        let mut bytes = packet(&offer(id));
        bytes.extend_from_slice(&[0, 0, 0, 6, 1, 0, 0, 0, 0, b'x']);
        write_bytes(&mut stream, &bytes).await;
        assert_eq!(
            read_json(&mut stream).await,
            json!({"type":"cancel","reason":"protocol"})
        );
        assert_closed(&mut stream).await;
        assert!(matches!(
            state(&mut events, id).await,
            TransferState::Waiting
        ));
        assert!(matches!(
            state(&mut events, id).await,
            Failed(Failure::Protocol)
        ));
        assert_no_events(&mut events);
    })
    .await;
}
