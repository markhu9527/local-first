use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};

use tokio::io::AsyncWrite;
use tokio::task::JoinSet;
use uuid::Uuid;

const MAX_NAME_BYTES: usize = 255;

pub(super) type Cleanups = Arc<Mutex<JoinSet<()>>>;
pub(super) type FirstPath = Arc<OnceLock<PathBuf>>;

pub(super) struct DownloadSink {
    file: Option<tokio::fs::File>,
    temp: Option<tempfile::TempPath>,
    dir: PathBuf,
    name: String,
    size: u64,
    written: u64,
    published: bool,
    failed: bool,
    cleanups: Cleanups,
    first_path: Option<FirstPath>,
}

impl DownloadSink {
    pub(super) fn create(
        dir: &Path,
        id: Uuid,
        index: u32,
        name: &str,
        size: u64,
        cleanups: Cleanups,
    ) -> io::Result<Self> {
        let named = tempfile::Builder::new()
            .prefix(&format!(".{id}-{index}-"))
            .suffix(".lfpart")
            .tempfile_in(dir)?;
        let (file, temp) = named.into_parts();
        Ok(Self {
            file: Some(tokio::fs::File::from_std(file)),
            temp: Some(temp),
            dir: dir.to_path_buf(),
            name: name.to_owned(),
            size,
            written: 0,
            published: false,
            failed: false,
            cleanups,
            first_path: None,
        })
    }

    pub(super) fn track_first(&mut self, path: FirstPath) {
        self.first_path = Some(path);
    }

    fn fail(&mut self, error: io::Error) -> io::Error {
        self.failed = true;
        self.discard();
        error
    }

    fn discard(&mut self) {
        if self.published {
            return;
        }
        if let Some(file) = self.file.take() {
            match file.try_into_std() {
                Ok(file) => drop(file),
                Err(file) => {
                    let temp = self.temp.take();
                    let mut tasks = self.cleanups.lock().expect("清理集合锁已损坏");
                    while tasks.try_join_next().is_some() {}
                    tasks.spawn(async move {
                        drop(file.into_std().await);
                        drop(temp);
                    });
                    return;
                }
            }
        }
        self.temp.take();
    }
}

impl AsyncWrite for DownloadSink {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.failed || self.published {
            return Poll::Ready(Err(io::Error::other("落地端已关闭")));
        }
        if self.written.saturating_add(buf.len() as u64) > self.size {
            return Poll::Ready(Err(
                self.fail(io::Error::new(ErrorKind::InvalidInput, "写入超过声明长度"))
            ));
        }
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("落地端已关闭"))?;
        match Pin::new(file).poll_write(cx, buf) {
            Poll::Ready(Ok(n)) => {
                self.written += n as u64;
                Poll::Ready(Ok(n))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(self.fail(error))),
            Poll::Pending => Poll::Pending,
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.failed {
            return Poll::Ready(Err(io::Error::other("落地端已失败")));
        }
        if self.published {
            return Poll::Ready(Ok(()));
        }
        let Some(file) = self.file.as_mut() else {
            return Poll::Ready(Err(io::Error::other("落地端已关闭")));
        };
        match Pin::new(file).poll_flush(cx) {
            Poll::Ready(Err(error)) => Poll::Ready(Err(self.fail(error))),
            other => other,
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.published {
            return Poll::Ready(Ok(()));
        }
        if self.failed {
            return Poll::Ready(Err(io::Error::other("落地端已失败")));
        }
        match self.as_mut().poll_flush(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(error)) => return Poll::Ready(Err(error)),
            Poll::Ready(Ok(())) => {}
        }
        if self.written != self.size {
            return Poll::Ready(Err(
                self.fail(io::Error::new(ErrorKind::UnexpectedEof, "写入长度不足"))
            ));
        }
        let Some(file) = self.file.take() else {
            return Poll::Ready(Err(self.fail(io::Error::other("落地端已关闭"))));
        };
        let std_file = match file.try_into_std() {
            Ok(file) => file,
            Err(file) => {
                self.file = Some(file);
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
        };
        drop(std_file);
        let Some(temp) = self.temp.take() else {
            return Poll::Ready(Err(self.fail(io::Error::other("临时文件已释放"))));
        };
        match publish(temp, &self.dir, &self.name) {
            Ok(dst) => {
                if let Some(first) = &self.first_path {
                    let _ = first.set(dst);
                }
                self.published = true;
                Poll::Ready(Ok(()))
            }
            Err(error) => Poll::Ready(Err(self.fail(error))),
        }
    }
}

