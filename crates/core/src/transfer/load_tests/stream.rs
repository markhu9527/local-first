use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::oneshot;

pub(super) const BLOCK: u64 = 65_536;

fn byte_at(offset: u64) -> u8 {
    ((offset as u32).wrapping_mul(0x9e37_79b9) >> 24) as u8
}

pub(super) struct Generator {
    bytes: u64,
    offset: u64,
}

impl Generator {
    pub(super) fn new(bytes: u64) -> Self {
        Self { bytes, offset: 0 }
    }
}

impl AsyncRead for Generator {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let n = (self.bytes - self.offset)
            .min(buf.remaining() as u64)
            .min(BLOCK) as usize;
        let out = buf.initialize_unfilled_to(n);
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = byte_at(self.offset + i as u64);
        }
        buf.advance(n);
        self.offset += n as u64;
        Poll::Ready(Ok(()))
    }
}

pub(super) struct Verifier {
    bytes: u64,
    offset: u64,
    writes: u64,
    done: Option<oneshot::Sender<(u64, u64)>>,
}

impl Verifier {
    pub(super) fn new(bytes: u64) -> (Self, oneshot::Receiver<(u64, u64)>) {
        let (done, rx) = oneshot::channel();
        (
            Self {
                bytes,
                offset: 0,
                writes: 0,
                done: Some(done),
            },
            rx,
        )
    }
}

impl AsyncWrite for Verifier {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let n = (self.bytes - self.offset).min(buf.len() as u64) as usize;
        let wrong = buf[..n]
            .iter()
            .enumerate()
            .position(|(i, &byte)| byte != byte_at(self.offset + i as u64));
        if let Some(i) = wrong.or((n < buf.len()).then_some(n)) {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("字节 {} 不符合样本", self.offset + i as u64),
            )));
        }
        if n != 0 {
            self.offset += n as u64;
            self.writes += 1;
        }
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.offset != self.bytes {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("已校验 {} 字节，预期 {}", self.offset, self.bytes),
            )));
        }
        if let Some(done) = self.done.take() {
            let _ = done.send((self.offset, self.writes));
        }
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn stream_faults() {
    use std::io::ErrorKind::{InvalidData, UnexpectedEof};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut source = Generator::new(65_539);
    let (mut sink, done) = Verifier::new(65_539);
    let mut buf = [0; 7];
    let mut head = [0; 4];
    let mut tail = [0; 4];
    let mut offset = 0;
    loop {
        let n = source.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        for (i, &byte) in buf[..n].iter().enumerate() {
            let index = offset + i;
            if index < head.len() {
                head[index] = byte;
            }
            if index >= 65_535 {
                tail[index - 65_535] = byte;
            }
        }
        offset += n;
        let cut = n.min(3);
        sink.write_all(&buf[..cut]).await.unwrap();
        sink.write_all(&buf[cut..n]).await.unwrap();
    }
    assert_eq!(head, [0, 158, 60, 218]);
    assert_eq!(tail, [219, 121, 23, 182]);
    assert_eq!(source.read(&mut buf).await.unwrap(), 0);
    sink.shutdown().await.unwrap();
    assert_eq!(done.await.unwrap().0, 65_539);

    let (mut sink, done) = Verifier::new(4);
    assert_eq!(
        sink.write_all(&[0, 158, 61, 218]).await.unwrap_err().kind(),
        InvalidData
    );
    drop(sink);
    assert!(done.await.is_err());

    let (mut sink, done) = Verifier::new(3);
    assert_eq!(sink.write_all(&head).await.unwrap_err().kind(), InvalidData);
    drop(sink);
    assert!(done.await.is_err());

    let mut block = vec![0; 65_536];
    Generator::new(65_536).read_exact(&mut block).await.unwrap();
    let (mut sink, done) = Verifier::new(131_072);
    sink.write_all(&block).await.unwrap();
    assert_eq!(
        sink.write_all(&block).await.unwrap_err().kind(),
        InvalidData
    );
    drop(sink);
    assert!(done.await.is_err());

    let (mut sink, done) = Verifier::new(5);
    sink.write_all(&head).await.unwrap();
    assert_eq!(sink.shutdown().await.unwrap_err().kind(), UnexpectedEof);
    drop(sink);
    assert!(done.await.is_err());
}
