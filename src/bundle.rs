//! `.framelens` bundles: a cached file packed into one ZIP to move it to another
//! computer, where it opens without a token or any Figma API call.
//!
//! ```text
//! manifest.json         format, file key, name, Figma version, export time, …
//! document.json.gz      the file (or the skeleton of a large file)
//! pages/*.json.gz       layers of loaded pages (large files)
//! svg/*.svgz            frame previews (optional)
//! translations/<l>.json translations of this file's text, per language
//! ```
//!
//! Entries are already gzipped, so they are stored without recompression.
//! Never contains the Figma token. Importing treats the bundle as untrusted:
//! only the entry names above are extracted, with sizes capped, and the file
//! key is validated before it becomes a folder name.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::cache::{self, Cache, Meta, atomic_write};

pub const EXTENSION: &str = "framelens";
/// Bundles exported before the rename (Figma Lite) still import.
pub const LEGACY_EXTENSION: &str = "figlite";
const FORMAT: &str = "framelens-bundle";
const LEGACY_FORMAT: &str = "figma-lite-bundle";
const FORMAT_VERSION: u32 = 1;
/// Limits for untrusted bundles.
const MAX_ENTRY: u64 = 2 << 30;
const MAX_TOTAL: u64 = 8 << 30;
/// Decompressed size of one gzipped entry (a page of layers can be 100s of MB).
const MAX_UNPACKED: u64 = 4 << 30;
/// One language's translations of one file.
const MAX_TRANSLATIONS: u64 = 16 << 20;

/// Imports are rare; doing one at a time keeps two imports of the same file
/// from mixing their files.
static IMPORT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub format_version: u32,
    pub app_version: String,
    pub file_key: String,
    pub name: String,
    pub version: String,
    pub last_modified: String,
    /// When the data was fetched from Figma (Unix seconds).
    pub fetched_at: u64,
    pub exported_at: u64,
    /// Large file: only `pages_loaded` have their layers.
    pub partial: bool,
    pub pages_loaded: Vec<String>,
    pub previews: usize,
    pub translations: Vec<String>,
}

/// What to put in a bundle.
pub struct ExportRequest {
    pub meta: Meta,
    /// Ids of pages whose layers are available.
    pub pages_loaded: Vec<String>,
    /// Layer names and text of the file, to pick its translations.
    pub strings: HashSet<String>,
    pub previews: bool,
    pub dest: PathBuf,
}

pub struct Exported {
    pub path: PathBuf,
    pub bytes: u64,
    pub previews: usize,
}

/// Writes a bundle of a cached file to `req.dest` (atomically).
pub fn export(cache: &Cache, req: &ExportRequest) -> Result<Exported> {
    let key = &req.meta.file_key;
    cache.migrate(key)?;
    let entries = cache.file_entries(key, req.previews);
    if !entries.iter().any(|(name, ..)| name == "document.json.gz") {
        bail!("this file is not cached");
    }
    let previews = entries
        .iter()
        .filter(|(n, ..)| n.starts_with("svg/"))
        .count();
    let translations = file_translations(&cache.translations_dir(), &req.strings);
    let manifest = Manifest {
        format: FORMAT.into(),
        format_version: FORMAT_VERSION,
        app_version: env!("CARGO_PKG_VERSION").into(),
        file_key: key.clone(),
        name: req.meta.name.clone(),
        version: req.meta.version.clone(),
        last_modified: req.meta.last_modified.clone(),
        fetched_at: req.meta.fetched_at,
        exported_at: cache::now_secs(),
        partial: req.meta.partial,
        pages_loaded: req.pages_loaded.clone(),
        previews,
        translations: translations.keys().cloned().collect(),
    };

    let tmp = temp_sibling(&req.dest);
    let result = (|| -> Result<()> {
        let mut zip = ZipWriter::new(BufWriter::new(File::create(&tmp)?));
        let stored = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true);
        let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file("manifest.json", deflated)?;
        zip.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
        for (name, path, _) in &entries {
            zip.start_file(name.as_str(), stored)?;
            io::copy(&mut File::open(path)?, &mut zip)
                .with_context(|| format!("cannot read {}", path.display()))?;
        }
        for (lang, map) in &translations {
            zip.start_file(format!("translations/{lang}.json"), deflated)?;
            zip.write_all(&serde_json::to_vec(map)?)?;
        }
        zip.finish()?.flush()?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("cannot write {}", req.dest.display()));
    }
    fs::rename(&tmp, &req.dest).with_context(|| format!("cannot write {}", req.dest.display()))?;
    let bytes = fs::metadata(&req.dest).map_or(0, |m| m.len());
    Ok(Exported {
        path: req.dest.clone(),
        bytes,
        previews,
    })
}

