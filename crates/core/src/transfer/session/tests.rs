use super::FrameWriter;
use crate::transfer::frame::PendingFrame;
use serde_json::json;
use std::io::ErrorKind;
use std::time::Duration;
use tokio::io::{AsyncReadExt, duplex};
use tokio::time::timeout;

#[tokio::test(start_paused = true)]
async fn stalled_write_releases_the_stream() {
    let limit = Duration::from_secs(16);
    let (tx, mut peer) = duplex(1);
    let mut writer = FrameWriter::new(tx);
    let frame = PendingFrame::control(&json!({"type":"cancel","reason":"protocol"})).unwrap();
    writer.begin(frame);
    let error = timeout(limit, writer.flush_with_timeout())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);

    writer.end(None).await;
    let mut received = Vec::new();
    peer.read_to_end(&mut received).await.unwrap();
    assert_eq!(received, b"\0");
}