impl Drop for DownloadSink {
    fn drop(&mut self) {
        self.discard();
    }
}

pub(super) fn candidate(name: &str, n: u32) -> String {
    let mut cleaned = sanitize(name);
    if reserved(&cleaned) {
        cleaned.insert(0, '_');
    }
    fit(&cleaned, n)
}

fn sanitize(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|ch| match ch {
            '<' | '>' | '"' | '|' | '?' | '*' => '_',
            _ => ch,
        })
        .collect();
    let trimmed = replaced.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        "_".into()
    } else {
        trimmed.to_owned()
    }
}

fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(
            upper.as_bytes(),
            [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
        )
}

fn split_name(name: &str) -> (&str, &str) {
    if let Some(rest) = name.strip_prefix('.')
        && !rest.contains('.')
    {
        return (name, "");
    }
    match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index..]),
        _ => (name, ""),
    }
}

fn fit(name: &str, n: u32) -> String {
    let suffix = if n == 0 {
        String::new()
    } else {
        format!(" ({n})")
    };
    let (stem, ext) = split_name(name);
    let budget = MAX_NAME_BYTES.saturating_sub(suffix.len());
    let mut stem = stem.to_owned();
    let mut ext = ext.to_owned();
    while stem.len() + ext.len() > budget {
        if stem.chars().count() > 1 {
            stem.pop();
            continue;
        }
        if ext.len() > 1 {
            ext.pop();
            while !ext.is_char_boundary(ext.len()) {
                ext.pop();
            }
            continue;
        }
        break;
    }
    if stem.is_empty() {
        stem.push('_');
    }
    format!("{stem}{suffix}{ext}")
}

