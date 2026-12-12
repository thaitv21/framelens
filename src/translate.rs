//! Machine translation of design text (layer names and text content) into
//! the developer's language.
//!
//! Strings are sent to Google Translate's public web endpoint in batches, on a
//! background thread, and every result is cached on disk per target language,
//! so each string is translated once, ever, across files.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, Sender, channel},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::progress::log;

const ENDPOINT: &str = "https://translate.googleapis.com/translate_a/t";
/// Per request: Google accepts many `q` values, but keep bodies small.
const BATCH_STRINGS: usize = 64;
const BATCH_CHARS: usize = 4_000;
/// Longer strings (articles, legal text) are not worth a request.
const MAX_LEN: usize = 2_000;

/// Target languages offered in the UI: (code, name).
pub const LANGUAGES: &[(&str, &str)] = &[
    ("en", "English"),
    ("vi", "Tiếng Việt"),
    ("zh-CN", "中文 (简体)"),
    ("zh-TW", "中文 (繁體)"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("th", "ไทย"),
    ("id", "Bahasa Indonesia"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("es", "Español"),
    ("pt", "Português"),
    ("ru", "Русский"),
];

pub fn language_name(code: &str) -> &str {
    LANGUAGES
        .iter()
        .find(|(c, _)| *c == code)
        .map_or(code, |(_, n)| n)
}

#[derive(Serialize, Deserialize)]
struct Settings {
    enabled: bool,
    target: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            target: "en".into(),
        }
    }
}

/// Results of one background run.
enum Update {
    Translated {
        target: String,
        pairs: Vec<(String, String)>,
    },
    Failed {
        target: String,
        strings: Vec<String>,
        error: String,
    },
    Done,
}

pub struct Translator {
    dir: PathBuf,
    settings: Settings,
    /// Source -> translation, for `settings.target`.
    map: HashMap<String, String>,
    pending: HashSet<String>,
    /// Failed this session; retried after restart or a language change.
    failed: HashSet<String>,
    running: bool,
    queue: Vec<String>,
    /// Bumped whenever what `get` returns may have changed.
    revision: usize,
    tx: Sender<Update>,
    rx: Receiver<Update>,
    ctx: egui::Context,
    pub error: Option<String>,
}

