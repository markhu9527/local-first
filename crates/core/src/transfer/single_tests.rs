use super::item::{ItemSink, ItemSource};
use super::{Failure, IncomingItem, ItemKind, OutgoingItem};
use std::collections::VecDeque;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::oneshot;

mod item;

// 测试先等到 I/O 确实挂起，再由对端放行。
struct Gate {
    reached: Option<oneshot::Sender<()>>,
    release: oneshot::Receiver<()>,
}

fn gate() -> (Gate, oneshot::Receiver<()>, oneshot::Sender<()>) {
    let (notify, reached) = oneshot::channel();
    let (release, wait) = oneshot::channel();
    (
        Gate {
            reached: Some(notify),
            release: wait,
        },
        reached,
        release,
    )
}

impl Gate {
    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        if let Some(notify) = self.reached.take() {
            notify.send(()).unwrap();
        }
        ready!(Pin::new(&mut self.release).poll(cx)).unwrap();
        Poll::Ready(())
    }
}

#[derive(Default)]
struct Reads {
    polls: AtomicUsize,
    bytes: AtomicUsize,
}

struct Source<R> {
    input: R,
    counts: Arc<Reads>,
    gate: Option<Gate>,
}

impl<R: io::Read + Unpin> AsyncRead for Source<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.counts.polls.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &mut self.gate {
            ready!(gate.poll(cx));
            self.gate = None;
        }
        let n = self
            .input
            .read(buf.initialize_unfilled_to(buf.remaining().min(7)))?;
        self.counts.bytes.fetch_add(n, Ordering::SeqCst);
        buf.advance(n);
        Poll::Ready(Ok(()))
    }
}

fn source(
    input: impl io::Read + Unpin + Send + 'static,
    size: u64,
    gate: Option<Gate>,
) -> (OutgoingItem, Arc<Reads>) {
    let counts = Arc::new(Reads::default());
    let source = Box::new(Source {
        input,
        counts: counts.clone(),
        gate,
    });
    (
        OutgoingItem {
            kind: ItemKind::Text,
            size,
            source,
        },
        counts,
    )
}

#[derive(Default)]
struct Writes {
    written: usize,
    published: Vec<u8>,
    discarded: usize,
    ends: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Write,
    Flush,
    Shutdown,
}

struct Sink {
    counts: Arc<Mutex<Writes>>,
    staged: Vec<u8>,
    finished: bool,
    fail: Option<Stage>,
    gates: VecDeque<(Stage, Gate)>,
}

fn sink(
    index: u32,
    fail: Option<Stage>,
    gates: VecDeque<(Stage, Gate)>,
) -> (IncomingItem, Arc<Mutex<Writes>>) {
    let counts = Arc::new(Mutex::new(Writes::default()));
    let sink = Box::new(Sink {
        counts: counts.clone(),
        staged: Vec::new(),
        finished: false,
        fail,
        gates,
    });
    (IncomingItem { index, sink }, counts)
}

impl Sink {
    fn check(&mut self, stage: Stage, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some((at, gate)) = self.gates.front_mut()
            && *at == stage
        {
            ready!(gate.poll(cx));
            self.gates.pop_front();
        }
        if self.fail == Some(stage) {
            return Poll::Ready(Err(io::Error::other(format!("{stage:?}"))));
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Sink {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if !self.staged.is_empty() {
            ready!(self.check(Stage::Write, cx))?;
        }
        let n = buf.len().min(2);
        self.staged.extend_from_slice(&buf[..n]);
        self.counts.lock().unwrap().written += n;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.check(Stage::Flush, cx))?;
        self.counts.lock().unwrap().ends.push("flush");
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.check(Stage::Shutdown, cx))?;
        self.finished = true;
        let bytes = std::mem::take(&mut self.staged);
        let mut counts = self.counts.lock().unwrap();
        counts.ends.push("shutdown");
        counts.published = bytes;
        Poll::Ready(Ok(()))
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        if !self.finished {
            self.counts.lock().unwrap().discarded += 1;
        }
    }
}

fn data_body(index: u32, payload: &[u8]) -> Vec<u8> {
    [&[1][..], &index.to_be_bytes(), payload].concat()
}