/// `<dir>/.<name>.tmp`, next to `path` so the final rename stays on one volume.
fn temp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map_or_else(|| "bundle".into(), |n| n.to_string_lossy().into_owned());
    path.with_file_name(format!(".{name}.tmp"))
}

/// The cached translations of `strings`, per language.
fn file_translations(
    dir: &Path,
    strings: &HashSet<String>,
) -> std::collections::BTreeMap<String, HashMap<String, String>> {
    let mut out = std::collections::BTreeMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(lang) = name
            .to_str()
            .and_then(|n| n.strip_suffix(".json"))
            .filter(|l| valid_language(l))
        else {
            continue;
        };
        let Some(map) = fs::read(e.path())
            .ok()
            .and_then(|b| serde_json::from_slice::<HashMap<String, String>>(&b).ok())
        else {
            continue;
        };
        let mine: HashMap<String, String> = map
            .into_iter()
            .filter(|(k, _)| strings.contains(k))
            .collect();
        if !mine.is_empty() {
            out.insert(lang.to_owned(), mine);
        }
    }
    out
}

/// A newer copy of the file is already cached; importing would replace it.
#[derive(Debug)]
pub struct Conflict {
    pub existing: Meta,
    pub incoming: Manifest,
}

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "this computer has a newer copy of \"{}\" (modified {}) than the bundle (modified {})",
            self.existing.name, self.existing.last_modified, self.incoming.last_modified
        )
    }
}

impl std::error::Error for Conflict {}

#[derive(Debug)]
pub struct Imported {
    pub manifest: Manifest,
}

/// Figma file keys are alphanumeric; anything else must not become a folder.
fn valid_key(key: &str) -> bool {
    (1..=64).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// File names written by the cache: `12-34.svgz`, `0-1~0.json.gz`.
fn valid_stem(stem: &str) -> bool {
    (1..=200).contains(&stem.len())
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'~'))
}

/// Only the languages the app offers: anything else in `translations/`
/// (such as the translator's own `settings.json`) is not a translation map.
fn valid_language(lang: &str) -> bool {
    crate::translate::LANGUAGES
        .iter()
        .any(|(code, _)| *code == lang)
}

/// Where a bundle entry goes inside the file's cache folder, if anywhere.
fn target_of(name: &str) -> Option<String> {
    if name == "document.json.gz" {
        return Some(name.to_owned());
    }
    let (dir, file) = name.split_once('/')?;
    let ok = match dir {
        "pages" => file.strip_suffix(".json.gz").is_some_and(valid_stem),
        "svg" => file.strip_suffix(".svgz").is_some_and(valid_stem),
        _ => false,
    };
    ok.then(|| name.to_owned())
}

/// Reads at most `limit` bytes; more is an error.
fn read_limited(r: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    r.take(limit + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        bail!("bundle entry is too large");
    }
    Ok(buf)
}

/// Reads a bundle's manifest without extracting anything.
#[cfg(test)]
fn read_manifest(path: &Path) -> Result<Manifest> {
    let mut zip =
        ZipArchive::new(File::open(path)?).context("not a .framelens bundle (not a ZIP file)")?;
    manifest_of(&mut zip)
}