fn publish(temp: tempfile::TempPath, dir: &Path, name: &str) -> io::Result<PathBuf> {
    let mut n = 0u32;
    loop {
        let dst = dir.join(candidate(name, n));
        match std::fs::File::create_new(&dst) {
            Ok(placeholder) => {
                drop(placeholder);
                return match temp.persist(&dst) {
                    Ok(()) => Ok(dst),
                    Err(error) => {
                        let _ = std::fs::remove_file(&dst);
                        Err(error.error)
                    }
                };
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                n = n.checked_add(1).ok_or_else(|| {
                    io::Error::new(ErrorKind::AlreadyExists, "无法分配不冲突的文件名")
                })?;
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Cleanups, DownloadSink, candidate};
    use std::path::{Path, PathBuf};
    use std::sync::Barrier;
    use std::time::{Duration, Instant};
    use tokio::io::AsyncWriteExt;
    use uuid::Uuid;

    fn only_part(dir: &Path) -> PathBuf {
        let parts: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("lfpart"))
            .collect();
        assert_eq!(parts.len(), 1);
        parts.into_iter().next().unwrap()
    }

    async fn wait_cleanups(cleanups: &Cleanups) {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            {
                let mut tasks = cleanups.lock().expect("清理集合锁已损坏");
                while tasks.try_join_next().is_some() {}
                if tasks.is_empty() {
                    return;
                }
            }
            assert!(Instant::now() < deadline, "清理任务未在 2 秒内结束");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[test]
    fn windows_names() {
        assert_eq!(candidate("a<>\"|?*.txt. ", 0), "a______.txt");
        assert_eq!(candidate("... ", 0), "_");
        for n in ["CON", "nul.txt", "COM1.a.b", "lPt9", "AUX", "prn.log"] {
            assert_eq!(candidate(n, 0), format!("_{n}"));
        }
        assert_eq!(candidate("COM10.txt", 0), "COM10.txt");
        assert_eq!(candidate("a.tar.gz", 2), "a.tar (2).gz");
        assert_eq!(candidate(".env", 1), ".env (1)");
        assert!(candidate(&"中".repeat(85), 1).len() <= 255);
    }

    #[tokio::test]
    async fn publishes_on_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let mut sink =
            DownloadSink::create(dir.path(), id, 0, "样本.bin", 3, Cleanups::default()).unwrap();
        let part = only_part(dir.path());
        let dst = dir.path().join("样本.bin");
        sink.write_all(b"abc").await.unwrap();
        sink.flush().await.unwrap();
        assert!(part.to_string_lossy().contains(&id.to_string()));
        assert_eq!(part.extension().unwrap(), "lfpart");
        assert!(!dst.exists());
        sink.shutdown().await.unwrap();
        sink.shutdown().await.unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"abc");
        assert!(!part.exists());
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            assert!(
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(&dst)
                    .is_ok()
            );
        }
    }

    #[tokio::test]
    async fn short_or_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let mut sink =
            DownloadSink::create(dir.path(), id, 0, "样本.bin", 3, Cleanups::default()).unwrap();
        sink.write_all(b"abc").await.unwrap();
        sink.flush().await.unwrap();
        sink.shutdown().await.unwrap();
        let dst = dir.path().join("样本.bin");

        let short_id = Uuid::new_v4();
        let mut short =
            DownloadSink::create(dir.path(), short_id, 0, "短.bin", 2, Cleanups::default())
                .unwrap();
        let short_part = only_part(dir.path());
        let short_dst = dir.path().join("短.bin");
        short.write_all(b"x").await.unwrap();
        assert!(short.shutdown().await.is_err());
        drop(short);
        assert!(!short_part.exists() && !short_dst.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"abc");
    }

    #[tokio::test]
    async fn zero_and_abort() {
        let dir = tempfile::tempdir().unwrap();
        let mut empty = DownloadSink::create(
            dir.path(),
            Uuid::new_v4(),
            0,
            "空.txt",
            0,
            Cleanups::default(),
        )
        .unwrap();
        empty.shutdown().await.unwrap();
        let dst = dir.path().join("空.txt");
        assert_eq!(std::fs::metadata(&dst).unwrap().len(), 0);

        let cleanups = Cleanups::default();
        let mut other =
            DownloadSink::create(dir.path(), Uuid::new_v4(), 1, "半.txt", 4, cleanups.clone())
                .unwrap();
        let part = only_part(dir.path());
        let other_dst = dir.path().join("半.txt");
        other.write_all(b"abcd").await.unwrap();
        drop(other);
        wait_cleanups(&cleanups).await;
        assert!(!part.exists() && !other_dst.exists());
    }

    #[tokio::test]
    async fn publish_failure() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = DownloadSink::create(
            dir.path(),
            Uuid::new_v4(),
            0,
            "丢.txt",
            0,
            Cleanups::default(),
        )
        .unwrap();
        let part = only_part(dir.path());
        std::fs::remove_file(&part).unwrap();
        assert!(sink.shutdown().await.is_err());
        assert!(sink.shutdown().await.is_err());
        assert!(!dir.path().join("丢.txt").exists());
    }

    #[test]
    fn concurrent_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a_.txt"), b"old").unwrap();
        let barrier = Barrier::new(2);
        let path = dir.path().to_path_buf();
        std::thread::scope(|scope| {
            for (name, content) in [("a?.txt", b"1".as_slice()), ("a*.txt", b"2".as_slice())] {
                let path = path.clone();
                let barrier = &barrier;
                scope.spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap();
                    rt.block_on(async {
                        let mut sink = DownloadSink::create(
                            &path,
                            Uuid::new_v4(),
                            0,
                            name,
                            1,
                            Cleanups::default(),
                        )
                        .unwrap();
                        sink.write_all(content).await.unwrap();
                        barrier.wait();
                        sink.shutdown().await.unwrap();
                    });
                });
            }
        });
        let mut contents = [
            std::fs::read(dir.path().join("a_ (1).txt")).unwrap(),
            std::fs::read(dir.path().join("a_ (2).txt")).unwrap(),
        ];
        contents.sort();
        assert_eq!(std::fs::read(dir.path().join("a_.txt")).unwrap(), b"old");
        assert_eq!(contents, [b"1".to_vec(), b"2".to_vec()]);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
    }
}
