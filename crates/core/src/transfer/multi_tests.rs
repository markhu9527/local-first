use super::frame::FrameReader;
use super::request_tests::*;
use super::session::DataSession;
use super::single_tests::*;
use super::{
    Failure, IncomingItem, ItemKind, OutgoingItem, RejectReason::Declined, TransferService,
    TransferState::*,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, duplex, split};
use uuid::Uuid;

mod pressure;
mod receive;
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

fn data(index: u32, payload: &[u8]) -> Vec<u8> {
    let mut wire = ((payload.len() + 5) as u32).to_be_bytes().to_vec();
    wire.extend(data_body(index, payload));
    wire
}

async fn receipts(peer: &mut (impl AsyncRead + Unpin), expected: &[u32]) {
    for &index in expected {
        assert_eq!(read_json(peer).await, receipt(index));
    }
}

type Records = BTreeMap<u32, Arc<Mutex<Writes>>>;

fn sinks(indices: &[u32], mut pause: Option<Gate>) -> (Vec<IncomingItem>, Records) {
    let mut records = Records::new();
    let mut items = Vec::new();
    for &index in indices {
        let mut gates = VecDeque::new();
        if index == 2
            && let Some(pause) = pause.take()
        {
            gates.push_back((Stage::Shutdown, pause));
        }
        let (item, writes) = sink(index, None, gates);
        records.insert(index, writes);
        items.push(item);
    }
    (items, records)
}

fn check_outputs(records: &Records, published: &[u32], discarded: &[u32]) -> usize {
    let mut finished = Vec::new();
    let mut dropped = Vec::new();
    let mut total = 0;
    for (&index, counts) in records {
        let writes = counts.lock().unwrap();
        total += writes.written;
        if writes.discarded == 0 {
            assert_eq!(writes.ends, ["flush", "shutdown"]);
            assert_eq!(writes.published, input(index));
            finished.push(index);
        } else {
            assert_eq!(writes.discarded, 1);
            assert!(writes.published.is_empty());
            dropped.push(index);
        }
    }
    assert_eq!(finished, published);
    assert_eq!(dropped, discarded);
    total
}
