//! Right panel: properties of the selected node.

use egui::{Color32, RichText, Sense, Ui, vec2};
use serde_json::{Map, Value};

use crate::{
    app::OpenFile,
    css::{self, Rgba, arr, f, is_visible, num, px, s},
    model::{Document, NodeIdx},
    translate::{self, Translator},
};

/// Translated text, set apart from the design's own text.
fn translation_color(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(0xF5, 0xC2, 0x4C)
    } else {
        Color32::from_rgb(0x9A, 0x67, 0x00)
    }
}

pub fn show(ui: &mut Ui, file: &OpenFile, tr: &Translator) {
    egui::ScrollArea::vertical()
        .auto_shrink(false)
        .show(ui, |ui| {
            ui.add_space(4.0);
            match file.selected {
                Some(idx) => node(ui, &file.doc, idx, tr),
                None => {
                    ui.heading(&file.doc.name);
                    ui.weak(format!(
                        "{} page(s) · {} layers",
                        file.doc.pages.len(),
                        file.doc.nodes.len()
                    ));
                    ui.add_space(8.0);
                    ui.label("Click a layer on the canvas or in the tree to inspect it.");
                    ui.weak("With a layer selected, hover another one to see distances.");
                }
            }
        });
}

fn node(ui: &mut Ui, doc: &Document, idx: NodeIdx, tr: &Translator) {
    let n = &doc.nodes[idx];
    let props = doc.props(idx);
    let m = &*props;
    match tr.get(&n.name) {
        Some(t) => {
            ui.add(egui::Label::new(RichText::new(t).heading()).wrap());
            ui.add(egui::Label::new(RichText::new(&n.name).weak()).wrap());
        }
        None => {
            ui.add(egui::Label::new(RichText::new(&n.name).heading()).wrap());
        }
    }
    ui.horizontal(|ui| {
        ui.weak(&n.kind);
        ui.label(RichText::new(&n.id).monospace());
        copy_button(ui, "Copy id", n.id.clone());
    });
    if !n.visible {
        ui.colored_label(Color32::from_rgb(0xE5, 0x9E, 0x2D), "Hidden layer");
    }

    section(ui, "Layout", true, |ui| {
        grid(ui, "layout", |ui| {
            if let Some(b) = n.bbox {
                let origin = doc
                    .reference_bounds(idx)
                    .map_or(egui::Pos2::ZERO, |r| r.min);
                row(ui, "X", num((b.min.x - origin.x) as f64));
                row(ui, "Y", num((b.min.y - origin.y) as f64));
                row(ui, "W", num(b.width() as f64));
                row(ui, "H", num(b.height() as f64));
                row(
                    ui,
                    "Absolute",
                    format!("{}, {}", num(b.min.x as f64), num(b.min.y as f64)),
                );
            }
            if let Some(r) = f(m, "rotation").filter(|r| *r != 0.0) {
                row(ui, "Rotation", num(r));
            }
            if let Some(c) = m.get("constraints").and_then(Value::as_object) {
                row(
                    ui,
                    "Constraints",
                    format!(
                        "{} / {}",
                        s(c, "horizontal").unwrap_or("-"),
                        s(c, "vertical").unwrap_or("-")
                    ),
                );
            }
            if let (Some(h), Some(v)) =
                (s(m, "layoutSizingHorizontal"), s(m, "layoutSizingVertical"))
            {
                row(ui, "Sizing", format!("{h} / {v}"));
            }
            if s(m, "layoutPositioning") == Some("ABSOLUTE") {
                row(ui, "Positioning", "Absolute".into());
            }
            for (k, label) in [
                ("minWidth", "Min W"),
                ("maxWidth", "Max W"),
                ("minHeight", "Min H"),
                ("maxHeight", "Max H"),
            ] {
                if let Some(v) = f(m, k) {
                    row(ui, label, num(v));
                }
            }
            if m.get("clipsContent").and_then(Value::as_bool) == Some(true) {
                row(ui, "Clip content", "yes".into());
            }
        });
    });

    if let Some(mode @ ("HORIZONTAL" | "VERTICAL" | "GRID")) = s(m, "layoutMode") {
        section(ui, "Auto layout", true, |ui| {
            grid(ui, "autolayout", |ui| {
                row(ui, "Direction", mode.to_lowercase());
                if let Some(g) = f(m, "itemSpacing") {
                    row(ui, "Gap", px(g));
                }
                if let Some(g) = f(m, "counterAxisSpacing") {
                    row(ui, "Row gap", px(g));
                }
                let pad = ["paddingTop", "paddingRight", "paddingBottom", "paddingLeft"]
                    .map(|k| f(m, k).unwrap_or(0.0));
                row(ui, "Padding", pad.map(num).join("  "));
                row(
                    ui,
                    "Main axis",
                    s(m, "primaryAxisAlignItems")
                        .unwrap_or("MIN")
                        .to_lowercase(),
                );
                row(
                    ui,
                    "Cross axis",
                    s(m, "counterAxisAlignItems")
                        .unwrap_or("MIN")
                        .to_lowercase(),
                );
                if let Some(w) = s(m, "layoutWrap") {
                    row(ui, "Wrap", w.to_lowercase());
                }
            });
        });
    }

    section(ui, "Appearance", true, |ui| {
        grid(ui, "appearance", |ui| {
            row(
                ui,
                "Opacity",
                f(m, "opacity").map_or("100%".into(), |o| format!("{}%", num(o * 100.0))),
            );
            if let Some(b) = s(m, "blendMode").filter(|b| *b != "PASS_THROUGH") {
                row(ui, "Blend", b.to_lowercase());
            }
            if let Some(radii) = m.get("rectangleCornerRadii").and_then(Value::as_array) {
                row(
                    ui,
                    "Radius",
                    radii
                        .iter()
                        .filter_map(Value::as_f64)
                        .map(num)
                        .collect::<Vec<_>>()
                        .join("  "),
                );
            } else if let Some(r) = f(m, "cornerRadius") {
                row(ui, "Radius", num(r));
            }
        });
    });

    let fills = arr(m, "fills");
    if !fills.is_empty() {
        section(ui, "Fill", true, |ui| {
            style_ref(ui, doc, m, "fill");
            paints(ui, fills, n.bbox);
        });
    }

    let strokes = arr(m, "strokes");
    if !strokes.is_empty() {
        section(ui, "Stroke", true, |ui| {
            style_ref(ui, doc, m, "stroke");
            paints(ui, strokes, n.bbox);
            grid(ui, "stroke", |ui| {
                if let Some(w) = m.get("individualStrokeWeights").and_then(Value::as_object) {
                    let side = |k| f(w, k).map_or("0".into(), num);
                    row(
                        ui,
                        "Weight",
                        format!(
                            "{} {} {} {}",
                            side("top"),
                            side("right"),
                            side("bottom"),
                            side("left")
                        ),
                    );
                } else if let Some(w) = f(m, "strokeWeight") {
                    row(ui, "Weight", num(w));
                }
                if let Some(a) = s(m, "strokeAlign") {
                    row(ui, "Align", a.to_lowercase());
                }
                if let Some(d) = m.get("strokeDashes").and_then(Value::as_array) {
                    row(
                        ui,
                        "Dashes",
                        d.iter()
                            .filter_map(Value::as_f64)
                            .map(num)
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                }
            });
        });
    }

    let effects = arr(m, "effects");
    if !effects.is_empty() {
        section(ui, "Effects", true, |ui| {
            style_ref(ui, doc, m, "effect");
            for e in effects {
                effect(ui, e);
            }
        });
    }

    if n.kind == "TEXT" {
        section(ui, "Text", true, |ui| {
            style_ref(ui, doc, m, "text");
            if let Some(st) = m.get("style").and_then(Value::as_object) {
                grid(ui, "text", |ui| {
                    if let Some(v) = s(st, "fontFamily") {
                        row(ui, "Font", v.to_owned());
                    }
                    if let Some(v) = s(st, "fontPostScriptName") {
                        row(ui, "PostScript", v.to_owned());
                    }
                    if let Some(v) = f(st, "fontWeight") {
                        row(ui, "Weight", num(v));
                    }
                    if let Some(v) = f(st, "fontSize") {
                        row(ui, "Size", num(v));
                    }
                    let lh = match (
                        s(st, "lineHeightUnit"),
                        f(st, "lineHeightPx"),
                        f(st, "lineHeightPercentFontSize"),
                    ) {
                        (Some("INTRINSIC_%"), ..) => "auto".to_owned(),
                        (Some("FONT_SIZE_%"), Some(p), Some(pct)) => {
                            format!("{} ({}%)", num(p), num(pct))
                        }
                        (_, Some(p), _) => num(p),
                        _ => "-".to_owned(),
                    };
                    row(ui, "Line height", lh);
                    if let Some(v) = f(st, "letterSpacing") {
                        row(ui, "Letter spacing", num(v));
                    }
                    if let Some(v) = f(st, "paragraphSpacing").filter(|v| *v != 0.0) {
                        row(ui, "Paragraph", num(v));
                    }
                    for (k, label) in [
                        ("textAlignHorizontal", "Align"),
                        ("textAlignVertical", "Vertical"),
                        ("textCase", "Case"),
                        ("textDecoration", "Decoration"),
                        ("textAutoResize", "Resize"),
                    ] {
                        if let Some(v) = s(st, k) {
                            row(ui, label, v.to_lowercase());
                        }
                    }
                });
            }
            if let Some(chars) = s(m, "characters") {
                ui.horizontal(|ui| {
                    ui.weak("Content");
                    copy_button(ui, "Copy text", chars.to_owned());
                });
                let shown: String = chars.chars().take(600).collect();
                ui.add(egui::Label::new(RichText::new(shown).monospace()).wrap());
                if let Some(t) = tr.get(chars) {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.weak(format!(
                            "Translation ({})",
                            translate::language_name(tr.target())
                        ));
                        copy_button(ui, "Copy translation", t.to_owned());
                    });
                    let shown: String = t.chars().take(600).collect();
                    ui.add(
                        egui::Label::new(RichText::new(shown).color(translation_color(ui))).wrap(),
                    );
                }
            }
            if arr(m, "characterStyleOverrides")
                .iter()
                .any(|v| v.as_u64().is_some_and(|x| x != 0))
            {
                ui.weak("Contains mixed styles (see Raw JSON → styleOverrideTable).");
            }
        });
    }

    if let Some(cid) = s(m, "componentId") {
        section(ui, "Component", true, |ui| {
            grid(ui, "component", |ui| {
                row(
                    ui,
                    "Main",
                    doc.components
                        .get(cid)
                        .cloned()
                        .unwrap_or_else(|| cid.to_owned()),
                );
                if let Some(props) = m.get("componentProperties").and_then(Value::as_object) {
                    for (k, v) in props {
                        let name = k.split('#').next().unwrap_or(k);
                        let value = v.get("value").map(value_text).unwrap_or_default();
                        row(ui, name, value);
                    }
                }
            });
        });
    }

    if let Some(bound) = m
        .get("boundVariables")
        .and_then(Value::as_object)
        .filter(|b| !b.is_empty())
    {
        section(ui, "Variables", false, |ui| {
            grid(ui, "vars", |ui| {
                for (k, v) in bound {
                    row(ui, k, compact_json(v));
                }
            });
        });
    }

    section(ui, "CSS", true, |ui| {
        let code = css::node_css(n, m);
        copy_button(ui, "Copy CSS", code.clone());
        ui.add(egui::Label::new(RichText::new(code).monospace().size(11.5)).wrap());
    });

    section(ui, "Raw JSON", false, |ui| {
        let json = serde_json::to_string_pretty(m).unwrap_or_default();
        copy_button(ui, "Copy JSON", json.clone());
        ui.add(egui::Label::new(RichText::new(json).monospace().size(11.0)).wrap());
    });
}

