//! Background work (network + parsing) on plain threads, reported back over a channel.

use std::{
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::Instant,
};

use anyhow::{Context, Result};

use crate::{
    api::{self, Client},
    bundle,
    cache::{self, Cache, Meta},
    model::Document,
    progress::{Progress, log},
};

/// Parsing recurses per tree level; give it plenty of stack.
const JOB_STACK: usize = 256 << 20;
/// Keep the `ids` query string comfortably short; each batch is one API call.
const MAX_IDS_CHARS: usize = 4000;
const DOWNLOAD_THREADS: usize = 6;

/// Running jobs, by id.
type ActiveJobs = Arc<Mutex<Vec<(u64, Arc<Progress>)>>>;

pub enum Source {
    Cache,
    Network {
        changed: bool,
    },
    /// Layers of one page were just fetched (large files).
    PageLoaded,
}

/// What a failed job was doing.
pub enum Task {
    Open,
    Render { page_id: String },
    LoadPage { page_id: String },
    Export,
    Import,
}

pub enum JobEvent {
    Opened {
        doc: Box<Document>,
        meta: Meta,
        source: Source,
        select: Option<String>,
    },
    PageRendered {
        file_key: String,
        page_id: String,
        failed: Vec<String>,
    },
    Exported {
        path: std::path::PathBuf,
        bytes: u64,
        previews: usize,
    },
    Imported {
        file_key: String,
        name: String,
    },
    /// A newer copy is cached; ask before replacing it.
    ImportConflict {
        path: std::path::PathBuf,
        existing: Meta,
        incoming: Box<bundle::Manifest>,
    },
    Failed {
        file_key: String,
        task: Task,
        error: String,
    },
}

pub struct Jobs {
    tx: Sender<JobEvent>,
    rx: Receiver<JobEvent>,
    ctx: egui::Context,
    active: ActiveJobs,
    next_id: u64,
}

