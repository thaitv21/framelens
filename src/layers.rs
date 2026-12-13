//! Left panel: a Pages list over a Layers tree, with Find.
//!
//! Rows are painted by hand on a fixed grid (chevron, icon, name, badge) so
//! they line up at every depth, fill the full width on hover and selection,
//! and end long names with an ellipsis. Only visible rows are built each
//! frame; the flattened tree, selection band and Find results are cached and
//! recomputed only when their inputs change, so pages with 100k+ layers stay
//! smooth.

use std::{collections::HashSet, ops::Range};

use egui::{
    Color32, CornerRadius, FontId, Key, KeyboardShortcut, Modifiers, Painter, Pos2, Rect, RichText,
    Sense, Shape, Stroke, StrokeKind, TextStyle, TextWrapMode, Ui, Vec2, WidgetText, pos2,
    text::{LayoutJob, TextFormat, TextWrapping},
    vec2,
};

use crate::{
    app::{Action, OpenFile, PageTask},
    model::{Document, LayoutDir, Node, NodeIdx},
    style,
    translate::Translator,
};

const ROW_H: f32 = 24.0;
const PAD: f32 = 8.0;
const INDENT: f32 = 12.0;
const SLOT: f32 = 16.0;
const GAP: f32 = 6.0;
const NAME_SIZE: f32 = 12.5;
const HEADER_SIZE: f32 = 11.0;
/// Find stops collecting here.
const MAX_RESULTS: usize = 10_000;
/// Alt+click expands at most this many nodes at once.
const MAX_EXPAND: usize = 20_000;

/// Per-file state of the panel.
#[derive(Default)]
pub struct LayerPanel {
    rows: Vec<Row>,
    rows_key: Option<(NodeIdx, u64, usize, usize)>,
    generation: u64,
    sel_key: Option<(Option<NodeIdx>, u64, bool)>,
    /// Row of the selection; the rows after it up to `sel_end` are its
    /// descendants (the band).
    sel_row: Option<usize>,
    sel_end: usize,
    /// Nearest visible ancestor when the selection is collapsed away.
    anchor_row: Option<usize>,
    query: String,
    results: Vec<Row>,
    results_key: Option<(String, NodeIdx, usize, bool, usize)>,
    results_capped: bool,
    /// The tree has keyboard focus (arrow keys); not egui focus, so the
    /// canvas shortcuts keep working.
    focused: bool,
    pages_collapsed: bool,
    pages_scrolled: bool,
    /// Last frame's scroll offset and viewport height of the active list.
    view: (f32, f32),
    ensure_visible: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Row {
    idx: NodeIdx,
    depth: u16,
    /// Hidden itself or under a hidden ancestor.
    hidden: bool,
}

/// Colors of one frame, derived from the theme.
struct Colors {
    text: Color32,
    strong: Color32,
    weak: Color32,
    hover_bg: Color32,
    sel_bg: Color32,
    sel_fg: Color32,
    band_bg: Color32,
    component: Color32,
    line: Color32,
}

impl Colors {
    fn of(ui: &Ui) -> Self {
        let v = ui.visuals();
        Self {
            text: v.text_color(),
            strong: v.strong_text_color(),
            weak: v.weak_text_color(),
            hover_bg: v.widgets.hovered.weak_bg_fill,
            sel_bg: v.selection.bg_fill,
            sel_fg: v.selection.stroke.color,
            band_bg: v.selection.bg_fill.gamma_multiply(0.35),
            component: style::component_color(v),
            line: v.widgets.noninteractive.bg_stroke.color,
        }
    }
}

pub fn show(
    ui: &mut Ui,
    file: &mut OpenFile,
    canvas_hover: Option<NodeIdx>,
    tr: &Translator,
    actions: &mut Vec<Action>,
) {
    let colors = Colors::of(ui);
    let panel_rect = ui.max_rect();
    // Arrow keys belong to the tree only after a click in it.
    if ui.input(|i| {
        i.pointer.any_pressed()
            && i.pointer
                .press_origin()
                .is_some_and(|p| !panel_rect.contains(p))
    }) {
        file.layers.focused = false;
    }

    if modal_open(ui) {
        file.layers.focused = false;
    }

    pages_section(ui, file, tr, &colors, actions);
    separator(ui, &colors);
    layers_header(ui, file, &colors, actions);
    find_field(ui, file);

    let page = file.page;
    if !file.doc.page_loaded(page) {
        unloaded_state(ui, file, actions);
        return;
    }
    if file.layers.query.trim().is_empty() {
        tree(ui, file, canvas_hover, tr, &colors, actions);
    } else {
        results(ui, file, tr, &colors, actions);
    }
}

fn modal_open(ui: &Ui) -> bool {
    ui.ctx().memory(|m| m.top_modal_layer().is_some())
}

impl LayerPanel {
    /// Keeps what the user set (Find text, folded Pages, keyboard focus) when
    /// the file is reloaded; caches start over because node indices change.
    pub fn carry_over(&mut self, previous: &LayerPanel) {
        self.query = previous.query.clone();
        self.pages_collapsed = previous.pages_collapsed;
        self.focused = previous.focused;
    }
}

// --- sections ---------------------------------------------------------------

fn separator(ui: &mut Ui, c: &Colors) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter()
        .hline(r.x_range(), r.center().y, Stroke::new(1.0, c.line));
}

/// Header line: a small weak title on the left.
fn header(ui: &mut Ui, title: &str, c: &Colors) -> (Rect, egui::Response) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
    ui.painter().text(
        pos2(r.left() + PAD, r.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        FontId::proportional(HEADER_SIZE),
        c.weak,
    );
    (r, resp)
}

