//! Right panel: properties of the selected node, laid out for developers who
//! implement the design. Every value is click-to-copy (with a short "Copied"
//! flash), colours follow a HEX / RGB / HSL toggle, auto layout is drawn as a
//! padding and gap diagram, and CSS and raw JSON are syntax coloured. Work
//! that depends only on the node (CSS text, bindings, the pretty JSON) is
//! cached per selection.

use std::{
    hash::Hash,
    ops::Range,
    sync::{Arc, OnceLock},
};

use egui::{
    Align2, Color32, FontFamily, FontId, Id, Mesh, Painter, Pos2, Rect, Response, RichText, Sense,
    Shape, Stroke, StrokeKind, TextStyle, TextWrapMode, Ui, Vec2, WidgetText, pos2,
    text::{LayoutJob, TextFormat, TextWrapping},
    vec2,
};
use serde_json::{Map, Value};

use crate::{
    app::OpenFile,
    css::{self, ColorFmt, Rgba, arr, f, is_visible, num, s},
    layers,
    model::{Document, NodeIdx},
    style,
    translate::{self, Translator},
};

const PAD: f32 = 8.0;
const HEADER_H: f32 = 24.0;
const ROW_H: f32 = 22.0;
const KEY_W: f32 = 84.0;
const KEY_SIZE: f32 = 11.5;
const VAL_SIZE: f32 = 12.0;
const HEADER_SIZE: f32 = 11.0;
const SMALL: f32 = 10.5;
const SWATCH: f32 = 14.0;
/// How long "Copied" stays after a click.
const COPY_FLASH: f64 = 1.2;
/// Text content shown (copy always takes all of it).
const MAX_TEXT: usize = 20_000;

// --- theme --------------------------------------------------------------------

struct Colors {
    text: Color32,
    strong: Color32,
    weak: Color32,
    line: Color32,
    hover_bg: Color32,
    field_bg: Color32,
    code_bg: Color32,
    component: Color32,
    translation: Color32,
    prop: Color32,
    number: Color32,
    string: Color32,
    checker: (Color32, Color32),
}

impl Colors {
    fn of(ui: &Ui) -> Self {
        let v = ui.visuals();
        let dark = v.dark_mode;
        let pick = |d: u32, l: u32| {
            let c = if dark { d } else { l };
            Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
        };
        Self {
            text: v.text_color(),
            strong: v.strong_text_color(),
            weak: v.weak_text_color(),
            line: v.widgets.noninteractive.bg_stroke.color,
            hover_bg: v.widgets.hovered.weak_bg_fill,
            field_bg: v.faint_bg_color,
            code_bg: v.extreme_bg_color,
            component: style::component_color(v),
            translation: pick(0xF5C24C, 0x9A6700),
            prop: pick(0x7CC4FF, 0x0B6BBF),
            number: pick(0xF0A868, 0xB35A00),
            string: pick(0x8FD18F, 0x1F7A3A),
            checker: if dark {
                (pick(0x5A5A5A, 0), pick(0x404040, 0))
            } else {
                (Color32::WHITE, pick(0, 0xD9D9D9))
            },
        }
    }
}

/// What every widget of one frame needs.
struct Kit {
    c: Colors,
    fmt: ColorFmt,
    now: f64,
}

fn fmt_id() -> Id {
    Id::unique("insp-color-fmt")
}

fn copied_id() -> Id {
    Id::unique("insp-copied")
}

impl Kit {
    fn new(ui: &Ui) -> Self {
        Self {
            c: Colors::of(ui),
            fmt: ui
                .ctx()
                .data(|d| d.get_temp::<ColorFmt>(fmt_id()))
                .unwrap_or_default(),
            now: ui.input(|i| i.time),
        }
    }

    fn copy(&self, ui: &Ui, id: Id, text: String) {
        ui.ctx().copy_text(text);
        ui.ctx()
            .data_mut(|d| d.insert_temp(copied_id(), (id, self.now)));
    }

    /// Whether `id` was copied a moment ago (and keeps repainting until the
    /// flash is over).
    fn flashing(&self, ui: &Ui, id: Id) -> bool {
        let Some((who, at)) = ui.ctx().data(|d| d.get_temp::<(Id, f64)>(copied_id())) else {
            return false;
        };
        let left = COPY_FLASH - (self.now - at);
        if who == id && left > 0.0 {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(left));
            true
        } else {
            false
        }
    }
}

// --- cache --------------------------------------------------------------------

/// Derived data of the selected node, rebuilt when the selection changes.
struct NodeCache {
    /// The document and node this was built for. Weak, so a closed file is
    /// freed, and compared by identity: an address can be reused by a new
    /// document, a live Weak's cannot.
    doc: std::sync::Weak<Document>,
    idx: NodeIdx,
    css: String,
    decls: Vec<(Range<usize>, Range<usize>)>,
    vars: Vec<(String, String)>,
    mixed: Vec<MixedStyle>,
    json: OnceLock<JsonView>,
    /// Raw JSON line filter: (query, matching line numbers).
    json_filter: std::sync::Mutex<Option<(String, Arc<Vec<u32>>)>>,
}

struct JsonView {
    text: String,
    line_starts: Vec<u32>,
}

impl JsonView {
    fn line(&self, i: usize) -> &str {
        let start = self.line_starts[i] as usize;
        let end = self
            .line_starts
            .get(i + 1)
            .map_or(self.text.len(), |&e| e as usize);
        self.text[start..end].trim_end_matches('\n')
    }
}

fn cache_for(ui: &Ui, doc: &Arc<Document>, idx: NodeIdx, m: &Map<String, Value>) -> Arc<NodeCache> {
    let id = Id::unique("insp-node-cache");
    if let Some(c) = ui.ctx().data(|d| d.get_temp::<Arc<NodeCache>>(id))
        && c.idx == idx
        && std::sync::Weak::ptr_eq(&c.doc, &Arc::downgrade(doc))
    {
        return c;
    }
    // A new selection: a "Copied" mark belongs to the previous one.
    ui.ctx().data_mut(|d| d.remove::<(Id, f64)>(copied_id()));
    let n = &doc.nodes[idx];
    let css = css::node_css(n, m);
    let decls = css::css_decls(&css);
    let cache = Arc::new(NodeCache {
        doc: Arc::downgrade(doc),
        idx,
        decls,
        css,
        vars: m
            .get("boundVariables")
            .map(flatten_bindings)
            .unwrap_or_default(),
        mixed: if n.kind == "TEXT" {
            mixed_styles(m)
        } else {
            Vec::new()
        },
        json: OnceLock::new(),
        json_filter: std::sync::Mutex::default(),
    });
    ui.ctx().data_mut(|d| d.insert_temp(id, cache.clone()));
    cache
}

impl NodeCache {
    fn json(&self, m: &Map<String, Value>) -> &JsonView {
        self.json.get_or_init(|| {
            let text = serde_json::to_string_pretty(m).unwrap_or_default();
            let line_starts = line_starts(&text);
            JsonView { text, line_starts }
        })
    }

    /// The variable bound to a field (`itemSpacing`, `fills[0]`, …).
    fn var_for(&self, field: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(path, _)| path == field)
            .map(|(_, id)| id.as_str())
    }

    /// A variable bound to any corner radius.
    fn radius_var(&self) -> Option<&str> {
        self.vars
            .iter()
            .find(|(path, _)| path.contains("Radius") || path.contains("RADIUS"))
            .map(|(_, id)| id.as_str())
    }

    /// CSS declarations whose property passes `keep`, one per line.
    fn css_where(&self, keep: impl Fn(&str) -> bool) -> String {
        self.decls
            .iter()
            .filter(|(p, _)| keep(&self.css[p.clone()]))
            .map(|(p, v)| format!("{}: {};\n", &self.css[p.clone()], &self.css[v.clone()]))
            .collect()
    }
}

// --- entry ------------------------------------------------------------------------

pub fn show(ui: &mut Ui, file: &OpenFile, tr: &Translator) {
    let kit = Kit::new(ui);
    let Some(idx) = file.selected else {
        empty_state(ui, file, &kit);
        return;
    };
    let doc = &file.doc;
    let props = doc.props(idx);
    let m = &*props;
    let cache = cache_for(ui, doc, idx, m);

    header(ui, file, idx, m, &cache, tr, &kit);
    separator(ui, &kit);
    egui::ScrollArea::vertical()
        .id_salt("inspector")
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            sections(ui, doc, idx, m, &cache, tr, &kit);
            ui.add_space(12.0);
        });
}

fn empty_state(ui: &mut Ui, file: &OpenFile, kit: &Kit) {
    let doc = &file.doc;
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.add_space(PAD);
        ui.add(egui::Label::new(RichText::new(&doc.name).size(14.0).color(kit.c.strong)).wrap());
    });
    ui.horizontal(|ui| {
        ui.add_space(PAD);
        ui.label(
            RichText::new(format!("Version {} · {}", doc.version, doc.last_modified))
                .size(KEY_SIZE)
                .color(kit.c.weak),
        );
    });
    ui.add_space(4.0);
    separator(ui, kit);
    ui.spacing_mut().item_spacing.y = 0.0;
    prop_row(
        ui,
        kit,
        "pages",
        "Pages",
        Val::new(doc.pages.len().to_string()).mono(),
    );
    prop_row(
        ui,
        kit,
        "layers",
        "Layers",
        Val::new(doc.nodes.len().to_string()).mono(),
    );
    if doc.partial {
        let loaded = doc.pages.iter().filter(|&&p| doc.page_loaded(p)).count();
        prop_row(
            ui,
            kit,
            "loaded",
            "Loaded",
            Val::new(format!("{loaded} of {} pages", doc.pages.len())),
        );
    }
    if !file.key.is_empty() {
        prop_row(
            ui,
            kit,
            "key",
            "File key",
            Val::new(file.key.clone()).mono(),
        );
        prop_row(
            ui,
            kit,
            "link",
            "Link",
            Val::new(format!("https://www.figma.com/design/{}/", file.key)).weak(),
        );
    }
    ui.add_space(12.0);
    for (k, v) in [
        ("Click", "inspect a layer"),
        ("Hover", "distances to the selection"),
        ("⌘F", "find a layer"),
        ("↑↓ ←→", "move in the layer tree"),
    ] {
        ui.horizontal(|ui| {
            ui.add_space(PAD);
            ui.add_sized(
                vec2(KEY_W - 4.0, 18.0),
                egui::Label::new(RichText::new(k).size(KEY_SIZE).color(kit.c.text)),
            );
            ui.label(RichText::new(v).size(KEY_SIZE).color(kit.c.weak));
        });
    }
}

// --- pinned header --------------------------------------------------------------------