impl Jobs {
    pub fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            ctx,
            active: Arc::default(),
            next_id: 0,
        }
    }

    pub fn poll(&self) -> Vec<JobEvent> {
        self.rx.try_iter().collect()
    }

    /// Progress lines of jobs still running.
    pub fn active(&self) -> Vec<String> {
        self.active
            .lock()
            .unwrap()
            .iter()
            .map(|(_, p)| p.summary())
            .collect()
    }

    /// Opens a file from cache, or from the API when uncached or `refresh` is set.
    pub fn open(
        &mut self,
        cache: Cache,
        token: Option<String>,
        key: String,
        refresh: bool,
        select: Option<String>,
    ) {
        let label = if refresh {
            "Refreshing from Figma…"
        } else {
            "Opening file…"
        };
        self.spawn(label, move |progress| {
            match open_file(&cache, token, &key, refresh, progress) {
                Ok((doc, meta, source)) => JobEvent::Opened {
                    doc: Box::new(doc),
                    meta,
                    source,
                    select,
                },
                Err(e) => {
                    log(&format!("open {key} failed: {e:#}"));
                    JobEvent::Failed {
                        file_key: key,
                        task: Task::Open,
                        error: format!("{e:#}"),
                    }
                }
            }
        });
    }

    /// Downloads SVG renders of the given top-level frames of one page.
    pub fn render_page(
        &mut self,
        cache: Cache,
        token: Option<String>,
        key: String,
        page_id: String,
        frame_ids: Vec<String>,
    ) {
        self.spawn(
            "Rendering page previews…",
            move |progress| match render_page(&cache, token, &key, &frame_ids, progress) {
                Ok(failed) => JobEvent::PageRendered {
                    file_key: key,
                    page_id,
                    failed,
                },
                Err(e) => {
                    log(&format!("render {key} page {page_id} failed: {e:#}"));
                    JobEvent::Failed {
                        file_key: key,
                        task: Task::Render { page_id },
                        error: format!("{e:#}"),
                    }
                }
            },
        );
    }

    /// Fetches the layers of one page of a large file, then re-opens it from cache.
    /// Packs a cached file into a `.framelens` bundle.
    pub fn export(&mut self, cache: Cache, req: bundle::ExportRequest) {
        self.spawn("Exporting…", move |_| {
            let key = req.meta.file_key.clone();
            match bundle::export(&cache, &req) {
                Ok(e) => {
                    log(&format!(
                        "export {key}: {} bytes to {}",
                        e.bytes,
                        e.path.display()
                    ));
                    JobEvent::Exported {
                        path: e.path,
                        bytes: e.bytes,
                        previews: e.previews,
                    }
                }
                Err(e) => {
                    log(&format!("export {key} failed: {e:#}"));
                    JobEvent::Failed {
                        file_key: key,
                        task: Task::Export,
                        error: format!("Export failed: {e:#}"),
                    }
                }
            }
        });
    }

    /// Unpacks a `.framelens` bundle into the cache.
    pub fn import(&mut self, cache: Cache, path: std::path::PathBuf, replace_newer: bool) {
        self.spawn("Importing…", move |_| {
            match bundle::import(&cache, &path, replace_newer) {
                Ok(i) => {
                    log(&format!(
                        "import {}: from {}",
                        i.manifest.file_key,
                        path.display()
                    ));
                    JobEvent::Imported {
                        file_key: i.manifest.file_key,
                        name: i.manifest.name,
                    }
                }
                Err(e) => match e.downcast::<bundle::Conflict>() {
                    Ok(c) => JobEvent::ImportConflict {
                        path,
                        existing: c.existing,
                        incoming: Box::new(c.incoming),
                    },
                    Err(e) => {
                        log(&format!("import {} failed: {e:#}", path.display()));
                        JobEvent::Failed {
                            file_key: String::new(),
                            task: Task::Import,
                            error: format!("Import failed: {e:#}"),
                        }
                    }
                },
            }
        });
    }

    pub fn load_page(
        &mut self,
        cache: Cache,
        token: Option<String>,
        key: String,
        page_id: String,
        node_ids: Vec<String>,
    ) {
        self.spawn("Loading page layers…", move |progress| {
            match load_page(&cache, token, &key, &page_id, &node_ids, progress) {
                Ok((doc, meta)) => JobEvent::Opened {
                    doc: Box::new(doc),
                    meta,
                    source: Source::PageLoaded,
                    select: None,
                },
                Err(e) => {
                    log(&format!("load {key} page {page_id} failed: {e:#}"));
                    JobEvent::Failed {
                        file_key: key,
                        task: Task::LoadPage { page_id },
                        error: format!("{e:#}"),
                    }
                }
            }
        });
    }

    fn spawn(&mut self, label: &str, work: impl FnOnce(&Progress) -> JobEvent + Send + 'static) {
        let id = self.next_id;
        self.next_id += 1;
        let progress = Arc::new(Progress::new(label));
        self.active.lock().unwrap().push((id, progress.clone()));
        let guard = ActiveGuard {
            id,
            active: self.active.clone(),
            ctx: self.ctx.clone(),
        };
        let tx = self.tx.clone();
        let spawned = thread::Builder::new()
            .name("framelens-job".into())
            .stack_size(JOB_STACK)
            .spawn(move || {
                let _guard = guard;
                let _ = tx.send(work(&progress));
                // Parsing leaves large transient allocations behind.
                crate::mem::request_trim();
            });
        if let Err(e) = spawned {
            let _ = self.tx.send(JobEvent::Failed {
                file_key: String::new(),
                task: Task::Open,
                error: format!("cannot start background job: {e}"),
            });
        }
    }
}

/// Removes the job from the active list and wakes the UI, even if the job panics.
struct ActiveGuard {
    id: u64,
    active: ActiveJobs,
    ctx: egui::Context,
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        if let Ok(mut a) = self.active.lock() {
            a.retain(|(i, _)| *i != self.id);
        }
        self.ctx.request_repaint();
    }
}

fn client(token: Option<String>) -> Result<Client> {
    let token =
        token.context("No Figma token. Set FIGMA_TOKEN or add one via the Token button.")?;
    Client::new(token)
}

/// Reads a cached file: the document, plus page chunks for partial (large) files.
fn load_cached(cache: &Cache, key: &str, meta: &Meta) -> Result<Document> {
    let bytes = cache.read_document(key).context("file is not cached")?;
    let mut doc = Document::parse(&bytes).context("cached file is unreadable; try Refresh")?;
    if meta.partial {
        doc.partial = true;
        for chunk in cache.read_page_chunks(key) {
            doc.graft(&chunk)
                .context("cached page is unreadable; try Refresh")?;
        }
    }
    Ok(doc)
}

