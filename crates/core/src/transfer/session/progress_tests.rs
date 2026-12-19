use super::*;
use crate::transfer::ItemKind;
use crate::transfer::single_tests::{assert_pending, data_body};
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufWriter, duplex};
use tokio::time::advance;
use uuid::Uuid;

fn progress(bytes: u64) -> (Progress, Arc<Mutex<Vec<u128>>>) {
    let id = Uuid::new_v4();
    let reports = Arc::new(Mutex::new(Vec::new()));
    let emit = {
        let reports = reports.clone();
        Arc::new(move |event| {
            let TransferEvent::Progress {
                transfer_id,
                transferred_bytes,
                total_bytes,
            } = event
            else {
                panic!("预期进度事件，收到 {event:?}");
            };
            assert_eq!(transfer_id, id);
            assert_eq!(total_bytes, u128::from(bytes));
            reports.lock().unwrap().push(transferred_bytes);
        })
    };
    (Progress::new(id, [bytes], emit), reports)
}

async fn send(fail: bool) {
    let (reverse, _hold) = duplex(16);
    let (tx, mut wire) = duplex(16);
    let mut session = DataSession::new(
        FrameReader::default(),
        reverse,
        BufWriter::with_capacity(32, tx),
    );
    let (progress, reports) = progress(16);
    session.progress = Some(progress);
    let payload = b"0123456789abcdef";
    let item = OutgoingItem {
        kind: ItemKind::Text,
        size: 16,
        source: Box::new(&payload[..]),
    };
    let work = session.send_body(ItemSource::new(0, item));
    tokio::pin!(work);
    assert_pending(&mut work).await;
    advance(Duration::from_millis(250)).await;
    assert!(reports.lock().unwrap().is_empty());

    if fail {
        drop(wire);
        assert!(matches!(
            work.await,
            Err(SessionError::Local(Failure::Io(_)))
        ));
        assert!(reports.lock().unwrap().is_empty());
    } else {
        let mut frame = [0; 25];
        let (result, read) = tokio::join!(work, wire.read_exact(&mut frame));
        result.unwrap();
        assert_eq!(read.unwrap(), 25);
        assert_eq!(&frame[..4], &21u32.to_be_bytes());
        assert_eq!(&frame[4..], data_body(0, payload));
        assert_eq!(*reports.lock().unwrap(), [16]);
    }
}

async fn receive(fail: bool) {
    let (rx, mut wire) = duplex(32);
    let mut session = DataSession::new(FrameReader::default(), rx, tokio::io::sink());
    let (progress, reports) = progress(3);
    session.progress = Some(progress);
    wire.write_u32(8).await.unwrap();
    wire.write_all(&data_body(0, b"abc")).await.unwrap();
    let (writer, mut drain) = duplex(2);
    let item = IncomingItem {
        index: 0,
        sink: Box::new(writer),
    };
    let work = session.receive_body(ItemSink::new(item, 3));
    tokio::pin!(work);
    assert_pending(&mut work).await;
    advance(Duration::from_millis(250)).await;
    assert!(reports.lock().unwrap().is_empty());

    if fail {
        drop(drain);
        assert!(matches!(
            work.await,
            Err(SessionError::Local(Failure::Storage(_)))
        ));
        assert!(reports.lock().unwrap().is_empty());
    } else {
        let mut output = [0; 3];
        let (result, read) = tokio::join!(work, drain.read_exact(&mut output));
        result.unwrap();
        assert_eq!(read.unwrap(), 3);
        assert_eq!(&output, b"abc");
        assert_eq!(*reports.lock().unwrap(), [3]);
    }
}

#[tokio::test(start_paused = true)]
async fn commit_points() {
    send(true).await;
    receive(true).await;
    tokio::join!(send(false), receive(false));
}