fn header(
    ui: &mut Ui,
    file: &OpenFile,
    idx: NodeIdx,
    m: &Map<String, Value>,
    cache: &NodeCache,
    tr: &Translator,
    kit: &Kit,
) {
    let doc = &file.doc;
    let n = &doc.nodes[idx];
    let c = &kit.c;
    ui.add_space(6.0);
    // Name (and translation), with the node's icon.
    ui.horizontal(|ui| {
        ui.add_space(PAD);
        let (icon_rect, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
        let icon_col = if is_component_kind(&n.kind) {
            c.component
        } else {
            c.weak
        };
        layers::paint_icon(ui.painter(), icon_rect.center(), n, icon_col);
        ui.vertical(|ui| {
            ui.set_width(ui.available_width() - PAD);
            let translated = tr.get(&n.name);
            let main = translated.unwrap_or(&n.name);
            name_label(ui, kit, main, 14.0, c.strong, "name");
            if translated.is_some() {
                name_label(ui, kit, &n.name, KEY_SIZE, c.weak, "name-original");
            }
        });
    });
    ui.add_space(4.0);

    // Chips: kind, size, id, hidden.
    ui.horizontal_wrapped(|ui| {
        ui.add_space(PAD);
        ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
        let kind = if n.kind == "INSTANCE" {
            m.get("componentId")
                .and_then(Value::as_str)
                .and_then(|cid| doc.components.get(cid))
                .map_or_else(
                    || "Instance".to_owned(),
                    |main| format!("Instance of {main}"),
                )
        } else {
            kind_label(&n.kind).to_owned()
        };
        let (fill, fg) = if is_component_kind(&n.kind) {
            (c.component.gamma_multiply(0.18), c.component)
        } else {
            (c.field_bg, c.text)
        };
        chip(ui, kit, "chip-kind", &kind, kind.clone(), false, fill, fg);
        if let Some(b) = n.bbox {
            let size = format!("{} × {}", num(b.width() as f64), num(b.height() as f64));
            let copy = format!(
                "width: {}px;\nheight: {}px;",
                num(b.width() as f64),
                num(b.height() as f64)
            );
            chip(ui, kit, "chip-size", &size, copy, true, c.field_bg, c.text);
        }
        chip(
            ui,
            kit,
            "chip-id",
            &n.id,
            n.id.clone(),
            true,
            c.field_bg,
            c.weak,
        );
        if !n.visible {
            chip(
                ui,
                kit,
                "chip-hidden",
                "Hidden",
                "hidden".into(),
                false,
                style::WARN.gamma_multiply(0.18),
                style::WARN,
            );
        }
    });
    ui.add_space(4.0);

    // Breadcrumb, colour format and quick copies.
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    let mut right = row.right() - PAD;
    let mut icon_button =
        |ui: &mut Ui, salt: &str, tip: &str, glyph: Glyph, text: &dyn Fn() -> String| {
            let rect = Rect::from_min_size(pos2(right - 20.0, row.top()), Vec2::splat(20.0));
            right -= 22.0;
            let id = ui.scope_id().with(("insp-hdr", salt));
            let resp = ui.interact(rect, id, Sense::click()).on_hover_text(tip);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
            if resp.hovered() {
                ui.painter().rect_filled(rect, 4.0, c.hover_bg);
            }
            if resp.clicked() {
                kit.copy(ui, id, text());
            }
            if kit.flashing(ui, id) {
                layers::check(ui.painter(), rect.center(), style::ACCENT);
            } else {
                paint_glyph(
                    ui.painter(),
                    rect.center(),
                    glyph,
                    if resp.hovered() { c.text } else { c.weak },
                );
            }
        };
    icon_button(ui, "css", "Copy CSS", Glyph::Braces, &|| cache.css.clone());
    if !file.key.is_empty() {
        icon_button(
            ui,
            "link",
            "Copy link to this layer in Figma",
            Glyph::Link,
            &|| figma_link(&file.key, &n.id),
        );
    }
    // HEX | RGB | HSL
    let mut fmt = kit.fmt;
    for (label, value) in [
        ("HSL", ColorFmt::Hsl),
        ("RGB", ColorFmt::Rgb),
        ("HEX", ColorFmt::Hex),
    ] {
        let rect = Rect::from_min_size(pos2(right - 30.0, row.top() + 1.0), vec2(30.0, 18.0));
        right -= 30.0;
        let resp = ui
            .interact(
                rect,
                ui.scope_id().with(("insp-fmt", label)),
                Sense::click(),
            )
            .on_hover_text("Colour format for display and copy");
        let active = fmt == value;
        if active {
            ui.painter().rect_filled(rect, 4.0, c.field_bg);
        } else if resp.hovered() {
            ui.painter().rect_filled(rect, 4.0, c.hover_bg);
        }
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(10.0),
            if active { c.strong } else { c.weak },
        );
        if resp.clicked() {
            fmt = value;
        }
    }
    if fmt != kit.fmt {
        ui.ctx().data_mut(|d| d.insert_temp(fmt_id(), fmt));
    }
    // Breadcrumb in what is left.
    let parts: Vec<&str> = doc
        .ancestors(idx)
        .take_while(|&a| doc.nodes[a].kind != "CANVAS")
        .map(|a| tr.get(&doc.nodes[a].name).unwrap_or(&doc.nodes[a].name))
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if !parts.is_empty() {
        let width = right - row.left() - PAD - 6.0;
        let crumb = elide_middle(&parts, ((width / 6.0) as usize).max(8));
        let g = galley(ui, &crumb, SMALL, c.weak, width, false);
        let rect = Rect::from_min_size(
            pos2(row.left() + PAD, row.center().y - g.size().y / 2.0),
            g.size(),
        );
        ui.painter().galley(rect.min, g, c.weak);
        ui.interact(rect, ui.scope_id().with("insp-crumb"), Sense::hover())
            .on_hover_text(parts.join(" / "));
    }
    ui.add_space(4.0);
}

fn name_label(ui: &mut Ui, kit: &Kit, text: &str, size: f32, color: Color32, salt: &str) {
    let id = ui.scope_id().with(("insp-name", salt));
    let resp = ui
        .add(
            egui::Label::new(RichText::new(text).size(size).color(color))
                .wrap()
                .sense(Sense::click()),
        )
        .on_hover_text("Click to copy");
    if resp.clicked() {
        kit.copy(ui, id, text.to_owned());
    }
    if kit.flashing(ui, id) {
        resp.show_tooltip_text("Copied");
    }
}

/// A small rounded, click-to-copy label.
#[allow(clippy::too_many_arguments)]
fn chip(
    ui: &mut Ui,
    kit: &Kit,
    salt: &str,
    text: &str,
    copy: String,
    mono: bool,
    fill: Color32,
    fg: Color32,
) {
    let font = if mono {
        FontId::monospace(SMALL)
    } else {
        FontId::proportional(HEADER_SIZE)
    };
    let max = (ui.available_width() - 4.0).max(30.0);
    let g = ui
        .painter()
        .layout(text.to_owned(), font, fg, f32::INFINITY);
    let w = (g.size().x + 12.0).min(max);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 20.0), Sense::click());
    let id = ui.scope_id().with(("insp-chip", salt));
    let resp = resp.on_hover_text(if g.size().x + 12.0 > max {
        format!("{text}\nClick to copy")
    } else {
        "Click to copy".into()
    });
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, text));
    let fill = if resp.hovered() { kit.c.hover_bg } else { fill };
    ui.painter().rect_filled(rect, 5.0, fill);
    if kit.flashing(ui, id) {
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Copied",
            FontId::proportional(SMALL),
            style::ACCENT,
        );
    } else {
        let clip = rect.shrink2(vec2(6.0, 0.0));
        ui.painter().with_clip_rect(clip).galley(
            pos2(clip.left(), rect.center().y - g.size().y / 2.0),
            g,
            fg,
        );
    }
    if resp.clicked() {
        kit.copy(ui, id, copy);
    }
}

// --- sections ---------------------------------------------------------------------

fn sections(
    ui: &mut Ui,
    doc: &Document,
    idx: NodeIdx,
    m: &Map<String, Value>,
    cache: &NodeCache,
    tr: &Translator,
    kit: &Kit,
) {
    let n = &doc.nodes[idx];
    layout_section(ui, doc, idx, m, cache, kit);
    if let Some(mode @ ("HORIZONTAL" | "VERTICAL" | "GRID")) = s(m, "layoutMode") {
        auto_layout_section(ui, m, mode, cache, kit);
    }
    appearance_section(ui, m, cache, kit);
    let bbox = n.bbox;
    let fills = arr(m, "fills");
    if !fills.is_empty() {
        let fill_css = cache.css_where(|p| p == "background" || p == "color");
        section(
            ui,
            kit,
            "Fill",
            Some(fills.len()),
            true,
            &actions_if(!fill_css.is_empty(), ("Copy CSS", &|| fill_css.clone())),
            |ui| {
                style_row(ui, doc, m, "fill", kit);
                paints(ui, "fills", fills, bbox, cache, kit);
            },
        );
    }
    let strokes = arr(m, "strokes");
    if !strokes.is_empty() {
        let border_css = cache.css_where(|p| p == "border" || p == "outline");
        section(
            ui,
            kit,
            "Stroke",
            Some(strokes.len()),
            true,
            &actions_if(!border_css.is_empty(), ("Copy CSS", &|| border_css.clone())),
            |ui| {
                style_row(ui, doc, m, "stroke", kit);
                paints(ui, "strokes", strokes, bbox, cache, kit);
                stroke_rows(ui, m, cache, kit);
            },
        );
    }
    let effects = arr(m, "effects");
    if !effects.is_empty() {
        let fx_css = cache.css_where(|p| matches!(p, "box-shadow" | "filter" | "backdrop-filter"));
        section(
            ui,
            kit,
            "Effects",
            Some(effects.len()),
            true,
            &actions_if(!fx_css.is_empty(), ("Copy CSS", &|| fx_css.clone())),
            |ui| {
                style_row(ui, doc, m, "effect", kit);
                for (i, e) in effects.iter().enumerate().rev() {
                    effect_block(ui, i, e, kit);
                }
            },
        );
    }
    if n.kind == "TEXT" {
        text_section(ui, doc, m, cache, tr, kit);
    }
    if let Some(cid) = s(m, "componentId") {
        component_section(ui, doc, m, cid, kit);
    }
    if !cache.vars.is_empty() {
        section(
            ui,
            kit,
            "Variables",
            Some(cache.vars.len()),
            false,
            &[],
            |ui| {
                for (i, (path, id)) in cache.vars.iter().enumerate() {
                    prop_row(
                        ui,
                        kit,
                        ("var", i),
                        &pretty_path(path, m),
                        Val::new(id.clone()).mono().weak().var(Some(id)),
                    );
                }
            },
        );
    }
    css_section(ui, cache, kit);
    json_section(ui, m, cache, kit);
}

fn layout_section(
    ui: &mut Ui,
    doc: &Document,
    idx: NodeIdx,
    m: &Map<String, Value>,
    cache: &NodeCache,
    kit: &Kit,
) {
    let n = &doc.nodes[idx];
    let size_css = n.bbox.map(|b| {
        format!(
            "width: {}px;\nheight: {}px;\n",
            num(b.width() as f64),
            num(b.height() as f64)
        )
    });
    let copy_size = || size_css.clone().unwrap_or_default();
    let actions: Vec<(&str, &dyn Fn() -> String)> = if size_css.is_some() {
        vec![("Copy size", &copy_size)]
    } else {
        vec![]
    };
    section(ui, kit, "Layout", None, true, &actions, |ui| {
        if let Some(b) = n.bbox {
            let origin = doc.reference_bounds(idx).map_or(Pos2::ZERO, |r| r.min);
            let (x, y) = ((b.min.x - origin.x) as f64, (b.min.y - origin.y) as f64);
            pair_row(
                ui,
                kit,
                "xy",
                [
                    Field::new("X", num(x), format!("{}px", num(x))),
                    Field::new("Y", num(y), format!("{}px", num(y))),
                ],
            );
            let (w, h) = (b.width() as f64, b.height() as f64);
            let sizing = |k| s(m, k).map(sizing_label);
            pair_row(
                ui,
                kit,
                "wh",
                [
                    Field::new("W", num(w), format!("{}px", num(w)))
                        .pill(sizing("layoutSizingHorizontal"))
                        .var(cache.var_for("size.x").or(cache.var_for("width"))),
                    Field::new("H", num(h), format!("{}px", num(h)))
                        .pill(sizing("layoutSizingVertical"))
                        .var(cache.var_for("size.y").or(cache.var_for("height"))),
                ],
            );
            prop_row(
                ui,
                kit,
                "abs",
                "Absolute",
                Val::new(format!("{}, {}", num(b.min.x as f64), num(b.min.y as f64)))
                    .mono()
                    .weak(),
            );
        }
        if let Some(r) = f(m, "rotation").filter(|r| show_rotation(*r)) {
            // The REST API gives radians.
            let deg = num(r.to_degrees());
            prop_row(
                ui,
                kit,
                "rot",
                "Rotation",
                Val::new(format!("{deg}°")).mono().copy(format!("{deg}deg")),
            );
        }
        if let Some(cons) = m.get("constraints").and_then(Value::as_object) {
            let h = s(cons, "horizontal").map_or("–".into(), |v| pretty_enum("constraint", v));
            let v = s(cons, "vertical").map_or("–".into(), |v| pretty_enum("constraint", v));
            prop_row(
                ui,
                kit,
                "cons",
                "Constraints",
                Val::new(format!("{h} · {v}")),
            );
        }
        if s(m, "layoutPositioning") == Some("ABSOLUTE") {
            prop_row(
                ui,
                kit,
                "pos",
                "Position",
                Val::new("Absolute (outside auto layout)".into())
                    .copy("position: absolute;".into()),
            );
        }
        for (a, b, label, ca, cb) in [
            ("minWidth", "maxWidth", "Width", "min-width", "max-width"),
            (
                "minHeight",
                "maxHeight",
                "Height",
                "min-height",
                "max-height",
            ),
        ] {
            let (lo, hi) = (f(m, a), f(m, b));
            if lo.is_some() || hi.is_some() {
                let show = |v: Option<f64>| v.map_or("–".into(), num);
                let mut css = String::new();
                if let Some(v) = lo {
                    css += &format!("{ca}: {}px; ", num(v));
                }
                if let Some(v) = hi {
                    css += &format!("{cb}: {}px;", num(v));
                }
                prop_row(
                    ui,
                    kit,
                    ("minmax", label),
                    &format!("Min/max {}", label.to_lowercase()),
                    Val::new(format!("{} · {}", show(lo), show(hi)))
                        .mono()
                        .copy(css.trim().to_owned()),
                );
            }
        }
        if m.get("clipsContent").and_then(Value::as_bool) == Some(true) {
            prop_row(
                ui,
                kit,
                "clip",
                "Clip content",
                Val::new("Yes".into())
                    .suffix("overflow: hidden")
                    .copy("overflow: hidden;".into()),
            );
        }
    });
}

