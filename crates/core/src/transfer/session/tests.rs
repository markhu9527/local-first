use super::FrameWriter;
use crate::transfer::frame::{PendingFrame, WireError};
use crate::transfer::protocol::Control;
use crate::transfer::request_tests::packet;
use crate::transfer::single_tests::assert_pending;
use serde_json::json;
use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, BufWriter, duplex};
use tokio::time::{Instant, advance, sleep, timeout};

const fn s(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

#[test]
fn timing_wire() {
    for original in [
        json!({"type":"ping"}),
        json!({"type":"reject","reason":"timeout"}),
    ] {
        let mut extended = original.clone();
        extended["future"] = json!(1);
        let frame = packet(&extended);
        let decoded = Control::decode(&frame[4..]).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), original);
    }
    let bad = packet(&json!({"type":"reject","reason":{"timeout":null}}));
    assert!(matches!(
        Control::decode(&bad[4..]),
        Err(WireError::Protocol)
    ));
}

struct StalledShutdown<W>(W, Arc<AtomicUsize>);

impl<W: AsyncWrite + Unpin> AsyncWrite for StalledShutdown<W> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Pending
    }
}

impl<W> Drop for StalledShutdown<W> {
    fn drop(&mut self) {
        self.1.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test(start_paused = true)]
async fn stalled_write_and_shutdown_release_the_stream() {
    let (tx, mut peer) = duplex(1);
    let drops = Arc::new(AtomicUsize::new(0));
    let mut buffered = BufWriter::with_capacity(128, StalledShutdown(tx, drops.clone()));
    buffered.write_all(b"x").await.unwrap();
    let mut writer = FrameWriter::new(buffered);
    let start = Instant::now();
    writer.begin(PendingFrame::data(7, b"abc").unwrap());
    let error = timeout(s(16), writer.flush_with_timeout())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::TimedOut);
    writer.end(None).await;
    assert_eq!((start.elapsed(), drops.load(Ordering::SeqCst)), (s(15), 1));
    let mut wire = Vec::new();
    peer.read_to_end(&mut wire).await.unwrap();
    assert_eq!(wire, b"x");

    let (tx, mut peer) = duplex(1);
    let drops = Arc::new(AtomicUsize::new(0));
    let writer = FrameWriter::new(StalledShutdown(tx, drops.clone()));
    let start = Instant::now();
    let ((), wire) = tokio::join!(writer.end(Some(super::CancelReason::User)), async {
        sleep(Duration::from_millis(900)).await;
        let mut wire = Vec::new();
        peer.read_to_end(&mut wire).await.unwrap();
        wire
    });
    assert_eq!((start.elapsed(), drops.load(Ordering::SeqCst)), (s(1), 1));
    assert_eq!(
        wire,
        b"\0\0\0\x22\0{\"type\":\"cancel\",\"reason\":\"user\"}"
    );
}

#[tokio::test(start_paused = true)]
async fn close_uses_remaining_frame_budget() {
    let (tx, mut peer) = duplex(1);
    let drops = Arc::new(AtomicUsize::new(0));
    let mut writer = FrameWriter::new(StalledShutdown(tx, drops.clone()));
    let start = Instant::now();
    writer.begin(PendingFrame::data(7, b"abc").unwrap());
    assert_pending(writer.flush_frame()).await;
    advance(Duration::from_millis(14_500)).await;
    writer.end(Some(super::CancelReason::User)).await;
    assert_eq!((start.elapsed(), drops.load(Ordering::SeqCst)), (s(15), 1));
    let mut wire = Vec::new();
    peer.read_to_end(&mut wire).await.unwrap();
    assert_eq!(wire, b"\0");
}

#[test]
fn independent_deadlines() {
    use super::timing::{Expiry::*, Phase::*, Timing};

    let t = Instant::now() + s(100);
    let mut clock = Timing::new(t);
    assert_eq!(clock.ping_at(), t + s(5));
    assert_eq!(clock.deadline(First(t), None), (t + s(10), NoOffer));
    clock.tx = t + s(4);
    assert_eq!(clock.ping_at(), t + s(9));
    assert_eq!(clock.deadline(Active, None), (t + s(15), Io));
    clock.rx = t + s(12);
    assert_eq!(clock.deadline(Active, Some(t + s(6))), (t + s(21), Io));
    assert_eq!(clock.deadline(Offering, None), (t + s(27), Io));
    assert_eq!(clock.deadline(Local(t - s(40)), None), (t + s(20), Reject));
    assert_eq!(clock.deadline(Remote(t - s(45)), None), (t + s(20), GiveUp));
    assert_eq!(clock.deadline(Local(t - s(33)), None), (t + s(27), Io));
    assert_eq!(clock.deadline(Remote(t - s(38)), None), (t + s(27), Io));
}
