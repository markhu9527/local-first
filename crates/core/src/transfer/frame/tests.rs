use super::{FrameReader, PendingFrame, WireError};
use serde_json::json;
use std::io::{Cursor, ErrorKind};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use tokio::time::timeout;

const EMPTY_OBJECT: &[u8] = b"\0\0\0\x03\0{}";

#[tokio::test]
async fn frame_bounds() {
    timeout(Duration::from_secs(5), async {
        let mut bytes = Vec::new();
        let mut frame = PendingFrame::control(&"a".repeat(1_048_573)).unwrap();
        frame.write_to(&mut bytes).await.unwrap();
        assert_eq!(bytes.len(), 1_048_580);
        assert_eq!(&bytes[..5], &[0, 16, 0, 0, 0]);
        let mut reader = FrameReader::default();
        assert_eq!(reader.read(&mut bytes.as_slice()).await.unwrap(), &bytes[4..]);
        assert_eq!(reader.read(&mut b"\0\0\0\x01\x01".as_slice()).await.unwrap(), [1]);
        assert!(matches!(reader.read(&mut tokio::io::empty()).await, Err(WireError::Io(e)) if e.kind() == ErrorKind::UnexpectedEof));

        for len in [0, 1_048_577, u32::MAX] {
            let (mut tx, mut rx) = duplex(4);
            tx.write_all(&len.to_be_bytes()).await.unwrap();
            let result = FrameReader::default().read(&mut rx).await;
            assert!(matches!(result, Err(WireError::Protocol)), "{len}");
        }
        for mut bad in [b"\0\0\0\x01\x02".as_slice(), &EMPTY_OBJECT[..3], &EMPTY_OBJECT[..6]] {
            assert!(matches!(FrameReader::default().read(&mut bad).await, Err(WireError::Protocol)));
        }

        let mut frame = PendingFrame::control(&json!({})).unwrap();
        let mut full = Cursor::new(&mut [][..]);
        assert_eq!(frame.write_to(&mut full).await.unwrap_err().kind(), ErrorKind::WriteZero);
        assert_eq!(PendingFrame::control(&"a".repeat(1_048_574)).err().unwrap().kind(), ErrorKind::InvalidInput);
    }).await.unwrap();
}

#[tokio::test]
async fn resume_frame() {
    timeout(Duration::from_secs(5), async {
        for offset in [2, 6] {
            let (mut tx, mut rx) = duplex(64);
            tx.write_all(&EMPTY_OBJECT[..offset]).await.unwrap();
            let mut reader = FrameReader::default();
            tokio::select! {
                biased;
                _ = reader.read(&mut rx) => panic!("不应交付半帧"),
                _ = std::future::ready(()) => {}
            }
            tx.write_all(&EMPTY_OBJECT[offset..]).await.unwrap();
            tx.write_all(EMPTY_OBJECT).await.unwrap();
            for _ in 0..2 {
                assert_eq!(reader.read(&mut rx).await.unwrap(), b"\0{}");
            }
        }

        let (mut tx, mut rx) = duplex(2);
        let mut frame = PendingFrame::control(&json!({})).unwrap();
        tokio::select! {
            biased;
            _ = frame.write_to(&mut tx) => panic!("容量不足，写入必须挂起"),
            _ = std::future::ready(()) => {}
        }
        let mut actual = Vec::new();
        let (_, read) = tokio::join!(
            async {
                frame.write_to(&mut tx).await.unwrap();
                tx.shutdown().await.unwrap();
            },
            rx.read_to_end(&mut actual)
        );
        read.unwrap();
        assert_eq!(actual, EMPTY_OBJECT);
    })
    .await
    .unwrap();
}