impl Translator {
    pub fn new(cache_root: &Path, ctx: egui::Context) -> Self {
        let dir = cache_root.join("translations");
        let settings: Settings = fs::read(dir.join("settings.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let (tx, rx) = channel();
        let mut t = Self {
            map: HashMap::new(),
            dir,
            settings,
            pending: HashSet::new(),
            failed: HashSet::new(),
            running: false,
            queue: Vec::new(),
            revision: 0,
            tx,
            rx,
            ctx,
            error: None,
        };
        t.map = t.load_map(&t.settings.target);
        t
    }

    pub fn enabled(&self) -> bool {
        self.settings.enabled
    }

    pub fn target(&self) -> &str {
        &self.settings.target
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.settings.enabled = on;
        self.revision += 1;
        self.error = None;
        self.save_settings();
    }

    pub fn set_target(&mut self, code: &str) {
        if code == self.settings.target {
            return;
        }
        self.settings.target = code.to_owned();
        self.map = self.load_map(code);
        self.revision += 1;
        self.pending.clear();
        self.failed.clear();
        self.queue.clear();
        self.error = None;
        self.save_settings();
    }

    /// Changes whenever translations arrive (to refresh derived views).
    pub fn revision(&self) -> usize {
        self.revision
    }

    /// Re-reads the cached translations (e.g. after an import added some).
    pub fn reload(&mut self) {
        self.map = self.load_map(&self.settings.target);
        self.revision += 1;
        self.failed.clear();
    }

    /// The translation of `s`, when translation is on and one is known.
    /// `None` also for strings already in the target language.
    pub fn get(&self, s: &str) -> Option<&str> {
        if !self.settings.enabled {
            return None;
        }
        self.map
            .get(s)
            .map(String::as_str)
            .filter(|t| t.trim() != s.trim())
    }

    /// Strings still being translated.
    pub fn pending(&self) -> usize {
        self.pending.len()
    }

    /// Queues strings that need translating (already known ones are skipped).
    pub fn request<'a>(&mut self, strings: impl IntoIterator<Item = &'a str>) {
        if !self.settings.enabled {
            return;
        }
        for s in strings {
            if needs_translation(s, &self.settings.target)
                && !self.map.contains_key(s)
                && !self.failed.contains(s)
                && self.pending.insert(s.to_owned())
            {
                self.queue.push(s.to_owned());
            }
        }
        self.start();
    }

    fn start(&mut self) {
        if self.running || self.queue.is_empty() {
            return;
        }
        self.running = true;
        let strings = std::mem::take(&mut self.queue);
        let target = self.settings.target.clone();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        log(&format!(
            "translate: {} string(s) to {target}",
            strings.len()
        ));
        let spawned = thread::Builder::new()
            .name("figma-lite-translate".into())
            .spawn(move || {
                run(&strings, &target, &tx, &ctx);
                let _ = tx.send(Update::Done);
                ctx.request_repaint();
            });
        if spawned.is_err() {
            self.running = false;
        }
    }

    /// Merges finished batches; call once per frame.
    pub fn poll(&mut self) {
        let mut changed = false;
        while let Ok(update) = self.rx.try_recv() {
            match update {
                Update::Translated { target, pairs } if target == self.settings.target => {
                    for (s, t) in pairs {
                        self.pending.remove(&s);
                        self.map.insert(s, t);
                    }
                    changed = true;
                }
                Update::Failed {
                    target,
                    strings,
                    error,
                } if target == self.settings.target => {
                    for s in strings {
                        self.pending.remove(&s);
                        self.failed.insert(s);
                    }
                    self.error = Some(error);
                }
                Update::Done => {
                    self.running = false;
                    self.start();
                }
                // A run for a language that is no longer selected.
                Update::Translated { .. } | Update::Failed { .. } => {}
            }
        }
        if changed {
            self.revision += 1;
            self.save_map();
        }
    }

    fn map_path(&self, target: &str) -> PathBuf {
        self.dir.join(format!("{target}.json"))
    }

    fn load_map(&self, target: &str) -> HashMap<String, String> {
        fs::read(self.map_path(target))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_map(&self) {
        let path = self.map_path(&self.settings.target);
        if let Err(e) = serde_json::to_vec(&self.map)
            .map_err(anyhow::Error::from)
            .and_then(|b| write(&path, &b))
        {
            log(&format!("translate: cannot save {}: {e:#}", path.display()));
        }
    }

    fn save_settings(&self) {
        if let Ok(b) = serde_json::to_vec_pretty(&self.settings) {
            let _ = write(&self.dir.join("settings.json"), &b);
        }
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Whether `s` should be sent for translation into `target`: it must hold
/// letters, and for English only text with non-ASCII letters (CJK, Thai, …)
/// is worth it, so English names and numbers cost nothing.
pub fn needs_translation(s: &str, target: &str) -> bool {
    let s = s.trim();
    if s.is_empty() || s.len() > MAX_LEN {
        return false;
    }
    if target == "en" {
        s.chars().any(|c| c.is_alphabetic() && !c.is_ascii())
    } else {
        s.chars().any(char::is_alphabetic)
    }
}

/// Groups strings into requests of bounded size.
fn batches(strings: &[String]) -> Vec<&[String]> {
    let mut out = Vec::new();
    let (mut start, mut chars) = (0, 0);
    for (i, s) in strings.iter().enumerate() {
        let n = s.chars().count();
        if i > start && (i - start >= BATCH_STRINGS || chars + n > BATCH_CHARS) {
            out.push(&strings[start..i]);
            (start, chars) = (i, 0);
        }
        chars += n;
    }
    if start < strings.len() {
        out.push(&strings[start..]);
    }
    out
}

fn run(strings: &[String], target: &str, tx: &Sender<Update>, ctx: &egui::Context) {
    let client = match reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send(Update::Failed {
                target: target.to_owned(),
                strings: strings.to_vec(),
                error: format!("Translation unavailable: {e}"),
            });
            return;
        }
    };
    let all = batches(strings);
    for (i, batch) in all.iter().enumerate() {
        match translate_batch(&client, batch, target) {
            Ok(out) => {
                let pairs = batch.iter().cloned().zip(out).collect();
                let _ = tx.send(Update::Translated {
                    target: target.to_owned(),
                    pairs,
                });
            }
            Err(e) => {
                log(&format!("translate: {e:#}"));
                // Give up on the rest of this run: the service is refusing or
                // unreachable, and hammering it would not help.
                let rest = all[i..].iter().flat_map(|b| b.iter().cloned()).collect();
                let _ = tx.send(Update::Failed {
                    target: target.to_owned(),
                    strings: rest,
                    error: format!("Translation failed: {e:#}"),
                });
                return;
            }
        }
        ctx.request_repaint();
    }
}

fn translate_batch(
    client: &reqwest::blocking::Client,
    batch: &[String],
    target: &str,
) -> Result<Vec<String>> {
    let form: Vec<(&str, &str)> = batch.iter().map(|s| ("q", s.as_str())).collect();
    let resp = client
        .post(ENDPOINT)
        .query(&[("client", "gtx"), ("sl", "auto"), ("tl", target)])
        .form(&form)
        .send()
        .context("cannot reach Google Translate")?;
    let status = resp.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        bail!("Google Translate is rate limiting requests; try again later");
    }
    if !status.is_success() {
        bail!("Google Translate answered HTTP {status}");
    }
    let body: Value = resp
        .json()
        .context("unexpected Google Translate response")?;
    let out = parse_response(&body, batch.len())?;
    Ok(out)
}

/// `[["text","zh-CN"], …]` (auto-detected source) or `["text", …]`; a single
/// string may also come back unwrapped.
fn parse_response(body: &Value, expected: usize) -> Result<Vec<String>> {
    let item = |v: &Value| -> Option<String> {
        match v {
            Value::String(s) => Some(s.clone()),
            Value::Array(a) => a.first()?.as_str().map(str::to_owned),
            _ => None,
        }
    };
    let out: Vec<String> = match body {
        Value::Array(items) if items.len() == expected => {
            items.iter().map(item).collect::<Option<_>>()
        }
        // One string, answered as ["text","zh-CN"].
        Value::Array(items) if expected == 1 && items.len() == 2 && items[1].is_string() => {
            item(&items[0]).map(|s| vec![s])
        }
        Value::String(s) if expected == 1 => Some(vec![s.clone()]),
        _ => None,
    }
    .context("unexpected Google Translate response shape")?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn decides_what_to_translate() {
        assert!(needs_translation("撤回成功", "en"));
        assert!(needs_translation("Frame 设置", "en"));
        assert!(!needs_translation("Frame 1686553700", "en"));
        assert!(!needs_translation("  ", "en"));
        assert!(!needs_translation("1234 / 56", "vi"));
        assert!(needs_translation("Settings", "vi"));
    }

    #[test]
    fn splits_batches_by_count_and_size() {
        let many: Vec<String> = (0..150).map(|i| format!("s{i}")).collect();
        let b = batches(&many);
        assert_eq!(b.iter().map(|b| b.len()).collect::<Vec<_>>(), [64, 64, 22]);
        let long = vec!["x".repeat(3_000), "y".repeat(3_000), "z".into()];
        assert_eq!(batches(&long).len(), 2);
        assert!(batches(&[]).is_empty());
    }

    #[test]
    fn parses_response_shapes() {
        let auto = json!([["Hello", "zh-CN"], ["Settings\nsecond", "zh-CN"]]);
        assert_eq!(
            parse_response(&auto, 2).unwrap(),
            ["Hello", "Settings\nsecond"]
        );
        assert_eq!(
            parse_response(&json!(["Hello", "set up"]), 2).unwrap(),
            ["Hello", "set up"]
        );
        assert_eq!(
            parse_response(&json!(["Hello", "zh-CN"]), 1).unwrap(),
            ["Hello"]
        );
        assert_eq!(
            parse_response(&json!([["Hello", "zh-CN"]]), 1).unwrap(),
            ["Hello"]
        );
        assert!(parse_response(&json!([["a", "zh"]]), 2).is_err());
    }

    #[test]
    fn hides_identity_translations() {
        let dir = std::env::temp_dir().join(format!("figma-lite-tr-{}", std::process::id()));
        let mut t = Translator::new(&dir, egui::Context::default());
        t.settings.enabled = true;
        t.map.insert("你好".into(), "Hello".into());
        t.map.insert("OK 好".into(), "OK 好".into());
        assert_eq!(t.get("你好"), Some("Hello"));
        assert_eq!(t.get("OK 好"), None);
        t.settings.enabled = false;
        assert_eq!(t.get("你好"), None);
        let _ = fs::remove_dir_all(dir);
    }
}