fn pages_section(
    ui: &mut Ui,
    file: &mut OpenFile,
    tr: &Translator,
    c: &Colors,
    actions: &mut Vec<Action>,
) {
    let doc = file.doc.clone();
    let name = |p: NodeIdx| tr.get(&doc.nodes[p].name).unwrap_or(&doc.nodes[p].name);
    let many = doc.pages.len() > 1;
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
    let painter = ui.painter();
    let collapsed = file.layers.pages_collapsed || !many;
    if many && resp.hovered() {
        painter.rect_filled(r.shrink2(vec2(4.0, 0.0)), 4.0, c.hover_bg);
    }
    let right = if many {
        chevron(
            painter,
            pos2(r.right() - PAD - SLOT / 2.0, r.center().y),
            !collapsed,
            c.weak,
        );
        let count = doc.pages.len().to_string();
        let g = painter.layout_no_wrap(count, FontId::proportional(HEADER_SIZE), c.weak);
        let x = r.right() - PAD - SLOT - 4.0 - g.size().x;
        painter.galley(pos2(x, r.center().y - g.size().y / 2.0), g, c.weak);
        x - GAP
    } else {
        r.right() - PAD
    };
    if collapsed {
        // The current page stands in for the list.
        let g = text_galley(ui, name(file.page), right - r.left() - PAD, c.strong);
        ui.painter().galley(
            pos2(r.left() + PAD, r.center().y - g.size().y / 2.0),
            g,
            c.strong,
        );
    } else {
        ui.painter().text(
            pos2(r.left() + PAD, r.center().y),
            egui::Align2::LEFT_CENTER,
            "Pages",
            FontId::proportional(HEADER_SIZE),
            c.weak,
        );
    }
    if many {
        resp.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                true,
                if collapsed {
                    "Show pages"
                } else {
                    "Hide pages"
                },
            )
        });
    }
    if many && resp.clicked() {
        file.layers.pages_collapsed = !file.layers.pages_collapsed;
    }
    if collapsed {
        return;
    }

    let full = doc.pages.len() as f32 * ROW_H;
    let avail = ui.available_height();
    egui::Panel::top("pages-list")
        .resizable(true)
        .frame(egui::Frame::NONE)
        .default_size(full.min(avail * 0.35).max(48.0))
        .size_range(48.0..=(avail * 0.6).max(60.0))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("pages")
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for &p in &doc.pages {
                        let n = &doc.nodes[p];
                        if is_divider(&n.name) {
                            let (r, _) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 9.0),
                                Sense::hover(),
                            );
                            ui.painter().hline(
                                (r.left() + PAD)..=(r.right() - PAD),
                                r.center().y,
                                Stroke::new(1.0, c.line),
                            );
                            continue;
                        }
                        let (r, _) = ui
                            .allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
                        let resp = ui.interact(r, ui.scope_id().with(("page", p)), Sense::click());
                        let current = p == file.page;
                        resp.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::Role::ListItem,
                                true,
                                current,
                                format!("Page {}", name(p)),
                            )
                        });
                        if resp.hovered() {
                            ui.painter()
                                .rect_filled(r.shrink2(vec2(4.0, 0.0)), 4.0, c.hover_bg);
                        }
                        if current {
                            check(
                                ui.painter(),
                                pos2(r.left() + PAD + SLOT / 2.0, r.center().y),
                                c.text,
                            );
                            if !file.layers.pages_scrolled {
                                ui.scroll_to_rect(r, Some(egui::Align::Center));
                                file.layers.pages_scrolled = true;
                            }
                        }
                        let x = r.left() + PAD + SLOT + 4.0;
                        let right = r.right() - PAD - if doc.partial { SLOT + 4.0 } else { 0.0 };
                        let color = if current { c.strong } else { c.text };
                        let label = name(p);
                        let g = text_galley(ui, label, right - x, color);
                        let elided = g.elided;
                        ui.painter()
                            .galley(pos2(x, r.center().y - g.size().y / 2.0), g, color);
                        if doc.partial {
                            page_status(
                                ui,
                                file,
                                p,
                                pos2(r.right() - PAD - SLOT / 2.0, r.center().y),
                                c,
                            );
                        }
                        let resp = if elided || label != n.name {
                            resp.on_hover_text(&n.name)
                        } else {
                            resp
                        };
                        if resp.clicked() {
                            actions.push(Action::SetPage(p));
                        }
                    }
                });
        });
}

/// Whether layers of a page of a large file are loaded, loading or failed.
fn page_status(ui: &mut Ui, file: &OpenFile, p: NodeIdx, at: Pos2, c: &Colors) {
    if file.doc.page_loaded(p) {
        return;
    }
    let rect = Rect::from_center_size(at, Vec2::splat(12.0));
    match file.page_load.get(&p) {
        Some(PageTask::Fetching) => {
            // `place`, not `put`: it must not move the list's cursor.
            ui.place(rect, egui::Spinner::new().size(10.0));
        }
        Some(PageTask::Failed(e)) => {
            ui.painter()
                .circle_filled(at, 3.0, ui.visuals().error_fg_color);
            ui.interact(rect, ui.scope_id().with(("page-err", p)), Sense::hover())
                .on_hover_text(e);
        }
        None => {
            ui.painter()
                .circle_stroke(at, 3.0, Stroke::new(1.0, c.weak));
            ui.interact(
                rect,
                ui.scope_id().with(("page-unloaded", p)),
                Sense::hover(),
            )
            .on_hover_text("Layers not loaded yet");
        }
    }
}

fn is_divider(name: &str) -> bool {
    let t = name.trim();
    !t.is_empty()
        && t.chars()
            .all(|ch| matches!(ch, '-' | '—' | '–' | '_' | ' '))
}

fn layers_header(ui: &mut Ui, file: &mut OpenFile, c: &Colors, actions: &mut Vec<Action>) {
    let (r, _) = header(ui, "Layers", c);
    let mut x = r.right() - PAD;
    let mut button =
        |ui: &mut Ui, tip: &str, enabled: bool, paint: &dyn Fn(&Painter, Pos2, Color32)| {
            let rect = Rect::from_min_size(pos2(x - 20.0, r.center().y - 10.0), Vec2::splat(20.0));
            x -= 22.0;
            let resp = ui
                .interact(
                    rect,
                    ui.scope_id().with(("layers-btn", tip)),
                    if enabled {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                )
                .on_hover_text(tip);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, tip));
            if enabled && resp.hovered() {
                ui.painter().rect_filled(rect, 4.0, c.hover_bg);
            }
            let col = if enabled {
                c.text
            } else {
                c.weak.gamma_multiply(0.5)
            };
            paint(ui.painter(), rect.center(), col);
            enabled && resp.clicked()
        };
    if button(
        ui,
        "Reveal selection",
        file.selected.is_some(),
        &paint_crosshair,
    ) {
        actions.push(Action::Select {
            node: file.selected,
            reveal: true,
        });
    }
    if button(
        ui,
        "Collapse all",
        !file.expanded.is_empty(),
        &paint_collapse_all,
    ) {
        let (doc, page) = (&file.doc, file.page);
        file.expanded.retain(|&n| doc.page_of(n) != Some(page));
        file.expanded_rev += 1;
        file.layers.ensure_visible = Some(0);
    }
    if !file.layers.query.trim().is_empty() && file.doc.page_loaded(file.page) {
        let count = if file.layers.results_capped {
            format!("{MAX_RESULTS}+ results")
        } else {
            format!("{} results", file.layers.results.len())
        };
        ui.painter().text(
            pos2(x - 4.0, r.center().y),
            egui::Align2::RIGHT_CENTER,
            count,
            FontId::proportional(HEADER_SIZE),
            c.weak,
        );
    }
}