fn manifest_of<R: Read + io::Seek>(zip: &mut ZipArchive<R>) -> Result<Manifest> {
    let entry = zip
        .by_name("manifest.json")
        .context("not a .framelens bundle (no manifest.json)")?;
    let m: Manifest = serde_json::from_slice(&read_limited(entry, 1 << 20)?)
        .context("not a .framelens bundle (invalid manifest.json)")?;
    if m.format != FORMAT && m.format != LEGACY_FORMAT {
        bail!("not a .framelens bundle");
    }
    if m.format_version > FORMAT_VERSION {
        bail!(
            "this bundle needs a newer Framelens (bundle format {}, this app reads {FORMAT_VERSION})",
            m.format_version
        );
    }
    if !valid_key(&m.file_key) {
        bail!("invalid file key in bundle");
    }
    Ok(m)
}

/// Unpacks a bundle into the cache. Fails with [`Conflict`] when a newer copy
/// of the file is cached, unless `replace_newer`. The same version is merged
/// (the bundle's files win, other cached pages and previews are kept); any
/// other version replaces the cached copy.
pub fn import(cache: &Cache, path: &Path, replace_newer: bool) -> Result<Imported> {
    let mut zip = ZipArchive::new(
        File::open(path).with_context(|| format!("cannot open {}", path.display()))?,
    )
    .context("not a .framelens bundle (not a ZIP file)")?;
    let manifest = manifest_of(&mut zip)?;
    let key = manifest.file_key.clone();
    let _lock = IMPORT_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let existing = cache.read_meta(&key).filter(|_| cache.has_document(&key));
    let same_version = existing
        .as_ref()
        .is_some_and(|e| e.version == manifest.version && e.partial == manifest.partial);
    // Replacing would lose something: a newer copy, or every page of the same
    // version when the bundle only carries some (large file).
    let loses_data = existing.as_ref().is_some_and(|e| {
        e.last_modified > manifest.last_modified
            || (e.version == manifest.version && !e.partial && manifest.partial)
    });
    if let Some(e) = &existing
        && !same_version
        && !replace_newer
        && loses_data
    {
        return Err(Conflict {
            existing: e.clone(),
            incoming: manifest,
        }
        .into());
    }

    // Extract into a staging folder first: a broken bundle leaves the cache alone.
    let staging = cache
        .root()
        .join("import")
        .join(format!("{key}-{}", std::process::id()));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;
    let result = (|| -> Result<HashMap<String, HashMap<String, String>>> {
        let mut total = 0u64;
        let mut translations = HashMap::new();
        let mut has_document = false;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            let name = entry.name()?.into_owned();
            if let Some(lang) = name
                .strip_prefix("translations/")
                .and_then(|f| f.strip_suffix(".json"))
                .filter(|l| valid_language(l))
            {
                let bytes = read_limited(&mut entry, MAX_TRANSLATIONS)?;
                total += bytes.len() as u64;
                if total > MAX_TOTAL {
                    bail!("bundle is too large");
                }
                let map: HashMap<String, String> = serde_json::from_slice(&bytes)
                    .with_context(|| format!("invalid {name} in bundle"))?;
                translations.insert(lang.to_owned(), map);
                continue;
            }
            let Some(target) = target_of(&name) else {
                continue; // manifest.json, or something this app does not know
            };
            let size = entry.size();
            total += size;
            if size > MAX_ENTRY || total > MAX_TOTAL {
                bail!("bundle is too large");
            }
            let bytes = read_limited(&mut entry, size)?;
            check_gzip(&bytes).with_context(|| format!("{name} in bundle is not valid"))?;
            has_document |= target == "document.json.gz";
            let dest = staging.join(&target);
            if let Some(dir) = dest.parent() {
                fs::create_dir_all(dir)?;
            }
            fs::write(&dest, bytes)?;
        }
        if !has_document {
            bail!("bundle has no document.json.gz");
        }
        Ok(translations)
    })();
    let translations = match result {
        Ok(t) => t,
        Err(e) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(e);
        }
    };

    let dir = cache.file_dir(&key);
    if same_version {
        merge_into(&staging, &dir)?;
        let _ = fs::remove_dir_all(&staging);
    } else {
        replace_dir(&staging, &dir)?;
    }
    let fetched_at = existing
        .filter(|_| same_version)
        .map_or(manifest.fetched_at, |e| {
            e.fetched_at.max(manifest.fetched_at)
        });
    cache.write_meta(&Meta {
        file_key: key,
        name: manifest.name.clone(),
        version: manifest.version.clone(),
        last_modified: manifest.last_modified.clone(),
        fetched_at,
        partial: manifest.partial,
    })?;
    merge_translations(&cache.translations_dir(), translations)?;
    let _ = fs::remove_dir(cache.root().join("import"));
    Ok(Imported { manifest })
}