fn section(ui: &mut Ui, title: &str, open: bool, body: impl FnOnce(&mut Ui)) {
    egui::CollapsingHeader::new(RichText::new(title).strong())
        .default_open(open)
        .show(ui, body);
}

fn grid(ui: &mut Ui, id: &str, body: impl FnOnce(&mut Ui)) {
    egui::Grid::new(id)
        .num_columns(2)
        .spacing(vec2(12.0, 4.0))
        .min_col_width(80.0)
        .show(ui, body);
}

fn row(ui: &mut Ui, key: &str, value: String) {
    ui.weak(key);
    ui.label(RichText::new(value).monospace());
    ui.end_row();
}

fn copy_button(ui: &mut Ui, label: &str, text: String) {
    if ui.small_button("⎘").on_hover_text(label).clicked() {
        ui.ctx().copy_text(text);
    }
}

fn style_ref(ui: &mut Ui, doc: &Document, m: &Map<String, Value>, kind: &str) {
    let name = m
        .get("styles")
        .and_then(|st| st.get(kind))
        .and_then(Value::as_str)
        .map(|id| doc.styles.get(id).cloned().unwrap_or_else(|| id.to_owned()));
    if let Some(name) = name {
        ui.label(RichText::new(format!("Style: {name}")).italics());
    }
}

