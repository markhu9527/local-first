use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::task::{Context, Poll};

use local_first_core::transfer::{IncomingItem, Item, ItemKind};
use tokio::io::AsyncWrite;
use tokio::sync::oneshot;

use super::TransferError;
use super::send::MAX_TEXT_BYTES;

/// 仅暂存写入结果。收到 Core 的 Completed 后才能交给本笔接收命令。
pub(super) type TextBody = oneshot::Receiver<Result<String, TransferError>>;

pub(super) fn target(items: &[Item]) -> Result<(IncomingItem, TextBody), TransferError> {
    let [item] = items else {
        return Err(TransferError::InvalidText);
    };
    if !matches!(item.kind, ItemKind::Text) || !(1..=MAX_TEXT_BYTES as u64).contains(&item.size) {
        return Err(TransferError::InvalidText);
    }
    let size = item.size as usize;
    let (sender, body) = oneshot::channel();
    let input = IncomingItem {
        index: item.index,
        sink: Box::new(TextSink::Receiving {
            size,
            bytes: Vec::with_capacity(size),
            sender,
        }),
    };
    Ok((input, body))
}

enum TextSink {
    Receiving {
        size: usize,
        bytes: Vec<u8>,
        sender: oneshot::Sender<Result<String, TransferError>>,
    },
    Closed,
    Failed,
}

impl AsyncWrite for TextSink {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let Self::Receiving { size, bytes, .. } = &mut *self else {
            return Poll::Ready(Err(ErrorKind::BrokenPipe.into()));
        };
        if buf.len() > *size - bytes.len() {
            *self = Self::Failed;
            return Poll::Ready(Err(ErrorKind::InvalidInput.into()));
        }
        bytes.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        match *self {
            Self::Failed => Poll::Ready(Err(ErrorKind::BrokenPipe.into())),
            _ => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        // 取走缓冲与通道。任何失败都不能因再次关闭而变成成功回执。
        match std::mem::replace(&mut *self, Self::Failed) {
            Self::Failed => return Poll::Ready(Err(ErrorKind::BrokenPipe.into())),
            Self::Closed => {}
            Self::Receiving {
                size,
                bytes,
                sender,
            } => {
                if bytes.len() != size {
                    let _ = sender.send(Err(TransferError::TextInterrupted));
                    return Poll::Ready(Err(ErrorKind::UnexpectedEof.into()));
                }
                let Ok(text) = String::from_utf8(bytes) else {
                    let _ = sender.send(Err(TransferError::InvalidText));
                    return Poll::Ready(Err(ErrorKind::InvalidData.into()));
                };
                sender.send(Ok(text)).map_err(|_| ErrorKind::BrokenPipe)?;
            }
        }
        *self = Self::Closed;
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::target;
    use crate::transfer::TransferError;
    use local_first_core::transfer::{Item, ItemKind};
    use serde_json::json;
    use std::io::ErrorKind;
    use tokio::io::AsyncWriteExt;
    use tokio::sync::oneshot::error::TryRecvError;

    fn item(index: u32, size: u64) -> Item {
        Item {
            index,
            size,
            kind: ItemKind::Text,
        }
    }

    #[tokio::test]
    async fn split_utf8() {
        let text = "a".repeat(65_535) + "🙂";
        let (mut input, mut body) = target(&[item(7, 65_539)]).unwrap();
        assert_eq!(input.index, 7);
        let (first, last) = text.as_bytes().split_at(65_536);
        input.sink.write_all(first).await.unwrap();
        assert!(matches!(body.try_recv(), Err(TryRecvError::Empty)));
        input.sink.write_all(last).await.unwrap();
        input.sink.flush().await.unwrap();
        assert!(matches!(body.try_recv(), Err(TryRecvError::Empty)));
        input.sink.shutdown().await.unwrap();
        assert!(body.try_recv().unwrap().unwrap() == text);
        input.sink.shutdown().await.unwrap();
        assert!(input.sink.write_all(b"x").await.is_err());
        assert!(matches!(body.try_recv(), Err(TryRecvError::Closed)));
    }

    #[tokio::test]
    async fn invalid_utf8() {
        for bytes in [&[0xff][..], b"abc\xff", b"abc\xf0\x9f"] {
            let (mut input, mut body) = target(&[item(7, bytes.len() as u64)]).unwrap();
            input.sink.write_all(bytes).await.unwrap();
            input.sink.flush().await.unwrap();
            assert!(matches!(body.try_recv(), Err(TryRecvError::Empty)));
            let error = input.sink.shutdown().await.unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData);
            assert!(error.get_ref().is_none());
            let code = body.try_recv().unwrap().err().unwrap();
            assert_eq!(code, TransferError::InvalidText);
            assert_eq!(json!(code), json!({"code": "invalidText"}));
            assert!(input.sink.shutdown().await.is_err());
        }
    }