/// Whole, well-formed gzip data that does not expand past [`MAX_UNPACKED`]
/// (the app decompresses cached files fully when it opens them).
fn check_gzip(bytes: &[u8]) -> Result<()> {
    if !bytes.starts_with(&[0x1f, 0x8b]) {
        bail!("not gzip data");
    }
    let n = io::copy(
        &mut flate2::read::GzDecoder::new(bytes).take(MAX_UNPACKED + 1),
        &mut io::sink(),
    )
    .context("corrupt gzip data")?;
    if n > MAX_UNPACKED {
        bail!("expands to more than {} GiB", MAX_UNPACKED >> 30);
    }
    Ok(())
}

/// Moves every file of `from` into `to`, overwriting same-named ones.
fn merge_into(from: &Path, to: &Path) -> Result<()> {
    for sub in ["", "pages", "svg"] {
        let Ok(entries) = fs::read_dir(from.join(sub)) else {
            continue;
        };
        fs::create_dir_all(to.join(sub))?;
        for e in entries.flatten() {
            if e.file_type()?.is_file() {
                fs::rename(e.path(), to.join(sub).join(e.file_name()))?;
            }
        }
    }
    Ok(())
}

/// Swaps `to` for `from`, restoring the old folder if the swap fails.
fn replace_dir(from: &Path, to: &Path) -> Result<()> {
    let old = to.with_file_name(format!(
        "{}.old",
        to.file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    ));
    if old.exists() {
        fs::remove_dir_all(&old)?;
    }
    let had_old = to.exists();
    if had_old {
        fs::rename(to, &old)?;
    }
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Err(e) = fs::rename(from, to) {
        if had_old {
            let _ = fs::rename(&old, to);
        }
        return Err(e).context("cannot install the imported file");
    }
    if had_old {
        let _ = fs::remove_dir_all(&old);
    }
    Ok(())
}

/// Adds imported translations; translations already on this computer win.
fn merge_translations(
    dir: &Path,
    incoming: HashMap<String, HashMap<String, String>>,
) -> Result<()> {
    for (lang, map) in incoming {
        if map.is_empty() {
            continue;
        }
        let path = dir.join(format!("{lang}.json"));
        let mut current: HashMap<String, String> = fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        for (k, v) in map {
            current.entry(k).or_insert(v);
        }
        fs::create_dir_all(dir)?;
        atomic_write(&path, &serde_json::to_vec(&current)?)?;
    }
    Ok(())
}