fn auto_layout_section(
    ui: &mut Ui,
    m: &Map<String, Value>,
    mode: &str,
    cache: &NodeCache,
    kit: &Kit,
) {
    let flex = cache.css_where(|p| {
        matches!(
            p,
            "display"
                | "grid-template-columns"
                | "grid-template-rows"
                | "column-gap"
                | "row-gap"
                | "flex-direction"
                | "flex-wrap"
                | "justify-content"
                | "align-items"
                | "gap"
                | "padding"
        )
    });
    section(
        ui,
        kit,
        "Auto layout",
        None,
        true,
        &actions_if(!flex.is_empty(), ("Copy layout CSS", &|| flex.clone())),
        |ui| {
            let grid = mode == "GRID";
            let pad = ["paddingTop", "paddingRight", "paddingBottom", "paddingLeft"]
                .map(|k| f(m, k).unwrap_or(0.0));
            // Grids keep their gaps in their own fields.
            let gap = f(m, if grid { "gridColumnGap" } else { "itemSpacing" }).unwrap_or(0.0);
            let primary = s(m, "primaryAxisAlignItems").unwrap_or("MIN");
            let counter = s(m, "counterAxisAlignItems").unwrap_or("MIN");
            let wrap = s(m, "layoutWrap") == Some("WRAP");
            ui.add_space(4.0);
            auto_layout_diagram(
                ui,
                kit,
                &Diagram {
                    mode,
                    pad,
                    gap,
                    row_gap: f(
                        m,
                        if grid {
                            "gridRowGap"
                        } else {
                            "counterAxisSpacing"
                        },
                    ),
                    primary,
                    counter,
                    wrap,
                },
            );
            ui.add_space(6.0);
            let (dir, css_dir) = match mode {
                "HORIZONTAL" => ("Horizontal", "row"),
                "VERTICAL" => ("Vertical", "column"),
                _ => ("Grid", "grid"),
            };
            prop_row(
                ui,
                kit,
                "dir",
                "Direction",
                Val::new(dir.into()).suffix(css_dir),
            );
            if grid {
                grid_rows(ui, m, pad, cache, kit);
                return;
            }
            if primary == "SPACE_BETWEEN" {
                prop_row(
                    ui,
                    kit,
                    "gap",
                    "Gap",
                    Val::new("Auto".into())
                        .suffix("space-between")
                        .copy("justify-content: space-between;".into()),
                );
            } else {
                prop_row(
                    ui,
                    kit,
                    "gap",
                    "Gap",
                    Val::new(num(gap))
                        .mono()
                        .copy(format!("gap: {}px;", num(gap)))
                        .var(cache.var_for("itemSpacing")),
                );
            }
            if let Some(rg) = f(m, "counterAxisSpacing") {
                prop_row(
                    ui,
                    kit,
                    "rowgap",
                    "Row gap",
                    Val::new(num(rg))
                        .mono()
                        .copy(format!("row-gap: {}px;", num(rg)))
                        .var(cache.var_for("counterAxisSpacing")),
                );
            }
            let pad_var = ["paddingTop", "paddingRight", "paddingBottom", "paddingLeft"]
                .iter()
                .find_map(|k| cache.var_for(k));
            prop_row(
                ui,
                kit,
                "pad",
                "Padding",
                Val::new(pad.map(num).join("  "))
                    .mono()
                    .copy(format!("padding: {};", css::padding_shorthand(pad)))
                    .var(pad_var),
            );
            let justify = css_justify(primary);
            prop_row(
                ui,
                kit,
                "main",
                "Main axis",
                Val::new(pretty_enum("align", primary).into_owned())
                    .suffix(justify)
                    .copy(format!("justify-content: {justify};")),
            );
            let align = css_align(counter);
            prop_row(
                ui,
                kit,
                "cross",
                "Cross axis",
                Val::new(pretty_enum("align", counter).into_owned())
                    .suffix(align)
                    .copy(format!("align-items: {align};")),
            );
            if let Some(w) = s(m, "layoutWrap") {
                prop_row(
                    ui,
                    kit,
                    "wrap",
                    "Wrap",
                    Val::new(if w == "WRAP" { "Wrap" } else { "No wrap" }.into()),
                );
            }
        },
    );
}

/// Grid auto layout: tracks, gaps and padding (no flex alignment).
fn grid_rows(ui: &mut Ui, m: &Map<String, Value>, pad: [f64; 4], cache: &NodeCache, kit: &Kit) {
    for (k, label, css) in [
        ("gridColumnCount", "Columns", "grid-template-columns"),
        ("gridRowCount", "Rows", "grid-template-rows"),
    ] {
        if let Some(n) = f(m, k) {
            prop_row(
                ui,
                kit,
                k,
                label,
                Val::new(num(n))
                    .mono()
                    .copy(format!("{css}: repeat({}, 1fr);", num(n))),
            );
        }
    }
    for (k, label, css) in [
        ("gridColumnGap", "Column gap", "column-gap"),
        ("gridRowGap", "Row gap", "row-gap"),
    ] {
        if let Some(g) = f(m, k) {
            prop_row(
                ui,
                kit,
                k,
                label,
                Val::new(num(g))
                    .mono()
                    .copy(format!("{css}: {}px;", num(g)))
                    .var(cache.var_for(k)),
            );
        }
    }
    prop_row(
        ui,
        kit,
        "pad",
        "Padding",
        Val::new(pad.map(num).join("  "))
            .mono()
            .copy(format!("padding: {};", css::padding_shorthand(pad))),
    );
}

/// A one-action list when `cond` holds (copy buttons with nothing to copy are hidden).
fn actions_if<'a>(
    cond: bool,
    action: (&'a str, &'a dyn Fn() -> String),
) -> Vec<(&'a str, &'a dyn Fn() -> String)> {
    if cond { vec![action] } else { Vec::new() }
}

fn appearance_section(ui: &mut Ui, m: &Map<String, Value>, cache: &NodeCache, kit: &Kit) {
    section(ui, kit, "Appearance", None, true, &[], |ui| {
        match f(m, "opacity") {
            Some(o) if o < 0.999 => prop_row(
                ui,
                kit,
                "opacity",
                "Opacity",
                Val::new(format!("{}%", num(o * 100.0)))
                    .mono()
                    .copy(num(o))
                    .suffix(&format!("opacity: {}", num(o)))
                    .var(cache.var_for("opacity")),
            ),
            _ => prop_row(
                ui,
                kit,
                "opacity",
                "Opacity",
                Val::new("100%".into()).mono().weak().copy("1".into()),
            ),
        };
        if let Some(b) = s(m, "blendMode").filter(|b| *b != "PASS_THROUGH") {
            let css = b.to_lowercase().replace('_', "-");
            prop_row(
                ui,
                kit,
                "blend",
                "Blend",
                Val::new(pretty_enum("blend", b).into_owned())
                    .suffix(&format!("mix-blend-mode: {css}"))
                    .copy(format!("mix-blend-mode: {css};")),
            );
        }
        let radii: Option<Vec<f64>> = m
            .get("rectangleCornerRadii")
            .and_then(Value::as_array)
            .map(|r| r.iter().filter_map(Value::as_f64).collect());
        match radii {
            Some(r) if r.len() == 4 && r.iter().any(|v| *v != r[0]) => {
                let css = r.iter().map(|v| css::px(*v)).collect::<Vec<_>>().join(" ");
                prop_row(
                    ui,
                    kit,
                    "radius",
                    "Radius",
                    Val::new(format!(
                        "TL {} · TR {} · BR {} · BL {}",
                        num(r[0]),
                        num(r[1]),
                        num(r[2]),
                        num(r[3])
                    ))
                    .mono()
                    .copy(format!("border-radius: {css};")),
                );
            }
            Some(r) if !r.is_empty() => {
                prop_row(
                    ui,
                    kit,
                    "radius",
                    "Radius",
                    Val::new(num(r[0]))
                        .mono()
                        .copy(format!("{}px", num(r[0])))
                        .var(cache.radius_var()),
                );
            }
            _ => {
                if let Some(r) = f(m, "cornerRadius") {
                    prop_row(
                        ui,
                        kit,
                        "radius",
                        "Radius",
                        Val::new(num(r))
                            .mono()
                            .copy(format!("{}px", num(r)))
                            .var(cache.radius_var()),
                    );
                }
            }
        }
    });
}

fn stroke_rows(ui: &mut Ui, m: &Map<String, Value>, cache: &NodeCache, kit: &Kit) {
    if let Some(w) = m.get("individualStrokeWeights").and_then(Value::as_object) {
        let side = |k| f(w, k).unwrap_or(0.0);
        let (t, r, b, l) = (side("top"), side("right"), side("bottom"), side("left"));
        prop_row(
            ui,
            kit,
            "sw",
            "Weight",
            Val::new(format!(
                "T {} · R {} · B {} · L {}",
                num(t),
                num(r),
                num(b),
                num(l)
            ))
            .mono()
            .copy(format!(
                "border-width: {} {} {} {};",
                css::px(t),
                css::px(r),
                css::px(b),
                css::px(l)
            )),
        );
    } else if let Some(w) = f(m, "strokeWeight") {
        prop_row(
            ui,
            kit,
            "sw",
            "Weight",
            Val::new(num(w))
                .mono()
                .copy(format!("{}px", num(w)))
                .var(cache.var_for("strokeWeight")),
        );
    }
    if let Some(a) = s(m, "strokeAlign") {
        prop_row(
            ui,
            kit,
            "sa",
            "Align",
            Val::new(pretty_enum("stroke", a).into_owned()),
        );
    }
    if let Some(d) = m.get("strokeDashes").and_then(Value::as_array) {
        let dashes = d
            .iter()
            .filter_map(Value::as_f64)
            .map(num)
            .collect::<Vec<_>>()
            .join(", ");
        prop_row(ui, kit, "sd", "Dashes", Val::new(dashes).mono());
    }
}

fn text_section(
    ui: &mut Ui,
    doc: &Document,
    m: &Map<String, Value>,
    cache: &NodeCache,
    tr: &Translator,
    kit: &Kit,
) {
    let font_css = cache.css_where(|p| {
        p.starts_with("font-")
            || p.starts_with("text-")
            || matches!(p, "line-height" | "letter-spacing" | "color")
    });
    section(
        ui,
        kit,
        "Text",
        None,
        true,
        &actions_if(
            !font_css.is_empty(),
            ("Copy font CSS", &|| font_css.clone()),
        ),
        |ui| {
            style_row(ui, doc, m, "text", kit);
            if let Some(st) = m.get("style").and_then(Value::as_object) {
                let size = f(st, "fontSize");
                let weight = f(st, "fontWeight");
                let family = s(st, "fontFamily").unwrap_or("?");
                let lh = line_height(st);
                let summary = format!(
                    "{family} · {}{} · {} / {lh}",
                    weight.map_or("?".into(), num),
                    weight
                        .and_then(weight_name)
                        .map_or(String::new(), |w| format!(" {w}")),
                    size.map_or("?".into(), num),
                );
                prop_row(
                    ui,
                    kit,
                    "tsum",
                    "Font",
                    Val::new(summary).copy(font_css.clone()),
                );
                pair_row(
                    ui,
                    kit,
                    "tsize",
                    [
                        Field::new(
                            "Size",
                            size.map_or("–".into(), num),
                            size.map_or(String::new(), |v| format!("{}px", num(v))),
                        ),
                        Field::new(
                            "Weight",
                            weight.map_or("–".into(), num),
                            weight.map_or(String::new(), num),
                        )
                        .pill(weight.and_then(weight_name)),
                    ],
                );
                let ls = f(st, "letterSpacing").unwrap_or(0.0);
                pair_row(
                    ui,
                    kit,
                    "tlh",
                    [
                        Field::new("Line", lh.clone(), line_height_css(st)),
                        Field::new("Letter", letter_spacing(ls, size), format!("{}px", num(ls))),
                    ],
                );
                if let Some(v) = s(st, "fontFamily") {
                    prop_row(
                        ui,
                        kit,
                        "tfam",
                        "Family",
                        Val::new(v.to_owned()).copy(format!("\"{v}\"")),
                    );
                }
                if let Some(v) = s(st, "fontPostScriptName") {
                    prop_row(
                        ui,
                        kit,
                        "tps",
                        "PostScript",
                        Val::new(v.to_owned()).mono().weak(),
                    );
                }
                if let Some(v) = f(st, "paragraphSpacing").filter(|v| *v != 0.0) {
                    prop_row(ui, kit, "tpara", "Paragraph", Val::new(num(v)).mono());
                }
                for (k, label) in [
                    ("textAlignHorizontal", "Align"),
                    ("textAlignVertical", "Vertical"),
                    ("textCase", "Case"),
                    ("textDecoration", "Decoration"),
                    ("textAutoResize", "Resize"),
                ] {
                    if let Some(v) = s(st, k) {
                        prop_row(
                            ui,
                            kit,
                            ("t", k),
                            label,
                            Val::new(pretty_enum(k, v).into_owned()),
                        );
                    }
                }
            }
            if !cache.mixed.is_empty() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(PAD);
                    ui.label(
                        RichText::new(format!("Mixed styles · {}", cache.mixed.len()))
                            .size(SMALL)
                            .color(kit.c.weak),
                    );
                });
                for (i, ms) in cache.mixed.iter().take(8).enumerate() {
                    let parts: Vec<String> = (!ms.summary.is_empty())
                        .then(|| ms.summary.clone())
                        .into_iter()
                        .chain(ms.color.map(|c| c.format(kit.fmt)))
                        .collect();
                    let mut v =
                        Val::new(format!("{} · {} chars", parts.join(" · "), ms.chars)).mono();
                    if let Some(c) = ms.color {
                        v = v.swatch(c);
                    }
                    prop_row(
                        ui,
                        kit,
                        ("mixed", i),
                        &format!("Style {}", i + 1),
                        v.copy(ms.css.clone()),
                    );
                }
                if cache.mixed.len() > 8 {
                    ui.horizontal(|ui| {
                        ui.add_space(PAD);
                        ui.label(
                            RichText::new(format!(
                                "+{} more (see Raw JSON)",
                                cache.mixed.len() - 8
                            ))
                            .size(SMALL)
                            .color(kit.c.weak),
                        );
                    });
                }
            }
            if let Some(chars) = s(m, "characters") {
                text_card(ui, kit, "Content", chars, None, "content");
                if let Some(t) = tr.get(chars) {
                    let title = format!("Translation ({})", translate::language_name(tr.target()));
                    text_card(ui, kit, &title, t, Some(kit.c.translation), "translation");
                }
            }
        },
    );
}

