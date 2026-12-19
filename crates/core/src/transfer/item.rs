use super::frame::{PendingFrame, data_parts};
use super::{Failure, OutgoingItem};
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const CHUNK_SIZE: usize = 64 * 1024;

/// 与请求清单中一个序号对应的异步落地端。
///
/// Core 写足声明长度并依次完成 flush、shutdown 后才回执。
/// 中途失败或连接断开时，Core 直接丢弃未完成的流，无法撤销已写出的字节。
/// 需要原子交付时，落地端须在 shutdown 成功时发布，提前 drop 时丢弃暂存内容。
pub struct IncomingItem {
    pub index: u32,
    pub sink: Box<dyn AsyncWrite + Unpin + Send>,
}

pub(super) struct ItemSource {
    index: u32,
    remaining: u64,
    source: Box<dyn AsyncRead + Unpin + Send>,
    buffer: Vec<u8>,
}

impl ItemSource {
    pub(super) fn new(index: u32, item: OutgoingItem) -> Self {
        Self {
            index,
            remaining: item.size,
            source: item.source,
            buffer: vec![0; CHUNK_SIZE],
        }
    }

    pub(super) fn remaining(&self) -> u64 {
        self.remaining
    }

    pub(super) async fn next_frame(&mut self) -> io::Result<Option<(PendingFrame, usize)>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        let n = self.remaining.min(CHUNK_SIZE as u64) as usize;
        let payload = &mut self.buffer[..n];
        self.source.read_exact(payload).await?;
        let frame = PendingFrame::data(self.index, payload)?;
        self.remaining -= n as u64;
        Ok(Some((frame, n)))
    }
}

pub(super) struct ItemSink {
    item: IncomingItem,
    remaining: u64,
}

impl ItemSink {
    pub(super) fn new(item: IncomingItem, size: u64) -> Self {
        Self {
            item,
            remaining: size,
        }
    }

    pub(super) fn remaining(&self) -> u64 {
        self.remaining
    }

    pub(super) fn index(&self) -> u32 {
        self.item.index
    }

    pub(super) async fn write_frame(&mut self, body: &[u8]) -> Result<usize, Failure> {
        let (index, bytes) = data_parts(body).map_err(|_| Failure::Protocol)?;
        if index != self.item.index || bytes.len() as u64 > self.remaining {
            return Err(Failure::Protocol);
        }
        self.item
            .sink
            .write_all(bytes)
            .await
            .map_err(Failure::Storage)?;
        self.remaining -= bytes.len() as u64;
        Ok(bytes.len())
    }

    pub(super) async fn finish(mut self) -> Result<(), Failure> {
        if self.remaining != 0 {
            return Err(Failure::Protocol);
        }
        self.item.sink.flush().await.map_err(Failure::Storage)?;
        self.item.sink.shutdown().await.map_err(Failure::Storage)
    }
}
