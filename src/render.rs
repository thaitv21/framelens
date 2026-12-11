//! SVG rasterization on a small worker pool.
//!
//! Each top-level frame has up to two tiles: a low-resolution `Base` tile of the
//! whole frame (always shown, so panning never reveals blank areas) and a
//! `Detail` tile covering just the visible part at the current zoom.

use std::{
    collections::{HashMap, VecDeque},
    fs,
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

use crate::model::NodeIdx;

const MAX_PARSED_TREES: usize = 48;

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
    trees: Mutex<HashMap<PathBuf, Arc<usvg::Tree>>>,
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

fn tree_for(shared: &Shared, path: &PathBuf) -> Result<Arc<usvg::Tree>, String> {
    if let Some(t) = shared.trees.lock().unwrap().get(path) {
        return Ok(t.clone());
    }
    let data = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let tree = usvg::Tree::from_data(
        &data,
        &usvg::Options::default(),
        &usvg::Resolvers::default(),
    )
    .map_err(|e| format!("invalid SVG: {e}"))?;
    let tree = Arc::new(tree);
    let mut trees = shared.trees.lock().unwrap();
    if trees.len() >= MAX_PARSED_TREES {
        trees.clear();
    }
    trees.insert(path.clone(), tree.clone());
    Ok(tree)
}

/// Renders `region` (canvas coords) of a frame whose SVG spans `frame_rect`.
pub fn rasterize(
    tree: &usvg::Tree,
    frame_rect: Rect,
    region: Rect,
    scale: f32,
) -> (Rect, Result<ColorImage, String>) {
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
    let image = ColorImage::from_rgba_premultiplied([w as usize, h as usize], pixmap.data());
    (covered, Ok(image))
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