fn find_field(ui: &mut Ui, file: &mut OpenFile) {
    let loaded = file.doc.page_loaded(file.page);
    let id = egui::Id::unique("layer-find");
    if !modal_open(ui)
        && ui.input_mut(|i| i.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, Key::F)))
        && loaded
    {
        ui.memory_mut(|m| m.request_focus(id));
    }
    // A fixed rect: laid out in a row, the field's margins would make the
    // side panel grow a little every frame.
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    let field = row.shrink2(vec2(6.0, 2.0));
    let has_query = !file.layers.query.is_empty();
    let edit_rect = if has_query {
        field.with_max_x(field.right() - 22.0)
    } else {
        field
    };
    let edit = egui::TextEdit::singleline(&mut file.layers.query)
        .id(id)
        .hint_text(if loaded {
            "Find layer…  ⌘F"
        } else {
            "Load layers to search"
        })
        .margin(egui::Margin {
            left: 22,
            right: 6,
            top: 4,
            bottom: 4,
        })
        .desired_width(edit_rect.width())
        // Keep focus on Esc so it clears the query instead of reaching the canvas.
        .event_filter(egui::EventFilter {
            escape: true,
            horizontal_arrows: true,
            ..Default::default()
        });
    let resp = ui
        .add_enabled_ui(loaded, |ui| ui.put(edit_rect, edit))
        .inner;
    paint_magnifier(
        ui.painter(),
        pos2(edit_rect.left() + 12.0, edit_rect.center().y),
        ui.visuals().weak_text_color(),
    );
    let escaped = resp.has_focus() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    if escaped && !has_query {
        resp.surrender_focus();
    }
    if resp.has_focus() {
        // Typing (and Enter) belongs to the field, not to the tree.
        file.layers.focused = false;
    }
    let cleared = has_query && {
        let rect = Rect::from_center_size(
            pos2(field.right() - 10.0, field.center().y),
            Vec2::splat(18.0),
        );
        let resp = ui
            .interact(rect, ui.scope_id().with("find-clear"), Sense::click())
            .on_hover_text("Clear");
        let col = if resp.hovered() {
            ui.visuals().text_color()
        } else {
            ui.visuals().weak_text_color()
        };
        let (c, s) = (rect.center(), Stroke::new(1.4, col));
        ui.painter()
            .line_segment([c + vec2(-3.5, -3.5), c + vec2(3.5, 3.5)], s);
        ui.painter()
            .line_segment([c + vec2(-3.5, 3.5), c + vec2(3.5, -3.5)], s);
        resp.clicked()
    };
    if (escaped || cleared) && !file.layers.query.is_empty() {
        file.layers.query.clear();
        file.layers.focused = true;
        file.scroll_to_selected = true;
        resp.surrender_focus();
    }
    ui.add_space(4.0);
}

fn unloaded_state(ui: &mut Ui, file: &OpenFile, actions: &mut Vec<Action>) {
    let page = file.page;
    let frames = file.doc.nodes[page].children.len();
    ui.add_space(24.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new("Layers for this page aren't loaded").size(NAME_SIZE));
        ui.label(
            RichText::new(format!("{frames} top-level frame(s)"))
                .size(HEADER_SIZE)
                .weak(),
        );
        ui.add_space(8.0);
        match file.page_load.get(&page) {
            Some(PageTask::Fetching) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("Loading layers…");
                });
            }
            Some(PageTask::Failed(e)) => {
                ui.label(
                    RichText::new(e)
                        .color(ui.visuals().error_fg_color)
                        .size(HEADER_SIZE),
                );
                if ui.button("Retry").clicked() {
                    actions.push(Action::LoadPage(page));
                }
            }
            None => {
                let b = egui::Button::new(RichText::new("Load layers").color(Color32::WHITE))
                    .fill(style::ACCENT);
                if ui.add(b).on_hover_text("1+ API call").clicked() {
                    actions.push(Action::LoadPage(page));
                }
            }
        }
    });
}

fn empty_note(ui: &mut Ui, text: String) {
    ui.add_space(24.0);
    ui.vertical_centered(|ui| ui.label(RichText::new(text).weak().size(NAME_SIZE)));
}

// --- tree -------------------------------------------------------------------

