use super::*;
use crate::identity::Platform;
use crate::transfer::frame::PendingFrame;
use crate::transfer::protocol::{Accepted, Control};
use crate::transfer::service::select_sources;
use crate::transfer::session::SessionError;
use crate::transfer::{Item, Offer};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::ReadBuf;
use tokio::sync::oneshot;
use tokio::time::timeout;

struct Paused<R>(R, Option<oneshot::Receiver<()>>);

impl<R: AsyncRead + Unpin> AsyncRead for Paused<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(start) = &mut self.1 {
            ready!(Pin::new(start).poll(cx)).unwrap();
            self.1 = None;
        }
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

// 只记录真正写入底层流的前缀。第一次短写挂起时通知对端放行。
struct Probe<'a, W> {
    tx: W,
    wire: &'a mut Vec<u8>,
    blocked: Option<oneshot::Sender<()>>,
}

impl<W: AsyncWrite + Unpin> AsyncWrite for Probe<'_, W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.tx).poll_write(cx, buf);
        match &result {
            Poll::Pending => {
                if let Some(notify) = self.blocked.take() {
                    notify.send(()).unwrap();
                }
            }
            Poll::Ready(Ok(n)) => self.wire.extend_from_slice(&buf[..*n]),
            _ => {}
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tx).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tx).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn blocked_receipts() {
    within_limit(async {
        let (sock, mut peer) = duplex(16);
        let (rx, tx) = split(sock);
        let mut session = DataSession::new(FrameReader::default(), rx, tx);
        let indices: Vec<_> = (0..128).collect();
        let (targets, records) = sinks(&indices, None);
        let receiving = session.receive_items(targets.into_iter().map(|item| (item, 33)).collect());
        tokio::pin!(receiving);
        tokio::select! {
            result = &mut receiving => panic!("回执仍然受阻: {result:?}"),
            () = async {
                for &index in &indices {
                    write_bytes(&mut peer, &data(index, &[index as u8; 33])).await;
                }
            } => {}
        }
        // 让接收方消费缓冲中最后几个字节，尚未读取任何回执。
        assert_pending(&mut receiving).await;
        assert_eq!(records.len(), 128);
        for (&index, record) in &records {
            let writes = record.lock().unwrap();
            assert_eq!(writes.ends, ["flush", "shutdown"]);
            assert_eq!(writes.published, [index as u8; 33]);
        }
        let (result, ()) = tokio::join!(receiving, receipts(&mut peer, &indices));
        result.unwrap();
    })
    .await;
}

#[tokio::test]
async fn abort_partial_receipt() {
    within_limit(async {
        // 发送方收到未选序号的回执，也不能等待对端读走取消帧。
        let (sock, mut peer) = duplex(16);
        let (rx, tx) = split(sock);
        let mut session = DataSession::new(FrameReader::default(), rx, tx);
        let (item, _) = source(io::empty(), 0, None);
        let invalid = packet(&receipt(1));
        let (result, ()) = tokio::join!(
            session.send_items(vec![(3, item)]),
            write_bytes(&mut peer, &invalid)
        );
        assert!(matches!(
            result,
            Err(SessionError::Local(Failure::Protocol))
        ));
        session.close().await;
        let mut prefix = Vec::new();
        peer.read_to_end(&mut prefix).await.unwrap();
        assert_eq!(prefix.len(), 16);

        // 帧边界可以尝试取消。取消帧自身写满时也不能在关闭阶段等待读端。
        let (sock, mut peer) = duplex(16);
        let (rx, tx) = split(sock);
        let mut session = DataSession::new(FrameReader::default(), rx, tx);
        let (targets, records) = sinks(&PARTIAL, None);
        write_bytes(&mut peer, &data(1, b"!")).await;
        let items = targets.into_iter().zip([3, 65_539, 0, 4]).collect();
        assert!(matches!(
            session.receive_items(items).await,
            Err(SessionError::Local(Failure::Protocol))
        ));
        assert_eq!(check_outputs(&records, &[], &PARTIAL), 0);
        session.close().await;
        let mut prefix = Vec::new();
        peer.read_to_end(&mut prefix).await.unwrap();
        assert_eq!(prefix.len(), 16);
        assert_eq!(
            &prefix[..5],
            &packet(&json!({"type":"cancel","reason":"protocol"}))[..5]
        );

        let (sock, mut peer) = duplex(16);
        let (rx, tx) = split(sock);
        let (notify, blocked) = oneshot::channel();
        let mut wire = Vec::new();
        let writer = Probe {
            tx,
            wire: &mut wire,
            blocked: Some(notify),
        };
        let mut session = DataSession::new(FrameReader::default(), rx, writer);
        let (targets, records) = sinks(&PARTIAL, None);
        let items = targets.into_iter().zip([3, 65_539, 0, 4]).collect();
        let (result, ()) = tokio::join!(session.receive_items(items), async {
            write_bytes(&mut peer, &data(0, &input(0))).await;
            blocked.await.unwrap();
            write_bytes(&mut peer, &data(2, b"a")).await;
            write_bytes(&mut peer, &data(4, b"b")).await;
        });
        assert!(matches!(
            result,
            Err(SessionError::Local(Failure::Protocol))
        ));
        assert_eq!(check_outputs(&records, &[0], &[2, 3, 4]), 4);
        session.close().await;
        let mut observed = Vec::new();
        peer.read_to_end(&mut observed).await.unwrap();
        assert_eq!(observed.len(), 16);
        assert_eq!(&observed[..5], &packet(&receipt(0))[..5]);
        assert_eq!(wire, observed);
    })
    .await;
}

