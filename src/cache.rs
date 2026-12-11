//! On-disk cache: one folder per Figma file holding the file JSON, its metadata
//! and SVG renders of top-level frames. Also counts API calls per month.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Meta {
    pub file_key: String,
    pub name: String,
    pub version: String,
    pub last_modified: String,
    /// Unix seconds of the last successful fetch.
    pub fetched_at: u64,
}

#[derive(Clone)]
pub struct Cache {
    root: PathBuf,
}

#[derive(Default, Serialize, Deserialize)]
struct Usage {
    month: String,
    calls: u32,
}

static USAGE_LOCK: Mutex<()> = Mutex::new(());

impl Cache {
    /// `FIGMA_LITE_CACHE_DIR` overrides the platform cache directory.
    pub fn open() -> Result<Self> {
        if let Some(dir) = std::env::var_os("FIGMA_LITE_CACHE_DIR") {
            return Self::at(PathBuf::from(dir));
        }
        let root = config::dirs()
            .context("cannot determine a cache directory")?
            .cache_dir()
            .to_path_buf();
        Self::at(root)
    }

    pub fn at(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(root.join("files"))
            .with_context(|| format!("cannot create cache at {}", root.display()))?;
        Ok(Self { root })
    }

    #[cfg(test)]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn file_dir(&self, key: &str) -> PathBuf {
        self.root.join("files").join(key)
    }

    pub fn document_path(&self, key: &str) -> PathBuf {
        self.file_dir(key).join("document.json")
    }

    fn meta_path(&self, key: &str) -> PathBuf {
        self.file_dir(key).join("meta.json")
    }

    fn svg_dir(&self, key: &str) -> PathBuf {
        self.file_dir(key).join("svg")
    }

    pub fn svg_path(&self, key: &str, node_id: &str) -> PathBuf {
        self.svg_dir(key)
            .join(format!("{}.svg", file_name_for(node_id)))
    }

    pub fn read_meta(&self, key: &str) -> Option<Meta> {
        serde_json::from_slice(&fs::read(self.meta_path(key)).ok()?).ok()
    }

    pub fn write_document(&self, key: &str, bytes: &[u8], meta: &Meta) -> Result<()> {
        fs::create_dir_all(self.file_dir(key))?;
        atomic_write(&self.document_path(key), bytes)?;
        atomic_write(&self.meta_path(key), &serde_json::to_vec_pretty(meta)?)
    }

    pub fn write_svg(&self, key: &str, node_id: &str, bytes: &[u8]) -> Result<()> {
        fs::create_dir_all(self.svg_dir(key))?;
        atomic_write(&self.svg_path(key, node_id), bytes)
    }

    pub fn clear_svgs(&self, key: &str) -> Result<()> {
        let dir = self.svg_dir(key);
        if dir.exists() {
            fs::remove_dir_all(&dir).with_context(|| format!("cannot clear {}", dir.display()))?;
        }
        Ok(())
    }

    /// Cached files, most recently fetched first.
    pub fn recent(&self) -> Vec<Meta> {
        let Ok(entries) = fs::read_dir(self.root.join("files")) else {
            return Vec::new();
        };
        let mut out: Vec<Meta> = entries
            .flatten()
            .filter_map(|e| self.read_meta(e.file_name().to_str()?))
            .collect();
        out.sort_by_key(|m| std::cmp::Reverse(m.fetched_at));
        out
    }

    pub fn record_api_call(&self) {
        let _guard = USAGE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let month = month_of(now_secs());
        let mut usage = self.read_usage();
        if usage.month != month {
            usage = Usage { month, calls: 0 };
        }
        usage.calls += 1;
        if let Ok(bytes) = serde_json::to_vec(&usage) {
            let _ = atomic_write(&self.root.join("usage.json"), &bytes);
        }
    }

    pub fn api_calls_this_month(&self) -> u32 {
        let usage = self.read_usage();
        if usage.month == month_of(now_secs()) {
            usage.calls
        } else {
            0
        }
    }

    fn read_usage(&self) -> Usage {
        fs::read(self.root.join("usage.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }
}

/// Node ids such as `12:34` are not portable file names.
fn file_name_for(node_id: &str) -> String {
    node_id
        .chars()
        .map(|c| match c {
            ':' => '-',
            c if c.is_ascii_alphanumeric() || c == '-' => c,
            _ => '_',
        })
        .collect()
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes).with_context(|| format!("cannot write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `YYYY-MM` (UTC) for a Unix timestamp.
fn month_of(secs: u64) -> String {
    // Civil-from-days, H. Hinnant.
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}")
}

/// Human-friendly age, e.g. `5m ago`.
pub fn ago(then: u64) -> String {
    let d = now_secs().saturating_sub(then);
    match d {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", d / 60),
        3600..86_400 => format!("{}h ago", d / 3600),
        _ => format!("{}d ago", d / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache(name: &str) -> Cache {
        let dir =
            std::env::temp_dir().join(format!("figma-lite-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Cache::at(dir).unwrap()
    }

    #[test]
    fn month_formatting() {
        assert_eq!(month_of(0), "1970-01");
        assert_eq!(month_of(1_798_675_200), "2026-12"); // 2026-12-31
        assert_eq!(month_of(1_772_323_200), "2026-03"); // 2026-03-01
    }

    #[test]
    fn node_ids_become_safe_file_names() {
        assert_eq!(file_name_for("12:34"), "12-34");
        assert_eq!(file_name_for("I1:2;3:4"), "I1-2_3-4");
    }

    #[test]
    fn document_roundtrip_and_recent() {
        let c = temp_cache("roundtrip");
        let meta = Meta {
            file_key: "KEY1234567890".into(),
            name: "File".into(),
            version: "1".into(),
            last_modified: String::new(),
            fetched_at: 10,
        };
        c.write_document("KEY1234567890", b"{}", &meta).unwrap();
        c.write_svg("KEY1234567890", "1:2", b"<svg/>").unwrap();
        assert!(c.svg_path("KEY1234567890", "1:2").exists());
        assert_eq!(c.read_meta("KEY1234567890").unwrap().name, "File");
        assert_eq!(c.recent().len(), 1);
        c.clear_svgs("KEY1234567890").unwrap();
        assert!(!c.svg_path("KEY1234567890", "1:2").exists());
        let _ = fs::remove_dir_all(c.root());
    }

    #[test]
    fn counts_api_calls() {
        let c = temp_cache("usage");
        assert_eq!(c.api_calls_this_month(), 0);
        c.record_api_call();
        c.record_api_call();
        assert_eq!(c.api_calls_this_month(), 2);
        let _ = fs::remove_dir_all(c.root());
    }
}
