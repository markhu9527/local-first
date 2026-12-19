use super::*;
use crate::transfer::cancel::Active;
use crate::transfer::request_tests::{
    assert_closed, offer, packet, read_json, within_limit, write_bytes,
};
use crate::transfer::single_tests::{
    ReadProbe, Stage, assert_pending, gate, receipt, sink, source,
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter, duplex};
use tokio::time::timeout;
use uuid::Uuid;

const DATA: &[u8] = b"\0\0\0\x08\x01\0\0\0\0abc";

#[tokio::test]
async fn terminal_race() {
    within_limit(async {
        for cancel_ready in [true, false] {
            let active = Active::new();
            let id = Uuid::new_v4();
            let mut lease = active.register(id).unwrap();
            let first = active.cancel(id);
            tokio::pin!(first);
            if cancel_ready {
                assert_pending(&mut first).await;
                assert!(!active.cancel(id).await);
            }

            let (sock, mut peer) = duplex(256);
            let (rx, tx) = split(sock);
            let mut session = DataSession::new(FrameReader::default(), rx, tx);
            let (item, _) = source(io::empty(), 0, None);
            write_bytes(&mut peer, &packet(&receipt(0))).await;
            let result = lease
                .race(async {
                    session.send_items(vec![(0, item)]).await?;
                    Ok(TransferState::Completed)
                })
                .await;
            let mut states = Vec::new();
            finish(
                lease,
                result,
                TransferSide::Sender,
                |state| states.push(state),
                async |notice| {
                    if !cancel_ready {
                        assert!(!active.cancel(id).await);
                    }
                    session.end(notice).await;
                },
            )
            .await;
            assert_eq!(first.await, cancel_ready);
            if cancel_ready {
                assert!(matches!(
                    states.as_slice(),
                    [TransferState::Cancelled {
                        by: TransferSide::Sender,
                        reason: CancelReason::User
                    }]
                ));
                assert_eq!(
                    read_json(&mut peer).await,
                    json!({"type":"cancel","reason":"user"})
                );
            } else {
                assert!(matches!(states.as_slice(), [TransferState::Completed]));
            }
            assert_closed(&mut peer).await;
        }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn frame_boundary() {
    within_limit(async {
        for cut in [2, 6] {
            let (sock, mut peer) = duplex(256);
            let (rx, tx) = split(sock);
            let consumed = Arc::new(AtomicUsize::new(0));
            let mut session =
                DataSession::new(FrameReader::default(), ReadProbe(rx, consumed.clone()), tx);
            let (item, _) = source(io::empty(), 0, None);
            write_bytes(&mut peer, &packet(&receipt(0))[..cut]).await;
            assert_pending(session.send_items(vec![(0, item)])).await;
            assert_eq!(consumed.load(Ordering::SeqCst), cut);
            tokio::join!(session.end(Some(CancelReason::User)), async {
                assert_eq!(
                    read_json(&mut peer).await,
                    json!({"type":"cancel","reason":"user"})
                );
                assert_closed(&mut peer).await;
                peer.shutdown().await.unwrap();
            });
        }

        for cut in [2, 10] {
            let (tx, mut peer) = duplex(cut);
            let mut session = DataSession::new(FrameReader::default(), tokio::io::empty(), tx);
            let id = Uuid::new_v4();
            let active = Active::new();
            let mut lease = active.register(id).unwrap();
            let offer = offer(id);
            let frame = PendingFrame::control(&offer).unwrap();
            let cancel = active.cancel(id);
            tokio::pin!(cancel);
            let result = {
                let sending = session.write_offer(&mut lease, frame);
                tokio::pin!(sending);
                assert_pending(&mut sending).await;
                assert_pending(&mut cancel).await;
                sending.await
            };
            finish(
                lease,
                result.map(|inner| {
                    inner
                        .map(|()| TransferState::Waiting)
                        .map_err(|e| Failure::Io(e).into())
                }),
                TransferSide::Sender,
                |state| assert!(matches!(state, TransferState::Cancelled { .. })),
                async |notice| {
                    session.end(notice).await;
                },
            )
            .await;
            assert!(cancel.await);
            let mut wire = Vec::new();
            peer.read_to_end(&mut wire).await.unwrap();
            assert_eq!(wire, packet(&offer)[..cut]);

            let (sock, mut peer) = duplex(cut);
            let (rx, tx) = split(sock);
            let mut session = DataSession::new(FrameReader::default(), rx, tx);
            let (item, _) = sink(0, None, VecDeque::new());
            // 末条回执尚未写完，此时收尾不能让对端收到成功结果。
            assert_pending(session.receive_items(vec![(item, 0)])).await;
            let mut wire = Vec::new();
            let ((), result) = tokio::join!(
                session.end(Some(CancelReason::User)),
                peer.read_to_end(&mut wire)
            );
            result.unwrap();
            assert_eq!(
                wire,
                b"\0\0\0\x22\0{\"type\":\"itemReceived\",\"index\":0}"[..cut]
            );

            let (sock, mut peer) = duplex(cut);
            let (rx, tx) = split(sock);
            let mut session = DataSession::new(FrameReader::default(), rx, tx);
            let (first, _) = sink(0, None, VecDeque::new());
            let (second, counts) = sink(1, None, VecDeque::new());
            assert_pending(session.receive_items(vec![(first, 0), (second, 3)])).await;
            assert_eq!(counts.lock().unwrap().discarded, 1);
            tokio::join!(session.end(Some(CancelReason::User)), async {
                assert_eq!(read_json(&mut peer).await, receipt(0));
                assert_eq!(
                    read_json(&mut peer).await,
                    json!({"type":"cancel","reason":"user"})
                );
                assert_closed(&mut peer).await;
                peer.shutdown().await.unwrap();
            });

            for capacity in [0, 128] {
                for drain in [false, true] {
                    let (tx, mut peer) = duplex(cut);
                    let mut writer = FrameWriter::new(BufWriter::with_capacity(capacity, tx));
                    writer.begin(PendingFrame::data(0, b"abc").unwrap());
                    assert_pending(writer.flush_frame()).await;
                    let mut wire = Vec::new();
                    if drain {
                        let ((), result) = tokio::join!(
                            writer.end(Some(CancelReason::User)),
                            peer.read_to_end(&mut wire)
                        );
                        result.unwrap();
                        assert_eq!(&wire[..DATA.len()], DATA);
                        let mut next = &wire[DATA.len()..];
                        assert_eq!(
                            read_json(&mut next).await,
                            json!({"type":"cancel","reason":"user"})
                        );
                        assert!(next.is_empty());
                    } else {
                        writer.end(Some(CancelReason::User)).await;
                        peer.read_to_end(&mut wire).await.unwrap();
                        assert_eq!(wire, DATA[..cut]);
                    }
                }
            }
        }

        let (tx, mut peer) = duplex(2);
        let mut session = DataSession::new(FrameReader::default(), tokio::io::empty(), tx);
        assert!(matches!(
            session.fail(Failure::Protocol).await,
            SessionError::Local(Failure::Protocol)
        ));
        let ((), ()) = tokio::join!(session.close(), async {
            assert_eq!(
                read_json(&mut peer).await,
                json!({"type":"cancel","reason":"protocol"})
            );
            assert_closed(&mut peer).await;
        });
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn blocked_close() {
    for stage in [Stage::Write, Stage::Flush, Stage::Shutdown] {
        let (pause, mut reached, _release) = gate();
        let (item, drops) = sink(0, None, VecDeque::from([(stage, pause)]));
        let writer = FrameWriter::new(item.sink);
        let start = tokio::time::Instant::now();
        timeout(Duration::from_secs(2), writer.end(Some(CancelReason::User)))
            .await
            .unwrap();
        reached.try_recv().unwrap();
        assert!(start.elapsed() >= Duration::from_secs(1));
        assert_eq!(drops.lock().unwrap().discarded, 1);
    }
}