async fn roundtrip(message: Control) -> Control {
    let mut wire = Vec::new();
    PendingFrame::control(&message)
        .unwrap()
        .write_to(&mut wire)
        .await
        .unwrap();
    let body_len = u32::from_be_bytes(wire[..4].try_into().unwrap()) as usize;
    assert_eq!(body_len, wire.len() - 4);
    assert!(body_len <= 1_048_576);
    let body = FrameReader::default()
        .read(&mut wire.as_slice())
        .await
        .unwrap();
    let decoded = Control::decode(&body).unwrap();
    assert_eq!(decoded, message);
    decoded
}

#[tokio::test]
async fn large_duplex() {
    timeout(Duration::from_secs(30), async {
        const LAST: u32 = 25_999;
        let indices: Vec<_> = (0..=LAST).collect();
        let offer = Offer {
            transfer_id: Uuid::new_v4(),
            sender_name: "甲".into(),
            sender_platform: Platform::Linux,
            items: indices
                .iter()
                .map(|&index| Item {
                    index,
                    kind: ItemKind::Text,
                    size: if index == LAST { 65_539 } else { 0 },
                })
                .collect(),
        };
        let Control::Offer(offer) = roundtrip(Control::Offer(offer)).await else {
            unreachable!()
        };
        offer.validate().unwrap();
        let items = indices
            .iter()
            .rev()
            .map(|&index| Accepted { index, offset: 0 })
            .collect();
        let Control::Accept { items } = roundtrip(Control::Accept { items }).await else {
            unreachable!()
        };
        let (sources, reads): (Vec<_>, Vec<_>) = offer
            .items
            .iter()
            .map(|entry| {
                let bytes = if entry.index == LAST {
                    input(2)
                } else {
                    vec![]
                };
                let (item, counts) = source(io::Cursor::new(bytes), entry.size, None);
                (item.source, counts)
            })
            .unzip();
        let (targets, records) = sinks(&indices, None);
        let targets = targets
            .into_iter()
            .zip(offer.items.iter().map(|item| item.size))
            .collect();
        let selected = select_sources(offer, sources, items).unwrap();

        let (a, b) = duplex(256);
        let (a_rx, a_tx) = split(a);
        let (b_rx, b_tx) = split(b);
        let (start_a, wait_a) = oneshot::channel();
        let (start_b, wait_b) = oneshot::channel();
        let (notify_a, data_blocked) = oneshot::channel();
        let (notify_b, receipt_blocked) = oneshot::channel();
        let mut data_wire = Vec::new();
        let mut ack_wire = Vec::new();
        let mut sender = DataSession::new(
            FrameReader::default(),
            Paused(a_rx, Some(wait_a)),
            Probe {
                tx: a_tx,
                wire: &mut data_wire,
                blocked: Some(notify_a),
            },
        );
        let mut receiver = DataSession::new(
            FrameReader::default(),
            Paused(b_rx, Some(wait_b)),
            Probe {
                tx: b_tx,
                wire: &mut ack_wire,
                blocked: Some(notify_b),
            },
        );
        let (sent, received, ()) = tokio::join!(
            sender.send_items(selected),
            receiver.receive_items(targets),
            async {
                data_blocked.await.unwrap();
                receipt_blocked.await.unwrap();
                start_a.send(()).unwrap();
                start_b.send(()).unwrap();
            }
        );
        sent.unwrap();
        received.unwrap();
        drop((sender, receiver));
        assert!(
            reads[..LAST as usize]
                .iter()
                .all(|r| r.polls.load(SeqCst) == 0)
        );
        let mut acks = ack_wire.as_slice();
        receipts(&mut acks, &indices).await;
        assert!(acks.is_empty());
        let bytes = input(2);
        assert_eq!(
            data_wire,
            [data(LAST, &bytes[..65_536]), data(LAST, &bytes[65_536..])].concat()
        );
        assert_eq!(records.len(), 26_000);
        for (&index, record) in &records {
            let writes = record.lock().unwrap();
            assert_eq!(writes.ends, ["flush", "shutdown"]);
            if index == LAST {
                assert_eq!(writes.published, bytes);
            } else {
                assert_eq!(writes.written, 0);
            }
        }
    })
    .await
    .unwrap();
}
