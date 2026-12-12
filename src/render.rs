//! SVG rasterization on a small worker pool.
//!
//! Each top-level frame has up to two tiles: a low-resolution `Base` tile of the
//! whole frame (always shown, so panning never reveals blank areas) and a
//! `Detail` tile covering just the visible part at the current zoom.

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
};

use egui::{ColorImage, Rect};
use resvg::{tiny_skia, usvg};

use crate::{cache, model::NodeIdx};

/// Parsed SVG trees are kept while their total source size stays under this.
/// A parsed tree takes about twice the memory of its SVG text, so this bounds
/// the cache to a predictable amount however many frames a page has. Rendered
/// tiles stay on the GPU, so trees are only needed again for sharper tiles.
const PARSED_TREES_BUDGET: usize = 32 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum TileKind {
    Base,
    Detail,
}

pub struct Request {
    /// Bumped whenever the canvas is reset; stale results are dropped.
    pub epoch: u64,
    pub frame: NodeIdx,
    pub kind: TileKind,
    pub seq: u64,
    pub svg_path: PathBuf,
    /// The frame's bounds in canvas coordinates (what the SVG covers).
    pub frame_rect: Rect,
    /// Part of the frame to rasterize, in canvas coordinates.
    pub region: Rect,
    /// Device pixels per canvas unit.
    pub scale: f32,
}

pub struct Rendered {
    pub epoch: u64,
    pub frame: NodeIdx,
    pub kind: TileKind,
    pub seq: u64,
    /// Region actually covered by the image (pixel rounding included).
    pub region: Rect,
    pub scale: f32,
    pub result: Result<ColorImage, String>,
}

struct Shared {
    queue: Mutex<VecDeque<Request>>,
    wake: Condvar,
    trees: Mutex<TreeCache>,
    shutdown: AtomicBool,
}

pub struct Renderer {
    shared: Arc<Shared>,
    rx: Receiver<Rendered>,
}

impl Renderer {
    pub fn new(ctx: egui::Context) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            wake: Condvar::new(),
            trees: Mutex::default(),
            shutdown: AtomicBool::new(false),
        });
        let (tx, rx) = channel();
        let workers = thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
        for i in 0..workers {
            let (shared, tx, ctx) = (shared.clone(), tx.clone(), ctx.clone());
            thread::Builder::new()
                .name(format!("figma-lite-render-{i}"))
                .spawn(move || worker(&shared, &tx, &ctx))
                .expect("cannot start render thread");
        }
        Self { shared, rx }
    }

    /// Queues a request, replacing any queued one for the same tile.
    pub fn submit(&self, req: Request) {
        let mut q = self.shared.queue.lock().unwrap();
        q.retain(|r| !(r.frame == req.frame && r.kind == req.kind));
        // Base tiles first: they make the page usable quickly.
        if req.kind == TileKind::Base {
            q.push_front(req);
        } else {
            q.push_back(req);
        }
        self.shared.wake.notify_one();
    }

    /// Drops queued work and parsed SVGs (file switched or refreshed).
    pub fn clear(&self) {
        self.shared.queue.lock().unwrap().clear();
        self.shared.trees.lock().unwrap().clear();
    }

    pub fn poll(&self) -> Vec<Rendered> {
        self.rx.try_iter().collect()
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
    }
}

