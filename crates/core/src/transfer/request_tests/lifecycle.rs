use super::*;
use crate::transfer::{Failure, RejectReason, TransferState::*};
use std::io::ErrorKind;
use tokio::net::TcpStream;

#[tokio::test]
async fn new_job_and_completed_session_preserve_inbound_handshake() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let ep = endpoint(&a);
        let (service, mut events) = service(&b);
        let address = addr(service.port());
        let tcp = TcpStream::connect(address).await.unwrap();
        tokio::task::yield_now().await;

        // TCP 已连上，先让同一服务跑完一笔出站，再继续入站握手。
        let (item, _) = tracked(ItemKind::Text);
        let id = service
            .send(a.device_id(), addr(ep.port()), vec![item])
            .await
            .unwrap();
        let (_, mut outbound) = ep.accept().await.unwrap().into_parts();
        assert_eq!(read_json(&mut outbound).await["transferId"], id.to_string());
        write_bytes(
            &mut outbound,
            &packet(&json!({"type":"reject","reason":"declined"})),
        )
        .await;
        assert_closed(&mut outbound).await;
        assert!(matches!(state(&mut events, id).await, Connecting));
        assert!(matches!(state(&mut events, id).await, Waiting));
        assert!(matches!(
            state(&mut events, id).await,
            Rejected(RejectReason::Declined)
        ));

        let (_, mut inbound) = ep
            .connect_with(b.device_id(), address, async { Ok(tcp) })
            .await
            .unwrap()
            .into_parts();
        let id = Uuid::new_v4();
        write_bytes(&mut inbound, &packet(&offer(id))).await;
        assert!(incoming(&mut events, id).await.reject());
        assert_eq!(
            read_json(&mut inbound).await,
            json!({"type":"reject","reason":"declined"})
        );
        assert_closed(&mut inbound).await;
        assert!(matches!(
            state(&mut events, id).await,
            Rejected(RejectReason::Declined)
        ));
        assert_no_events(&mut events);
    })
    .await;
}

#[tokio::test]
async fn dropping_service_interrupts_waiting_sessions() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let (tx, mut sending) = service(&a);
        let (rx, mut receiving) = service(&b);
        let (item, counts) = tracked(ItemKind::Text);
        let id = tx
            .send(b.device_id(), addr(rx.port()), vec![item])
            .await
            .unwrap();
        let req = incoming(&mut receiving, id).await;
        assert!(matches!(state(&mut sending, id).await, Connecting));
        assert!(matches!(state(&mut sending, id).await, Waiting));
        drop(tx);
        assert!(matches!(
            state(&mut receiving, id).await,
            Failed(Failure::Io(_))
        ));
        assert!(!req.reject());
        assert_eq!(counts.snapshot(), (0, 1));
    })
    .await;
}

#[tokio::test]
async fn closed_queue_releases_unsent_sources() {
    within_limit(async {
        let (_da, a) = identity();
        let (_db, b) = identity();
        let ep = endpoint(&b);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let tx =
            TransferService::start(rt.handle(), &a, LOOPBACK, |_| panic!("不应上报事件")).unwrap();
        rt.shutdown_background();

        let (item, counts) = tracked(ItemKind::Text);
        let error = tx
            .send(b.device_id(), addr(ep.port()), vec![item])
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::BrokenPipe);
        assert_eq!(counts.snapshot(), (0, 1));
    })
    .await;
}
