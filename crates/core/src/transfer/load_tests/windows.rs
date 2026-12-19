use super::{Sample, run_sample};
use serde::{Deserialize, Serialize};
use std::env;
use std::io::{self, ErrorKind, Read};
use std::path::PathBuf;
use std::process::{self, Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use tokio::runtime::Builder;
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

const BYTES_ENV: &str = "LOCAL_FIRST_T12_BYTES";
const DIR_ENV: &str = "LOCAL_FIRST_T12_DIR";
const SAMPLE_MARKER: &str = "T12_SAMPLE ";
const CHILD_TEST: &str = "transfer::load_tests::windows::sample_child";
const SIZES_MIB: [u64; 3] = [64, 256, 1024];

#[derive(Debug, Deserialize, Serialize)]
struct Reading {
    pid: u32,
    sample: Sample,
    peak_working_set_bytes: u64,
}

#[derive(Debug, Eq, PartialEq)]
enum Trend {
    Stable,
    Growing,
    Unclear,
}

fn peak_bytes() -> io::Result<u64> {
    let cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb,
        ..Default::default()
    };
    // SAFETY: GetCurrentProcess returns this process's pseudo-handle. The output
    // points to a live, writable PROCESS_MEMORY_COUNTERS and cb is its exact size.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, cb) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(counters.PeakWorkingSetSize as u64)
}

#[test]
#[ignore = "由 compare 在独立进程运行"]
fn sample_child() {
    let bytes = env::var(BYTES_ENV).unwrap().parse().unwrap();
    let root = PathBuf::from(env::var_os(DIR_ENV).unwrap());
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let sample = runtime.block_on(run_sample(&root, bytes));
    let reading = Reading {
        pid: process::id(),
        sample,
        peak_working_set_bytes: peak_bytes().unwrap(),
    };
    println!(
        "\n{SAMPLE_MARKER}{}",
        serde_json::to_string(&reading).unwrap()
    );
}

fn parse(output: &str, pid: u32, bytes: u64) -> io::Result<Reading> {
    let mut records = output.lines().filter_map(|line| {
        let line = if line.starts_with("test ") {
            line.split_once(" ... ")?.1
        } else {
            line
        };
        line.strip_prefix(SAMPLE_MARKER)
    });
    let json = records
        .next()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "缺少 T12 样本"))?;
    if records.next().is_some() {
        return Err(io::Error::new(ErrorKind::InvalidData, "重复的 T12 样本"));
    }
    let record: Reading =
        serde_json::from_str(json).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    if record.pid != pid
        || record.sample.bytes != bytes
        || record.sample.verified != bytes
        || record.peak_working_set_bytes == 0
    {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("T12 样本与请求不符：{record:?}"),
        ));
    }
    Ok(record)
}

fn sorted(mut readings: [u64; 3]) -> [u64; 3] {
    readings.sort_unstable();
    readings
}

fn trend(rounds: [[u64; 3]; 3]) -> Trend {
    let bands = [0, 1, 2].map(|i| sorted(rounds.map(|round| round[i])));
    let ranges = bands.map(|[min, _, max]| max - min);
    let medians = bands.map(|[_, median, _]| median);
    if ranges
        .iter()
        .zip(medians)
        .any(|(&range, median)| range >= median)
    {
        return Trend::Unclear;
    }
    let jitter = sorted(ranges)[1];
    let [small, medium, large] = medians;
    if medium.saturating_sub(small) > jitter && large.saturating_sub(medium) > jitter {
        return Trend::Growing;
    }
    let all_grow = rounds.iter().all(|[a, b, c]| a < b && b < c);
    if medium.max(large) <= small.saturating_add(jitter) && !all_grow {
        Trend::Stable
    } else {
        Trend::Unclear
    }
}

struct ChildGuard(Child);