/// A file name for the bundle of a file called `name`.
pub fn default_file_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim().trim_matches('.');
    format!(
        "{}.{EXTENSION}",
        if clean.is_empty() {
            "figma-file"
        } else {
            clean
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("framelens-bundle-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn meta(key: &str, version: &str, modified: &str) -> Meta {
        Meta {
            file_key: key.into(),
            name: "Demo".into(),
            version: version.into(),
            last_modified: modified.into(),
            fetched_at: 100,
            partial: true,
        }
    }

    /// A cached file with one page chunk, one preview and a translation.
    fn seeded(name: &str) -> (PathBuf, Cache) {
        let dir = temp(name);
        let cache = Cache::at(dir.join("cache")).unwrap();
        let m = meta("KEY1", "7", "2026-12-01T00:00:00Z");
        cache
            .write_document("KEY1", br#"{"document":{}}"#, &m)
            .unwrap();
        cache
            .write_page_chunk("KEY1", "0:1", 0, b"{\"page\":1}")
            .unwrap();
        cache.write_svg("KEY1", "1:2", b"<svg/>").unwrap();
        fs::create_dir_all(cache.translations_dir()).unwrap();
        fs::write(
            cache.translations_dir().join("en.json"),
            r#"{"你好":"Hello","别的":"Other"}"#,
        )
        .unwrap();
        (dir, cache)
    }

    fn request(cache_meta: Meta, dest: PathBuf, previews: bool) -> ExportRequest {
        ExportRequest {
            meta: cache_meta,
            pages_loaded: vec!["0:1".into()],
            strings: ["你好".to_owned()].into(),
            previews,
            dest,
        }
    }

    #[test]
    fn round_trip_to_another_cache() {
        let (dir, cache) = seeded("roundtrip");
        let dest = dir.join("Demo.framelens");
        let m = cache.read_meta("KEY1").unwrap();
        let out = export(&cache, &request(m, dest.clone(), true)).unwrap();
        assert_eq!(out.previews, 1);
        assert!(!temp_sibling(&dest).exists());

        let manifest = read_manifest(&dest).unwrap();
        assert_eq!(manifest.file_key, "KEY1");
        assert_eq!(manifest.translations, ["en"]);

        let other = Cache::at(dir.join("other")).unwrap();
        let imported = import(&other, &dest, false).unwrap();
        assert_eq!(imported.manifest.name, "Demo");
        assert_eq!(other.read_document("KEY1").unwrap(), br#"{"document":{}}"#);
        assert_eq!(
            other.read_page_chunks("KEY1").collect::<Vec<_>>(),
            [b"{\"page\":1}".to_vec()]
        );
        assert_eq!(
            cache::read_file(&other.svg_path("KEY1", "1:2")).unwrap(),
            b"<svg/>"
        );
        let meta = other.read_meta("KEY1").unwrap();
        assert!(meta.partial);
        assert_eq!(meta.fetched_at, 100);
        // Only this file's strings travel.
        let tr = fs::read_to_string(other.translations_dir().join("en.json")).unwrap();
        assert!(tr.contains("Hello") && !tr.contains("Other"));
        assert!(!other.root().join("import").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn previews_are_optional() {
        let (dir, cache) = seeded("nopreviews");
        let dest = dir.join("x.framelens");
        let m = cache.read_meta("KEY1").unwrap();
        assert_eq!(
            export(&cache, &request(m, dest.clone(), false))
                .unwrap()
                .previews,
            0
        );
        let other = Cache::at(dir.join("other")).unwrap();
        import(&other, &dest, false).unwrap();
        assert!(!other.svg_path("KEY1", "1:2").exists());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn newer_cached_copy_needs_confirmation() {
        let (dir, cache) = seeded("conflict");
        let dest = dir.join("x.framelens");
        let m = cache.read_meta("KEY1").unwrap();
        export(&cache, &request(m, dest.clone(), true)).unwrap();

        let other = Cache::at(dir.join("other")).unwrap();
        other
            .write_document(
                "KEY1",
                b"{\"newer\":1}",
                &meta("KEY1", "9", "2026-12-09T00:00:00Z"),
            )
            .unwrap();
        let err = import(&other, &dest, false).unwrap_err();
        assert!(err.downcast_ref::<Conflict>().is_some());
        assert_eq!(other.read_document("KEY1").unwrap(), b"{\"newer\":1}");
        import(&other, &dest, true).unwrap();
        assert_eq!(other.read_document("KEY1").unwrap(), br#"{"document":{}}"#);
        assert_eq!(other.read_meta("KEY1").unwrap().version, "7");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn partial_bundle_does_not_silently_replace_full_copy() {
        let (dir, cache) = seeded("partial");
        let dest = dir.join("x.framelens");
        let m = cache.read_meta("KEY1").unwrap(); // partial, version 7
        export(&cache, &request(m.clone(), dest.clone(), false)).unwrap();
        let other = Cache::at(dir.join("other")).unwrap();
        let full = Meta {
            partial: false,
            ..m
        };
        other
            .write_document("KEY1", b"{\"full\":1}", &full)
            .unwrap();
        let err = import(&other, &dest, false).unwrap_err();
        assert!(err.downcast_ref::<Conflict>().is_some());
        assert_eq!(other.read_document("KEY1").unwrap(), b"{\"full\":1}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn same_version_merges() {
        let (dir, cache) = seeded("merge");
        let dest = dir.join("x.framelens");
        let m = cache.read_meta("KEY1").unwrap();
        export(&cache, &request(m.clone(), dest.clone(), true)).unwrap();
        let other = Cache::at(dir.join("other")).unwrap();
        other
            .write_document("KEY1", br#"{"document":{}}"#, &m)
            .unwrap();
        other.write_svg("KEY1", "5:5", b"<svg id='mine'/>").unwrap();
        import(&other, &dest, false).unwrap();
        assert!(other.svg_path("KEY1", "5:5").exists(), "kept");
        assert!(other.svg_path("KEY1", "1:2").exists(), "added");
        let _ = fs::remove_dir_all(dir);
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut zip = ZipWriter::new(File::create(path).unwrap());
        for (name, bytes) in entries {
            zip.start_file(*name, SimpleFileOptions::default()).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    fn manifest_json(key: &str) -> Vec<u8> {
        serde_json::to_vec(&Manifest {
            format: FORMAT.into(),
            format_version: 1,
            app_version: "0".into(),
            file_key: key.into(),
            name: "Evil".into(),
            version: "1".into(),
            last_modified: String::new(),
            fetched_at: 0,
            exported_at: 0,
            partial: false,
            pages_loaded: vec![],
            previews: 0,
            translations: vec![],
        })
        .unwrap()
    }

    #[test]
    fn rejects_hostile_bundles() {
        let dir = temp("hostile");
        let cache = Cache::at(dir.join("cache")).unwrap();
        let gz = {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(b"{}").unwrap();
            e.finish().unwrap()
        };

        // Path traversal through the file key.
        let p = dir.join("key.framelens");
        write_zip(
            &p,
            &[
                ("manifest.json", &manifest_json("../../etc")),
                ("document.json.gz", &gz),
            ],
        );
        assert!(import(&cache, &p, false).is_err());

        // Path traversal through entry names is ignored, not extracted.
        let p = dir.join("names.framelens");
        write_zip(
            &p,
            &[
                ("manifest.json", &manifest_json("GOOD1")),
                ("document.json.gz", &gz),
                ("../../escape.json.gz", &gz),
                ("svg/../../escape.svgz", &gz),
                ("pages/a/b.json.gz", &gz),
                ("translations/../x.json", b"{}"),
            ],
        );
        import(&cache, &p, false).unwrap();
        assert!(!dir.join("escape.json.gz").exists());
        assert!(!cache.root().join("escape.svgz").exists());
        assert!(!cache.root().join("files").join("escape.json.gz").exists());

        // The translator's settings file is not a language.
        let p = dir.join("settings.framelens");
        fs::create_dir_all(cache.translations_dir()).unwrap();
        fs::write(
            cache.translations_dir().join("settings.json"),
            br#"{"enabled":true,"target":"vi"}"#,
        )
        .unwrap();
        write_zip(
            &p,
            &[
                ("manifest.json", &manifest_json("GOOD4")),
                ("document.json.gz", &gz),
                ("translations/settings.json", br#"{"x":"y"}"#),
            ],
        );
        import(&cache, &p, false).unwrap();
        assert!(
            fs::read_to_string(cache.translations_dir().join("settings.json"))
                .unwrap()
                .contains("enabled")
        );

        // A gzip bomb (or corrupt gzip) is refused before it reaches the cache.
        let p = dir.join("corrupt.framelens");
        write_zip(
            &p,
            &[
                ("manifest.json", &manifest_json("GOOD5")),
                ("document.json.gz", &[0x1f, 0x8b, 1, 2, 3]),
            ],
        );
        assert!(import(&cache, &p, false).is_err());
        assert!(!cache.file_dir("GOOD5").exists());

        // Not a bundle.
        let p = dir.join("plain.framelens");
        write_zip(&p, &[("hello.txt", b"hi")]);
        assert!(import(&cache, &p, false).is_err());
        fs::write(dir.join("junk.framelens"), b"not a zip").unwrap();
        assert!(import(&cache, &dir.join("junk.framelens"), false).is_err());

        // Newer format.
        let mut m: Manifest = serde_json::from_slice(&manifest_json("GOOD2")).unwrap();
        m.format_version = 99;
        let p = dir.join("future.framelens");
        write_zip(
            &p,
            &[
                ("manifest.json", &serde_json::to_vec(&m).unwrap()),
                ("document.json.gz", &gz),
            ],
        );
        let err = import(&cache, &p, false).unwrap_err().to_string();
        assert!(err.contains("newer Framelens"), "{err}");

        // Missing document leaves no trace.
        let p = dir.join("nodoc.framelens");
        write_zip(&p, &[("manifest.json", &manifest_json("GOOD3"))]);
        assert!(import(&cache, &p, false).is_err());
        assert!(!cache.file_dir("GOOD3").exists());
        let _ = fs::remove_dir_all(dir);
    }

    /// Exports a real cached file and imports it into a scratch cache:
    /// `FRAMELENS_REAL_CACHE=<cache dir> FRAMELENS_REAL_KEY=<key>
    ///  FRAMELENS_REAL_OUT=<dir> cargo test real_bundle -- --ignored`
    #[test]
    #[ignore = "needs a real cache (FRAMELENS_REAL_CACHE, FRAMELENS_REAL_KEY, FRAMELENS_REAL_OUT)"]
    fn real_bundle_round_trip() {
        let var = |k| std::env::var(k).unwrap();
        let cache = Cache::at(var("FRAMELENS_REAL_CACHE").into()).unwrap();
        let key = var("FRAMELENS_REAL_KEY");
        let out = PathBuf::from(var("FRAMELENS_REAL_OUT"));
        let dest = out.join("real.framelens");
        let meta = cache.read_meta(&key).unwrap();
        let t = std::time::Instant::now();
        let e = export(&cache, &request(meta.clone(), dest.clone(), true)).unwrap();
        eprintln!(
            "export: {} bytes, {} previews, {:?}",
            e.bytes,
            e.previews,
            t.elapsed()
        );
        let other = Cache::at(out.join("imported-cache")).unwrap();
        let t = std::time::Instant::now();
        import(&other, &dest, false).unwrap();
        eprintln!("import: {:?}", t.elapsed());
        assert_eq!(other.read_meta(&key).unwrap().version, meta.version);
        assert_eq!(
            other.file_entries(&key, true).len(),
            cache.file_entries(&key, true).len()
        );
    }

    #[test]
    fn imports_bundles_from_before_the_rename() {
        let (dir, cache) = seeded("legacy");
        let dest = dir.join("old.figlite");
        let m = cache.read_meta("KEY1").unwrap();
        export(&cache, &request(m, dest.clone(), false)).unwrap();
        // Rewrite the manifest as Figma Lite wrote it.
        let mut zip = ZipArchive::new(File::open(&dest).unwrap()).unwrap();
        let mut manifest = manifest_of(&mut zip).unwrap();
        manifest.format = LEGACY_FORMAT.into();
        let doc = read_limited(zip.by_name("document.json.gz").unwrap(), 1 << 20).unwrap();
        write_zip(
            &dest,
            &[
                ("manifest.json", &serde_json::to_vec(&manifest).unwrap()),
                ("document.json.gz", &doc),
            ],
        );
        let other = Cache::at(dir.join("other")).unwrap();
        assert_eq!(
            import(&other, &dest, false).unwrap().manifest.file_key,
            "KEY1"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn names_and_keys() {
        assert!(valid_key("aBcDeFgHiJkLmNoPqRsTuV"));
        assert!(!valid_key("a/b") && !valid_key("..") && !valid_key(""));
        assert_eq!(
            target_of("svg/12-34.svgz").as_deref(),
            Some("svg/12-34.svgz")
        );
        assert_eq!(
            target_of("pages/0-1~0.json.gz").as_deref(),
            Some("pages/0-1~0.json.gz")
        );
        assert_eq!(target_of("svg/../x.svgz"), None);
        assert_eq!(target_of("meta.json"), None);
        assert_eq!(
            default_file_name("Shop App_V5.0"),
            "Shop App_V5.0.framelens"
        );
        assert_eq!(default_file_name("a/b:c"), "a_b_c.framelens");
        assert_eq!(default_file_name(".."), "figma-file.framelens");
    }
}
