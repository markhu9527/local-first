use serde::Serialize;
use std::io::{self, ErrorKind};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const HEADER_LEN: usize = 4;
const MAX_BODY: usize = 1_048_576;

#[derive(Debug)]
pub(super) enum WireError {
    Protocol,
    Invalid,
    Io(io::Error),
}

/// 进度随连接保存。每次只等一次 read，取消等待不会丢失已读字节。
#[derive(Default)]
pub(super) struct FrameReader {
    header: [u8; HEADER_LEN],
    body: Vec<u8>,
    offset: usize,
}

impl FrameReader {
    pub(super) async fn read(
        &mut self,
        r: &mut (impl AsyncRead + Unpin),
    ) -> Result<Vec<u8>, WireError> {
        if self.body.is_empty() {
            while self.offset < HEADER_LEN {
                self.offset +=
                    read_part(r, &mut self.header[self.offset..], self.offset != 0).await?;
            }
            let len = u32::from_be_bytes(self.header) as usize;
            if !(1..=MAX_BODY).contains(&len) {
                return Err(WireError::Protocol);
            }
            self.body.resize(len, 0);
            self.offset = 0;
        }

        while self.offset < self.body.len() {
            self.offset += read_part(r, &mut self.body[self.offset..], true).await?;
            if !matches!(self.body[0], 0 | 1) {
                return Err(WireError::Protocol);
            }
        }
        self.offset = 0;
        Ok(std::mem::take(&mut self.body))
    }
}

async fn read_part(
    r: &mut (impl AsyncRead + Unpin),
    buf: &mut [u8],
    started: bool,
) -> Result<usize, WireError> {
    let error = match r.read(buf).await {
        Ok(0) => io::Error::from(ErrorKind::UnexpectedEof),
        Ok(n) => return Ok(n),
        Err(e) => e,
    };
    if started && error.kind() == ErrorKind::UnexpectedEof {
        Err(WireError::Protocol)
    } else {
        Err(WireError::Io(error))
    }
}

/// 在序列化过程中限制长度，避免先构造任意大的 JSON。
struct ControlBuffer(Vec<u8>);

impl io::Write for ControlBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > HEADER_LEN + MAX_BODY - self.0.len() {
            return Err(ErrorKind::InvalidInput.into());
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 同一条流只允许一个写者。写到一半时只能续写该帧或关闭连接。
pub(super) struct PendingFrame {
    bytes: Vec<u8>,
    offset: usize,
}

impl PendingFrame {
    pub(super) fn control(value: &impl Serialize) -> io::Result<Self> {
        let mut buffer = ControlBuffer(vec![0; HEADER_LEN + 1]);
        serde_json::to_writer(&mut buffer, value)
            .map_err(|e| io::Error::new(ErrorKind::InvalidInput, e))?;
        let mut bytes = buffer.0;
        let len = (bytes.len() - HEADER_LEN) as u32;
        bytes[..HEADER_LEN].copy_from_slice(&len.to_be_bytes());
        Ok(Self { bytes, offset: 0 })
    }

    pub(super) async fn write_to(&mut self, w: &mut (impl AsyncWrite + Unpin)) -> io::Result<()> {
        while self.offset < self.bytes.len() {
            let n = w.write(&self.bytes[self.offset..]).await?;
            if n == 0 {
                return Err(ErrorKind::WriteZero.into());
            }
            self.offset += n;
        }
        w.flush().await
    }
}

#[cfg(test)]
mod tests;
