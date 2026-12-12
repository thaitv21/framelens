//! The zoomable page canvas: frame previews, hover/selection overlays and redlines.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind,
    TextureFilter, TextureHandle, TextureOptions, TextureWrapMode, Ui, Vec2, pos2, vec2,
};

use crate::{
    app::{Action, OpenFile, PageTask},
    cache::Cache,
    css::{Rgba, num},
    measure,
    model::{Document, NodeIdx},
    render::{Rendered, Renderer, Request, TileKind},
    spacing::{self, Spacing},
    translate::Translator,
};

const MIN_ZOOM: f32 = 0.01;
const SHORTCUTS: &str = "Drag / scroll — pan\n\
    Pinch, ⌘ + scroll — zoom\n\
    Click — select · double-click — zoom to layer\n\
    Hover with a selection — distances\n\
    ⇧1 fit page · ⇧2 fit selection · ⇧0 100%\n\
    ⇧S spacing overlay · ⇧T translate\n\
    Esc — select parent";
const MAX_ZOOM: f32 = 256.0;
/// Longest side, in pixels, of the whole-frame base tile.
const BASE_MAX_PX: f32 = 1024.0;
/// Wait this long after the last pan/zoom before rendering a sharp tile.
const SETTLE_SECS: f64 = 0.12;
/// Relative scale difference below which a tile counts as rendered for the current zoom.
const SCALE_EPS: f32 = 1e-3;
const SPACING: Color32 = Color32::from_rgb(0xE8, 0x3E, 0x8C);
const ACCENT: Color32 = Color32::from_rgb(0x0D, 0x99, 0xFF);
const REDLINE: Color32 = Color32::from_rgb(0xF2, 0x48, 0x22);

const TEXTURE: TextureOptions = TextureOptions {
    magnification: TextureFilter::Linear,
    minification: TextureFilter::Linear,
    wrap_mode: TextureWrapMode::ClampToEdge,
    mipmap_mode: Some(TextureFilter::Linear),
};

/// Maps canvas (Figma) coordinates to the screen: `screen = rect.min + (p - origin) * zoom`.
#[derive(Clone, Copy, Debug)]
pub struct View {
    pub origin: Pos2,
    pub zoom: f32,
    fitted: bool,
    /// Last fit target and the canvas size it was fitted to. Re-applied when the
    /// canvas resizes (start-up, panel drags) until the user pans or zooms.
    fit_target: Option<(Rect, Vec2)>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            origin: Pos2::ZERO,
            zoom: 1.0,
            fitted: false,
            fit_target: None,
        }
    }
}

impl View {
    fn to_screen(self, canvas: Rect, p: Pos2) -> Pos2 {
        canvas.min + (p - self.origin) * self.zoom
    }

    fn to_world(self, canvas: Rect, p: Pos2) -> Pos2 {
        self.origin + (p - canvas.min) / self.zoom
    }

    fn rect_to_screen(self, canvas: Rect, r: Rect) -> Rect {
        Rect::from_min_max(self.to_screen(canvas, r.min), self.to_screen(canvas, r.max))
    }

    fn fit(&mut self, canvas: Rect, target: Rect) {
        let avail = (canvas.size() - vec2(80.0, 80.0)).max(vec2(1.0, 1.0));
        self.zoom = (avail.x / target.width().max(1.0))
            .min(avail.y / target.height().max(1.0))
            .clamp(MIN_ZOOM, MAX_ZOOM);
        self.origin = target.center() - canvas.size() / (2.0 * self.zoom);
        self.fitted = true;
        self.fit_target = Some((target, canvas.size()));
    }

    fn zoom_at(&mut self, canvas: Rect, screen: Pos2, factor: f32) {
        let anchor = self.to_world(canvas, screen);
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.origin = anchor - (screen - canvas.min) / self.zoom;
    }
}

struct Tile {
    texture: TextureHandle,
    region: Rect,
    scale: f32,
    seq: u64,
    /// Texture size in pixels.
    px: Vec2,
}

impl Tile {
    /// Draws the tile; when it was rendered for the current zoom it is placed on
    /// the device pixel grid so each texel lands on exactly one pixel (no resampling blur).
    fn draw(&self, painter: &egui::Painter, view: View, canvas: Rect, ppp: f32, desired: f32) {
        let mut rect = view.rect_to_screen(canvas, self.region);
        if (self.scale / desired - 1.0).abs() < SCALE_EPS {
            let snap = |v: f32| (v * ppp).round() / ppp;
            rect = Rect::from_min_size(pos2(snap(rect.min.x), snap(rect.min.y)), self.px / ppp);
        }
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        painter.image(self.texture.id(), rect, uv, Color32::WHITE);
    }
}