    #[tokio::test]
    async fn overrun_disallows_finish_even_after_exact_prefix() {
        for prefix in [&b"a"[..], b"ab"] {
            let (mut input, mut body) = target(&[item(1, 2)]).unwrap();
            input.sink.write_all(prefix).await.unwrap();
            assert!(input.sink.write_all(b"cd").await.is_err());
            assert!(input.sink.shutdown().await.is_err());
            assert!(matches!(body.try_recv(), Err(TryRecvError::Closed)));
        }
    }

    #[tokio::test]
    async fn short_write_never_delivers_a_prefix() {
        let (mut input, mut body) = target(&[item(1, 2)]).unwrap();
        input.sink.write_all(b"a").await.unwrap();
        input.sink.flush().await.unwrap();
        assert_eq!(
            input.sink.shutdown().await.unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
        let code = body.try_recv().unwrap().err().unwrap();
        assert_eq!(code, TransferError::TextInterrupted);
        assert_eq!(json!(code), json!({"code": "textInterrupted"}));
        assert!(input.sink.shutdown().await.is_err());
    }

    #[tokio::test]
    async fn dropping_before_shutdown_discards_even_a_full_buffer() {
        for bytes in [&b"a"[..], b"ab"] {
            let (mut input, mut body) = target(&[item(1, 2)]).unwrap();
            input.sink.write_all(bytes).await.unwrap();
            input.sink.flush().await.unwrap();
            drop(input);
            assert!(matches!(body.try_recv(), Err(TryRecvError::Closed)));
        }
    }

    #[tokio::test]
    async fn dropped_receiver_prevents_successful_shutdown() {
        let (mut input, body) = target(&[item(1, 1)]).unwrap();
        input.sink.write_all(b"a").await.unwrap();
        drop(body);
        assert!(input.sink.shutdown().await.is_err());
        assert!(input.sink.shutdown().await.is_err());
    }

    #[tokio::test]
    async fn accepts_byte_limits_and_preserves_whitespace() {
        for text in [" ".into(), "\t\r\n ".repeat(262_144)] {
            let (mut input, mut body) = target(&[item(0, text.len() as u64)]).unwrap();
            input.sink.write_all(text.as_bytes()).await.unwrap();
            input.sink.shutdown().await.unwrap();
            assert!(body.try_recv().unwrap().unwrap() == text);
        }
    }

    #[test]
    fn rejects_invalid_manifests() {
        let file = || Item {
            index: 2,
            size: 1,
            kind: ItemKind::File { name: "a".into() },
        };
        for items in [
            vec![],
            vec![item(1, 0)],
            vec![item(1, 1_048_577)],
            vec![item(1, u64::MAX)],
            vec![item(1, 1), item(2, 1)],
            vec![file()],
            vec![item(1, 1), file()],
        ] {
            assert!(matches!(target(&items), Err(TransferError::InvalidText)));
        }
    }
}
