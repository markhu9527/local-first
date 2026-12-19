use super::{close, write_frame};
use crate::transfer::frame::PendingFrame;
use serde_json::json;
use std::io::ErrorKind;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter, duplex};
use tokio::time::timeout;

#[tokio::test(start_paused = true)]
async fn stalled_write_and_shutdown_release_the_stream() {
    let limit = Duration::from_secs(16);
    let (mut writer, _peer) = duplex(1);
    let frame = PendingFrame::control(&json!({"type":"cancel","reason":"protocol"})).unwrap();
    let error = timeout(limit, write_frame(&mut writer, frame))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);

    let (writer, mut peer) = duplex(1);
    let mut buffered = BufWriter::new(writer);
    buffered.write_all(b"xy").await.unwrap();
    timeout(limit, close(buffered)).await.unwrap();
    let mut received = Vec::new();
    peer.read_to_end(&mut received).await.unwrap();
    assert_eq!(received, b"x");
}