struct Pending {
    seq: u64,
    region: Rect,
    scale: f32,
}

#[derive(Default)]
pub struct CanvasState {
    epoch: u64,
    seq: u64,
    tiles: HashMap<(NodeIdx, TileKind), Tile>,
    pending: HashMap<(NodeIdx, TileKind), Pending>,
    failed: HashMap<NodeIdx, String>,
    last_change: f64,
    /// Top-level frames of the current page with a cached SVG.
    pub svg_ready: HashSet<NodeIdx>,
    /// Toggled with ⇧S.
    hide_spacing: bool,
    ctx: Option<egui::Context>,
}

impl CanvasState {
    /// Forget every tile (page switched); in-flight results become stale.
    pub fn reset(&mut self) {
        self.epoch += 1;
        self.tiles.clear();
        self.pending.clear();
        self.failed.clear();
    }

    pub fn accept(&mut self, r: Rendered) {
        if r.epoch != self.epoch {
            return;
        }
        let key = (r.frame, r.kind);
        if self.pending.get(&key).is_some_and(|p| p.seq == r.seq) {
            self.pending.remove(&key);
        }
        if self.tiles.get(&key).is_some_and(|t| t.seq > r.seq) {
            return;
        }
        match r.result {
            Ok(image) => {
                let [w, h] = image.resolution();
                let px = vec2(w as f32, h as f32);
                if let Some(t) = self.tiles.get_mut(&key) {
                    t.texture.set(image, TEXTURE);
                    t.region = r.region;
                    t.scale = r.scale;
                    t.seq = r.seq;
                    t.px = px;
                } else if let Some(ctx) = &self.ctx {
                    let texture =
                        ctx.load_texture(format!("frame-{}-{:?}", r.frame, r.kind), image, TEXTURE);
                    self.tiles.insert(
                        key,
                        Tile {
                            texture,
                            region: r.region,
                            scale: r.scale,
                            seq: r.seq,
                            px,
                        },
                    );
                }
            }
            Err(e) => {
                self.failed.insert(r.frame, e);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn submit(
        &mut self,
        renderer: &Renderer,
        svg_path: std::path::PathBuf,
        frame: NodeIdx,
        kind: TileKind,
        frame_rect: Rect,
        region: Rect,
        scale: f32,
    ) {
        self.seq += 1;
        self.pending.insert(
            (frame, kind),
            Pending {
                seq: self.seq,
                region,
                scale,
            },
        );
        renderer.submit(Request {
            epoch: self.epoch,
            frame,
            kind,
            seq: self.seq,
            svg_path,
            frame_rect,
            region,
            scale,
        });
    }
}

pub fn show(
    ui: &mut Ui,
    file: &mut OpenFile,
    renderer: &Renderer,
    cache: &Cache,
    tr: &Translator,
    actions: &mut Vec<Action>,
) {
    let (resp, painter) = ui.allocate_painter(ui.available_size(), Sense::click_and_drag());
    let canvas = resp.rect;
    let OpenFile {
        key,
        doc,
        page,
        selected,
        hovered,
        canvas_hovered,
        views,
        fit_request,
        canvas: st,
        page_render,
        page_load,
        ..
    } = file;
    let page = *page;
    st.ctx.get_or_insert_with(|| ui.ctx().clone());
    let now = ui.input(|i| i.time);

    // --- viewport -------------------------------------------------------
    let view = views.entry(page).or_default();
    if !view.fitted {
        match doc.page_bounds(page) {
            Some(b) => view.fit(canvas, b),
            None => view.fitted = true,
        }
    }
    if let Some(target) = fit_request.take() {
        view.fit(canvas, target);
    }
    if let Some((target, size)) = view.fit_target
        && size != canvas.size()
    {
        view.fit(canvas, target);
    }
    let before = (view.origin, view.zoom);
    if resp.dragged() {
        view.origin -= resp.drag_delta() / view.zoom;
        view.fit_target = None;
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    if resp.contains_pointer() {
        let (zoom, scroll, pointer) = ui.input(|i| {
            (
                i.zoom_delta(),
                i.smooth_scroll_delta(),
                i.pointer.hover_pos(),
            )
        });
        if zoom != 1.0 {
            if let Some(p) = pointer {
                view.zoom_at(canvas, p, zoom);
                view.fit_target = None;
            }
        } else if scroll != Vec2::ZERO {
            view.origin -= scroll / view.zoom;
            view.fit_target = None;
        }
    }
    // Not while typing, nor while a dialog is open over the canvas.
    let modal_open = ui.ctx().memory(|m| m.top_modal_layer().is_some());
    if !ui.ctx().egui_wants_keyboard_input() && !modal_open {
        let (fit_page, fit_sel, actual, esc, toggle_spacing, toggle_translate) = ui.input(|i| {
            let shift = i.modifiers.shift;
            (
                shift && i.key_pressed(egui::Key::Num1),
                shift && i.key_pressed(egui::Key::Num2),
                shift && i.key_pressed(egui::Key::Num0),
                i.key_pressed(egui::Key::Escape),
                shift && i.key_pressed(egui::Key::S),
                shift && i.key_pressed(egui::Key::T),
            )
        });
        if toggle_translate {
            actions.push(Action::ToggleTranslate);
        }
        if toggle_spacing {
            st.hide_spacing = !st.hide_spacing;
        }
        if fit_page && let Some(b) = doc.page_bounds(page) {
            view.fit(canvas, b);
        }
        if fit_sel && let Some(b) = selected.and_then(|s| doc.nodes[s].bbox) {
            view.fit(canvas, b);
        }
        if actual {
            view.zoom_at(canvas, canvas.center(), 1.0 / view.zoom);
            view.fit_target = None;
        }
        if esc {
            let parent = selected
                .and_then(|s| doc.nodes[s].parent)
                .filter(|&p| doc.nodes[p].kind != "CANVAS");
            actions.push(Action::Select {
                node: parent,
                reveal: true,
            });
        }
    }
    if (view.origin, view.zoom) != before {
        st.last_change = now;
    }
    let view = *view;

    // --- hit testing ----------------------------------------------------
    let hit = resp
        .hover_pos()
        .and_then(|p| doc.hit_test(page, view.to_world(canvas, p)));
    if resp.contains_pointer() {
        *hovered = hit;
    }
    *canvas_hovered = if resp.contains_pointer() { hit } else { None };
    if resp.clicked() {
        actions.push(Action::Select {
            node: hit,
            reveal: true,
        });
    }
    if resp.double_clicked()
        && let Some(h) = hit
    {
        actions.push(Action::ZoomTo(h));
    }

    // --- frames ---------------------------------------------------------
    let bg = doc
        .props(page)
        .get("backgroundColor")
        .and_then(Rgba::from_value)
        .map_or(Color32::from_gray(0xF5), |c| {
            let [r, g, b, _] = c.bytes();
            Color32::from_rgb(r, g, b)
        });
    painter.rect_filled(canvas, 0.0, bg);
    let dark_bg = (bg.r() as u32 + bg.g() as u32 + bg.b() as u32) < 384;
    let label_color = if dark_bg {
        Color32::from_gray(170)
    } else {
        Color32::from_gray(110)
    };

    let world_vis = Rect::from_min_max(
        view.to_world(canvas, canvas.min),
        view.to_world(canvas, canvas.max),
    );
    let keep_zone = world_vis.expand2(world_vis.size());
    let ppp = ui.ctx().pixels_per_point();
    let desired = view.zoom * ppp;
    let max_px = (ui.input(|i| i.max_texture_side) as f32).min(8192.0);
    let settled = now - st.last_change > SETTLE_SECS;
    let mut repaint_soon = false;
    let mut sharpening = false;

    for &f in &doc.nodes[page].children {
        let n = &doc.nodes[f];
        let Some(fr) = n.bbox.filter(|_| n.visible) else {
            continue;
        };
        let sr = view.rect_to_screen(canvas, fr);
        if !sr.intersects(canvas) {
            continue;
        }
        if sr.width() > 24.0 {
            let label = painter.layout(
                n.name.clone(),
                FontId::proportional(11.0),
                label_color,
                sr.width(),
            );
            let pos =
                sr.left_top() - vec2(0.0, label.rows.first().map_or(12.0, |r| r.height()) + 3.0);
            painter.galley(pos, label, label_color);
        }

        if !st.svg_ready.contains(&f) || sr.width().max(sr.height()) < 3.0 {
            placeholder(&painter, sr, None);
            wireframe(&painter, doc, f, view, canvas);
            continue;
        }
        if let Some(err) = st.failed.get(&f) {
            placeholder(&painter, sr, Some(err));
            continue;
        }

        let svg_path = cache.svg_path(key, &n.id);
        let base_key = (f, TileKind::Base);
        let base_scale = (BASE_MAX_PX / fr.width().max(fr.height()).max(1.0)).min(2.0);
        if !st.tiles.contains_key(&base_key) && !st.pending.contains_key(&base_key) {
            st.submit(
                renderer,
                svg_path.clone(),
                f,
                TileKind::Base,
                fr,
                fr,
                base_scale,
            );
        }

        let detail_key = (f, TileKind::Detail);
        if desired > base_scale * 1.05 {
            let visible = fr.intersect(world_vis);
            let slack = 1.0 / desired;
            let good = |region: Rect, scale: f32| {
                (scale / desired - 1.0).abs() < SCALE_EPS
                    && region.expand(slack).contains_rect(visible)
            };
            let have = st
                .tiles
                .get(&detail_key)
                .is_some_and(|t| good(t.region, t.scale));
            let queued = st
                .pending
                .get(&detail_key)
                .is_some_and(|p| good(p.region, p.scale));
            sharpening |= !have;
            if !have && !queued {
                if settled {
                    let region = fr.intersect(world_vis.expand2(world_vis.size() * 0.25));
                    let side = region.width().max(region.height()) * desired;
                    let scale = if side > max_px {
                        desired * max_px / side
                    } else {
                        desired
                    };
                    st.submit(renderer, svg_path, f, TileKind::Detail, fr, region, scale);
                } else {
                    repaint_soon = true;
                }
            }
        } else {
            st.tiles.remove(&detail_key);
            st.pending.remove(&detail_key);
        }

        match st.tiles.get(&base_key) {
            Some(t) => t.draw(&painter, view, canvas, ppp, desired),
            None => placeholder(&painter, sr, None),
        }
        if let Some(t) = st.tiles.get(&detail_key) {
            t.draw(&painter, view, canvas, ppp, desired);
        }
    }
    // Free GPU memory for frames far outside the viewport.
    st.tiles
        .retain(|(f, _), _| doc.nodes[*f].bbox.is_some_and(|b| b.intersects(keep_zone)));
    if repaint_soon {
        ui.ctx().request_repaint_after(Duration::from_millis(60));
    }

    // --- translations -----------------------------------------------------
    if tr.enabled() {
        draw_translations(&painter, doc, page, view, canvas, tr);
    }

    // --- overlays -------------------------------------------------------
    let on_page = |i: NodeIdx| doc.page_of(i) == Some(page);
    // Auto layout spacing: the selected frame (or the frame laying out the selected
    // layer); with nothing selected, the hovered frame.
    let spacing_of = |i: NodeIdx| spacing::is_auto_layout(doc, i).then_some(i);
    let spacing_target = if st.hide_spacing {
        None
    } else if let Some(s) = selected.filter(|&s| on_page(s)) {
        spacing_of(s).or_else(|| doc.nodes[s].parent.and_then(spacing_of))
    } else {
        hovered.filter(|&h| on_page(h)).and_then(spacing_of)
    };
    if let Some(sp) = spacing_target.and_then(|t| spacing::spacing(doc, t)) {
        draw_spacing(&painter, &sp, view, canvas);
    }
    let sel = selected
        .filter(|&s| on_page(s))
        .and_then(|s| doc.nodes[s].bbox);
    let hov = hovered
        .filter(|&h| Some(h) != *selected && on_page(h))
        .and_then(|h| doc.nodes[h].bbox);
    if let Some(h) = hov {
        painter.rect_stroke(
            view.rect_to_screen(canvas, h),
            0.0,
            Stroke::new(1.0, ACCENT),
            StrokeKind::Outside,
        );
    }
    if let Some(s) = sel {
        let sr = view.rect_to_screen(canvas, s);
        painter.rect_stroke(sr, 0.0, Stroke::new(2.0, ACCENT), StrokeKind::Outside);
        badge(
            &painter,
            pos2(sr.center().x, sr.bottom() + 6.0),
            Align2::CENTER_TOP,
            &format!("{} × {}", num(s.width() as f64), num(s.height() as f64)),
            ACCENT,
        );
    }
    if let (Some(s), Some(h)) = (sel, hov) {
        for m in measure::measure(s, h) {
            let (a, b) = (view.to_screen(canvas, m.from), view.to_screen(canvas, m.to));
            painter.line_segment([a, b], Stroke::new(1.0, REDLINE));
            let tick = if (a.x - b.x).abs() > (a.y - b.y).abs() {
                vec2(0.0, 4.0)
            } else {
                vec2(4.0, 0.0)
            };
            for p in [a, b] {
                painter.line_segment([p - tick, p + tick], Stroke::new(1.0, REDLINE));
            }
            badge(
                &painter,
                a + (b - a) / 2.0,
                Align2::CENTER_CENTER,
                &num(m.value as f64),
                REDLINE,
            );
        }
    }

    // --- HUD ------------------------------------------------------------
    egui::Area::new(egui::Id::unique(("hud", page)))
        .fixed_pos(canvas.left_bottom() + vec2(10.0, -10.0))
        .pivot(Align2::LEFT_BOTTOM)
        .interactable(true)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style())
                .inner_margin(egui::Margin::symmetric(8, 3))
                .corner_radius(6)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("{}%", (view.zoom * 100.0).round())).monospace(),
                        );
                        if sharpening {
                            ui.weak("sharpening…");
                        }
                        ui.weak("ⓘ").on_hover_text(SHORTCUTS);
                    });
                });
        });

    let missing = doc.nodes[page]
        .children
        .iter()
        .filter(|&&f| {
            doc.nodes[f].visible && doc.nodes[f].bbox.is_some() && !st.svg_ready.contains(&f)
        })
        .count();
    let layers_missing = !doc.page_loaded(page) && !doc.nodes[page].children.is_empty();
    if missing > 0 || layers_missing {
        egui::Area::new(egui::Id::unique(("page-tasks", page)))
            .fixed_pos(pos2(canvas.center().x, canvas.top() + 12.0))
            .pivot(Align2::CENTER_TOP)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    if layers_missing {
                        task_row(
                            ui,
                            page_load.get(&page),
                            "Large file: this page's layers are not loaded yet.",
                            "Loading page layers…",
                            "Load layers (1+ API call)",
                            || actions.push(Action::LoadPage(page)),
                        );
                    }
                    if missing > 0 {
                        task_row(
                            ui,
                            page_render.get(&page),
                            &format!("{missing} frame(s) have no preview yet. Inspecting works without them."),
                            "Rendering page previews…",
                            "Render previews (1 API call)",
                            || actions.push(Action::RenderPage(page)),
                        );
                    }
                });
            });
    }
}