fn tree(
    ui: &mut Ui,
    file: &mut OpenFile,
    canvas_hover: Option<NodeIdx>,
    tr: &Translator,
    c: &Colors,
    actions: &mut Vec<Action>,
) {
    let doc = file.doc.clone();
    let page = file.page;
    let p = &mut file.layers;
    let key = (
        page,
        file.expanded_rev,
        doc.nodes.len(),
        file.expanded.len(),
    );
    if p.rows_key != Some(key) {
        p.rows = flatten(&doc, &file.expanded, &doc.nodes[page].children);
        p.rows_key = Some(key);
        p.generation += 1;
    }
    let sel_key = (file.selected, p.generation, false);
    if p.sel_key != Some(sel_key) {
        (p.sel_row, p.sel_end, p.anchor_row) = anchors(&p.rows, &doc, file.selected);
        p.sel_key = Some(sel_key);
    }
    if p.rows.is_empty() {
        empty_note(ui, "This page is empty".into());
        return;
    }

    // Keyboard.
    if p.focused && !ui.ctx().egui_wants_keyboard_input() {
        let cur = p.sel_row;
        let key = ui.input_mut(read_nav_key);
        if let Some(k) = key {
            match nav(&p.rows, cur, p.anchor_row, k, &doc, &file.expanded, true) {
                Nav::None => {}
                Nav::Select(row) => {
                    actions.push(Action::Select {
                        node: Some(p.rows[row].idx),
                        reveal: false,
                    });
                    p.ensure_visible = Some(row);
                }
                Nav::Expand(n) => {
                    file.expanded.insert(n);
                    file.expanded_rev += 1;
                }
                Nav::Collapse(n) => {
                    file.expanded.remove(&n);
                    file.expanded_rev += 1;
                }
                Nav::ExpandAll(n, open) => {
                    set_subtree(&doc, &mut file.expanded, n, open);
                    file.expanded_rev += 1;
                }
                Nav::Zoom(n) => actions.push(Action::ZoomTo(n)),
            }
        }
    }

    let mut area = egui::ScrollArea::vertical()
        .id_salt(("layer-tree", page))
        .auto_shrink(false);
    if std::mem::take(&mut file.scroll_to_selected) {
        if let Some(i) = p.sel_row.or(p.anchor_row) {
            area = area.vertical_scroll_offset((i as f32 * ROW_H - p.view.1 / 2.0).max(0.0));
        }
    } else if let Some(i) = p.ensure_visible.take() {
        let (off, h) = p.view;
        let top = i as f32 * ROW_H;
        if top < off {
            area = area.vertical_scroll_offset(top);
        } else if top + ROW_H > off + h {
            area = area.vertical_scroll_offset(top + ROW_H - h);
        }
    }

    let rows = &p.rows;
    let (sel_row, sel_end, anchor_row) = (p.sel_row, p.sel_end, p.anchor_row);
    let mut toggle: Option<(NodeIdx, bool)> = None;
    let mut clicked_row = false;
    let out = ui
        .scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            area.show_rows(ui, ROW_H, rows.len(), |ui, range| {
                let tree_id = ui.scope_id().with("tree-rows");
                for i in range {
                    let row = rows[i];
                    let n = &doc.nodes[row.idx];
                    let (r, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
                    let resp = ui.interact(r, tree_id.with(row.idx), Sense::click());
                    let is_sel = sel_row == Some(i);
                    resp.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::Role::TreeItem,
                            true,
                            is_sel,
                            format!(
                                "{} {}, level {}",
                                n.kind,
                                tr.get(&n.name).unwrap_or(&n.name),
                                row.depth + 1
                            ),
                        )
                    });
                    let in_band = sel_row.is_some_and(|s| i > s && i < sel_end);
                    let bg = r.shrink2(vec2(4.0, 0.0));
                    let painter = ui.painter();
                    if is_sel {
                        let joined = sel_end > i + 1;
                        let radius = if joined {
                            CornerRadius {
                                nw: 4,
                                ne: 4,
                                sw: 0,
                                se: 0,
                            }
                        } else {
                            CornerRadius::same(4)
                        };
                        painter.rect_filled(bg, radius, c.sel_bg);
                    } else if in_band {
                        let last = i + 1 == sel_end;
                        let radius = if last {
                            CornerRadius {
                                nw: 0,
                                ne: 0,
                                sw: 4,
                                se: 4,
                            }
                        } else {
                            CornerRadius::ZERO
                        };
                        painter.rect_filled(bg, radius, c.band_bg);
                    } else if anchor_row == Some(i) {
                        painter.rect_filled(bg, 4.0, c.band_bg);
                    }
                    if resp.hovered() && !is_sel {
                        painter.rect_filled(bg, 4.0, c.hover_bg);
                    }
                    if canvas_hover == Some(row.idx) && !resp.hovered() {
                        painter.rect_stroke(
                            bg,
                            4.0,
                            Stroke::new(1.0, style::ACCENT),
                            StrokeKind::Inside,
                        );
                    }

                    let indent = (row.depth as f32 * INDENT).min(r.width() * 0.4);
                    let x0 = r.left() + PAD + indent;
                    let chevron_rect = Rect::from_min_size(pos2(x0, r.top()), vec2(SLOT, ROW_H));
                    let has_children = !n.children.is_empty();
                    let open = file.expanded.contains(&row.idx);
                    let pointer = resp.hover_pos();
                    if has_children {
                        let hot = pointer.is_some_and(|p| chevron_rect.contains(p));
                        chevron(
                            painter,
                            chevron_rect.center(),
                            open,
                            if hot { c.text } else { c.weak },
                        );
                    }
                    let (mut name_col, mut icon_col) = (c.text, c.weak);
                    if matches!(n.kind.as_str(), "COMPONENT" | "COMPONENT_SET" | "INSTANCE") {
                        (name_col, icon_col) = (c.component, c.component);
                    }
                    if is_sel {
                        (name_col, icon_col) = (c.sel_fg, c.sel_fg);
                    }
                    if row.hidden {
                        name_col = name_col.gamma_multiply(0.45);
                        icon_col = icon_col.gamma_multiply(0.45);
                    }
                    paint_icon(
                        painter,
                        pos2(x0 + SLOT + SLOT / 2.0, r.center().y),
                        n,
                        icon_col,
                    );

                    let badge = !n.visible;
                    let name_x = x0 + 2.0 * SLOT + GAP;
                    let name_w = r.right() - PAD - if badge { SLOT + 4.0 } else { 0.0 } - name_x;
                    let translated = tr.get(&n.name);
                    let display = translated.unwrap_or(&n.name);
                    let mut elided = false;
                    if name_w >= 24.0 {
                        let g = text_galley(ui, display, name_w, name_col);
                        elided = g.elided;
                        ui.painter().galley(
                            pos2(name_x, r.center().y - g.size().y / 2.0),
                            g,
                            name_col,
                        );
                    }
                    if badge {
                        paint_eye_off(
                            ui.painter(),
                            pos2(r.right() - PAD - SLOT / 2.0, r.center().y),
                            c.weak,
                        );
                    }

                    if resp.hovered() {
                        file.hovered = Some(row.idx);
                    }
                    let resp = resp.on_hover_text_at_pointer(if elided || translated.is_some() {
                        format!("{}\n{} · {}", n.name, n.kind, n.id)
                    } else {
                        format!("{} · {}", n.kind, n.id)
                    });
                    let on_chevron = has_children
                        && resp
                            .interact_pointer_pos()
                            .is_some_and(|p| chevron_rect.contains(p));
                    // A double click is also a click: check both.
                    if resp.clicked() {
                        clicked_row = true;
                        if on_chevron {
                            let alt = ui.input(|i| i.modifiers.alt);
                            toggle = Some((row.idx, alt));
                        } else {
                            actions.push(Action::Select {
                                node: Some(row.idx),
                                reveal: false,
                            });
                        }
                    }
                    if resp.double_clicked() && !on_chevron {
                        actions.push(Action::ZoomTo(row.idx));
                    }
                }
            })
        })
        .inner;
    p.view = (out.state.clamped_offset().y, out.inner_rect.height());
    // Click on the empty space below the rows clears the selection.
    let content_bottom = out.inner_rect.top() + rows.len() as f32 * ROW_H - p.view.0;
    if content_bottom < out.inner_rect.bottom() {
        let empty = out
            .inner_rect
            .with_min_y(content_bottom.max(out.inner_rect.top()));
        if ui
            .interact(
                empty,
                ui.scope_id().with(("tree-empty", page)),
                Sense::click(),
            )
            .clicked()
        {
            clicked_row = true;
            actions.push(Action::Select {
                node: None,
                reveal: false,
            });
        }
    }
    if clicked_row {
        p.focused = true;
    }
    if let Some((n, alt)) = toggle {
        let open = !file.expanded.contains(&n);
        if alt {
            set_subtree(&doc, &mut file.expanded, n, open);
        } else if open {
            file.expanded.insert(n);
        } else {
            file.expanded.remove(&n);
        }
        file.expanded_rev += 1;
    }
}

// --- find -------------------------------------------------------------------

