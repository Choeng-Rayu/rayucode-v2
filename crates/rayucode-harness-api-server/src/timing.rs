//! Always-on, low-volume request timing for the API bridge.
//!
//! One line per client request when its reply is written, plus slow event
//! translations, appended to `$RAYU_HOME/logs/api-timing.log`. Bridges run
//! over SSH stdio have no useful stderr, so this goes to a file. Never logs
//! session content, only request kinds, ids, durations and byte counts.
use std::collections::HashMap;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

const MAX_BYTES: u64 = 4 * 1024 * 1024;
const LOG_QUEUE_CAPACITY: usize = 1024;
/// Translations slower than this are logged even without a request.
pub const SLOW_TRANSLATE: Duration = Duration::from_millis(20);

fn path() -> Option<PathBuf> {
    let home = std::env::var_os("RAYU_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".rayu")))?;
    Some(home.join("logs").join("api-timing.log"))
}

struct LogEntry {
    path: PathBuf,
    line: String,
}

fn open_log_writer(path: &std::path::Path) -> Option<BufWriter<std::fs::File>> {
    if let Some(dir) = path.parent()
        && let Err(error) = std::fs::create_dir_all(dir)
    {
        eprintln!("Cannot create API timing log directory: {error}");
    }
    // Keep one previous generation instead of growing forever.
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_BYTES)
        && let Err(error) = std::fs::rename(path, path.with_extension("log.1"))
    {
        eprintln!("Cannot rotate API timing log: {error}");
    }
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        Ok(file) => Some(BufWriter::new(file)),
        Err(error) => {
            eprintln!("Cannot open API timing log: {error}");
            None
        }
    }
}

fn log_sender() -> &'static mpsc::SyncSender<LogEntry> {
    static TX: OnceLock<mpsc::SyncSender<LogEntry>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<LogEntry>(LOG_QUEUE_CAPACITY);
        let _ = std::thread::Builder::new()
            .name("rayu-api-timing".into())
            .spawn(move || {
                let mut current_path: Option<PathBuf> = None;
                let mut writer: Option<BufWriter<std::fs::File>> = None;
                while let Ok(first) = rx.recv() {
                    let mut write_one = |entry: LogEntry| {
                        if current_path.as_ref() != Some(&entry.path) || writer.is_none() {
                            if let Some(prev) = writer.as_mut() {
                                let _ = prev.flush();
                            }
                            writer = open_log_writer(&entry.path);
                            current_path = Some(entry.path);
                        }
                        if let Some(w) = writer.as_mut()
                            && let Err(error) = w.write_all(entry.line.as_bytes())
                        {
                            eprintln!("Cannot write API timing log: {error}");
                            writer = None;
                        }
                    };
                    write_one(first);
                    // Drain queued bursts before issuing a single flush syscall.
                    while let Ok(next) = rx.try_recv() {
                        write_one(next);
                    }
                    if let Some(w) = writer.as_mut() {
                        let _ = w.flush();
                    }
                }
            });
        tx
    })
}

pub fn log(line: &str) {
    let Some(path) = path() else { return };
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let formatted = format!("{ms} pid={} {line}\n", std::process::id());
    // Never block Tokio worker threads if disk I/O stalls; drop telemetry when full.
    let _ = log_sender().try_send(LogEntry {
        path,
        line: formatted,
    });
}

pub fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Requests awaiting their reply on one connection.
#[derive(Default)]
pub struct Pending {
    started: Instant_,
    inflight: HashMap<u64, (String, Instant, Duration)>,
}

struct Instant_(Instant);
impl Default for Instant_ {
    fn default() -> Self {
        Self(Instant::now())
    }
}

impl Pending {
    pub fn connection_age(&self) -> Duration {
        self.started.0.elapsed()
    }

    /// Note a request; `translate` is the synchronous bridge time spent on it.
    pub fn begin(&mut self, id: u64, kind: &str, received: Instant, translate: Duration) {
        if self.inflight.len() > 1024 {
            self.inflight.clear();
        }
        self.inflight
            .insert(id, (kind.to_string(), received, translate));
    }

    /// A reply was written. `source` is "bridge" (answered locally) or
    /// "daemon" (came back over the legacy socket).
    pub fn finish(&mut self, reply_to: u64, event: &str, bytes: usize, source: &str) {
        if let Some((kind, received, translate)) = self.inflight.remove(&reply_to) {
            log(&format!(
                "req {kind} id={reply_to} total={:.1}ms translate={:.1}ms reply={event} bytes={bytes} via={source} conn_age={:.0}ms",
                ms(received.elapsed()),
                ms(translate),
                ms(self.connection_age()),
            ));
        }
    }
}