/// One line of the page task popup: a hint and a button, a spinner, or an error.
fn task_row(
    ui: &mut Ui,
    state: Option<&PageTask>,
    hint: &str,
    busy: &str,
    button: &str,
    mut on_click: impl FnMut(),
) {
    ui.horizontal(|ui| match state {
        Some(PageTask::Fetching) => {
            ui.spinner();
            ui.label(busy);
        }
        state => {
            if let Some(PageTask::Failed(e)) = state {
                ui.colored_label(REDLINE, "Failed").on_hover_text(e);
            } else {
                ui.label(hint);
            }
            if ui.button(button).clicked() {
                on_click();
            }
        }
    });
}

/// Outlines of a frame's descendants, so a page is usable before its previews exist.
fn wireframe(painter: &egui::Painter, doc: &Document, frame: NodeIdx, view: View, canvas: Rect) {
    const MAX_OUTLINES: usize = 4000;
    let stroke = Stroke::new(1.0, Color32::from_gray(205));
    let mut stack: Vec<NodeIdx> = doc.nodes[frame].children.clone();
    let mut drawn = 0;
    while let Some(i) = stack.pop() {
        let n = &doc.nodes[i];
        if !n.visible {
            continue;
        }
        if let Some(b) = n.bbox {
            let r = view.rect_to_screen(canvas, b);
            if r.width() < 2.0 && r.height() < 2.0 {
                continue;
            }
            if r.intersects(canvas) {
                painter.rect_stroke(r, 0.0, stroke, StrokeKind::Inside);
                drawn += 1;
                if drawn >= MAX_OUTLINES {
                    return;
                }
            }
        }
        stack.extend(&n.children);
    }
}