fn results(
    ui: &mut Ui,
    file: &mut OpenFile,
    tr: &Translator,
    c: &Colors,
    actions: &mut Vec<Action>,
) {
    let doc = file.doc.clone();
    let page = file.page;
    let p = &mut file.layers;
    let q = p.query.trim().to_owned();
    let key = (
        q.clone(),
        page,
        doc.nodes.len(),
        tr.enabled(),
        tr.revision(),
    );
    if p.results_key.as_ref() != Some(&key) {
        (p.results, p.results_capped) = search(&doc, page, &q, |s| tr.get(s));
        p.results_key = Some(key);
    }
    if p.results.is_empty() {
        empty_note(ui, format!("No layers match \"{q}\""));
        return;
    }
    let q_lower = q.to_lowercase();

    if p.focused && !ui.ctx().egui_wants_keyboard_input() {
        let cur = file
            .selected
            .and_then(|s| p.results.iter().position(|r| r.idx == s));
        if let Some(k) = ui.input_mut(read_nav_key) {
            match nav(&p.results, cur, None, k, &doc, &file.expanded, false) {
                Nav::Select(row) => {
                    actions.push(Action::Select {
                        node: Some(p.results[row].idx),
                        reveal: true,
                    });
                    p.ensure_visible = Some(row);
                }
                Nav::Zoom(n) => actions.push(Action::ZoomTo(n)),
                _ => {}
            }
        }
    }

    let mut area = egui::ScrollArea::vertical()
        .id_salt(("layer-results", page))
        .auto_shrink(false);
    let scroll_to = std::mem::take(&mut file.scroll_to_selected)
        .then(|| {
            file.selected
                .and_then(|s| p.results.iter().position(|r| r.idx == s))
        })
        .flatten()
        .or(p.ensure_visible.take());
    if let Some(i) = scroll_to {
        let (off, h) = p.view;
        let top = i as f32 * ROW_H;
        if top < off || top + ROW_H > off + h {
            area = area.vertical_scroll_offset((top - h / 2.0).max(0.0));
        }
    }
    let results = &p.results;
    let selected = file.selected;
    let mut clicked = false;
    let out = ui
        .scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            area.show_rows(ui, ROW_H, results.len(), |ui, range| {
                let id = ui.scope_id().with("result-rows");
                for i in range {
                    let row = results[i];
                    let n = &doc.nodes[row.idx];
                    let (r, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
                    let resp = ui.interact(r, id.with(row.idx), Sense::click());
                    let is_sel = selected == Some(row.idx);
                    resp.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::Role::ListItem,
                            true,
                            is_sel,
                            format!("{} {}", n.kind, tr.get(&n.name).unwrap_or(&n.name)),
                        )
                    });
                    let bg = r.shrink2(vec2(4.0, 0.0));
                    if is_sel {
                        ui.painter().rect_filled(bg, 4.0, c.sel_bg);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(bg, 4.0, c.hover_bg);
                    }
                    let mut name_col =
                        if matches!(n.kind.as_str(), "COMPONENT" | "COMPONENT_SET" | "INSTANCE") {
                            c.component
                        } else {
                            c.text
                        };
                    if is_sel {
                        name_col = c.sel_fg;
                    }
                    let icon_col = if is_sel {
                        c.sel_fg
                    } else if name_col == c.text {
                        c.weak
                    } else {
                        name_col
                    };
                    let (name_col, icon_col) = if row.hidden {
                        (name_col.gamma_multiply(0.45), icon_col.gamma_multiply(0.45))
                    } else {
                        (name_col, icon_col)
                    };
                    let x0 = r.left() + PAD;
                    paint_icon(
                        ui.painter(),
                        pos2(x0 + SLOT / 2.0, r.center().y),
                        n,
                        icon_col,
                    );
                    let name_x = x0 + SLOT + GAP;
                    let translated = tr.get(&n.name);
                    let display = translated.unwrap_or(&n.name);
                    let context = parents(&doc, row.idx, tr);
                    let job = result_job(
                        display,
                        &q_lower,
                        &context,
                        name_col,
                        c,
                        r.right() - PAD - name_x,
                    );
                    let g = ui.fonts_mut(|f| f.layout_job(job));
                    ui.painter()
                        .galley(pos2(name_x, r.center().y - g.size().y / 2.0), g, name_col);
                    if resp.hovered() {
                        file.hovered = Some(row.idx);
                    }
                    let resp = resp.on_hover_text_at_pointer(format!(
                        "{}{}\n{} · {}",
                        n.name,
                        translated.map_or(String::new(), |t| format!("\n{t}")),
                        n.kind,
                        n.id
                    ));
                    if resp.clicked() {
                        clicked = true;
                        actions.push(Action::Select {
                            node: Some(row.idx),
                            reveal: true,
                        });
                    }
                    if resp.double_clicked() {
                        actions.push(Action::ZoomTo(row.idx));
                    }
                }
            })
        })
        .inner;
    p.view = (out.state.clamped_offset().y, out.inner_rect.height());
    if clicked {
        p.focused = true;
    }
}

/// Name with the match highlighted, then a weak " · Parent / Grandparent".
fn result_job(
    display: &str,
    q_lower: &str,
    context: &str,
    color: Color32,
    c: &Colors,
    width: f32,
) -> LayoutJob {
    let font = FontId::proportional(NAME_SIZE);
    let plain = TextFormat::simple(font.clone(), color);
    let mut job = LayoutJob {
        wrap: TextWrapping::truncate_at_width(width.max(10.0)),
        ..Default::default()
    };
    match match_range(display, q_lower) {
        Some(m) => {
            job.append(&display[..m.start], 0.0, plain.clone());
            job.append(
                &display[m.clone()],
                0.0,
                TextFormat {
                    background: c.sel_bg,
                    color: c.strong,
                    ..plain.clone()
                },
            );
            job.append(&display[m.end..], 0.0, plain);
        }
        None => job.append(display, 0.0, plain),
    }
    if !context.is_empty() {
        job.append(
            &format!("  ·  {context}"),
            0.0,
            TextFormat::simple(FontId::proportional(HEADER_SIZE), c.weak),
        );
    }
    job
}

/// The two nearest ancestors below the page, nearest last: "Screen / Card".
fn parents(doc: &Document, idx: NodeIdx, tr: &Translator) -> String {
    let mut names: Vec<&str> = doc
        .ancestors(idx)
        .take_while(|&a| doc.nodes[a].kind != "CANVAS")
        .take(2)
        .map(|a| tr.get(&doc.nodes[a].name).unwrap_or(&doc.nodes[a].name))
        .collect();
    names.reverse();
    names.join(" / ")
}

/// Byte range of a case-insensitive match of `q_lower` in `hay`, when the
/// lowercased text keeps the same byte offsets (true for ASCII and CJK).
fn match_range(hay: &str, q_lower: &str) -> Option<Range<usize>> {
    if q_lower.is_empty() {
        return None;
    }
    let lower = hay.to_lowercase();
    if lower.len() != hay.len() {
        return None;
    }
    let start = lower.find(q_lower)?;
    hay.is_char_boundary(start)
        .then_some(start..start + q_lower.len())
        .filter(|r| hay.is_char_boundary(r.end))
}

fn contains_ci(hay: &str, q_lower: &str) -> bool {
    if hay.is_ascii() && q_lower.is_ascii() {
        hay.as_bytes()
            .windows(q_lower.len().max(1))
            .any(|w| w.eq_ignore_ascii_case(q_lower.as_bytes()))
    } else {
        hay.to_lowercase().contains(q_lower)
    }
}

/// Layers of `page` whose name (or its translation) contains `query`, in
/// panel order; an exact node id comes first. Capped at [`MAX_RESULTS`].
fn search<'a>(
    doc: &Document,
    page: NodeIdx,
    query: &str,
    translate: impl Fn(&str) -> Option<&'a str>,
) -> (Vec<Row>, bool) {
    let q = query.trim().to_lowercase();
    let mut out = Vec::new();
    if q.is_empty() {
        return (out, false);
    }
    let by_id = doc
        .by_id
        .get(query.trim())
        .copied()
        .filter(|&i| doc.page_of(i) == Some(page) && i != page);
    if let Some(i) = by_id {
        let hidden = std::iter::once(i)
            .chain(doc.ancestors(i))
            .any(|a| !doc.nodes[a].visible);
        out.push(Row {
            idx: i,
            depth: 0,
            hidden,
        });
    }
    let mut stack: Vec<(NodeIdx, bool)> = doc.nodes[page]
        .children
        .iter()
        .map(|&c| (c, false))
        .collect();
    while let Some((i, parent_hidden)) = stack.pop() {
        let n = &doc.nodes[i];
        let hidden = parent_hidden || !n.visible;
        let hit =
            contains_ci(&n.name, &q) || translate(&n.name).is_some_and(|t| contains_ci(t, &q));
        if hit && Some(i) != by_id {
            if out.len() == MAX_RESULTS {
                return (out, true);
            }
            out.push(Row {
                idx: i,
                depth: 0,
                hidden,
            });
        }
        stack.extend(n.children.iter().map(|&c| (c, hidden)));
    }
    (out, false)
}