fn swatch(ui: &mut Ui, c: Rgba) {
    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
    let [r, g, b, a] = c.bytes();
    ui.painter()
        .rect_filled(rect, 2.0, Color32::from_rgba_unmultiplied(r, g, b, a));
    ui.painter().rect_stroke(
        rect,
        2.0,
        egui::Stroke::new(1.0, Color32::from_gray(160)),
        egui::StrokeKind::Inside,
    );
}

fn paints(ui: &mut Ui, paints: &[Value], bbox: Option<egui::Rect>) {
    let (w, h) = bbox.map_or((100.0, 100.0), |b| (b.width() as f64, b.height() as f64));
    // Topmost paint first, matching Figma's panel.
    for p in paints.iter().rev() {
        let kind = p.get("type").and_then(Value::as_str).unwrap_or("?");
        ui.horizontal(|ui| {
            if !is_visible(p) {
                ui.weak("(hidden)");
            }
            if let Some(c) = css::solid_color(p) {
                swatch(ui, c);
                ui.label(RichText::new(c.hex()).monospace());
                if c.a < 0.999 {
                    ui.weak(format!("{}%", num(c.a * 100.0)));
                }
                copy_button(ui, "Copy colour", c.css());
            } else if kind.starts_with("GRADIENT") {
                if let Some(stops) = p.get("gradientStops").and_then(Value::as_array) {
                    for st in stops {
                        if let Some(c) = st.get("color").and_then(Rgba::from_value) {
                            swatch(ui, c);
                        }
                    }
                }
                ui.label(kind.trim_start_matches("GRADIENT_").to_lowercase() + " gradient");
                if let Some(g) = css::gradient_css(p, w, h) {
                    copy_button(ui, "Copy CSS gradient", g);
                }
            } else if kind == "IMAGE" {
                let mode = p.get("scaleMode").and_then(Value::as_str).unwrap_or("FILL");
                ui.label(format!("Image ({})", mode.to_lowercase()));
            } else {
                ui.label(kind.to_lowercase());
            }
            if let Some(b) = p
                .get("blendMode")
                .and_then(Value::as_str)
                .filter(|b| *b != "NORMAL")
            {
                ui.weak(b.to_lowercase());
            }
        });
    }
}

fn effect(ui: &mut Ui, e: &Value) {
    let kind = e.get("type").and_then(Value::as_str).unwrap_or("?");
    let g = |k: &str| e.get(k).and_then(Value::as_f64);
    ui.horizontal(|ui| {
        if !is_visible(e) {
            ui.weak("(hidden)");
        }
        if let Some(c) = e.get("color").and_then(Rgba::from_value) {
            swatch(ui, c);
        }
        let mut text = kind.to_lowercase().replace('_', " ");
        if let Some(o) = e.get("offset") {
            let x = o.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = o.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            text += &format!("  x {} y {}", num(x), num(y));
        }
        if let Some(r) = g("radius") {
            text += &format!("  blur {}", num(r));
        }
        if let Some(sp) = g("spread").filter(|s| *s != 0.0) {
            text += &format!("  spread {}", num(sp));
        }
        ui.label(RichText::new(text).monospace());
    });
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn compact_json(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 80 {
        s.chars().take(80).collect::<String>() + "…"
    } else {
        s
    }
}