fn placeholder(painter: &egui::Painter, r: Rect, error: Option<&String>) {
    painter.rect_filled(r, 0.0, Color32::from_gray(250));
    painter.rect_stroke(
        r,
        0.0,
        Stroke::new(1.0, Color32::from_gray(200)),
        StrokeKind::Inside,
    );
    if let Some(e) = error
        && r.width() > 80.0
        && r.height() > 30.0
    {
        let galley = painter.layout(
            format!("Preview failed: {e}"),
            FontId::proportional(11.0),
            REDLINE,
            r.width() - 16.0,
        );
        painter.galley(r.min + vec2(8.0, 8.0), galley, REDLINE);
    }
}

fn draw_spacing(painter: &egui::Painter, sp: &Spacing, view: View, canvas: Rect) {
    for a in &sp.paddings {
        let r = view.rect_to_screen(canvas, a.rect);
        painter.rect_filled(r, 0.0, SPACING.gamma_multiply(0.22));
    }
    for a in &sp.gaps {
        let r = view.rect_to_screen(canvas, a.rect);
        painter.rect_filled(r, 0.0, SPACING.gamma_multiply(0.12));
        stripes(painter, r, SPACING.gamma_multiply(0.6));
    }
    for a in sp.paddings.iter().chain(&sp.gaps) {
        let r = view.rect_to_screen(canvas, a.rect);
        if r.intersects(canvas) {
            badge(
                painter,
                r.center(),
                Align2::CENTER_CENTER,
                &num(a.value as f64),
                SPACING,
            );
        }
    }
}