fn open_file(
    cache: &Cache,
    token: Option<String>,
    key: &str,
    refresh: bool,
    progress: &Progress,
) -> Result<(Document, Meta, Source)> {
    let old = cache.read_meta(key);
    if !refresh
        && let Some(meta) = old.clone()
        && cache.has_document(key)
    {
        progress.stage("Compressing cache…");
        if cache.migrate(key)? {
            log(&format!("open {key}: compressed legacy cache files"));
        }
        progress.stage("Reading cache…");
        let doc = load_cached(cache, key, &meta)?;
        return Ok((doc, meta, Source::Cache));
    }

    let client = client(token)?;
    // A file known to be too large goes straight to the skeleton.
    let mut partial = old.as_ref().is_some_and(|m| m.partial);
    let bytes = loop {
        let query: Vec<(&str, String)> = if partial {
            vec![("depth", "2".to_owned())]
        } else {
            vec![]
        };
        cache.record_api_call();
        log(&format!(
            "open {key}: fetching from Figma (refresh={refresh}, partial={partial})"
        ));
        match client.file(key, &query, progress) {
            Ok(bytes) => break bytes,
            Err(e) if !partial && api::is_too_large(&e) => {
                log(&format!(
                    "open {key}: too large for one request, loading pages on demand"
                ));
                partial = true;
            }
            Err(e) => return Err(e),
        }
    };

    progress.stage("Parsing…");
    let parse_started = Instant::now();
    let mut doc = Document::parse(&bytes)?;
    log(&format!(
        "open {key}: parsed {} nodes in {:.1}s",
        doc.nodes.len(),
        parse_started.elapsed().as_secs_f64()
    ));
    progress.stage("Saving to cache…");
    let meta = Meta {
        file_key: key.to_owned(),
        name: doc.name.clone(),
        version: doc.version.clone(),
        last_modified: doc.last_modified.clone(),
        fetched_at: cache::now_secs(),
        partial,
    };
    let changed = old.is_none_or(|m| m.version != meta.version || m.partial != meta.partial);
    if changed {
        // Renders and page layers of an older version would no longer match.
        cache.clear_svgs(key)?;
        cache.clear_page_chunks(key, None)?;
    }
    // Kept renders and page layers from an older, uncompressed cache.
    cache.migrate(key)?;
    cache.write_document(key, &bytes, &meta)?;
    if partial {
        doc.partial = true;
        for chunk in cache.read_page_chunks(key) {
            doc.graft(&chunk)?;
        }
    }
    Ok((doc, meta, Source::Network { changed }))
}

/// Fetches `GET /v1/files/:key?ids=…` for a page's top-level nodes, halving the
/// batch whenever Figma says it is too large, and caches each part.
fn load_page(
    cache: &Cache,
    token: Option<String>,
    key: &str,
    page_id: &str,
    node_ids: &[String],
    progress: &Progress,
) -> Result<(Document, Meta)> {
    let meta = cache
        .read_meta(key)
        .context("file is not cached; open it first")?;
    let client = client(token)?;
    let mut parts: Vec<Vec<u8>> = Vec::new();
    let mut queue: Vec<Vec<String>> = batches(node_ids);
    while let Some(batch) = queue.pop() {
        cache.record_api_call();
        log(&format!(
            "load {key} page {page_id}: {} node(s)",
            batch.len()
        ));
        match client.file(key, &[("ids", batch.join(","))], progress) {
            Ok(bytes) => parts.push(bytes),
            Err(e) if api::is_too_large(&e) && batch.len() > 1 => {
                let (a, b) = batch.split_at(batch.len() / 2);
                queue.push(b.to_vec());
                queue.push(a.to_vec());
            }
            Err(e) if api::is_too_large(&e) => {
                let id = batch[0].clone();
                return Err(e.context(format!("layer {id} alone is too large for the Figma API")));
            }
            Err(e) => return Err(e),
        }
    }
    progress.stage("Saving to cache…");
    cache.clear_page_chunks(key, Some(page_id))?;
    for (n, bytes) in parts.iter().enumerate() {
        cache.write_page_chunk(key, page_id, n, bytes)?;
    }
    progress.stage("Parsing…");
    let doc = load_cached(cache, key, &meta)?;
    Ok((doc, meta))
}

