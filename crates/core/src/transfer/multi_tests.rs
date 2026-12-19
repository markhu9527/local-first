use super::frame::FrameReader;
use super::request_tests::*;
use super::session::DataSession;
use super::single_tests::*;
use super::{
    Failure, ItemKind, OutgoingItem, RejectReason::Declined, TransferService, TransferState::*,
};
use serde_json::{Value, json};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, duplex, split};
use uuid::Uuid;

mod send;

const PARTIAL: [u32; 4] = [0, 2, 3, 4];

fn input(index: u32) -> Vec<u8> {
    match index {
        0 => "甲".as_bytes().to_vec(),
        1 => b"skip".to_vec(),
        2 => (0..65_539).map(|i| (i % 251) as u8).collect(),
        3 => vec![],
        4 => "尾!".as_bytes().to_vec(),
        _ => unreachable!(),
    }
}

fn sources(mut pause: Option<Gate>) -> (Vec<OutgoingItem>, Vec<Arc<Reads>>) {
    (0..5)
        .map(|index| {
            let bytes = input(index);
            let size = bytes.len() as u64;
            let gate = if index == 2 { pause.take() } else { None };
            let (mut item, reads) = source(io::Cursor::new(bytes), size, gate);
            item.kind = match index {
                2 => ItemKind::File {
                    name: "样本.bin".into(),
                },
                3 => ItemKind::File {
                    name: "空.bin".into(),
                },
                _ => ItemKind::Text,
            };
            (item, reads)
        })
        .unzip()
}

fn selection(indices: &[u32]) -> Value {
    let items: Vec<_> = indices
        .iter()
        .map(|i| json!({"index":i,"offset":0}))
        .collect();
    json!({"type":"accept", "items":items})
}

fn manifest() -> Value {
    json!([
        {"index":0,"kind":"text","size":3},
        {"index":1,"kind":"text","size":4},
        {"index":2,"kind":"file","name":"样本.bin","size":65_539},
        {"index":3,"kind":"file","name":"空.bin","size":0},
        {"index":4,"kind":"text","size":4}
    ])
}
