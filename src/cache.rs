//! On-disk cache: one folder per Figma file holding the file JSON, its metadata
//! and SVG renders of top-level frames. Also counts API calls per month.
//!
//! JSON and SVG compress about tenfold, so they are stored gzipped
//! (`.json.gz`, `.svgz`). Caches written uncompressed by older builds are
//! converted in place by [`Cache::migrate`], without new API calls.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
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
    /// Too large for one request: `document.json` is a skeleton (pages and
    /// top-level nodes) and page layers are cached separately as chunks.
    #[serde(default)]
    pub partial: bool,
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
    /// `FRAMELENS_CACHE_DIR` overrides the platform cache directory.
    pub fn open() -> Result<Self> {
        if let Some(dir) = config::env_var("CACHE_DIR") {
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

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn file_dir(&self, key: &str) -> PathBuf {
        self.root.join("files").join(key)
    }

    fn document_path(&self, key: &str) -> PathBuf {
        self.file_dir(key).join("document.json.gz")
    }

    pub fn has_document(&self, key: &str) -> bool {
        self.document_path(key).exists() || self.file_dir(key).join("document.json").exists()
    }

    /// The cached file JSON, decompressed.
    pub fn read_document(&self, key: &str) -> Result<Vec<u8>> {
        let path = self.document_path(key);
        let path = if path.exists() {
            path
        } else {
            self.file_dir(key).join("document.json")
        };
        read_file(&path).with_context(|| format!("cannot read {}", path.display()))
    }

    /// Compresses files cached uncompressed by older builds. Returns whether
    /// there was anything to convert.
    pub fn migrate(&self, key: &str) -> Result<bool> {
        let mut legacy = Vec::new();
        let doc = self.file_dir(key).join("document.json");
        if doc.exists() {
            legacy.push((doc, self.document_path(key)));
        }
        for (dir, from, to) in [
            (self.pages_dir(key), "json", "json.gz"),
            (self.svg_dir(key), "svg", "svgz"),
        ] {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for p in entries.flatten().map(|e| e.path()) {
                if p.extension().is_some_and(|x| x == from) {
                    let target = p.with_extension(to);
                    legacy.push((p, target));
                }
            }
        }
        for (from, to) in &legacy {
            let bytes =
                fs::read(from).with_context(|| format!("cannot read {}", from.display()))?;
            atomic_write(to, &gzip(&bytes)?)?;
            fs::remove_file(from)?;
        }
        Ok(!legacy.is_empty())
    }

    fn meta_path(&self, key: &str) -> PathBuf {
        self.file_dir(key).join("meta.json")
    }

    fn svg_dir(&self, key: &str) -> PathBuf {
        self.file_dir(key).join("svg")
    }

    fn pages_dir(&self, key: &str) -> PathBuf {
        self.file_dir(key).join("pages")
    }

    fn chunk_prefix(page_id: &str) -> String {
        format!("{}~", file_name_for(page_id))
    }

    /// Saves part `n` of a page's layers (a `GET /v1/files/:key?ids=…` response).
    pub fn write_page_chunk(&self, key: &str, page_id: &str, n: usize, bytes: &[u8]) -> Result<()> {
        let dir = self.pages_dir(key);
        fs::create_dir_all(&dir)?;
        atomic_write(
            &dir.join(format!("{}{n}.json.gz", Self::chunk_prefix(page_id))),
            &gzip(bytes)?,
        )
    }

    /// All cached page chunks of a file, read one at a time so only one
    /// (possibly 100+ MB) chunk is in memory at once.
    pub fn read_page_chunks(&self, key: &str) -> impl Iterator<Item = Vec<u8>> {
        let mut paths: Vec<PathBuf> = fs::read_dir(self.pages_dir(key))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.to_string_lossy();
                name.ends_with(".json") || name.ends_with(".json.gz")
            })
            .collect();
        paths.sort();
        paths.into_iter().filter_map(|p| read_file(&p).ok())
    }

    /// Removes the chunks of one page, or of every page when `page_id` is `None`.
    pub fn clear_page_chunks(&self, key: &str, page_id: Option<&str>) -> Result<()> {
        let dir = self.pages_dir(key);
        let Ok(entries) = fs::read_dir(&dir) else {
            return Ok(());
        };
        let prefix = page_id.map(Self::chunk_prefix);
        for e in entries.flatten() {
            let name = e.file_name();
            if prefix
                .as_deref()
                .is_none_or(|p| name.to_string_lossy().starts_with(p))
            {
                fs::remove_file(e.path())?;
            }
        }
        Ok(())
    }

    /// SVG of one layer fetched on request (MCP `get_node_svg`), apart from
    /// the frame previews (and not part of bundles).
    pub fn node_svg_path(&self, key: &str, node_id: &str) -> PathBuf {
        self.svg_dir(key)
            .join("nodes")
            .join(format!("{}.svgz", file_name_for(node_id)))
    }

    pub fn write_node_svg(&self, key: &str, node_id: &str, bytes: &[u8]) -> Result<()> {
        let path = self.node_svg_path(key, node_id);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        atomic_write(&path, &gzip(bytes)?)
    }

    pub fn svg_path(&self, key: &str, node_id: &str) -> PathBuf {
        self.svg_dir(key)
            .join(format!("{}.svgz", file_name_for(node_id)))
    }

    /// Cached translations, one JSON map per language.
    pub fn translations_dir(&self) -> PathBuf {
        self.root.join("translations")
    }

    /// The files of a cached file worth carrying to another computer, as
    /// (path inside the file's folder, absolute path, size): the document,
    /// page chunks and, with `previews`, frame SVGs. Call [`Cache::migrate`]
    /// first so everything is compressed.
    pub fn file_entries(&self, key: &str, previews: bool) -> Vec<(String, PathBuf, u64)> {
        let mut out = Vec::new();
        let doc = self.document_path(key);
        if let Ok(m) = fs::metadata(&doc) {
            out.push(("document.json.gz".to_owned(), doc, m.len()));
        }
        let mut dirs = vec![("pages", self.pages_dir(key), ".json.gz")];
        if previews {
            dirs.push(("svg", self.svg_dir(key), ".svgz"));
        }
        for (prefix, dir, suffix) in dirs {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let mut files: Vec<(String, PathBuf, u64)> = entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_str()?.to_owned();
                    let len = e.metadata().ok()?.len();
                    name.ends_with(suffix)
                        .then(|| (format!("{prefix}/{name}"), e.path(), len))
                })
                .collect();
            files.sort();
            out.extend(files);
        }
        out
    }

    pub fn write_meta(&self, meta: &Meta) -> Result<()> {
        fs::create_dir_all(self.file_dir(&meta.file_key))?;
        atomic_write(
            &self.meta_path(&meta.file_key),
            &serde_json::to_vec_pretty(meta)?,
        )
    }

    pub fn read_meta(&self, key: &str) -> Option<Meta> {
        serde_json::from_slice(&fs::read(self.meta_path(key)).ok()?).ok()
    }

    pub fn write_document(&self, key: &str, bytes: &[u8], meta: &Meta) -> Result<()> {
        fs::create_dir_all(self.file_dir(key))?;
        atomic_write(&self.document_path(key), &gzip(bytes)?)?;
        let legacy = self.file_dir(key).join("document.json");
        if legacy.exists() {
            fs::remove_file(legacy)?;
        }
        atomic_write(&self.meta_path(key), &serde_json::to_vec_pretty(meta)?)
    }

    pub fn write_svg(&self, key: &str, node_id: &str, bytes: &[u8]) -> Result<()> {
        fs::create_dir_all(self.svg_dir(key))?;
        atomic_write(&self.svg_path(key, node_id), &gzip(bytes)?)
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

/// Fast compression: within ~15% of the default level's ratio at a few times
/// the speed, which matters for page chunks of 100 MB and more.
fn gzip(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut e = GzEncoder::new(Vec::with_capacity(bytes.len() / 8), Compression::fast());
    e.write_all(bytes)?;
    Ok(e.finish()?)
}

/// Reads a cached file, decompressing it when it is gzipped.
pub fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        return Ok(bytes);
    }
    // The gzip trailer holds the uncompressed size (mod 4 GiB).
    let size = bytes
        .last_chunk::<4>()
        .map_or(0, |t| u32::from_le_bytes(*t) as usize);
    // Bounded: cached files may come from an untrusted bundle.
    const MAX: u64 = 4 << 30;
    let mut out = Vec::with_capacity(size.min(MAX as usize).max(bytes.len()));
    GzDecoder::new(&bytes[..])
        .take(MAX + 1)
        .read_to_end(&mut out)?;
    if out.len() as u64 > MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cached file is too large",
        ));
    }
    Ok(out)
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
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
            std::env::temp_dir().join(format!("framelens-test-{name}-{}", std::process::id()));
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
            partial: false,
        };
        c.write_document("KEY1234567890", b"{}", &meta).unwrap();
        assert_eq!(c.read_document("KEY1234567890").unwrap(), b"{}");
        c.write_svg("KEY1234567890", "1:2", b"<svg/>").unwrap();
        let svg = c.svg_path("KEY1234567890", "1:2");
        assert!(fs::read(&svg).unwrap().starts_with(&[0x1f, 0x8b]));
        assert_eq!(read_file(&svg).unwrap(), b"<svg/>");
        assert_eq!(c.read_meta("KEY1234567890").unwrap().name, "File");
        assert_eq!(c.recent().len(), 1);
        c.clear_svgs("KEY1234567890").unwrap();
        assert!(!c.svg_path("KEY1234567890", "1:2").exists());
        let _ = fs::remove_dir_all(c.root());
    }

    #[test]
    fn page_chunks() {
        let c = temp_cache("chunks");
        c.write_page_chunk("K", "0:1", 0, b"a").unwrap();
        c.write_page_chunk("K", "0:1", 1, b"b").unwrap();
        c.write_page_chunk("K", "0:12", 0, b"c").unwrap();
        assert_eq!(c.read_page_chunks("K").count(), 3);
        // "0:1" must not match the chunks of "0:12".
        c.clear_page_chunks("K", Some("0:1")).unwrap();
        assert_eq!(
            c.read_page_chunks("K").collect::<Vec<_>>(),
            vec![b"c".to_vec()]
        );
        c.clear_page_chunks("K", None).unwrap();
        assert!(c.read_page_chunks("K").next().is_none());
        let _ = fs::remove_dir_all(c.root());
    }

    #[test]
    fn migrates_uncompressed_cache() {
        let c = temp_cache("migrate");
        let dir = c.file_dir("K");
        fs::create_dir_all(dir.join("pages")).unwrap();
        fs::create_dir_all(dir.join("svg")).unwrap();
        fs::write(dir.join("document.json"), b"{\"a\":1}").unwrap();
        fs::write(dir.join("pages/0-1~0.json"), b"chunk").unwrap();
        fs::write(dir.join("svg/1-2.svg"), b"<svg/>").unwrap();
        assert!(c.has_document("K"));
        assert_eq!(c.read_document("K").unwrap(), b"{\"a\":1}");

        assert!(c.migrate("K").unwrap());
        assert!(!dir.join("document.json").exists());
        assert!(c.has_document("K"));
        assert_eq!(c.read_document("K").unwrap(), b"{\"a\":1}");
        assert_eq!(
            c.read_page_chunks("K").collect::<Vec<_>>(),
            vec![b"chunk".to_vec()]
        );
        assert_eq!(read_file(&c.svg_path("K", "1:2")).unwrap(), b"<svg/>");
        assert!(!c.migrate("K").unwrap());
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