// --- model helpers (pure, tested) ---------------------------------------------

/// Visible rows in panel order (topmost layer first, like Figma). Iterative:
/// files nest deeply.
fn flatten(doc: &Document, expanded: &HashSet<NodeIdx>, roots: &[NodeIdx]) -> Vec<Row> {
    let mut out = Vec::new();
    let mut stack: Vec<(NodeIdx, u16, bool)> = roots.iter().map(|&i| (i, 0, false)).collect();
    while let Some((i, depth, parent_hidden)) = stack.pop() {
        let n = &doc.nodes[i];
        let hidden = parent_hidden || !n.visible;
        out.push(Row {
            idx: i,
            depth,
            hidden,
        });
        if expanded.contains(&i) {
            stack.extend(
                n.children
                    .iter()
                    .map(|&c| (c, depth.saturating_add(1), hidden)),
            );
        }
    }
    out
}

/// (selected row, end of its descendants, visible ancestor row).
fn anchors(
    rows: &[Row],
    doc: &Document,
    selected: Option<NodeIdx>,
) -> (Option<usize>, usize, Option<usize>) {
    let Some(s) = selected else {
        return (None, 0, None);
    };
    if let Some(r) = rows.iter().position(|row| row.idx == s) {
        let d = rows[r].depth;
        let end = rows[r + 1..]
            .iter()
            .position(|x| x.depth <= d)
            .map_or(rows.len(), |k| r + 1 + k);
        return (Some(r), end, None);
    }
    let ancestors: HashSet<NodeIdx> = doc.ancestors(s).collect();
    let anchor = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| ancestors.contains(&r.idx))
        .max_by_key(|(_, r)| r.depth)
        .map(|(i, _)| i);
    (None, 0, anchor)
}

