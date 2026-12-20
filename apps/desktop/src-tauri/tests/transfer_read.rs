use std::fs::File as StdFile;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

#[path = "../src/transfer/source.rs"]
mod source;

use local_first_core::identity::DeviceIdentity;
use local_first_core::transfer::{
    IncomingItem, ItemKind, ListenConfig, OutgoingItem, TransferEvent, TransferService,
    TransferState,
};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::time::timeout;

const CHUNK: usize = 1024 * 1024;
const GIB: u64 = 1_073_741_824;

#[derive(Clone, Copy, Debug)]
enum Mode {
    Direct,
    Tokio,
}

struct Direct(StdFile);

impl AsyncRead for Direct {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let read = self.0.read(buf.initialize_unfilled())?;
        buf.advance(read);
        Poll::Ready(Ok(()))
    }
}

struct Observation {
    events: mpsc::UnboundedReceiver<(Instant, TransferEvent)>,
}

impl Observation {
    fn start(identity: &DeviceIdentity) -> (TransferService, Self) {
        let (tx, events) = mpsc::unbounded_channel();
        let service = TransferService::start(
            &Handle::current(),
            identity,
            ListenConfig {
                interface: Ipv4Addr::LOCALHOST,
                port: 0,
            },
            move |event| {
                let _ = tx.send((Instant::now(), event));
            },
        )
        .unwrap();
        (service, Self { events })
    }

    async fn next(&mut self) -> (Instant, TransferEvent) {
        self.events.recv().await.expect("传输事件通道提前关闭")
    }
}

async fn write_pattern(path: &Path, bytes: u64, seed: u8) {
    let mut file = StdFile::create(path).unwrap();
    let mut buf = vec![0u8; CHUNK.min(bytes.max(1) as usize)];
    let mut written = 0u64;
    while written < bytes {
        let n = ((bytes - written) as usize).min(buf.len());
        for (i, slot) in buf.iter_mut().enumerate().take(n) {
            *slot = seed
                .wrapping_add(((written as usize + i) % 251) as u8)
                .max(1);
        }
        file.write_all(&buf[..n]).unwrap();
        written += n as u64;
    }
}

async fn pread(path: &Path) {
    let mut file = StdFile::open(path).unwrap();
    let mut buf = vec![0u8; CHUNK];
    loop {
        if file.read(&mut buf).unwrap() == 0 {
            break;
        }
    }
}

async fn compare_files(source: &Path, saved: &Path, bytes: u64) -> u64 {
    let mut left = StdFile::open(source).unwrap();
    let mut right = StdFile::open(saved).unwrap();
    let mut a = vec![0u8; CHUNK];
    let mut b = vec![0u8; CHUNK];
    let mut offset = 0u64;
    while offset < bytes {
        let want = ((bytes - offset) as usize).min(CHUNK);
        left.read_exact(&mut a[..want]).unwrap();
        right.read_exact(&mut b[..want]).unwrap();
        assert_eq!(&a[..want], &b[..want], "mismatch at {offset}");
        offset += want as u64;
    }
    let mut extra = [0u8; 1];
    assert_eq!(left.read(&mut extra).unwrap(), 0);
    assert_eq!(right.read(&mut extra).unwrap(), 0);
    offset
}

async fn open_source(path: &Path, mode: Mode) -> Box<dyn AsyncRead + Unpin + Send> {
    match mode {
        Mode::Tokio => Box::new(source::FileSource::open(path).await.unwrap().0),
        Mode::Direct => Box::new(Direct(StdFile::open(path).unwrap())),
    }
}

