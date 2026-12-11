//! Background work (network + parsing) on plain threads, reported back over a channel.

use std::{
    fs,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    thread,
};

use anyhow::{Context, Result};

use crate::{
    api::Client,
    cache::{self, Cache, Meta},
    model::Document,
};

/// Parsing recurses per tree level; give it plenty of stack.
const JOB_STACK: usize = 256 << 20;
/// Keep the `ids` query string comfortably short; each batch is one API call.
const MAX_IDS_CHARS: usize = 4000;
const DOWNLOAD_THREADS: usize = 6;

pub enum Source {
    Cache,
    Network { changed: bool },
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
    Failed {
        file_key: String,
        page_id: Option<String>,
        error: String,
    },
}

pub struct Jobs {
    tx: Sender<JobEvent>,
    rx: Receiver<JobEvent>,
    ctx: egui::Context,
    active: Arc<Mutex<Vec<(u64, String)>>>,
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

    /// Labels of jobs still running.
    pub fn active(&self) -> Vec<String> {
        self.active
            .lock()
            .unwrap()
            .iter()
            .map(|(_, l)| l.clone())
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
        self.spawn(label, move || {
            match open_file(&cache, token, &key, refresh) {
                Ok((doc, meta, source)) => JobEvent::Opened {
                    doc: Box::new(doc),
                    meta,
                    source,
                    select,
                },
                Err(e) => JobEvent::Failed {
                    file_key: key,
                    page_id: None,
                    error: format!("{e:#}"),
                },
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
        self.spawn("Rendering page previews…", move || {
            match render_page(&cache, token, &key, &frame_ids) {
                Ok(failed) => JobEvent::PageRendered {
                    file_key: key,
                    page_id,
                    failed,
                },
                Err(e) => JobEvent::Failed {
                    file_key: key,
                    page_id: Some(page_id),
                    error: format!("{e:#}"),
                },
            }
        });
    }

    fn spawn(&mut self, label: &str, work: impl FnOnce() -> JobEvent + Send + 'static) {
        let id = self.next_id;
        self.next_id += 1;
        self.active.lock().unwrap().push((id, label.to_owned()));
        let guard = ActiveGuard {
            id,
            active: self.active.clone(),
            ctx: self.ctx.clone(),
        };
        let tx = self.tx.clone();
        let spawned = thread::Builder::new()
            .name("figma-lite-job".into())
            .stack_size(JOB_STACK)
            .spawn(move || {
                let _guard = guard;
                let _ = tx.send(work());
            });
        if let Err(e) = spawned {
            let _ = self.tx.send(JobEvent::Failed {
                file_key: String::new(),
                page_id: None,
                error: format!("cannot start background job: {e}"),
            });
        }
    }
}

/// Removes the job from the active list and wakes the UI, even if the job panics.
struct ActiveGuard {
    id: u64,
    active: Arc<Mutex<Vec<(u64, String)>>>,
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

fn open_file(
    cache: &Cache,
    token: Option<String>,
    key: &str,
    refresh: bool,
) -> Result<(Document, Meta, Source)> {
    let old = cache.read_meta(key);
    if !refresh && let (Some(meta), Ok(bytes)) = (old.clone(), fs::read(cache.document_path(key))) {
        let doc = Document::parse(&bytes).context("cached file is unreadable; try Refresh")?;
        return Ok((doc, meta, Source::Cache));
    }

    let client = client(token)?;
    cache.record_api_call();
    let bytes = client.file(key)?;
    let doc = Document::parse(&bytes)?;
    let meta = Meta {
        file_key: key.to_owned(),
        name: doc.name.clone(),
        version: doc.version.clone(),
        last_modified: doc.last_modified.clone(),
        fetched_at: cache::now_secs(),
    };
    let changed = old.is_none_or(|m| m.version != meta.version);
    if changed {
        // Renders of an older version would no longer match the tree.
        cache.clear_svgs(key)?;
    }
    cache.write_document(key, &bytes, &meta)?;
    Ok((doc, meta, Source::Network { changed }))
}

fn render_page(
    cache: &Cache,
    token: Option<String>,
    key: &str,
    frame_ids: &[String],
) -> Result<Vec<String>> {
    let client = client(token)?;
    let mut urls = Vec::new();
    for batch in batches(frame_ids) {
        cache.record_api_call();
        let got = client.svg_urls(key, &batch)?;
        urls.extend(batch.into_iter().map(|id| {
            let url = got.get(&id).cloned().flatten();
            (id, url)
        }));
    }

    let failed = Mutex::new(Vec::new());
    let per_thread = urls.len().div_ceil(DOWNLOAD_THREADS).max(1);
    thread::scope(|s| {
        for chunk in urls.chunks(per_thread) {
            let (client, failed) = (&client, &failed);
            s.spawn(move || {
                for (id, url) in chunk {
                    let result = match url {
                        Some(url) => client
                            .download(url)
                            .and_then(|b| cache.write_svg(key, id, &b)),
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