fn render_page(
    cache: &Cache,
    token: Option<String>,
    key: &str,
    frame_ids: &[String],
    progress: &Progress,
) -> Result<Vec<String>> {
    let client = client(token)?;
    progress.stage("Asking Figma to render frames…");
    let mut urls = Vec::new();
    for batch in batches(frame_ids) {
        cache.record_api_call();
        let got = client.svg_urls(key, &batch)?;
        urls.extend(batch.into_iter().map(|id| {
            let url = got.get(&id).cloned().flatten();
            (id, url)
        }));
    }

    progress.stage(&format!("Downloading {} previews…", urls.len()));
    let failed = Mutex::new(Vec::new());
    let per_thread = urls.len().div_ceil(DOWNLOAD_THREADS).max(1);
    thread::scope(|s| {
        for chunk in urls.chunks(per_thread) {
            let (client, failed) = (&client, &failed);
            s.spawn(move || {
                for (id, url) in chunk {
                    let result = match url {
                        Some(url) => client.download(url).and_then(|b| {
                            progress.add_bytes(b.len() as u64);
                            cache.write_svg(key, id, &b)
                        }),
                        None => Err(anyhow::anyhow!("Figma returned no image")),
                    };
                    if let Err(e) = result {
                        failed.lock().unwrap().push(format!("{id}: {e:#}"));
                    }
                }
            });
        }
    });
    Ok(failed.into_inner().unwrap())
}

/// Splits ids into groups whose comma-joined length stays under `MAX_IDS_CHARS`.
fn batches(ids: &[String]) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut len = 0;
    for id in ids {
        if out.is_empty() || len + id.len() + 1 > MAX_IDS_CHARS {
            out.push(Vec::new());
            len = 0;
        }
        len += id.len() + 1;
        out.last_mut().unwrap().push(id.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// End-to-end large-file flow against a mock Figma API (not included; see
    /// docs/development.md for what it must serve):
    /// `FRAMELENS_API_BASE=http://127.0.0.1:8765/v1 cargo test large_file_flow -- --ignored`.
    #[test]
    #[ignore = "needs a mock Figma server at FRAMELENS_API_BASE"]
    fn large_file_flow_against_mock() {
        const KEY: &str = "DemoFile0000000001";
        let token = || Some("test-token".to_owned());
        let dir = std::env::var("FRAMELENS_TEST_CACHE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::env::temp_dir().join(format!("framelens-mock-{}", std::process::id()))
            });
        let _ = std::fs::remove_dir_all(&dir);
        let cache = Cache::at(dir).unwrap();
        let p = Progress::new("test");

        // Full request is refused, so the skeleton is fetched: 2 calls.
        let (doc, meta, _) = open_file(&cache, token(), KEY, false, &p).unwrap();
        assert!(meta.partial && doc.partial);
        assert!(doc.pages.iter().all(|&pg| !doc.page_loaded(pg)));
        assert!(!doc.by_id.contains_key("20:4"));
        assert_eq!(cache.api_calls_this_month(), 2);

        // 3 frames are too many for the mock: split into 1 + 2 after one refusal.
        let page = doc.pages[0];
        let ids: Vec<String> = doc.nodes[page]
            .children
            .iter()
            .map(|&c| doc.nodes[c].id.clone())
            .collect();
        let (doc, _) = load_page(&cache, token(), KEY, &doc.nodes[page].id, &ids, &p).unwrap();
        assert!(doc.page_loaded(page));
        assert!(!doc.page_loaded(doc.pages[1]));
        assert_eq!(doc.nodes[doc.by_id["20:4"]].name, "Label");
        assert_eq!(cache.api_calls_this_month(), 5);

        // Re-opening is free and keeps the loaded page.
        let (doc, _, source) = open_file(&cache, None, KEY, false, &p).unwrap();
        assert!(matches!(source, Source::Cache));
        assert!(doc.page_loaded(doc.pages[0]));
        assert_eq!(cache.api_calls_this_month(), 5);

        // Refresh goes straight to the skeleton; same version keeps cached pages.
        let (doc, _, source) = open_file(&cache, token(), KEY, true, &p).unwrap();
        assert!(matches!(source, Source::Network { changed: false }));
        assert!(doc.page_loaded(doc.pages[0]));
        assert_eq!(cache.api_calls_this_month(), 6);
    }

    #[test]
    fn batches_respect_length() {
        let ids: Vec<String> = (0..2000).map(|i| format!("{i}:{i}")).collect();
        let b = batches(&ids);
        assert!(b.len() > 1);
        assert!(b.iter().all(|g| g.join(",").len() <= MAX_IDS_CHARS));
        assert_eq!(b.iter().map(Vec::len).sum::<usize>(), 2000);
        assert!(batches(&[]).is_empty());
    }
}
