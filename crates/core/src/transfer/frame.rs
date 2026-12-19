use serde::Serialize;
use std::io::{self, ErrorKind};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const HEADER_LEN: usize = 4;
const MAX_BODY: usize = 1_048_576;
const DATA_PREFIX: usize = 1 + size_of::<u32>();

#[derive(Debug)]
pub(super) enum WireError {
    Protocol,
    Invalid,
    Io(io::Error),
}

pub(super) enum FrameKind {
    Control,
    Data { payload_len: usize },
}

/// 进度随连接保存。每次只等一次 read，取消等待不会丢失已读字节。
#[derive(Default)]
pub(super) struct FrameReader {
    header: [u8; HEADER_LEN],
    body: Vec<u8>,
    // 包括长度字段在内，整帧共用同一个游标。
    offset: usize,
}

impl FrameReader {
    pub(super) fn has_partial(&self) -> bool {
        self.offset != 0
    }

    /// 一旦有入站字节就阻止落地端发布，即使暂时还无法判断消息类型。
    pub(super) async fn wait_start(
        &mut self,
        r: &mut (impl AsyncRead + Unpin),
    ) -> Result<(), WireError> {
        if !self.has_partial() {
            self.offset = read_part(r, &mut self.header[..1], false).await?;
        }
        Ok(())
    }

    async fn read_len(&mut self, r: &mut (impl AsyncRead + Unpin)) -> Result<usize, WireError> {
        while self.offset < HEADER_LEN {
            self.offset += read_part(r, &mut self.header[self.offset..], self.offset != 0).await?;
        }
        let len = u32::from_be_bytes(self.header) as usize;
        if !(1..=MAX_BODY).contains(&len) {
            return Err(WireError::Protocol);
        }
        Ok(len)
    }

    /// 写落地端挂起时只探测长度和类型，不预读下一块数据。
    pub(super) async fn read_kind(
        &mut self,
        r: &mut (impl AsyncRead + Unpin),
    ) -> Result<FrameKind, WireError> {
        let len = self.read_len(r).await?;
        if self.offset == HEADER_LEN {
            self.body.resize(1, 0);
            self.offset += read_part(r, &mut self.body, true).await?;
        }
        match self.body[0] {
            0 => Ok(FrameKind::Control),
            1 if len > DATA_PREFIX => Ok(FrameKind::Data {
                payload_len: len - DATA_PREFIX,
            }),
            _ => Err(WireError::Protocol),
        }
    }