/// Text content in a scrollable card with a copy button.
fn text_card(ui: &mut Ui, kit: &Kit, title: &str, text: &str, accent: Option<Color32>, salt: &str) {
    let c = &kit.c;
    ui.add_space(6.0);
    let chars = text.chars().count();
    let lines = text.lines().count().max(1);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    ui.painter().text(
        pos2(row.left() + PAD, row.center().y),
        Align2::LEFT_CENTER,
        format!(
            "{title} · {chars} chars · {lines} line{}",
            if lines == 1 { "" } else { "s" }
        ),
        FontId::proportional(SMALL),
        c.weak,
    );
    let rect = Rect::from_min_size(pos2(row.right() - PAD - 20.0, row.top()), Vec2::splat(20.0));
    let id = ui.scope_id().with(("insp-card", salt));
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_text("Copy text");
    if resp.hovered() {
        ui.painter().rect_filled(rect, 4.0, c.hover_bg);
    }
    if resp.clicked() {
        kit.copy(ui, id, text.to_owned());
    }
    if kit.flashing(ui, id) {
        layers::check(ui.painter(), rect.center(), style::ACCENT);
    } else {
        paint_glyph(ui.painter(), rect.center(), Glyph::Copy, c.weak);
    }
    ui.horizontal(|ui| {
        ui.add_space(PAD);
        let frame = egui::Frame::new()
            .fill(c.code_bg)
            .corner_radius(6)
            .inner_margin(egui::Margin {
                left: if accent.is_some() { 12 } else { 8 },
                right: 8,
                top: 6,
                bottom: 6,
            });
        let out = frame.show(ui, |ui| {
            ui.set_width(ui.available_width() - PAD);
            ui.vertical(|ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("insp-text", salt))
                    .max_height(160.0)
                    .show(ui, |ui| {
                        let shown: String = text.chars().take(MAX_TEXT).collect();
                        let mut rt = RichText::new(shown).size(12.5);
                        if let Some(a) = accent {
                            rt = rt.color(a);
                        }
                        ui.add(egui::Label::new(rt).selectable(true).wrap());
                        if chars > MAX_TEXT {
                            ui.label(
                                RichText::new(format!("Showing {MAX_TEXT} of {chars} chars"))
                                    .size(SMALL)
                                    .color(c.weak),
                            );
                        }
                    })
            });
        });
        if let Some(a) = accent {
            let r = out.response.rect;
            ui.painter().rect_filled(
                Rect::from_min_size(r.min + vec2(3.0, 6.0), vec2(2.0, r.height() - 12.0)),
                1.0,
                a,
            );
        }
    });
}

fn component_section(ui: &mut Ui, doc: &Document, m: &Map<String, Value>, cid: &str, kit: &Kit) {
    section(ui, kit, "Component", None, true, &[], |ui| {
        let main = doc
            .components
            .get(cid)
            .cloned()
            .unwrap_or_else(|| cid.to_owned());
        prop_row(
            ui,
            kit,
            "cmain",
            "Main",
            Val::new(main.clone()).color(kit.c.component),
        );
        if let Some(set) = doc.component_set_name(cid) {
            prop_row(
                ui,
                kit,
                "cset",
                "Set",
                Val::new(set.to_owned()).color(kit.c.component),
            );
        }
        prop_row(
            ui,
            kit,
            "cid",
            "Component id",
            Val::new(cid.to_owned()).mono().weak(),
        );
        if main.contains('=') {
            for (i, pair) in main.split(", ").enumerate() {
                if let Some((k, v)) = pair.split_once('=') {
                    prop_row(
                        ui,
                        kit,
                        ("cvar", i),
                        k,
                        Val::new(v.to_owned()).color(kit.c.component),
                    );
                }
            }
        }
        if let Some(props) = m.get("componentProperties").and_then(Value::as_object) {
            for (i, (k, v)) in props.iter().enumerate() {
                let name = k.split('#').next().unwrap_or(k);
                let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
                let raw = v.get("value").map(value_text).unwrap_or_default();
                let val = match kind {
                    "BOOLEAN" => Val::new(raw.clone()).toggle(raw == "true"),
                    "TEXT" => Val::new(format!("\"{raw}\"")).copy(raw.clone()),
                    "VARIANT" => Val::new(raw.clone()).color(kit.c.component),
                    "INSTANCE_SWAP" => Val::new(
                        doc.components
                            .get(&raw)
                            .cloned()
                            .unwrap_or_else(|| raw.clone()),
                    )
                    .copy(raw.clone()),
                    _ => Val::new(raw.clone()),
                };
                let tag = match kind {
                    "BOOLEAN" => "bool",
                    "TEXT" => "text",
                    "VARIANT" => "variant",
                    "INSTANCE_SWAP" => "swap",
                    _ => "",
                };
                prop_row(ui, kit, ("cprop", i), name, val.suffix(tag));
            }
        }
    });
}

fn css_section(ui: &mut Ui, cache: &NodeCache, kit: &Kit) {
    section(
        ui,
        kit,
        "CSS",
        None,
        true,
        &[("Copy CSS", &|| cache.css.clone())],
        |ui| {
            let c = &kit.c;
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                egui::Frame::new()
                    .fill(c.code_bg)
                    .corner_radius(6)
                    .inner_margin(egui::Margin::symmetric(4, 6))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width() - PAD);
                        // The frame sits in a row: stack the lines.
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            for (i, (p, v)) in cache.decls.iter().enumerate() {
                                css_line(ui, kit, i, &cache.css[p.clone()], &cache.css[v.clone()]);
                            }
                        });
                    });
            });
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                ui.label(
                    RichText::new("Positions omitted · blur = Figma radius ÷ 2")
                        .size(SMALL)
                        .color(c.weak),
                );
            });
        },
    );
}

/// One `prop: value;` line, coloured, wrapped with a hanging indent.
fn css_line(ui: &mut Ui, kit: &Kit, i: usize, prop: &str, value: &str) {
    let c = &kit.c;
    let width = ui.available_width();
    let mono = FontId::monospace(11.5);
    let prop_g = ui
        .painter()
        .layout_no_wrap(format!("{prop}: "), mono.clone(), c.prop);
    let indent = prop_g.size().x.min(width * 0.5);
    let swatch = css_value_tokens(value)
        .first()
        .filter(|(_, t)| *t == Tok::Color)
        .and_then(|(r, _)| parse_css_color(&value[r.clone()]));
    let sw = if swatch.is_some() { 14.0 } else { 0.0 };
    let mut job = LayoutJob {
        wrap: TextWrapping {
            max_width: (width - indent - sw - 8.0).max(40.0),
            ..Default::default()
        },
        ..Default::default()
    };
    for (r, t) in css_value_tokens(value) {
        let col = match t {
            Tok::Number => c.number,
            Tok::String => c.string,
            Tok::Color => c.text,
            Tok::Punct => c.weak,
            Tok::Word | Tok::Key | Tok::Literal => c.text,
        };
        job.append(&value[r], 0.0, TextFormat::simple(mono.clone(), col));
    }
    job.append(";", 0.0, TextFormat::simple(mono.clone(), c.weak));
    let value_g = ui.fonts_mut(|f| f.layout_job(job));
    let h = value_g.size().y.max(prop_g.size().y) + 2.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, h), Sense::click());
    let id = ui.scope_id().with(("insp-css", i));
    if resp.hovered() {
        ui.painter().rect_filled(rect, 3.0, c.hover_bg);
    }
    let x = rect.left() + 4.0;
    ui.painter()
        .galley(pos2(x, rect.top() + 1.0), prop_g, c.prop);
    if let Some(col) = swatch {
        swatch_at(
            ui.painter(),
            Rect::from_min_size(pos2(x + indent, rect.top() + 3.0), Vec2::splat(10.0)),
            col,
            c,
        );
    }
    ui.painter()
        .galley(pos2(x + indent + sw, rect.top() + 1.0), value_g, c.text);
    if resp.clicked() {
        kit.copy(ui, id, format!("{prop}: {value};"));
    }
    if kit.flashing(ui, id) {
        flash_label(ui.painter(), rect, c);
    }
    resp.on_hover_text("Click to copy this declaration");
}

fn json_section(ui: &mut Ui, m: &Map<String, Value>, cache: &NodeCache, kit: &Kit) {
    let open_id = section_id("Raw JSON");
    let open = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(open_id))
        .unwrap_or(false);
    // Serialise only when it is shown or copied.
    let copy_pretty = || cache.json(m).text.clone();
    let copy_compact = || serde_json::to_string(m).unwrap_or_default();
    section(
        ui,
        kit,
        "Raw JSON",
        None,
        false,
        &[
            ("Copy JSON", &copy_pretty),
            ("Copy compact JSON", &copy_compact),
        ],
        |ui| {
            if !open {
                return;
            }
            let view = cache.json(m);
            let c = &kit.c;
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                ui.label(
                    RichText::new(format!(
                        "{} lines · {:.1} KB",
                        view.line_starts.len(),
                        view.text.len() as f64 / 1024.0
                    ))
                    .size(SMALL)
                    .color(c.weak),
                );
            });
            let q_id = Id::unique("insp-json-q");
            let mut q = ui
                .ctx()
                .data(|d| d.get_temp::<String>(q_id))
                .unwrap_or_default();
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                ui.add(
                    egui::TextEdit::singleline(&mut q)
                        .hint_text("Filter lines…")
                        .desired_width(ui.available_width() - PAD),
                );
            });
            ui.ctx().data_mut(|d| d.insert_temp(q_id, q.clone()));
            let lines: Arc<Vec<u32>> = {
                let mut filter = cache.json_filter.lock().unwrap_or_else(|e| e.into_inner());
                match &*filter {
                    Some((fq, v)) if *fq == q => v.clone(),
                    _ => {
                        let ql = q.to_lowercase();
                        let v: Arc<Vec<u32>> = Arc::new(
                            (0..view.line_starts.len() as u32)
                                .filter(|&i| {
                                    ql.is_empty()
                                        || view.line(i as usize).to_lowercase().contains(&ql)
                                })
                                .collect(),
                        );
                        *filter = Some((q.clone(), v.clone()));
                        v
                    }
                }
            };
            let mono = FontId::monospace(11.0);
            let row_h = ui.fonts_mut(|f| f.row_height(&mono)) + 1.0;
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add_space(PAD);
                egui::Frame::new()
                    .fill(c.code_bg)
                    .corner_radius(6)
                    .inner_margin(6)
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width() - PAD);
                        egui::ScrollArea::both()
                            .id_salt("insp-json")
                            .max_height(360.0)
                            .auto_shrink([false, true])
                            .show_rows(ui, row_h, lines.len(), |ui, range| {
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    for &i in &lines[range] {
                                        let full = view.line(i as usize);
                                        // Very long values (e.g. big text) are cut for display;
                                        // Copy JSON keeps them whole.
                                        let line = match full.char_indices().nth(2000) {
                                            Some((cut, _)) => &full[..cut],
                                            None => full,
                                        };
                                        let mut job = LayoutJob::default();
                                        for (r, t) in json_tokens(line) {
                                            let col = match t {
                                                Tok::Key => c.prop,
                                                Tok::String => c.string,
                                                Tok::Number => c.number,
                                                Tok::Literal => c.number,
                                                Tok::Punct => c.weak,
                                                Tok::Word | Tok::Color => c.text,
                                            };
                                            job.append(
                                                &line[r],
                                                0.0,
                                                TextFormat::simple(mono.clone(), col),
                                            );
                                        }
                                        let g = ui.fonts_mut(|f| f.layout_job(job));
                                        let (rect, _) = ui.allocate_exact_size(
                                            vec2(g.size().x.max(10.0), row_h),
                                            Sense::hover(),
                                        );
                                        ui.painter().galley(rect.min, g, c.text);
                                    }
                                });
                            });
                    });
            });
        },
    );
}