fn worker(shared: &Shared, tx: &Sender<Rendered>, ctx: &egui::Context) {
    loop {
        let req = {
            let mut q = shared.queue.lock().unwrap();
            loop {
                if shared.shutdown.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(r) = q.pop_front() {
                    break r;
                }
                q = shared.wake.wait(q).unwrap();
            }
        };

        let (region, result) = match tree_for(shared, &req.svg_path) {
            Ok(tree) => rasterize(&tree, req.frame_rect, req.region, req.scale),
            Err(e) => (req.region, Err(e)),
        };
        let out = Rendered {
            epoch: req.epoch,
            frame: req.frame,
            kind: req.kind,
            seq: req.seq,
            region,
            scale: req.scale,
            result,
        };
        if tx.send(out).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

/// Least-recently-used parsed SVGs, bounded by total SVG size.
#[derive(Default)]
struct TreeCache {
    entries: HashMap<PathBuf, CachedTree>,
    bytes: usize,
    clock: u64,
}

struct CachedTree {
    tree: Arc<usvg::Tree>,
    bytes: usize,
    used: u64,
}

impl TreeCache {
    fn get(&mut self, path: &PathBuf) -> Option<Arc<usvg::Tree>> {
        self.clock += 1;
        let e = self.entries.get_mut(path)?;
        e.used = self.clock;
        Some(e.tree.clone())
    }

    fn insert(&mut self, path: PathBuf, tree: Arc<usvg::Tree>, bytes: usize, budget: usize) {
        self.clock += 1;
        if let Some(old) = self.entries.remove(&path) {
            self.bytes -= old.bytes;
        }
        // Evict least recently used trees; the new one always stays.
        while self.bytes + bytes > budget {
            let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(p, _)| p.clone())
            else {
                break;
            };
            if let Some(e) = self.entries.remove(&victim) {
                self.bytes -= e.bytes;
            }
        }
        self.bytes += bytes;
        let used = self.clock;
        self.entries.insert(path, CachedTree { tree, bytes, used });
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

fn tree_for(shared: &Shared, path: &PathBuf) -> Result<Arc<usvg::Tree>, String> {
    if let Some(t) = shared.trees.lock().unwrap().get(path) {
        return Ok(t);
    }
    let data =
        cache::read_file(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let tree = usvg::Tree::from_data(
        &data,
        &usvg::Options::default(),
        &usvg::Resolvers::default(),
    )
    .map_err(|e| format!("invalid SVG: {e}"))?;
    let tree = Arc::new(tree);
    shared.trees.lock().unwrap().insert(
        path.clone(),
        tree.clone(),
        data.len(),
        PARSED_TREES_BUDGET,
    );
    Ok(tree)
}

/// Renders `region` (canvas coords) of a frame whose SVG spans `frame_rect`.
pub fn rasterize(
    tree: &usvg::Tree,
    frame_rect: Rect,
    region: Rect,
    scale: f32,
) -> (Rect, Result<ColorImage, String>) {
    let (covered, pixmap) = rasterize_pixmap(tree, frame_rect, region, scale);
    let image = pixmap.map(|p| {
        ColorImage::from_rgba_premultiplied([p.width() as usize, p.height() as usize], p.data())
    });
    (covered, image)
}

/// [`rasterize`], keeping tiny-skia's pixmap (e.g. to encode a PNG).
pub fn rasterize_pixmap(
    tree: &usvg::Tree,
    frame_rect: Rect,
    region: Rect,
    scale: f32,
) -> (Rect, Result<tiny_skia::Pixmap, String>) {
    let w = (region.width() * scale).ceil().max(1.0) as u32;
    let h = (region.height() * scale).ceil().max(1.0) as u32;
    let covered = Rect::from_min_size(region.min, egui::vec2(w as f32, h as f32) / scale);

    let Some(mut pixmap) = tiny_skia::Pixmap::new(w, h) else {
        return (covered, Err(format!("cannot allocate {w}x{h} image")));
    };
    let svg = tree.size();
    let sx = scale * frame_rect.width().max(f32::EPSILON) / svg.width();
    let sy = scale * frame_rect.height().max(f32::EPSILON) / svg.height();
    let transform = tiny_skia::Transform::from_row(
        sx,
        0.0,
        0.0,
        sy,
        -(region.min.x - frame_rect.min.x) * scale,
        -(region.min.y - frame_rect.min.y) * scale,
    );
    resvg::render(tree, transform, &mut pixmap.as_mut());
    (covered, Ok(pixmap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, pos2, vec2};

    /// 100x100 SVG: left half red, right half blue.
    fn tree() -> usvg::Tree {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100">
            <rect x="0" y="0" width="50" height="100" fill="#ff0000"/>
            <rect x="50" y="0" width="50" height="100" fill="#0000ff"/></svg>"##;
        usvg::Tree::from_data(svg, &usvg::Options::default(), &usvg::Resolvers::default()).unwrap()
    }

    #[test]
    fn tree_cache_evicts_least_recently_used() {
        let t = Arc::new(tree());
        let p = |s: &str| PathBuf::from(s);
        let mut c = TreeCache::default();
        c.insert(p("a"), t.clone(), 40, 100);
        c.insert(p("b"), t.clone(), 40, 100);
        assert!(c.get(&p("a")).is_some()); // `b` is now the oldest
        c.insert(p("c"), t.clone(), 40, 100);
        assert!(c.get(&p("b")).is_none());
        assert!(c.get(&p("a")).is_some() && c.get(&p("c")).is_some());
        assert_eq!(c.bytes, 80);
        // Larger than the whole budget: kept alone.
        c.insert(p("d"), t, 500, 100);
        assert_eq!(c.entries.len(), 1);
        assert_eq!(c.bytes, 500);
    }

    #[test]
    fn renders_full_frame_at_scale() {
        let frame = Rect::from_min_size(pos2(1000.0, 500.0), vec2(100.0, 100.0));
        let (covered, img) = rasterize(&tree(), frame, frame, 2.0);
        let img = img.unwrap();
        assert_eq!(img.resolution(), [200, 200]);
        assert_eq!(covered, frame);
        assert_eq!(img.pixels()[10 * 200 + 10], Color32::from_rgb(255, 0, 0));
        assert_eq!(img.pixels()[10 * 200 + 190], Color32::from_rgb(0, 0, 255));
    }

    #[test]
    fn renders_sub_region_with_offset() {
        let frame = Rect::from_min_size(pos2(1000.0, 500.0), vec2(100.0, 100.0));
        // Right half only, at 4x.
        let region = Rect::from_min_size(pos2(1050.0, 500.0), vec2(50.0, 10.0));
        let (_, img) = rasterize(&tree(), frame, region, 4.0);
        let img = img.unwrap();
        assert_eq!(img.resolution(), [200, 40]);
        assert_eq!(img.pixels()[5], Color32::from_rgb(0, 0, 255));
    }

    #[test]
    fn stretches_svg_to_frame_bounds() {
        // SVG is 100 wide but the frame is 200 wide: content must scale 2x.
        let frame = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0));
        let (_, img) = rasterize(&tree(), frame, frame, 1.0);
        let img = img.unwrap();
        assert_eq!(img.pixels()[90], Color32::from_rgb(255, 0, 0));
        assert_eq!(img.pixels()[110], Color32::from_rgb(0, 0, 255));
    }
}