async fn sample(src: &Path, dst: &Path, mode: Mode) -> (u64, f64) {
    timeout(Duration::from_secs(180), async {
        let dir = tempfile::tempdir().unwrap();
        let sender_id = DeviceIdentity::load_or_create(&dir.path().join("a")).unwrap();
        let receiver_id = DeviceIdentity::load_or_create(&dir.path().join("b")).unwrap();
        let (tx, mut sender) = Observation::start(&sender_id);
        let (rx, mut receiver) = Observation::start(&receiver_id);
        let size = std::fs::metadata(src).unwrap().len();
        let source = open_source(src, mode).await;
        let id = tx
            .send(
                receiver_id.device_id(),
                SocketAddrV4::new(Ipv4Addr::LOCALHOST, rx.port().get()),
                vec![OutgoingItem {
                    kind: ItemKind::File {
                        name: "sample.bin".into(),
                    },
                    size,
                    source,
                }],
            )
            .await
            .unwrap();

        loop {
            let (_, event) = sender.next().await;
            match event {
                TransferEvent::State {
                    transfer_id,
                    state: TransferState::Waiting,
                } if transfer_id == id => break,
                TransferEvent::State { transfer_id, .. } if transfer_id == id => {}
                other => panic!("sender expected waiting, got {other:?}"),
            }
        }
        let req = loop {
            let (_, event) = receiver.next().await;
            match event {
                TransferEvent::Incoming(req) => {
                    assert_eq!(req.offer.transfer_id, id);
                    break req;
                }
                TransferEvent::State { transfer_id, .. } if transfer_id == id => {}
                other => panic!("receiver expected incoming, got {other:?}"),
            }
        };
        assert_eq!(req.offer.items[0].index, 0);
        let sink = tokio::fs::File::create(dst).await.unwrap();
        let t0 = Instant::now();
        assert!(req.accept(vec![IncomingItem {
            index: 0,
            sink: Box::new(sink),
        }]));

        let mut sent_at = None;
        let mut received_at = None;
        while sent_at.is_none() || received_at.is_none() {
            tokio::select! {
                (at, event) = sender.next(), if sent_at.is_none() => {
                    match event {
                        TransferEvent::Progress { transfer_id, .. } if transfer_id == id => {}
                        TransferEvent::State { transfer_id, state: TransferState::Sending { .. } } if transfer_id == id => {}
                        TransferEvent::State { transfer_id, state: TransferState::Completed } if transfer_id == id => {
                            sent_at = Some(at);
                        }
                        other => panic!("sender expected progress or completed, got {other:?}"),
                    }
                }
                (at, event) = receiver.next(), if received_at.is_none() => {
                    match event {
                        TransferEvent::Progress { transfer_id, .. } if transfer_id == id => {}
                        TransferEvent::State { transfer_id, state: TransferState::Receiving } if transfer_id == id => {}
                        TransferEvent::State { transfer_id, state: TransferState::Completed } if transfer_id == id => {
                            received_at = Some(at);
                        }
                        other => panic!("receiver expected progress or completed, got {other:?}"),
                    }
                }
            }
        }
        let elapsed = sent_at.unwrap().max(received_at.unwrap()) - t0;
        tx.shutdown().await.unwrap();
        rx.shutdown().await.unwrap();
        let verified = compare_files(src, dst, size).await;
        let mib_s = verified as f64 * 1e9 / elapsed.as_nanos() as f64 / 1_048_576.0;
        (verified, mib_s)
    })
    .await
    .expect("sample timeout")
}

#[tokio::test(flavor = "current_thread")]
async fn source_smoke() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src.bin");
    let dst = dir.path().join("dst.bin");
    write_pattern(&src, 65_539, 7).await;
    for mode in [Mode::Direct, Mode::Tokio] {
        let (verified, mib_s) = sample(&src, &dst, mode).await;
        assert_eq!(verified, 65_539);
        assert!(mib_s.is_finite() && mib_s > 0.0);
    }
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore]
async fn paired_read() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("load.bin");
    write_pattern(&src, GIB, 11).await;
    let pairs = [
        (Mode::Direct, Mode::Tokio),
        (Mode::Tokio, Mode::Direct),
        (Mode::Tokio, Mode::Direct),
        (Mode::Direct, Mode::Tokio),
    ];
    let mut direct = Vec::new();
    let mut tokio_rates = Vec::new();
    for (index, (first, second)) in pairs.into_iter().enumerate() {
        let mut results = Vec::new();
        for mode in [first, second] {
            pread(&src).await;
            let dst = dir.path().join(format!("dst-{index}-{mode:?}.bin"));
            let started = Instant::now();
            let (verified, mib_s) = sample(&src, &dst, mode).await;
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(verified, GIB);
            println!(
                "T11_READ pair={} mode={mode:?} verified={verified} elapsed_ms={elapsed_ms:.3} mib_s={mib_s:.3}",
                index + 1
            );
            results.push((mode, mib_s));
            match mode {
                Mode::Direct => direct.push(mib_s),
                Mode::Tokio => tokio_rates.push(mib_s),
            }
        }
        let direct_rate = results
            .iter()
            .find(|(mode, _)| matches!(mode, Mode::Direct))
            .unwrap()
            .1;
        let tokio_rate = results
            .iter()
            .find(|(mode, _)| matches!(mode, Mode::Tokio))
            .unwrap()
            .1;
        let delta = 100.0 * (tokio_rate / direct_rate - 1.0);
        println!(
            "T11_READ_PAIR pair={} direct={direct_rate:.3} tokio={tokio_rate:.3} delta_pct={delta:.3}",
            index + 1
        );
    }
    let direct_min = direct.iter().copied().fold(f64::INFINITY, f64::min);
    let direct_max = direct.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let tokio_min = tokio_rates.iter().copied().fold(f64::INFINITY, f64::min);
    let tokio_max = tokio_rates
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    println!(
        "T11_READ_SUMMARY direct_n={} direct_min={direct_min:.3} direct_median={:.3} direct_max={direct_max:.3} tokio_n={} tokio_min={tokio_min:.3} tokio_median={:.3} tokio_max={tokio_max:.3}",
        direct.len(),
        median(&mut direct),
        tokio_rates.len(),
        median(&mut tokio_rates)
    );
}