// --- section chrome and rows -------------------------------------------------------------

fn separator(ui: &mut Ui, kit: &Kit) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter()
        .hline(r.x_range(), r.center().y, Stroke::new(1.0, kit.c.line));
}

fn section_id(title: &str) -> Id {
    Id::unique(("insp-sec", title))
}

/// A section with a header that folds it (remembered per title for the
/// session), an optional count and copy actions.
fn section(
    ui: &mut Ui,
    kit: &Kit,
    title: &str,
    count: Option<usize>,
    default_open: bool,
    actions: &[(&str, &dyn Fn() -> String)],
    body: impl FnOnce(&mut Ui),
) {
    let c = &kit.c;
    let id = section_id(title);
    let mut open = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(id))
        .unwrap_or(default_open);
    separator(ui, kit);
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect.shrink2(vec2(4.0, 0.0)), 4.0, c.hover_bg);
    }
    let title_g =
        ui.painter()
            .layout_no_wrap(title.to_owned(), FontId::proportional(HEADER_SIZE), c.text);
    let tw = title_g.size().x;
    ui.painter().galley(
        pos2(rect.left() + PAD, rect.center().y - title_g.size().y / 2.0),
        title_g,
        c.text,
    );
    if let Some(n) = count {
        ui.painter().text(
            pos2(rect.left() + PAD + tw + 6.0, rect.center().y),
            Align2::LEFT_CENTER,
            n.to_string(),
            FontId::proportional(HEADER_SIZE),
            c.weak,
        );
    }
    layers::chevron(
        ui.painter(),
        pos2(rect.right() - 14.0, rect.center().y),
        open,
        c.weak,
    );
    let mut x = rect.right() - 26.0;
    let mut action_clicked = false;
    for (i, (tip, make)) in actions.iter().enumerate() {
        let r = Rect::from_min_size(pos2(x - 20.0, rect.center().y - 10.0), Vec2::splat(20.0));
        x -= 22.0;
        let aid = id.with(("action", i));
        let ar = ui.interact(r, aid, Sense::click()).on_hover_text(*tip);
        ar.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, *tip));
        if ar.hovered() {
            ui.painter().rect_filled(r, 4.0, c.field_bg);
        }
        if ar.clicked() {
            action_clicked = true;
            kit.copy(ui, aid, make());
        }
        if kit.flashing(ui, aid) {
            layers::check(ui.painter(), r.center(), style::ACCENT);
        } else if resp.hovered() || ar.hovered() {
            paint_glyph(
                ui.painter(),
                r.center(),
                Glyph::Copy,
                if ar.hovered() { c.text } else { c.weak },
            );
        }
    }
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    if resp.clicked() && !action_clicked {
        open = !open;
        ui.ctx().data_mut(|d| d.insert_temp(id, open));
    }
    if open {
        body(ui);
        ui.add_space(6.0);
    }
}

/// A displayed value and what copying it yields.
struct Val<'a> {
    text: String,
    copy: Option<String>,
    mono: bool,
    weak: bool,
    color: Option<Color32>,
    suffix: Option<String>,
    var: Option<&'a str>,
    swatch: Option<Rgba>,
    toggle: Option<bool>,
}

impl<'a> Val<'a> {
    fn new(text: String) -> Self {
        Self {
            text,
            copy: None,
            mono: false,
            weak: false,
            color: None,
            suffix: None,
            var: None,
            swatch: None,
            toggle: None,
        }
    }
    fn mono(mut self) -> Self {
        self.mono = true;
        self
    }
    fn weak(mut self) -> Self {
        self.weak = true;
        self
    }
    fn color(mut self, c: Color32) -> Self {
        self.color = Some(c);
        self
    }
    fn copy(mut self, c: String) -> Self {
        self.copy = Some(c);
        self
    }
    fn suffix(mut self, s: &str) -> Self {
        if !s.is_empty() {
            self.suffix = Some(s.to_owned());
        }
        self
    }
    fn var(mut self, v: Option<&'a str>) -> Self {
        self.var = v;
        self
    }
    fn swatch(mut self, c: Rgba) -> Self {
        self.swatch = Some(c);
        self
    }
    fn toggle(mut self, on: bool) -> Self {
        self.toggle = Some(on);
        self
    }
}

/// Key / value row; click copies the value.
fn prop_row(
    ui: &mut Ui,
    kit: &Kit,
    salt: impl Hash + std::fmt::Debug,
    key: &str,
    val: Val,
) -> Response {
    let c = &kit.c;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
    let id = ui.scope_id().with(("insp-row", salt));
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(rect.shrink2(vec2(4.0, 0.0)), 4.0, c.hover_bg);
    }
    let key_g = galley(ui, key, KEY_SIZE, c.weak, KEY_W - 6.0, false);
    let key_elided = key_g.elided;
    p.galley(
        pos2(rect.left() + PAD, rect.center().y - key_g.size().y / 2.0),
        key_g,
        c.weak,
    );
    let mut x = rect.left() + PAD + KEY_W;
    let right = rect.right() - PAD - 18.0 - if val.var.is_some() { 14.0 } else { 0.0 };
    if let Some(on) = val.toggle {
        paint_toggle(p, pos2(x, rect.center().y), on, c);
        x += 24.0;
    }
    if let Some(col) = val.swatch {
        swatch_at(
            p,
            Rect::from_min_size(pos2(x, rect.center().y - SWATCH / 2.0), Vec2::splat(SWATCH)),
            col,
            c,
        );
        x += SWATCH + 6.0;
    }
    let color = val.color.unwrap_or(if val.weak { c.weak } else { c.text });
    let g = galley(
        ui,
        &val.text,
        VAL_SIZE,
        color,
        (right - x).max(10.0),
        val.mono,
    );
    let elided = g.elided;
    let gw = g.size().x;
    p.galley(pos2(x, rect.center().y - g.size().y / 2.0), g, color);
    if let Some(sfx) = &val.suffix {
        let room = right - (x + gw + 8.0);
        if room > 24.0 {
            let sg = galley(ui, sfx, SMALL, c.weak, room, true);
            p.galley(
                pos2(x + gw + 8.0, rect.center().y - sg.size().y / 2.0),
                sg,
                c.weak,
            );
        }
    }
    if let Some(v) = val.var {
        paint_hexagon(
            p,
            pos2(rect.right() - PAD - 26.0, rect.center().y),
            style::ACCENT,
        );
        let _ = v;
    }
    let copy_text = val.copy.clone().unwrap_or_else(|| val.text.clone());
    if kit.flashing(ui, id) {
        flash_label(p, rect, c);
    } else if resp.hovered() {
        paint_glyph(
            p,
            pos2(rect.right() - PAD - 6.0, rect.center().y),
            Glyph::Copy,
            c.weak,
        );
    }
    if resp.clicked() {
        kit.copy(ui, id, copy_text.clone());
    }
    let mut tip = String::new();
    if key_elided {
        tip += &format!("{key}\n");
    }
    if elided {
        tip += &format!("{}\n", val.text);
    }
    if let Some(v) = val.var {
        tip += &format!("Bound to variable {v}\n");
    }
    tip += &format!("Click to copy: {}", truncate_chars(&copy_text, 120));
    let resp = resp.on_hover_text(tip);
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{key}: {}", val.text))
    });
    resp.context_menu(|ui| {
        if ui.button("Copy value").clicked() {
            kit.copy(ui, id, copy_text.clone());
            ui.close();
        }
        if ui.button(format!("Copy \"{key}: …\"")).clicked() {
            kit.copy(ui, id, format!("{key}: {}", val.text));
            ui.close();
        }
    });
    resp
}

/// One of the two chips of a [`pair_row`].
struct Field<'a> {
    prefix: &'a str,
    value: String,
    copy: String,
    pill: Option<&'a str>,
    var: Option<&'a str>,
}

impl<'a> Field<'a> {
    fn new(prefix: &'a str, value: String, copy: String) -> Self {
        Self {
            prefix,
            value,
            copy,
            pill: None,
            var: None,
        }
    }
    fn pill(mut self, p: Option<&'a str>) -> Self {
        self.pill = p;
        self
    }
    fn var(mut self, v: Option<&'a str>) -> Self {
        self.var = v;
        self
    }
}

/// Two Figma-style field chips side by side (X | Y, W | H, …).
fn pair_row(ui: &mut Ui, kit: &Kit, salt: &str, fields: [Field; 2]) {
    let c = &kit.c;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H + 4.0), Sense::hover());
    let w = (rect.width() - 2.0 * PAD - 6.0) / 2.0;
    for (i, fld) in fields.iter().enumerate() {
        let r = Rect::from_min_size(
            pos2(rect.left() + PAD + i as f32 * (w + 6.0), rect.top() + 2.0),
            vec2(w, ROW_H),
        );
        let id = ui.scope_id().with(("insp-pair", salt, i));
        let resp = ui.interact(r, id, Sense::click());
        resp.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                true,
                format!("{} {}", fld.prefix, fld.value),
            )
        });
        let p = ui.painter();
        p.rect_filled(
            r,
            4.0,
            if resp.hovered() {
                c.hover_bg
            } else {
                c.field_bg
            },
        );
        let pre = p.layout_no_wrap(fld.prefix.to_owned(), FontId::proportional(SMALL), c.weak);
        let pre_w = pre.size().x;
        p.galley(
            pos2(r.left() + 6.0, r.center().y - pre.size().y / 2.0),
            pre,
            c.weak,
        );
        let mut right = r.right() - 6.0;
        if let Some(pill) = fld.pill {
            let pg = p.layout_no_wrap(pill.to_owned(), FontId::proportional(9.5), c.weak);
            let pw = pg.size().x + 8.0;
            let pr = Rect::from_min_size(pos2(right - pw, r.center().y - 7.0), vec2(pw, 14.0));
            let (fill, fg) = match pill {
                "Fill" => (style::ACCENT.gamma_multiply(0.2), style::ACCENT),
                _ => (Color32::TRANSPARENT, c.weak),
            };
            p.rect_filled(pr, 3.0, fill);
            if pill == "Hug" {
                p.rect_stroke(pr, 3.0, Stroke::new(1.0, c.line), StrokeKind::Inside);
            }
            p.text(
                pr.center(),
                Align2::CENTER_CENTER,
                pill,
                FontId::proportional(9.5),
                fg,
            );
            right -= pw + 4.0;
        }
        if fld.var.is_some() {
            paint_hexagon(p, pos2(right - 5.0, r.center().y), style::ACCENT);
            right -= 12.0;
        }
        let x = r.left() + 6.0 + pre_w + 6.0;
        let g = galley(
            ui,
            &fld.value,
            VAL_SIZE,
            c.text,
            (right - x).max(10.0),
            true,
        );
        ui.painter()
            .galley(pos2(x, r.center().y - g.size().y / 2.0), g, c.text);
        if kit.flashing(ui, id) {
            flash_label(ui.painter(), r, c);
        }
        if resp.clicked() && !fld.copy.is_empty() {
            kit.copy(ui, id, fld.copy.clone());
        }
        let mut tip = format!("{} {}", fld.prefix, fld.value);
        if let Some(v) = fld.var {
            tip += &format!("\nBound to variable {v}");
        }
        resp.on_hover_text(format!("{tip}\nClick to copy: {}", fld.copy));
    }
}

fn flash_label(p: &Painter, rect: Rect, c: &Colors) {
    let r = Rect::from_min_max(
        pos2(rect.right() - 62.0, rect.top() + 2.0),
        pos2(rect.right() - 4.0, rect.bottom() - 2.0),
    );
    p.rect_filled(r, 4.0, c.hover_bg);
    layers::check(p, pos2(r.left() + 9.0, r.center().y), style::ACCENT);
    p.text(
        pos2(r.left() + 17.0, r.center().y),
        Align2::LEFT_CENTER,
        "Copied",
        FontId::proportional(SMALL),
        style::ACCENT,
    );
}