/// Diagonal hatching inside `r`, the way Figma marks gaps.
fn stripes(painter: &egui::Painter, r: Rect, color: Color32) {
    const STEP: f32 = 6.0;
    let clip = r.intersect(painter.clip_rect());
    if clip.width() <= 0.0 || clip.height() <= 0.0 {
        return;
    }
    let p = painter.with_clip_rect(clip);
    let stroke = Stroke::new(1.0, color);
    // Lines x - y = c, covering the visible part only.
    let mut c = (clip.left() - clip.bottom()) - (clip.left() - clip.bottom()).rem_euclid(STEP);
    while c < clip.right() - clip.top() {
        p.line_segment(
            [
                pos2(c + clip.top(), clip.top()),
                pos2(c + clip.bottom(), clip.bottom()),
            ],
            stroke,
        );
        c += STEP;
    }
}

/// Most translation labels drawn per frame (zoomed far out, they are noise).
const MAX_TRANSLATIONS: usize = 600;
const TRANSLATION_BG: Color32 = Color32::from_rgb(0xFF, 0xF4, 0xC8);
const TRANSLATION_FG: Color32 = Color32::from_rgb(0x2B, 0x23, 0x0A);

/// Paints each visible text layer's translation over it, sized to its box.
fn draw_translations(
    painter: &egui::Painter,
    doc: &Document,
    page: NodeIdx,
    view: View,
    canvas: Rect,
    tr: &Translator,
) {
    let mut drawn = 0;
    let mut stack: Vec<NodeIdx> = doc.nodes[page].children.iter().rev().copied().collect();
    while let Some(i) = stack.pop() {
        let n = &doc.nodes[i];
        if !n.visible {
            continue;
        }
        let Some(b) = n.bbox else { continue };
        let r = view.rect_to_screen(canvas, b);
        // Off screen: skip the subtree (frames clip their children).
        if !r.intersects(canvas) {
            continue;
        }
        stack.extend(n.children.iter().rev());
        let Some(t) = n.text.as_deref().and_then(|s| tr.get(s)) else {
            continue;
        };
        if r.height() < 5.0 || r.width() < 8.0 {
            continue;
        }
        let lines = n.text.as_deref().map_or(1, |s| s.lines().count().max(1)) as f32;
        let mut size = (r.height() / lines / 1.3).clamp(7.0, 48.0);
        let mut galley;
        loop {
            galley = painter.layout(
                t.to_owned(),
                FontId::proportional(size),
                TRANSLATION_FG,
                r.width().max(40.0),
            );
            if galley.size().y <= r.height() * 1.15 || size <= 7.0 {
                break;
            }
            size = (size * 0.85).max(7.0);
        }
        let area = Rect::from_min_size(r.min, galley.size().max(r.size())).expand(1.0);
        painter.rect_filled(area, 2.0, TRANSLATION_BG);
        let top = r.center().y - galley.size().y / 2.0;
        painter.galley(pos2(r.left(), top.max(area.top())), galley, TRANSLATION_FG);
        drawn += 1;
        if drawn >= MAX_TRANSLATIONS {
            break;
        }
    }
}

fn badge(painter: &egui::Painter, pos: Pos2, anchor: Align2, text: &str, color: Color32) {
    let galley =
        painter.layout_no_wrap(text.to_owned(), FontId::proportional(11.0), Color32::WHITE);
    let rect = anchor.anchor_size(pos, galley.size() + vec2(8.0, 4.0));
    painter.rect_filled(rect, CornerRadius::same(3), color);
    painter.galley(rect.min + vec2(4.0, 2.0), galley, Color32::WHITE);
}