/// Expands (or collapses) a whole subtree, at most [`MAX_EXPAND`] nodes.
fn set_subtree(doc: &Document, expanded: &mut HashSet<NodeIdx>, root: NodeIdx, open: bool) {
    let mut stack = vec![root];
    let mut seen = 0;
    while let Some(i) = stack.pop() {
        let n = &doc.nodes[i];
        if n.children.is_empty() {
            continue;
        }
        if open {
            expanded.insert(i);
        } else {
            expanded.remove(&i);
        }
        seen += 1;
        if seen >= MAX_EXPAND && open {
            break;
        }
        stack.extend(n.children.iter().copied());
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum NavKey {
    Up,
    Down,
    Left,
    Right,
    AltLeft,
    AltRight,
    Home,
    End,
    Enter,
}

#[derive(Debug, PartialEq)]
enum Nav {
    None,
    Select(usize),
    Expand(NodeIdx),
    Collapse(NodeIdx),
    ExpandAll(NodeIdx, bool),
    Zoom(NodeIdx),
}

fn read_nav_key(i: &mut egui::InputState) -> Option<NavKey> {
    [
        (Modifiers::ALT, Key::ArrowLeft, NavKey::AltLeft),
        (Modifiers::ALT, Key::ArrowRight, NavKey::AltRight),
        (Modifiers::NONE, Key::ArrowUp, NavKey::Up),
        (Modifiers::NONE, Key::ArrowDown, NavKey::Down),
        (Modifiers::NONE, Key::ArrowLeft, NavKey::Left),
        (Modifiers::NONE, Key::ArrowRight, NavKey::Right),
        (Modifiers::NONE, Key::Home, NavKey::Home),
        (Modifiers::NONE, Key::End, NavKey::End),
        (Modifiers::NONE, Key::Enter, NavKey::Enter),
    ]
    .into_iter()
    .find(|&(m, k, _)| i.consume_key(m, k))
    .map(|(.., nav)| nav)
}

/// Keyboard navigation over a row list. `tree`: rows form a tree (Left and
/// Right expand, collapse and move between parents and children).
fn nav(
    rows: &[Row],
    cur: Option<usize>,
    anchor: Option<usize>,
    key: NavKey,
    doc: &Document,
    expanded: &HashSet<NodeIdx>,
    tree: bool,
) -> Nav {
    if rows.is_empty() {
        return Nav::None;
    }
    let last = rows.len() - 1;
    let at = cur.or(anchor);
    match key {
        NavKey::Down => Nav::Select(at.map_or(0, |c| (c + 1).min(last))),
        NavKey::Up => Nav::Select(at.map_or(last, |c| c.saturating_sub(1))),
        NavKey::Home => Nav::Select(0),
        NavKey::End => Nav::Select(last),
        NavKey::Enter => cur.map_or(Nav::None, |c| Nav::Zoom(rows[c].idx)),
        _ if !tree => Nav::None,
        NavKey::Right | NavKey::Left | NavKey::AltRight | NavKey::AltLeft => {
            let Some(c) = cur else {
                return at.map_or(Nav::None, Nav::Select);
            };
            let row = rows[c];
            let has_children = !doc.nodes[row.idx].children.is_empty();
            let open = expanded.contains(&row.idx);
            match key {
                NavKey::AltRight if has_children => Nav::ExpandAll(row.idx, true),
                NavKey::AltLeft if has_children => Nav::ExpandAll(row.idx, false),
                NavKey::Right if has_children && !open => Nav::Expand(row.idx),
                NavKey::Right if has_children => Nav::Select((c + 1).min(last)),
                NavKey::Left if has_children && open => Nav::Collapse(row.idx),
                NavKey::Left | NavKey::AltLeft => rows[..c]
                    .iter()
                    .rposition(|r| r.depth < row.depth)
                    .map_or(Nav::None, Nav::Select),
                _ => Nav::None,
            }
        }
    }
}

// --- painting -----------------------------------------------------------------

fn text_galley(ui: &Ui, text: &str, width: f32, color: Color32) -> std::sync::Arc<egui::Galley> {
    WidgetText::from(RichText::new(text).size(NAME_SIZE).color(color)).into_galley(
        ui,
        Some(TextWrapMode::Truncate),
        width.max(1.0),
        TextStyle::Body,
    )
}

pub(crate) fn chevron(p: &Painter, c: Pos2, open: bool, col: Color32) {
    let pts = if open {
        vec![
            c + vec2(-3.5, -2.0),
            c + vec2(3.5, -2.0),
            c + vec2(0.0, 2.5),
        ]
    } else {
        vec![
            c + vec2(-2.0, -3.5),
            c + vec2(2.5, 0.0),
            c + vec2(-2.0, 3.5),
        ]
    };
    p.add(Shape::convex_polygon(pts, col, Stroke::NONE));
}

pub(crate) fn check(p: &Painter, c: Pos2, col: Color32) {
    p.add(Shape::line(
        vec![
            c + vec2(-4.0, 0.0),
            c + vec2(-1.0, 3.0),
            c + vec2(4.0, -3.0),
        ],
        Stroke::new(1.5, col),
    ));
}

fn diamond(c: Pos2, r: f32) -> Vec<Pos2> {
    vec![
        c + vec2(0.0, -r),
        c + vec2(r, 0.0),
        c + vec2(0.0, r),
        c + vec2(-r, 0.0),
    ]
}

fn dashed_square(p: &Painter, c: Pos2, half: f32, s: Stroke) {
    let r = Rect::from_center_size(c, Vec2::splat(half * 2.0));
    let pts = [
        r.left_top(),
        r.right_top(),
        r.right_bottom(),
        r.left_bottom(),
        r.left_top(),
    ];
    p.extend(Shape::dashed_line(&pts, s, 2.0, 2.0));
}

pub(crate) fn paint_icon(p: &Painter, c: Pos2, n: &Node, col: Color32) {
    let s = Stroke::new(1.2, col);
    match n.kind.as_str() {
        "FRAME" => match n.layout {
            LayoutDir::Vertical => {
                for dy in [-4.0, 0.0, 4.0] {
                    p.rect_filled(
                        Rect::from_center_size(c + vec2(0.0, dy), vec2(10.0, 2.0)),
                        0.5,
                        col,
                    );
                }
            }
            LayoutDir::Horizontal => {
                for dx in [-4.0, 0.0, 4.0] {
                    p.rect_filled(
                        Rect::from_center_size(c + vec2(dx, 0.0), vec2(2.0, 10.0)),
                        0.5,
                        col,
                    );
                }
            }
            LayoutDir::Grid => {
                for (dx, dy) in [(-3.0, -3.0), (3.0, -3.0), (-3.0, 3.0), (3.0, 3.0)] {
                    p.rect_filled(
                        Rect::from_center_size(c + vec2(dx, dy), Vec2::splat(4.0)),
                        0.5,
                        col,
                    );
                }
            }
            LayoutDir::None => {
                for d in [-2.5, 2.5] {
                    p.line_segment([c + vec2(d, -5.0), c + vec2(d, 5.0)], s);
                    p.line_segment([c + vec2(-5.0, d), c + vec2(5.0, d)], s);
                }
            }
        },
        "GROUP" => dashed_square(p, c, 5.0, s),
        "SECTION" => {
            let body = Rect::from_min_size(c + vec2(-5.5, -2.5), vec2(11.0, 8.0));
            p.rect_stroke(body, 1.0, s, StrokeKind::Middle);
            p.rect_filled(
                Rect::from_min_size(c + vec2(-5.5, -5.0), vec2(5.0, 2.0)),
                0.5,
                col,
            );
        }
        "COMPONENT" => {
            for (dx, dy) in [(0.0, -3.2), (3.2, 0.0), (0.0, 3.2), (-3.2, 0.0)] {
                p.add(Shape::convex_polygon(
                    diamond(c + vec2(dx, dy), 2.2),
                    col,
                    Stroke::NONE,
                ));
            }
        }
        "COMPONENT_SET" => {
            for (dx, dy) in [(0.0, -2.6), (2.6, 0.0), (0.0, 2.6), (-2.6, 0.0)] {
                p.add(Shape::convex_polygon(
                    diamond(c + vec2(dx, dy), 1.6),
                    col,
                    Stroke::NONE,
                ));
            }
            dashed_square(p, c, 6.0, Stroke::new(1.0, col));
        }
        "INSTANCE" => {
            p.add(Shape::closed_line(diamond(c, 5.0), s));
        }
        "TEXT" => {
            let s = Stroke::new(1.4, col);
            p.line_segment([c + vec2(-4.0, -4.5), c + vec2(4.0, -4.5)], s);
            p.line_segment([c + vec2(0.0, -4.5), c + vec2(0.0, 4.5)], s);
        }
        "RECTANGLE" => {
            p.rect_stroke(
                Rect::from_center_size(c, Vec2::splat(10.0)),
                1.0,
                s,
                StrokeKind::Middle,
            );
        }
        "ELLIPSE" => {
            p.circle_stroke(c, 5.0, s);
        }
        "LINE" => {
            p.line_segment([c + vec2(-5.0, 5.0), c + vec2(5.0, -5.0)], s);
        }
        "STAR" => {
            let pts = (0..10)
                .map(|k| {
                    let a = std::f32::consts::PI * (k as f32) / 5.0 - std::f32::consts::FRAC_PI_2;
                    let r = if k % 2 == 0 { 5.0 } else { 2.2 };
                    c + vec2(a.cos() * r, a.sin() * r)
                })
                .collect();
            p.add(Shape::closed_line(pts, s));
        }
        "REGULAR_POLYGON" => {
            p.add(Shape::closed_line(
                vec![c + vec2(0.0, -5.0), c + vec2(5.0, 4.0), c + vec2(-5.0, 4.0)],
                s,
            ));
        }
        "VECTOR" => {
            p.add(Shape::closed_line(
                vec![
                    c + vec2(0.0, -5.0),
                    c + vec2(4.0, 1.0),
                    c + vec2(0.0, 5.0),
                    c + vec2(-4.0, 1.0),
                ],
                s,
            ));
            p.circle_filled(c + vec2(0.0, 0.5), 1.0, col);
        }
        "BOOLEAN_OPERATION" => {
            p.circle_stroke(c + vec2(-1.8, 0.0), 3.5, s);
            p.circle_stroke(c + vec2(1.8, 0.0), 3.5, s);
        }
        _ => {
            p.circle_filled(c, 1.5, col);
        }
    }
}

pub(crate) fn paint_eye_off(p: &Painter, c: Pos2, col: Color32) {
    let s = Stroke::new(1.2, col);
    p.add(Shape::closed_line(
        vec![
            c + vec2(-5.0, 0.0),
            c + vec2(0.0, -3.0),
            c + vec2(5.0, 0.0),
            c + vec2(0.0, 3.0),
        ],
        s,
    ));
    p.line_segment([c + vec2(-4.0, 4.0), c + vec2(4.0, -4.0)], s);
}

fn paint_magnifier(p: &Painter, c: Pos2, col: Color32) {
    let s = Stroke::new(1.3, col);
    p.circle_stroke(c + vec2(-1.0, -1.0), 4.0, s);
    p.line_segment([c + vec2(2.0, 2.0), c + vec2(5.0, 5.0)], s);
}

fn paint_crosshair(p: &Painter, c: Pos2, col: Color32) {
    let s = Stroke::new(1.2, col);
    p.circle_stroke(c, 4.0, s);
    for (a, b) in [
        (vec2(0.0, -7.0), vec2(0.0, -2.0)),
        (vec2(0.0, 2.0), vec2(0.0, 7.0)),
        (vec2(-7.0, 0.0), vec2(-2.0, 0.0)),
        (vec2(2.0, 0.0), vec2(7.0, 0.0)),
    ] {
        p.line_segment([c + a, c + b], s);
    }
}

fn paint_collapse_all(p: &Painter, c: Pos2, col: Color32) {
    let s = Stroke::new(1.3, col);
    p.add(Shape::line(
        vec![
            c + vec2(-4.0, -6.0),
            c + vec2(0.0, -2.0),
            c + vec2(4.0, -6.0),
        ],
        s,
    ));
    p.add(Shape::line(
        vec![c + vec2(-4.0, 6.0), c + vec2(0.0, 2.0), c + vec2(4.0, 6.0)],
        s,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::sample;
    use serde_json::json;

    fn ids(d: &Document, rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| d.nodes[r.idx].id.clone()).collect()
    }

    #[test]
    fn flatten_respects_expansion_order_and_hidden() {
        let d = sample();
        let page = d.pages[0];
        let rows = flatten(&d, &HashSet::new(), &d.nodes[page].children);
        assert_eq!(ids(&d, &rows), ["1:1"]);

        let expanded: HashSet<_> = [d.by_id["1:1"], d.by_id["1:2"]].into();
        let rows = flatten(&d, &expanded, &d.nodes[page].children);
        assert_eq!(ids(&d, &rows), ["1:1", "1:4", "1:2", "1:3"]);
        assert_eq!(
            rows.iter().map(|r| r.depth).collect::<Vec<_>>(),
            [0, 1, 1, 2]
        );
        assert!(rows[1].hidden && !rows[2].hidden);
    }

    #[test]
    fn hidden_is_inherited() {
        let d = Document::from_value(
            json!({ "document": { "id": "0:0", "type": "DOCUMENT", "children": [
            { "id": "0:1", "type": "CANVAS", "children": [
                { "id": "1:1", "type": "FRAME", "visible": false, "children": [
                    { "id": "1:2", "type": "TEXT", "name": "child" } ] } ] } ] } }),
        )
        .unwrap();
        let rows = flatten(&d, &[d.by_id["1:1"]].into(), &d.nodes[d.pages[0]].children);
        assert!(rows.iter().all(|r| r.hidden));
    }

    #[test]
    fn deep_chain_does_not_overflow() {
        // Built as text: a 5000-deep serde_json::Value would itself overflow
        // the test thread's stack when serialized or dropped.
        const DEPTH: usize = 5000;
        let mut text = String::from(
            r#"{"document":{"id":"0:0","type":"DOCUMENT","children":[{"id":"0:1","type":"CANVAS","children":["#,
        );
        for i in (1..=DEPTH).rev() {
            text.push_str(&format!(r#"{{"id":"9:{i}","type":"GROUP","children":["#));
        }
        text.push_str(r#"{"id":"9:0","type":"RECTANGLE"}"#);
        text.push_str(&"]}".repeat(DEPTH));
        text.push_str("]}]}}");
        let n = std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(move || {
                let d = Document::parse(text.as_bytes()).unwrap();
                let all: HashSet<_> = (0..d.nodes.len()).collect();
                flatten(&d, &all, &d.nodes[d.pages[0]].children).len()
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(n, DEPTH + 1);
    }

    #[test]
    fn selection_band_and_anchor() {
        let d = sample();
        let page = d.pages[0];
        let expanded: HashSet<_> = [d.by_id["1:1"], d.by_id["1:2"]].into();
        let rows = flatten(&d, &expanded, &d.nodes[page].children);
        // Frame selected: every other row is its descendant.
        assert_eq!(anchors(&rows, &d, Some(d.by_id["1:1"])), (Some(0), 4, None));
        // Group selected: the band is its one child.
        assert_eq!(anchors(&rows, &d, Some(d.by_id["1:2"])), (Some(2), 4, None));
        // Leaf: no band.
        assert_eq!(anchors(&rows, &d, Some(d.by_id["1:4"])), (Some(1), 2, None));
        // Selection inside a collapsed group: anchored on the group.
        let rows = flatten(&d, &[d.by_id["1:1"]].into(), &d.nodes[page].children);
        assert_eq!(anchors(&rows, &d, Some(d.by_id["1:3"])), (None, 0, Some(2)));
    }

    #[test]
    fn find_matches_names_translations_and_ids() {
        let d = sample();
        let page = d.pages[0];
        let none = |_: &str| -> Option<&str> { None };
        let names = |q: &str| {
            let (rows, _) = search(&d, page, q, none);
            ids(&d, &rows)
        };
        assert_eq!(names("BOX"), ["1:3"]);
        assert_eq!(names("e"), ["1:1", "1:4"]); // Screen, Hidden
        assert!(names("zzz").is_empty());
        assert_eq!(names("1:3"), ["1:3"]);
        let tr = |s: &str| (s == "Group").then_some("Nhóm");
        let (rows, _) = search(&d, page, "nhóm", tr);
        assert_eq!(ids(&d, &rows), ["1:2"]);
        assert_eq!(match_range("撤回成功", "成功"), Some(6..12));
        assert_eq!(match_range("Status Bar", "bar"), Some(7..10));
    }

    #[test]
    fn keyboard_navigation() {
        let d = sample();
        let page = d.pages[0];
        let mut expanded: HashSet<_> = [d.by_id["1:1"]].into();
        let rows = flatten(&d, &expanded, &d.nodes[page].children); // 1:1, 1:4, 1:2
        let n =
            |cur, key, expanded: &HashSet<NodeIdx>| nav(&rows, cur, None, key, &d, expanded, true);
        assert_eq!(n(None, NavKey::Down, &expanded), Nav::Select(0));
        assert_eq!(n(None, NavKey::Up, &expanded), Nav::Select(2));
        assert_eq!(n(Some(2), NavKey::Down, &expanded), Nav::Select(2));
        assert_eq!(n(Some(0), NavKey::Up, &expanded), Nav::Select(0));
        assert_eq!(
            n(Some(2), NavKey::Right, &expanded),
            Nav::Expand(d.by_id["1:2"])
        );
        assert_eq!(n(Some(0), NavKey::Right, &expanded), Nav::Select(1));
        assert_eq!(
            n(Some(0), NavKey::Left, &expanded),
            Nav::Collapse(d.by_id["1:1"])
        );
        assert_eq!(n(Some(1), NavKey::Left, &expanded), Nav::Select(0));
        expanded.clear();
        assert_eq!(
            n(Some(0), NavKey::Left, &expanded),
            Nav::None,
            "top level: parent is the page"
        );
        assert_eq!(
            n(Some(1), NavKey::Enter, &expanded),
            Nav::Zoom(d.by_id["1:4"])
        );
        assert_eq!(
            n(Some(0), NavKey::AltRight, &expanded),
            Nav::ExpandAll(d.by_id["1:1"], true)
        );
        // Flat lists ignore Left/Right.
        assert_eq!(
            nav(&rows, Some(0), None, NavKey::Right, &d, &expanded, false),
            Nav::None
        );
        // From the anchor when the selection is collapsed away.
        assert_eq!(
            nav(&rows, None, Some(2), NavKey::Up, &d, &expanded, true),
            Nav::Select(1)
        );
    }

    #[test]
    fn subtree_expansion() {
        let d = sample();
        let mut expanded = HashSet::new();
        set_subtree(&d, &mut expanded, d.by_id["1:1"], true);
        assert!(expanded.contains(&d.by_id["1:1"]) && expanded.contains(&d.by_id["1:2"]));
        set_subtree(&d, &mut expanded, d.by_id["1:1"], false);
        assert!(expanded.is_empty());
    }

    #[test]
    fn dividers() {
        assert!(is_divider("----------"));
        assert!(is_divider(" — — "));
        assert!(!is_divider("Page 1"));
        assert!(!is_divider(""));
    }
}
