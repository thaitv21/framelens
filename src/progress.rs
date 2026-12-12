//! Progress of a background job (stage, elapsed time, bytes received) and a
//! small append-only log file for diagnosing API problems.

use std::{
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

pub struct Progress {
    stage: Mutex<String>,
    bytes: AtomicU64,
    started: Instant,
}

impl Progress {
    pub fn new(stage: &str) -> Self {
        Self {
            stage: Mutex::new(stage.to_owned()),
            bytes: AtomicU64::new(0),
            started: Instant::now(),
        }
    }

    pub fn stage(&self, stage: &str) {
        *self.stage.lock().unwrap() = stage.to_owned();
    }

    pub fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
    }

    /// e.g. `Downloading file… · 12s · 34.5 MB`
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{} · {}s",
            self.stage.lock().unwrap(),
            self.started.elapsed().as_secs()
        );
        let bytes = self.bytes.load(Ordering::Relaxed);
        if bytes > 0 {
            s += &format!(" · {:.1} MB", bytes as f64 / 1_048_576.0);
        }
        s
    }
}

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Sets the log file location (inside the cache directory).
pub fn init_log(path: PathBuf) {
    let _ = LOG_PATH.set(path);
}

/// Appends a timestamped line to the log and echoes it to stderr. Never logs secrets.
pub fn log(line: &str) {
    let stamp = crate::cache::now_secs();
    eprintln!("figma-lite: {line}");
    if let Some(path) = LOG_PATH.get()
        && let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path)
    {
        let _ = writeln!(f, "{stamp} {line}");
    }
}
