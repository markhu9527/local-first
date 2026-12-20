use std::io;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::fs::File;
use tokio::io::{AsyncRead, BufReader, ReadBuf};

/// Bytes fetched from disk per fill. Must stay above Core's 64 KiB read.
pub(crate) const READ_AHEAD: usize = 1024 * 1024;

/// Async file source that starts buffering only on the first read.
pub(crate) struct FileSource {
    file: Option<File>,
    buffered: Option<BufReader<File>>,
}

impl FileSource {
    pub(crate) async fn open(path: &Path) -> io::Result<(Self, u64)> {
        let file = File::open(path).await?;
        let size = file.metadata().await?.len();
        Ok((
            Self {
                file: Some(file),
                buffered: None,
            },
            size,
        ))
    }

    #[cfg(test)]
    pub(crate) fn buffered_bytes(&self) -> usize {
        if self.buffered.is_some() {
            READ_AHEAD
        } else {
            0
        }
    }
}

impl AsyncRead for FileSource {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.buffered.is_none() {
            let file = self.file.take().expect("file source already closed");
            self.buffered = Some(BufReader::with_capacity(READ_AHEAD, file));
        }
        Pin::new(self.buffered.as_mut().expect("read buffer")).poll_read(cx, buf)
    }
}

#[cfg(test)]
mod tests {
    use super::{FileSource, READ_AHEAD};
    use std::io::Write;
    use tokio::io::AsyncReadExt;

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[tokio::test]
    async fn unread_source_holds_no_buffer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wait.bin");
        std::fs::write(&path, pattern(65_539)).unwrap();
        let (source, size) = FileSource::open(&path).await.unwrap();
        assert_eq!(size, 65_539);
        assert_eq!(source.buffered_bytes(), 0);
    }

    #[tokio::test]
    async fn first_read_allocates_bounded_buffer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("read.bin");
        let bytes = pattern(READ_AHEAD + 65_539);
        std::fs::write(&path, &bytes).unwrap();
        let (mut source, size) = FileSource::open(&path).await.unwrap();
        assert_eq!(size, bytes.len() as u64);
        let mut chunk = vec![0u8; 65_536];
        source.read_exact(&mut chunk).await.unwrap();
        assert_eq!(chunk, bytes[..65_536]);
        assert_eq!(source.buffered_bytes(), READ_AHEAD);
        let mut rest = Vec::new();
        source.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, bytes[65_536..]);
        assert_eq!(source.buffered_bytes(), READ_AHEAD);
    }

    #[tokio::test]
    async fn shrink_after_open_fails_the_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("short.bin");
        std::fs::write(&path, pattern(65_539)).unwrap();
        let (mut source, size) = FileSource::open(&path).await.unwrap();
        assert_eq!(size, 65_539);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(16)
            .unwrap();
        let mut buf = vec![0u8; 65_536];
        let error = source.read_exact(&mut buf).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn append_after_open_does_not_change_declared_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("append.bin");
        let original = pattern(65_539);
        std::fs::write(&path, &original).unwrap();
        let (mut source, size) = FileSource::open(&path).await.unwrap();
        assert_eq!(size, 65_539);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&[9, 9, 9])
            .unwrap();
        let mut got = vec![0u8; 65_539];
        source.read_exact(&mut got).await.unwrap();
        assert_eq!(got, original);
    }
}
