//! Opt-in numeric frame trace. The media path never waits for the writer or copies pixels.
//! Set NNREMOTE_VIDEO_TRACE to a new absolute CSV path before launching the process.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub enum Stage {
    Wgc,
    Dxgi,
    Merged,
    Submit,
    Hardware,
    Software,
    Output,
    Publish,
    Queue,
    Write,
    Reset,
    Recovery,
    Received,
    Decoded,
    Render,
    Presented,
    Late,
    Refinement,
    Fec,
    Budget,
    HighRefresh,
    Timer,
    Cadence,
    Wake,
    InFlight,
    Bitrate,
    BitrateRejected,
    Decision,
    // The stream is a subscription, value is its source ID. Both are aliased on disk.
    Route,
    Skipped,
    Invalidate,
    InputCredit,
    Fallback,
    PeriodicIdr,
    RecoveryIdr,
    Config,
}

struct Sample {
    at: u64,
    stage: Stage,
    stream: u64,
    segment: u64,
    seq: u64,
    pts: u64,
    value: u64,
}

enum Message {
    Row(Sample),
    Flush(mpsc::Sender<()>),
}

struct Trace {
    start: Instant,
    tx: mpsc::SyncSender<Message>,
}
static TRACE: OnceLock<Option<Trace>> = OnceLock::new();
static DROPPED: AtomicU64 = AtomicU64::new(0);
const LIMIT: usize = 16 * 1024 * 1024;

fn start() -> Option<Trace> {
    let path = PathBuf::from(std::env::var_os("NNREMOTE_VIDEO_TRACE")?);
    if !path.is_absolute() {
        return None;
    }
    let (tx, rx) = mpsc::sync_channel(2048);
    std::thread::Builder::new()
        .name("nn-video-trace".into())
        .spawn(move || {
            let _ = write_csv(path, rx);
        })
        .ok()?;
    Some(Trace {
        start: Instant::now(),
        tx,
    })
}

/// Windows capture and encoder use the input index and PTS. Once published, use wire frame IDs.
/// Raw target IDs are remapped on the writer thread and never leave memory.
#[inline]
pub fn record(stage: Stage, stream: u64, segment: u64, seq: u64, pts: u64, value: u64) {
    let Some(trace) = TRACE.get_or_init(start) else {
        return;
    };
    let at = trace.start.elapsed().as_micros() as u64;
    if trace
        .tx
        .try_send(Message::Row(Sample {
            at,
            stage,
            stream,
            segment,
            seq,
            pts,
            value,
        }))
        .is_err()
    {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Only for teardown, never called by a capture, network or render callback.
pub fn flush() {
    let Some(Some(trace)) = TRACE.get() else {
        return;
    };
    let (done, rx) = mpsc::channel();
    if trace.tx.try_send(Message::Flush(done)).is_ok() {
        let _ = rx.recv_timeout(Duration::from_millis(150));
    }
}

fn write_csv(path: PathBuf, rx: mpsc::Receiver<Message>) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut out = BufWriter::new(options.open(path)?);
    let mut streams = HashMap::new();
    writeln!(
        out,
        "local_us,stage,stream,segment,sequence,pts_us,value,dropped"
    )?;
    let mut size = 64;
    let mut last = Instant::now();
    let mut row = Vec::with_capacity(160);
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Message::Flush(done)) => {
                out.flush()?;
                let _ = done.send(());
            }
            Ok(Message::Row(s)) => {
                let next = streams.len() + 1;
                let stream = *streams.entry(s.stream).or_insert(next);
                let value = if matches!(s.stage, Stage::Route) {
                    let next = streams.len() + 1;
                    *streams.entry(s.value).or_insert(next) as u64
                } else {
                    s.value
                };
                row.clear();
                writeln!(
                    &mut row,
                    "{},{:?},{},{},{},{},{},{}",
                    s.at,
                    s.stage,
                    stream,
                    s.segment,
                    s.seq,
                    s.pts,
                    value,
                    DROPPED.load(Ordering::Relaxed)
                )?;
                size += row.len();
                if size > LIMIT {
                    return out.flush();
                }
                out.write_all(&row)?;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => return out.flush(),
        }
        if last.elapsed() >= Duration::from_millis(100) {
            out.flush()?;
            last = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aliases_streams_and_never_replaces_an_existing_file() {
        let path = std::env::temp_dir().join(format!(
            "nn-video-test-{}-{}.csv",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let (tx, rx) = mpsc::channel();
        for stream in [9132418, 8132517, 9132418] {
            tx.send(Message::Row(Sample {
                at: 0,
                stage: Stage::Wgc,
                stream,
                segment: 1,
                seq: 3,
                pts: 10,
                value: 15,
            }))
            .unwrap();
        }
        tx.send(Message::Row(Sample {
            at: 1,
            stage: Stage::Route,
            stream: 8132517,
            segment: 0,
            seq: 0,
            pts: 0,
            value: 9132418,
        }))
        .unwrap();
        drop(tx);
        write_csv(path.clone(), rx).unwrap();
        assert!(write_csv(path.clone(), mpsc::channel().1).is_err());
        let csv = std::fs::read_to_string(&path).unwrap();
        assert!(!csv.contains("9132418"));
        assert!(!csv.contains("8132517"));
        assert!(csv.contains(",Route,2,0,0,0,1,"));
        assert_eq!(csv.matches(",Wgc,1,").count(), 2);
        assert_eq!(csv.matches(",Wgc,2,").count(), 1);
        std::fs::remove_file(path).unwrap();
    }
}