impl ChildGuard {
    fn wait(&mut self) -> io::Result<ExitStatus> {
        let deadline = Instant::now() + Duration::from_secs(150);
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(ErrorKind::TimedOut, "T12 样本子进程超时"));
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn isolated(bytes: u64) -> Reading {
    let dir = tempfile::tempdir().unwrap();
    let mut child = ChildGuard(
        Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                CHILD_TEST,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(BYTES_ENV, bytes.to_string())
            .env(DIR_ENV, dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let pid = child.0.id();
    let mut stdout = child.0.stdout.take().unwrap();
    let reader = thread::spawn(move || {
        let mut text = String::new();
        stdout.read_to_string(&mut text).map(|_| text)
    });
    let status = child.wait();
    drop(child);
    let output = reader.join().unwrap().unwrap();
    let status = status.unwrap_or_else(|e| panic!("样本 {pid}（{bytes} 字节）：{e}\n{output}"));
    assert!(
        status.success(),
        "样本 {pid}（{bytes} 字节）退出 {status}\n{output}"
    );
    parse(&output, pid, bytes)
        .unwrap_or_else(|e| panic!("样本 {pid}（{bytes} 字节）：{e}\n{output}"))
}

#[test]
#[ignore = "Windows Release 九个独立进程，需显式运行"]
fn compare() {
    let mut peaks = [[0; 3]; 3];
    let mut rates = [[0.0; 3]; 3];
    for round in 0..3 {
        for visit in 0..3 {
            let band = (round + visit) % 3;
            let reading = isolated(SIZES_MIB[band] * 1_048_576);
            peaks[round][band] = reading.peak_working_set_bytes;
            rates[round][band] = reading.sample.mib_s;
            println!(
                "T12_RESULT round={} {}",
                round + 1,
                serde_json::to_string(&reading).unwrap()
            );
        }
    }
    for (band, mib) in SIZES_MIB.into_iter().enumerate() {
        let [min, median, max] = sorted(peaks.map(|round| round[band]));
        let mut throughput = rates.map(|round| round[band]);
        throughput.sort_by(f64::total_cmp);
        println!(
            "T12_SUMMARY mib={mib} peak_min_bytes={min} peak_median_bytes={median} peak_max_bytes={max} median_mib_s={:.3}",
            throughput[1],
        );
    }
    let observed = trend(peaks);
    println!("T12_TREND {observed:?}");
    assert_eq!(observed, Trend::Stable, "{peaks:?}");
}

#[test]
fn measurement_guard() {
    use self::Trend::{Growing, Stable, Unclear};

    let line = concat!(
        r#"T12_SAMPLE {"pid":300,"peak_working_set_bytes":100,"sample":"#,
        r#"{"bytes":67108864,"verified":67108864,"blocks":1024,"elapsed_ns":125000000,"mib_s":512.0,"#,
        r#""tx":{"count":1,"min_gap_ns":null},"rx":{"count":1,"min_gap_ns":null}}}"#
    );
    let stdout = format!(
        "running 1 test\ntest transfer::load_tests::windows::sample_child ... {line}\nok\n"
    );
    let r = parse(&stdout, 300, 67_108_864).unwrap();
    assert_eq!(r.sample.verified, 67_108_864);
    assert_eq!(r.peak_working_set_bytes, 100);
    assert!(parse("ok\n", 300, 67_108_864).is_err());
    assert!(parse(&format!("{line}\n{line}"), 300, 67_108_864).is_err());
    assert!(parse(&stdout, 301, 67_108_864).is_err());
    assert!(parse(&stdout, 300, 1).is_err());
    assert!(
        parse(
            &line.replace("\"verified\":67108864", "\"verified\":1"),
            300,
            67_108_864
        )
        .is_err()
    );
    assert!(
        parse(
            &line.replace(
                "\"peak_working_set_bytes\":100",
                "\"peak_working_set_bytes\":0"
            ),
            300,
            67_108_864
        )
        .is_err()
    );

    assert_eq!(trend([[10, 11, 10], [11, 10, 11], [10, 10, 10]]), Stable);
    assert_eq!(trend([[10, 14, 30]; 3]), Growing);
    assert_eq!(trend([[10, 10, 30]; 3]), Unclear);
}