fn style_row(ui: &mut Ui, doc: &Document, m: &Map<String, Value>, kind: &str, kit: &Kit) {
    let Some(id) = m
        .get("styles")
        .and_then(|st| st.get(kind))
        .and_then(Value::as_str)
    else {
        return;
    };
    let name = doc.styles.get(id).cloned().unwrap_or_else(|| id.to_owned());
    prop_row(
        ui,
        kit,
        ("style", kind),
        "Style",
        Val::new(name).color(kit.c.prop),
    );
}

// --- paints and effects ------------------------------------------------------------------

fn paints(
    ui: &mut Ui,
    field: &str,
    paints: &[Value],
    bbox: Option<Rect>,
    cache: &NodeCache,
    kit: &Kit,
) {
    let (w, h) = bbox.map_or((100.0, 100.0), |b| (b.width() as f64, b.height() as f64));
    let c = &kit.c;
    // Topmost paint first, like Figma's panel.
    for (i, p) in paints.iter().enumerate().rev() {
        let visible = is_visible(p);
        let kind = p.get("type").and_then(Value::as_str).unwrap_or("?");
        let var = cache.var_for(&format!("{field}[{i}]"));
        ui.scope(|ui| {
            if !visible {
                ui.multiply_opacity(0.45);
            }
            let label = format!(
                "{} {}",
                if field == "fills" { "Fill" } else { "Stroke" },
                paints.len() - i
            );
            if let Some(col) = css::solid_color(p) {
                let text = col.format(kit.fmt);
                let mut v = Val::new(text.clone()).mono().swatch(col).var(var);
                if let Some(b) = p
                    .get("blendMode")
                    .and_then(Value::as_str)
                    .filter(|b| *b != "NORMAL")
                {
                    v = v.suffix(&pretty_enum("blend", b));
                }
                prop_row(ui, kit, (field, i), &label, v.copy(text));
            } else if kind.starts_with("GRADIENT") {
                let pretty = pretty_enum("gradient", kind).into_owned();
                let angle = (kind == "GRADIENT_LINEAR")
                    .then(|| css::linear_angle(p, w, h))
                    .flatten()
                    .map_or(String::new(), |a| format!(" · {}°", num(a)));
                let css = css::gradient_css(p, w, h).unwrap_or_default();
                prop_row(
                    ui,
                    kit,
                    (field, i),
                    &label,
                    Val::new(format!("{pretty}{angle}")).copy(css).var(var),
                );
                let stops = gradient_stops(p);
                gradient_bar(ui, &stops, c);
                for (j, (pos, col)) in stops.iter().enumerate() {
                    let text = col.format(kit.fmt);
                    prop_row(
                        ui,
                        kit,
                        (field, i, j),
                        &format!("  Stop {}", j + 1),
                        Val::new(text.clone())
                            .mono()
                            .swatch(*col)
                            .suffix(&format!("{}%", num(pos * 100.0)))
                            .copy(text),
                    );
                }
            } else if kind == "IMAGE" {
                let mode = p.get("scaleMode").and_then(Value::as_str).unwrap_or("FILL");
                let image_ref = p.get("imageRef").and_then(Value::as_str).unwrap_or("");
                prop_row(
                    ui,
                    kit,
                    (field, i),
                    &label,
                    Val::new(format!("Image · {}", pretty_enum("scale", mode)))
                        .copy(image_ref.to_owned())
                        .suffix(if image_ref.is_empty() { "" } else { "ref" }),
                );
            } else {
                prop_row(
                    ui,
                    kit,
                    (field, i),
                    &label,
                    Val::new(pretty_enum("paint", kind).into_owned()),
                );
            }
            if !visible {
                ui.horizontal(|ui| {
                    ui.add_space(PAD + KEY_W);
                    ui.label(
                        RichText::new("Hidden · not in CSS")
                            .size(SMALL)
                            .color(c.weak),
                    );
                });
            }
        });
    }
}

fn gradient_stops(p: &Value) -> Vec<(f64, Rgba)> {
    let opacity = p.get("opacity").and_then(Value::as_f64).unwrap_or(1.0);
    p.get("gradientStops")
        .and_then(Value::as_array)
        .map(|stops| {
            stops
                .iter()
                .filter_map(|s| {
                    let mut c = Rgba::from_value(s.get("color")?)?;
                    c.a *= opacity;
                    Some((s.get("position").and_then(Value::as_f64).unwrap_or(0.0), c))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn gradient_bar(ui: &mut Ui, stops: &[(f64, Rgba)], c: &Colors) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 18.0), Sense::hover());
    let r = Rect::from_min_max(
        pos2(row.left() + PAD + KEY_W, row.top() + 3.0),
        pos2(row.right() - PAD, row.bottom() - 3.0),
    );
    checkerboard(ui.painter(), r, c);
    let col = |c: &Rgba| {
        let [r, g, b, a] = c.bytes();
        Color32::from_rgba_unmultiplied(r, g, b, a)
    };
    let mut mesh = Mesh::default();
    let at = |pos: f64| r.left() + (pos.clamp(0.0, 1.0) as f32) * r.width();
    let mut pts: Vec<(f32, Color32)> = stops.iter().map(|(p, c)| (at(*p), col(c))).collect();
    if let (Some(first), Some(last)) = (pts.first().copied(), pts.last().copied()) {
        if first.0 > r.left() {
            pts.insert(0, (r.left(), first.1));
        }
        if last.0 < r.right() {
            pts.push((r.right(), last.1));
        }
    }
    for w in pts.windows(2) {
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(pos2(w[0].0, r.top()), w[0].1);
        mesh.colored_vertex(pos2(w[1].0, r.top()), w[1].1);
        mesh.colored_vertex(pos2(w[1].0, r.bottom()), w[1].1);
        mesh.colored_vertex(pos2(w[0].0, r.bottom()), w[0].1);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    ui.painter().add(Shape::mesh(mesh));
    ui.painter()
        .rect_stroke(r, 2.0, Stroke::new(1.0, c.line), StrokeKind::Inside);
}

fn effect_block(ui: &mut Ui, i: usize, e: &Value, kit: &Kit) {
    let c = &kit.c;
    let kind = e.get("type").and_then(Value::as_str).unwrap_or("?");
    let g = |k: &str| e.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let css = css::effect_css(e)
        .map(|(p, v)| format!("{p}: {v};"))
        .unwrap_or_default();
    ui.scope(|ui| {
        if !is_visible(e) {
            ui.multiply_opacity(0.45);
        }
        let color = e.get("color").and_then(Rgba::from_value);
        let mut v = Val::new(pretty_enum("effect", kind).into_owned()).copy(css);
        if let Some(col) = color {
            v = v.swatch(col);
        }
        prop_row(ui, kit, ("fx", i), &format!("Effect {}", i + 1), v);
        let mut parts: Vec<(String, String)> = Vec::new();
        if let Some(o) = e.get("offset") {
            let x = o.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = o.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            parts.push((format!("x {}", num(x)), css::px(x)));
            parts.push((format!("y {}", num(y)), css::px(y)));
        }
        if kind.contains("SHADOW") {
            parts.push((format!("blur {}", num(g("radius"))), css::px(g("radius"))));
            parts.push((format!("spread {}", num(g("spread"))), css::px(g("spread"))));
            if let Some(col) = color {
                parts.push((col.format(kit.fmt), col.format(kit.fmt)));
            }
        } else {
            parts.push((format!("radius {}", num(g("radius"))), num(g("radius"))));
            parts.push((
                format!("CSS blur({})", css::px(g("radius") / 2.0)),
                format!("blur({})", css::px(g("radius") / 2.0)),
            ));
        }
        ui.horizontal(|ui| {
            ui.add_space(PAD + KEY_W);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                for (j, (label, copy)) in parts.into_iter().enumerate() {
                    chip(
                        ui,
                        kit,
                        &format!("fx-{i}-{j}"),
                        &label,
                        copy,
                        true,
                        c.field_bg,
                        c.text,
                    );
                }
            });
        });
        ui.add_space(4.0);
        if !is_visible(e) {
            ui.horizontal(|ui| {
                ui.add_space(PAD + KEY_W);
                ui.label(
                    RichText::new("Hidden · not in CSS")
                        .size(SMALL)
                        .color(c.weak),
                );
            });
        }
    });
}

// --- painting helpers ---------------------------------------------------------------------

fn galley(
    ui: &Ui,
    text: &str,
    size: f32,
    color: Color32,
    width: f32,
    mono: bool,
) -> Arc<egui::Galley> {
    let font = if mono {
        FontFamily::Monospace
    } else {
        FontFamily::Proportional
    };
    WidgetText::from(
        RichText::new(text)
            .font(FontId::new(size, font))
            .color(color),
    )
    .into_galley(
        ui,
        Some(TextWrapMode::Truncate),
        width.max(1.0),
        TextStyle::Body,
    )
}

fn checkerboard(p: &Painter, r: Rect, c: &Colors) {
    let p = p.with_clip_rect(r);
    p.rect_filled(r, 0.0, c.checker.0);
    let cell = 4.0;
    let (cols, rows) = (
        (r.width() / cell).ceil() as i32,
        (r.height() / cell).ceil() as i32,
    );
    for y in 0..rows {
        for x in 0..cols {
            if (x + y) % 2 == 1 {
                p.rect_filled(
                    Rect::from_min_size(
                        r.min + vec2(x as f32 * cell, y as f32 * cell),
                        Vec2::splat(cell),
                    ),
                    0.0,
                    c.checker.1,
                );
            }
        }
    }
}

fn swatch_at(p: &Painter, r: Rect, col: Rgba, c: &Colors) {
    if col.a < 0.999 {
        checkerboard(p, r, c);
    }
    let [red, g, b, a] = col.bytes();
    p.rect_filled(r, 3.0, Color32::from_rgba_unmultiplied(red, g, b, a));
    p.rect_stroke(r, 3.0, Stroke::new(1.0, c.line), StrokeKind::Inside);
}

fn paint_toggle(p: &Painter, left_center: Pos2, on: bool, c: &Colors) {
    let r = Rect::from_min_size(left_center - vec2(0.0, 5.0), vec2(18.0, 10.0));
    p.rect_filled(r, 5.0, if on { style::ACCENT } else { c.line });
    let knob = if on { r.right() - 5.0 } else { r.left() + 5.0 };
    p.circle_filled(pos2(knob, r.center().y), 3.5, Color32::WHITE);
}

fn paint_hexagon(p: &Painter, c: Pos2, col: Color32) {
    let pts = (0..6)
        .map(|k| {
            let a = std::f32::consts::FRAC_PI_3 * k as f32 + std::f32::consts::FRAC_PI_6;
            c + vec2(a.cos(), a.sin()) * 4.5
        })
        .collect();
    p.add(Shape::closed_line(pts, Stroke::new(1.3, col)));
}

#[derive(Clone, Copy)]
enum Glyph {
    Copy,
    Link,
    Braces,
}

fn paint_glyph(p: &Painter, c: Pos2, g: Glyph, col: Color32) {
    let s = Stroke::new(1.2, col);
    match g {
        Glyph::Copy => {
            p.rect_stroke(
                Rect::from_min_size(c + vec2(-4.5, -2.5), vec2(7.0, 8.0)),
                1.5,
                s,
                StrokeKind::Middle,
            );
            p.rect_stroke(
                Rect::from_min_size(c + vec2(-2.0, -5.5), vec2(7.0, 8.0)),
                1.5,
                s,
                StrokeKind::Middle,
            );
        }
        Glyph::Link => {
            p.rect_stroke(
                Rect::from_center_size(c + vec2(-2.6, 0.0), vec2(8.0, 5.0)),
                2.5,
                s,
                StrokeKind::Middle,
            );
            p.rect_stroke(
                Rect::from_center_size(c + vec2(2.6, 0.0), vec2(8.0, 5.0)),
                2.5,
                s,
                StrokeKind::Middle,
            );
        }
        Glyph::Braces => {
            p.text(
                c,
                Align2::CENTER_CENTER,
                "{ }",
                FontId::monospace(10.5),
                col,
            );
        }
    }
}

struct Diagram<'a> {
    mode: &'a str,
    pad: [f64; 4],
    gap: f64,
    row_gap: Option<f64>,
    primary: &'a str,
    counter: &'a str,
    wrap: bool,
}