    pub(super) async fn read(
        &mut self,
        r: &mut (impl AsyncRead + Unpin),
    ) -> Result<Vec<u8>, WireError> {
        let len = self.read_len(r).await?;
        self.body.resize(len, 0);
        while self.offset < HEADER_LEN + len {
            self.offset += read_part(r, &mut self.body[self.offset - HEADER_LEN..], true).await?;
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

pub(super) fn data_parts(body: &[u8]) -> Result<(u32, &[u8]), WireError> {
    if !(DATA_PREFIX + 1..=MAX_BODY).contains(&body.len()) || body[0] != 1 {
        return Err(WireError::Protocol);
    }
    let (prefix, payload) = body.split_at(DATA_PREFIX);
    Ok((u32::from_be_bytes(prefix[1..].try_into().unwrap()), payload))
}

/// 同一条流只允许一个写者。写到一半时只能续写该帧或关闭连接。
pub(super) struct PendingFrame {
    bytes: Vec<u8>,
    offset: usize,
}

impl PendingFrame {
    pub(super) fn started(&self) -> bool {
        self.offset != 0
    }

    pub(super) fn data(index: u32, payload: &[u8]) -> io::Result<Self> {
        if !(1..=MAX_BODY - DATA_PREFIX).contains(&payload.len()) {
            return Err(ErrorKind::InvalidInput.into());
        }
        let len = DATA_PREFIX + payload.len();
        let mut bytes = Vec::with_capacity(HEADER_LEN + len);
        bytes.extend_from_slice(&(len as u32).to_be_bytes());
        bytes.push(1);
        bytes.extend_from_slice(&index.to_be_bytes());
        bytes.extend_from_slice(payload);
        Ok(Self { bytes, offset: 0 })
    }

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

#[cfg(test)]
mod data_tests {
    use super::*;
    use std::future::ready;
    use std::time::Duration;
    use tokio::io::{BufWriter, duplex};

    const WIRE: &[u8] = &[0, 0, 0, 7, 1, 1, 2, 3, 4, 0xab, 0xcd];

    #[tokio::test]
    async fn data_layout_and_limit() {
        let mut wire = Vec::new();
        PendingFrame::data(0x01020304, &[0xab, 0xcd])
            .unwrap()
            .write_to(&mut wire)
            .await
            .unwrap();
        assert_eq!(wire, WIRE);
        assert_eq!(
            data_parts(&WIRE[4..]).unwrap(),
            (0x01020304, &[0xab, 0xcd][..])
        );

        let bytes = vec![0xab; 1_048_571];
        wire.clear();
        PendingFrame::data(7, &bytes)
            .unwrap()
            .write_to(&mut wire)
            .await
            .unwrap();
        assert_eq!(&wire[..9], &[0, 16, 0, 0, 1, 0, 0, 0, 7]);
        let body = FrameReader::default()
            .read(&mut wire.as_slice())
            .await
            .unwrap();
        assert_eq!(data_parts(&body).unwrap(), (7, bytes.as_slice()));
        assert!(PendingFrame::data(7, &[]).is_err());
        assert!(PendingFrame::data(7, &vec![0; 1_048_572]).is_err());
        for body in [
            &[0, 0, 0, 0, 7, 1][..],
            &WIRE[4..8],
            &WIRE[4..9],
            &vec![1; 1_048_577],
        ] {
            assert!(matches!(data_parts(body), Err(WireError::Protocol)));
        }
    }

    #[tokio::test]
    async fn resume_frame_after_select() {
        tokio::time::timeout(Duration::from_secs(5), async {
            for cut in [1, 2, 4, 10] {
                let (mut tx, mut rx) = duplex(32);
                let mut reader = FrameReader::default();
                tx.write_all(&WIRE[..cut]).await.unwrap();
                tokio::select! {
                    biased;
                    _ = reader.read(&mut rx) => panic!("半帧不可交付"),
                    _ = ready(()) => {}
                }
                assert!(reader.has_partial());
                tx.write_all(&WIRE[cut..]).await.unwrap();
                assert_eq!(reader.read(&mut rx).await.unwrap(), &WIRE[4..]);
                assert!(!reader.has_partial());

                for capacity in [0, 32] {
                    // 缓冲小于帧时写入挂起，能容纳整帧时刷新挂起。
                    let (tx, mut rx) = duplex(cut);
                    let mut tx = BufWriter::with_capacity(capacity, tx);
                    let mut pending = PendingFrame::data(0x01020304, &[0xab, 0xcd]).unwrap();
                    assert!(!pending.started());
                    tokio::select! {
                        biased;
                        _ = pending.write_to(&mut tx) => panic!("容量不足"),
                        _ = ready(()) => {}
                    }
                    assert!(pending.started());
                    let mut observed = Vec::new();
                    let (_, result) = tokio::join!(
                        async {
                            pending.write_to(&mut tx).await.unwrap();
                            PendingFrame::data(7, &[42])
                                .unwrap()
                                .write_to(&mut tx)
                                .await
                                .unwrap();
                            tx.shutdown().await.unwrap();
                        },
                        rx.read_to_end(&mut observed)
                    );
                    result.unwrap();
                    assert_eq!(observed, [WIRE, &[0, 0, 0, 6, 1, 0, 0, 0, 7, 42]].concat());
                }
            }
        })
        .await
        .unwrap();
    }
}