/// Padding bands, item bars placed by alignment, and the gap, with values.
fn auto_layout_diagram(ui: &mut Ui, kit: &Kit, d: &Diagram) {
    let c = &kit.c;
    let width = (ui.available_width() - 2.0 * PAD).min(240.0);
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 92.0), Sense::hover());
    let outer = Rect::from_min_size(pos2(row.left() + PAD, row.top()), vec2(width, 92.0));
    let p = ui.painter();
    p.rect_stroke(outer, 4.0, Stroke::new(1.0, c.line), StrokeKind::Inside);
    let band = |v: f64| if v > 0.0 { 14.0 } else { 4.0 };
    let [t, r, b, l] = d.pad;
    let inner = Rect::from_min_max(
        outer.min + vec2(band(l), band(t)),
        outer.max - vec2(band(r), band(b)),
    );
    let fill = style::SPACING.gamma_multiply(0.15);
    let mono = FontId::monospace(SMALL);
    let sides = [
        (
            Rect::from_min_max(outer.min, pos2(outer.right(), inner.top())),
            t,
        ),
        (
            Rect::from_min_max(
                pos2(inner.right(), inner.top()),
                pos2(outer.right(), inner.bottom()),
            ),
            r,
        ),
        (
            Rect::from_min_max(pos2(outer.left(), inner.bottom()), outer.max),
            b,
        ),
        (
            Rect::from_min_max(
                pos2(outer.left(), inner.top()),
                pos2(inner.left(), inner.bottom()),
            ),
            l,
        ),
    ];
    for (i, (rect, v)) in sides.iter().enumerate() {
        let id = ui.scope_id().with(("insp-pad", i));
        let resp = ui.interact(*rect, id, Sense::click());
        let side = ["top", "right", "bottom", "left"][i];
        let p = ui.painter();
        p.rect_filled(
            *rect,
            0.0,
            if resp.hovered() {
                style::SPACING.gamma_multiply(0.3)
            } else {
                fill
            },
        );
        if *v > 0.0 {
            p.text(
                rect.center(),
                Align2::CENTER_CENTER,
                num(*v),
                mono.clone(),
                style::SPACING,
            );
        }
        if resp.clicked() {
            kit.copy(ui, id, format!("padding-{side}: {};", css::px(*v)));
        }
        if kit.flashing(ui, id) {
            flash_label(ui.painter(), outer, c);
        }
        resp.on_hover_text(format!("padding-{side}: {} (click to copy)", css::px(*v)));
    }
    let p = ui.painter();
    // Direction arrow.
    let arrow_at = pos2(outer.right() - 8.0, outer.top() + 7.0);
    let (a, z) = match d.mode {
        "HORIZONTAL" => (arrow_at - vec2(5.0, 0.0), arrow_at + vec2(3.0, 0.0)),
        _ => (arrow_at - vec2(0.0, 4.0), arrow_at + vec2(0.0, 4.0)),
    };
    if d.mode != "GRID" {
        p.arrow(a, z - a, Stroke::new(1.2, c.weak));
    }
    let item_fill = c.field_bg;
    let item_stroke = Stroke::new(1.0, c.weak);
    let horizontal = d.mode == "HORIZONTAL";
    if d.mode == "GRID" || d.wrap {
        // 2 × 2 cells.
        let gx = 8.0;
        let cw = (inner.width() - gx) / 2.0;
        let ch = (inner.height() - gx) / 2.0;
        for (i, j) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let cell = Rect::from_min_size(
                inner.min + vec2(i as f32 * (cw + gx), j as f32 * (ch + gx)),
                vec2(cw, ch),
            );
            p.rect_filled(cell.shrink(2.0), 2.0, item_fill);
            p.rect_stroke(cell.shrink(2.0), 2.0, item_stroke, StrokeKind::Inside);
        }
        p.text(
            inner.center(),
            Align2::CENTER_CENTER,
            num(d.gap),
            mono.clone(),
            style::SPACING,
        );
        if let Some(rg) = d.row_gap {
            p.text(
                pos2(inner.center().x, inner.top() + ch + gx / 2.0 + 10.0),
                Align2::CENTER_CENTER,
                num(rg),
                mono,
                style::SPACING,
            );
        }
        return;
    }
    let main_len = if horizontal {
        inner.width()
    } else {
        inner.height()
    };
    let cross_len = if horizontal {
        inner.height()
    } else {
        inner.width()
    };
    // Three items and two gaps must fit inside the padding bands.
    let gap = (main_len * 0.12).min(10.0);
    let item = ((main_len - 2.0 * gap) / 3.0).clamp(4.0, 18.0);
    let total = 3.0 * item + 2.0 * gap;
    let (start, step) = match d.primary {
        "CENTER" => ((main_len - total) / 2.0, item + gap),
        "MAX" => (main_len - total, item + gap),
        "SPACE_BETWEEN" => (0.0, (main_len - item) / 2.0),
        _ => (0.0, item + gap),
    };
    let fractions = [0.6_f32, 1.0, 0.8];
    let mut gap_center = None;
    for (k, frac) in fractions.iter().enumerate() {
        let len = cross_len * frac;
        let off = match d.counter {
            "CENTER" => (cross_len - len) / 2.0,
            "MAX" | "BASELINE" => cross_len - len,
            _ => 0.0,
        };
        let main_at = start + k as f32 * step;
        let rect = if horizontal {
            Rect::from_min_size(inner.min + vec2(main_at, off), vec2(item, len))
        } else {
            Rect::from_min_size(inner.min + vec2(off, main_at), vec2(len, item))
        };
        p.rect_filled(rect, 2.0, item_fill);
        p.rect_stroke(rect, 2.0, item_stroke, StrokeKind::Inside);
        if k == 0 {
            let g0 = main_at + item;
            let g1 = start + step;
            gap_center = Some(if horizontal {
                pos2(inner.left() + (g0 + g1) / 2.0, inner.center().y)
            } else {
                pos2(inner.center().x, inner.top() + (g0 + g1) / 2.0)
            });
        }
    }
    if let Some(gc) = gap_center {
        let label = if d.primary == "SPACE_BETWEEN" {
            "auto".to_owned()
        } else {
            num(d.gap)
        };
        let g = p.layout_no_wrap(label, mono, style::SPACING);
        let bg = Rect::from_center_size(gc, g.size() + vec2(4.0, 2.0));
        p.rect_filled(bg, 2.0, ui.visuals().panel_fill);
        p.galley(bg.min + vec2(2.0, 1.0), g, style::SPACING);
    }
}

// --- pure helpers ---------------------------------------------------------------------

fn is_component_kind(kind: &str) -> bool {
    matches!(kind, "COMPONENT" | "COMPONENT_SET" | "INSTANCE")
}

fn kind_label(kind: &str) -> &str {
    match kind {
        "FRAME" => "Frame",
        "GROUP" => "Group",
        "SECTION" => "Section",
        "COMPONENT" => "Component",
        "COMPONENT_SET" => "Component set",
        "INSTANCE" => "Instance",
        "TEXT" => "Text",
        "RECTANGLE" => "Rectangle",
        "ELLIPSE" => "Ellipse",
        "LINE" => "Line",
        "VECTOR" => "Vector",
        "STAR" => "Star",
        "REGULAR_POLYGON" => "Polygon",
        "BOOLEAN_OPERATION" => "Boolean",
        "CANVAS" => "Page",
        "SLICE" => "Slice",
        other => other,
    }
}

/// Human labels for Figma enums.
fn pretty_enum<'a>(field: &str, raw: &'a str) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow::*;
    let special = match (field, raw) {
        ("textAutoResize", "WIDTH_AND_HEIGHT") => Some("Auto width"),
        ("textAutoResize", "HEIGHT") => Some("Auto height"),
        ("textAutoResize", "NONE") => Some("Fixed size"),
        ("textAutoResize", "TRUNCATE") => Some("Truncate"),
        ("constraint", "LEFT_RIGHT") | ("constraint", "TOP_BOTTOM") => {
            Some(if raw == "LEFT_RIGHT" {
                "Left & right"
            } else {
                "Top & bottom"
            })
        }
        ("align", "MIN") => Some("Start"),
        ("align", "MAX") => Some("End"),
        ("align", "SPACE_BETWEEN") => Some("Space between"),
        ("gradient", "GRADIENT_LINEAR") => Some("Linear"),
        ("gradient", "GRADIENT_RADIAL") => Some("Radial"),
        ("gradient", "GRADIENT_ANGULAR") => Some("Angular"),
        ("gradient", "GRADIENT_DIAMOND") => Some("Diamond"),
        ("effect", "DROP_SHADOW") => Some("Drop shadow"),
        ("effect", "INNER_SHADOW") => Some("Inner shadow"),
        ("effect", "LAYER_BLUR") => Some("Layer blur"),
        ("effect", "BACKGROUND_BLUR") => Some("Background blur"),
        _ => None,
    };
    if let Some(s) = special {
        return Borrowed(s);
    }
    let lower = raw.replace('_', " ").to_lowercase();
    let mut chars = lower.chars();
    Owned(match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    })
}

fn sizing_label(raw: &str) -> &'static str {
    match raw {
        "FILL" => "Fill",
        "HUG" => "Hug",
        _ => "Fixed",
    }
}

fn css_justify(primary: &str) -> &'static str {
    match primary {
        "CENTER" => "center",
        "MAX" => "flex-end",
        "SPACE_BETWEEN" => "space-between",
        _ => "flex-start",
    }
}

fn css_align(counter: &str) -> &'static str {
    match counter {
        "CENTER" => "center",
        "MAX" => "flex-end",
        "BASELINE" => "baseline",
        _ => "flex-start",
    }
}

fn weight_name(w: f64) -> Option<&'static str> {
    Some(match w.round() as i64 {
        100 => "Thin",
        200 => "Extra light",
        300 => "Light",
        400 => "Regular",
        500 => "Medium",
        600 => "Semibold",
        700 => "Bold",
        800 => "Extra bold",
        900 => "Black",
        _ => return None,
    })
}

fn line_height(st: &Map<String, Value>) -> String {
    match (
        s(st, "lineHeightUnit"),
        f(st, "lineHeightPx"),
        f(st, "lineHeightPercentFontSize"),
    ) {
        (Some("INTRINSIC_%"), ..) => "auto".into(),
        (Some("FONT_SIZE_%"), Some(px), Some(pct)) => format!("{} · {}%", num(px), num(pct)),
        (_, Some(px), _) => num(px),
        _ => "auto".into(),
    }
}

/// `line-height` value to paste into CSS.
fn line_height_css(st: &Map<String, Value>) -> String {
    match (s(st, "lineHeightUnit"), f(st, "lineHeightPx")) {
        (Some("INTRINSIC_%"), _) | (_, None) => "normal".into(),
        (_, Some(px)) => format!("{}px", num(px)),
    }
}

fn letter_spacing(ls: f64, size: Option<f64>) -> String {
    match size.filter(|s| *s > 0.0) {
        Some(s) if ls != 0.0 => format!(
            "{} · {}em",
            num(ls),
            num((ls / s * 1000.0).round() / 1000.0)
        ),
        _ => num(ls),
    }
}

fn show_rotation(r: f64) -> bool {
    num(r.to_degrees()) != "0"
}

fn figma_link(key: &str, id: &str) -> String {
    format!(
        "https://www.figma.com/design/{key}/?node-id={}",
        id.replace(':', "-")
    )
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() > max {
        s.chars().take(max).collect::<String>() + "…"
    } else {
        s.to_owned()
    }
}

/// "A / B / … / Z" within about `max` chars, keeping the first and last parts.
fn elide_middle(parts: &[&str], max: usize) -> String {
    let full = parts.join(" / ");
    if full.chars().count() <= max || parts.len() < 3 {
        return full;
    }
    let first = parts[0];
    let mut tail: Vec<&str> = Vec::new();
    let mut len = first.chars().count() + 6;
    for p in parts[1..].iter().rev() {
        let l = p.chars().count() + 3;
        if !tail.is_empty() && len + l > max {
            break;
        }
        len += l;
        tail.push(p);
    }
    tail.reverse();
    format!("{first} / … / {}", tail.join(" / "))
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `boundVariables` as (field path, variable id): `fills[0]`, `itemSpacing`, …
fn flatten_bindings(v: &Value) -> Vec<(String, String)> {
    fn walk(path: String, v: &Value, out: &mut Vec<(String, String)>) {
        match v {
            Value::Object(o) if o.get("type").and_then(Value::as_str) == Some("VARIABLE_ALIAS") => {
                let id = o.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
                out.push((path, id));
            }
            Value::Object(o) => {
                for (k, v) in o {
                    let p = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    walk(p, v, out);
                }
            }
            Value::Array(a) => {
                for (i, v) in a.iter().enumerate() {
                    walk(format!("{path}[{i}]"), v, out);
                }
            }
            other => out.push((path, other.to_string())),
        }
    }
    let mut out = Vec::new();
    walk(String::new(), v, &mut out);
    out
}

/// Readable name of a `boundVariables` path, numbering paints like the
/// Fill / Stroke sections do (topmost = 1).
fn pretty_path(path: &str, m: &Map<String, Value>) -> String {
    let (base, idx) = match path.split_once('[') {
        Some((b, rest)) => (
            b,
            rest.split(']').next().and_then(|n| n.parse::<usize>().ok()),
        ),
        None => (path, None),
    };
    match (base, idx) {
        ("fills", Some(i)) => return format!("Fill {}", arr(m, "fills").len().saturating_sub(i)),
        ("strokes", Some(i)) => {
            return format!("Stroke {}", arr(m, "strokes").len().saturating_sub(i));
        }
        ("effects", Some(i)) => return format!("Effect {}", i + 1),
        _ => {}
    }
    let named = match path {
        "size.x" => Some("Width"),
        "size.y" => Some("Height"),
        _ => None,
    };
    if let Some(n) = named {
        return n.to_owned();
    }
    let words: Vec<String> = path
        .split(['.', '[', ']'])
        .filter(|seg| !seg.is_empty())
        .map(|seg| {
            if seg.contains('_') || seg.chars().all(|c| !c.is_lowercase()) {
                seg.to_lowercase().replace('_', " ")
            } else {
                // camelCase: break at lower→upper transitions only.
                let mut out = String::new();
                let mut prev_lower = false;
                for ch in seg.chars() {
                    if ch.is_uppercase() && prev_lower {
                        out.push(' ');
                    }
                    prev_lower = ch.is_lowercase();
                    out.extend(ch.to_lowercase());
                }
                out
            }
        })
        .collect();
    let joined = words.join(" · ");
    let mut chars = joined.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

struct MixedStyle {
    summary: String,
    css: String,
    color: Option<Rgba>,
    chars: usize,
}

/// Text runs with overridden styles (`characterStyleOverrides` ids into
/// `styleOverrideTable`).
fn mixed_styles(m: &Map<String, Value>) -> Vec<MixedStyle> {
    let overrides = arr(m, "characterStyleOverrides");
    let Some(table) = m.get("styleOverrideTable").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut ids: Vec<(String, usize)> = Vec::new();
    for v in overrides {
        let Some(id) = v.as_u64().filter(|&x| x != 0) else {
            continue;
        };
        let id = id.to_string();
        match ids.iter_mut().find(|(k, _)| *k == id) {
            Some((_, n)) => *n += 1,
            None => ids.push((id, 1)),
        }
    }
    ids.into_iter()
        .filter_map(|(id, chars)| {
            let st = table.get(&id)?.as_object()?;
            let mut parts = Vec::new();
            let mut css = String::new();
            if let Some(v) = f(st, "fontSize") {
                parts.push(num(v));
                css += &format!("font-size: {}px; ", num(v));
            }
            if let Some(v) = f(st, "fontWeight") {
                parts.push(num(v));
                css += &format!("font-weight: {}; ", num(v));
            }
            if let Some(v) = s(st, "fontFamily") {
                parts.push(v.to_owned());
                css += &format!("font-family: \"{v}\"; ");
            }
            let color = arr(st, "fills").iter().rev().find_map(css::solid_color);
            if let Some(c) = color {
                css += &format!("color: {}; ", c.css());
            }
            if parts.is_empty() && color.is_none() {
                parts.push("other".into());
            }
            Some(MixedStyle {
                summary: parts.join(" · "),
                css: css.trim().to_owned(),
                color,
                chars,
            })
        })
        .collect()
}

fn line_starts(text: &str) -> Vec<u32> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i as u32 + 1))
        .filter(|&i| (i as usize) < text.len())
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok {
    Key,
    String,
    Number,
    Literal,
    Color,
    Punct,
    Word,
}

/// Token kinds of one line of pretty-printed JSON.
fn json_tokens(line: &str) -> Vec<(Range<usize>, Tok)> {
    let b = line.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let tok = match b[i] {
            b'"' => {
                i += 1;
                while i < b.len() && b[i] != b'"' {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(b.len());
                let rest = line[i..].trim_start();
                if rest.starts_with(':') {
                    Tok::Key
                } else {
                    Tok::String
                }
            }
            b'-' | b'0'..=b'9' => {
                while i < b.len() && matches!(b[i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                {
                    i += 1;
                }
                Tok::Number
            }
            b't' | b'f' | b'n' => {
                while i < b.len() && b[i].is_ascii_alphabetic() {
                    i += 1;
                }
                Tok::Literal
            }
            _ => {
                i += 1;
                while i < b.len() && !matches!(b[i], b'"' | b'-' | b'0'..=b'9' | b't' | b'f' | b'n')
                {
                    i += 1;
                }
                Tok::Punct
            }
        };
        // Keep ranges on char boundaries (strings may hold multi-byte text).
        while i < line.len() && !line.is_char_boundary(i) {
            i += 1;
        }
        out.push((start..i, tok));
    }
    out
}

/// Token kinds of a CSS value: numbers with units, colours, strings.
fn css_value_tokens(v: &str) -> Vec<(Range<usize>, Tok)> {
    let b = v.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let rest = &v[i..];
        let tok = if b[i] == b' ' {
            while i < b.len() && b[i] == b' ' {
                i += 1;
            }
            Tok::Punct
        } else if rest.starts_with("rgba(") || rest.starts_with("rgb(") || rest.starts_with("hsl") {
            i += rest.find(')').map_or(rest.len(), |e| e + 1);
            Tok::Color
        } else if b[i] == b'#' {
            i += 1;
            while i < b.len() && b[i].is_ascii_hexdigit() {
                i += 1;
            }
            Tok::Color
        } else if b[i] == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += 1;
            }
            i = (i + 1).min(b.len());
            Tok::String
        } else if b[i].is_ascii_digit()
            || (b[i] == b'-' && b.get(i + 1).is_some_and(u8::is_ascii_digit))
            || (b[i] == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            i += 1;
            while i < b.len()
                && (b[i].is_ascii_digit()
                    || b[i] == b'.'
                    || b[i].is_ascii_alphabetic()
                    || b[i] == b'%')
            {
                i += 1;
            }
            Tok::Number
        } else if matches!(b[i], b',' | b'(' | b')' | b'/') {
            i += 1;
            Tok::Punct
        } else {
            i += 1;
            while i < b.len()
                && !matches!(b[i], b',' | b'(' | b')' | b'#' | b'"' | b' ')
                && !b[i].is_ascii_digit()
            {
                i += 1;
            }
            if i < b.len() && b[i] == b' ' {
                i += 1;
            }
            Tok::Word
        };
        while i < v.len() && !v.is_char_boundary(i) {
            i += 1;
        }
        out.push((start..i.max(start + 1).min(v.len()), tok));
    }
    out
}

/// `#RRGGBB` or `rgba(r, g, b, a)` as written by [`css::node_css`].
fn parse_css_color(s: &str) -> Option<Rgba> {
    if let Some(hex) = s.strip_prefix('#') {
        let v = u32::from_str_radix(hex.get(..6)?, 16).ok()?;
        let byte = |shift: u32| ((v >> shift) & 0xFF) as f64 / 255.0;
        return Some(Rgba {
            r: byte(16),
            g: byte(8),
            b: byte(0),
            a: 1.0,
        });
    }
    let inner = s
        .strip_prefix("rgba(")
        .or_else(|| s.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<f64> = inner
        .split(',')
        .filter_map(|p| p.trim().parse().ok())
        .collect();
    Some(Rgba {
        r: *parts.first()? / 255.0,
        g: *parts.get(1)? / 255.0,
        b: *parts.get(2)? / 255.0,
        a: parts.get(3).copied().unwrap_or(1.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn enums_and_labels() {
        assert_eq!(
            pretty_enum("textAutoResize", "WIDTH_AND_HEIGHT"),
            "Auto width"
        );
        assert_eq!(pretty_enum("constraint", "LEFT_RIGHT"), "Left & right");
        assert_eq!(pretty_enum("constraint", "SCALE"), "Scale");
        assert_eq!(pretty_enum("align", "SPACE_BETWEEN"), "Space between");
        assert_eq!(pretty_enum("blend", "COLOR_DODGE"), "Color dodge");
        assert_eq!(weight_name(400.0), Some("Regular"));
        assert_eq!(weight_name(700.0), Some("Bold"));
        assert_eq!(weight_name(450.0), None);
        assert_eq!(
            figma_link("abc", "1:2"),
            "https://www.figma.com/design/abc/?node-id=1-2"
        );
        assert_eq!(kind_label("INSTANCE"), "Instance");
        let m = json!({"fills": [{}, {}]});
        let m = m.as_object().unwrap();
        assert_eq!(
            pretty_path("fills[0]", m),
            "Fill 2",
            "bottom paint, numbered top-down"
        );
        assert_eq!(pretty_path("fills[1]", m), "Fill 1");
        assert_eq!(pretty_path("itemSpacing", m), "Item spacing");
        assert_eq!(pretty_path("size.x", m), "Width");
        assert_eq!(
            pretty_path("rectangleCornerRadii.RECTANGLE_TOP_LEFT_CORNER_RADIUS", m),
            "Rectangle corner radii · rectangle top left corner radius"
        );
    }

    #[test]
    fn rotation_is_radians_and_hides_rounding_noise() {
        assert!(!show_rotation(8.7e-8));
        assert!(show_rotation(std::f64::consts::FRAC_PI_2));
        assert_eq!(num(std::f64::consts::PI.to_degrees()), "180");
    }

    #[test]
    fn text_metrics() {
        assert_eq!(letter_spacing(0.0, Some(16.0)), "0");
        assert_eq!(letter_spacing(-0.5, Some(16.0)), "-0.5 · -0.03em");
        let st = json!({"lineHeightUnit": "FONT_SIZE_%", "lineHeightPx": 24.0, "lineHeightPercentFontSize": 150.0});
        assert_eq!(line_height(st.as_object().unwrap()), "24 · 150%");
        let auto = json!({"lineHeightUnit": "INTRINSIC_%", "lineHeightPx": 24.0});
        assert_eq!(line_height(auto.as_object().unwrap()), "auto");
    }

    #[test]
    fn breadcrumb_elision_keeps_ends_and_handles_cjk() {
        let parts = ["屏幕", "卡片组", "中间层", "很深的层", "按钮"];
        let e = elide_middle(&parts, 14);
        assert!(e.starts_with("屏幕 / … / ") && e.ends_with("按钮"), "{e}");
        assert_eq!(elide_middle(&["A", "B"], 2), "A / B");
    }

    #[test]
    fn bindings_flatten_to_paths() {
        let v = json!({
            "fills": [{"type": "VARIABLE_ALIAS", "id": "VariableID:1"}],
            "itemSpacing": {"type": "VARIABLE_ALIAS", "id": "VariableID:2"}
        });
        let mut got = flatten_bindings(&v);
        got.sort();
        assert_eq!(
            got,
            [
                ("fills[0]".to_owned(), "VariableID:1".to_owned()),
                ("itemSpacing".to_owned(), "VariableID:2".to_owned())
            ]
        );
    }

    #[test]
    fn mixed_styles_count_characters_per_override() {
        let m = json!({
            "characterStyleOverrides": [0, 0, 3, 3, 3, 7],
            "styleOverrideTable": {
                "3": {"fontWeight": 700, "fills": [{"type": "SOLID", "color": {"r": 1, "g": 0, "b": 0, "a": 1}}]},
                "7": {"fontSize": 20}
            }
        });
        let got = mixed_styles(m.as_object().unwrap());
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].chars, 3);
        assert_eq!(got[0].summary, "700");
        assert_eq!(got[0].color.map(|c| c.hex8()), Some("#FF0000".into()));
        assert_eq!(got[1].summary, "20");
    }

    #[test]
    fn tokenizers() {
        let line = r#"  "key": "v", 1.5, true"#;
        let kinds: Vec<Tok> = json_tokens(line)
            .into_iter()
            .filter(|(_, t)| *t != Tok::Punct)
            .map(|(_, t)| t)
            .collect();
        assert_eq!(kinds, [Tok::Key, Tok::String, Tok::Number, Tok::Literal]);
        let cjk = r#"  "name": "撤回成功","#;
        let toks = json_tokens(cjk);
        assert!(
            toks.iter()
                .all(|(r, _)| cjk.is_char_boundary(r.start) && cjk.is_char_boundary(r.end))
        );

        let v = "0 4px rgba(0, 0, 0, 0.25)";
        let toks = css_value_tokens(v);
        assert!(
            toks.iter()
                .any(|(r, t)| &v[r.clone()] == "4px" && *t == Tok::Number)
        );
        assert!(
            toks.iter()
                .any(|(r, t)| &v[r.clone()] == "rgba(0, 0, 0, 0.25)" && *t == Tok::Color)
        );
        assert_eq!(
            parse_css_color("#FF0000").map(|c| c.hex8()),
            Some("#FF0000".into())
        );
        assert_eq!(
            parse_css_color("rgba(0, 0, 0, 0.25)").map(|c| c.a),
            Some(0.25)
        );
        assert_eq!(line_starts("a\nbc\n"), [0, 2]);
    }
}
