//! Formatting helpers and a best-effort CSS translation of a node.

use std::fmt::Write;

use serde_json::{Map, Value};

use crate::model::Node;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f64,
    pub g: f64,
    pub b: f64,
    pub a: f64,
}

impl Rgba {
    pub fn from_value(v: &Value) -> Option<Self> {
        let f = |k| v.get(k).and_then(Value::as_f64);
        Some(Self {
            r: f("r")?,
            g: f("g")?,
            b: f("b")?,
            a: f("a").unwrap_or(1.0),
        })
    }

    fn byte(c: f64) -> u8 {
        (c.clamp(0.0, 1.0) * 255.0).round() as u8
    }

    pub fn bytes(&self) -> [u8; 4] {
        [
            Self::byte(self.r),
            Self::byte(self.g),
            Self::byte(self.b),
            Self::byte(self.a),
        ]
    }

    pub fn hex(&self) -> String {
        let [r, g, b, _] = self.bytes();
        format!("#{r:02X}{g:02X}{b:02X}")
    }

    pub fn css(&self) -> String {
        if self.a >= 0.999 {
            self.hex()
        } else {
            let [r, g, b, _] = self.bytes();
            format!("rgba({r}, {g}, {b}, {})", num(self.a))
        }
    }
}

/// Rounds to 2 decimals without trailing zeros.
pub fn num(v: f64) -> String {
    let mut s = format!("{:.2}", (v * 100.0).round() / 100.0);
    while s.ends_with('0') {
        s.pop();
    }
    if s.ends_with('.') {
        s.pop();
    }
    if s == "-0" { "0".into() } else { s }
}

pub fn px(v: f64) -> String {
    if v == 0.0 {
        "0".into()
    } else {
        format!("{}px", num(v))
    }
}

pub fn f(m: &Map<String, Value>, k: &str) -> Option<f64> {
    m.get(k).and_then(Value::as_f64)
}

pub fn s<'a>(m: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    m.get(k).and_then(Value::as_str)
}

pub fn arr<'a>(m: &'a Map<String, Value>, k: &str) -> &'a [Value] {
    m.get(k)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

pub fn is_visible(v: &Value) -> bool {
    v.get("visible").and_then(Value::as_bool).unwrap_or(true)
}

/// Solid paint colour with the paint's own opacity folded into alpha.
pub fn solid_color(paint: &Value) -> Option<Rgba> {
    if paint.get("type").and_then(Value::as_str) != Some("SOLID") {
        return None;
    }
    let mut c = Rgba::from_value(paint.get("color")?)?;
    c.a *= paint.get("opacity").and_then(Value::as_f64).unwrap_or(1.0);
    Some(c)
}

/// `linear-gradient(...)` / `radial-gradient(...)` for gradient paints.
pub fn gradient_css(paint: &Value, w: f64, h: f64) -> Option<String> {
    let kind = paint.get("type").and_then(Value::as_str)?;
    let opacity = paint.get("opacity").and_then(Value::as_f64).unwrap_or(1.0);
    let stops: Vec<String> = paint
        .get("gradientStops")?
        .as_array()?
        .iter()
        .filter_map(|s| {
            let mut c = Rgba::from_value(s.get("color")?)?;
            c.a *= opacity;
            let pos = s.get("position").and_then(Value::as_f64).unwrap_or(0.0);
            Some(format!("{} {}%", c.css(), num(pos * 100.0)))
        })
        .collect();
    let stops = stops.join(", ");
    match kind {
        "GRADIENT_LINEAR" => {
            let handles = paint.get("gradientHandlePositions")?.as_array()?;
            let p = |i: usize, k: &str| handles.get(i)?.get(k)?.as_f64();
            let dx = (p(1, "x")? - p(0, "x")?) * w;
            let dy = (p(1, "y")? - p(0, "y")?) * h;
            let deg = dx.atan2(-dy).to_degrees().rem_euclid(360.0);
            Some(format!("linear-gradient({}deg, {stops})", num(deg)))
        }
        "GRADIENT_RADIAL" | "GRADIENT_DIAMOND" => Some(format!("radial-gradient({stops})")),
        "GRADIENT_ANGULAR" => Some(format!("conic-gradient({stops})")),
        _ => None,
    }
}

fn effect_shadow(e: &Value) -> Option<String> {
    let inset = match e.get("type")?.as_str()? {
        "DROP_SHADOW" => "",
        "INNER_SHADOW" => "inset ",
        _ => return None,
    };
    let g = |k: &str| e.get(k).and_then(Value::as_f64).unwrap_or(0.0);
    let off = e.get("offset");
    let o = |k: &str| {
        off.and_then(|o| o.get(k))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
    };
    let color = e.get("color").and_then(Rgba::from_value)?;
    Some(format!(
        "{inset}{} {} {} {} {}",
        px(o("x")),
        px(o("y")),
        px(g("radius")),
        px(g("spread")),
        color.css()
    ))
}

/// Best-effort CSS for the node. Not a layout engine: positions are omitted.
pub fn node_css(node: &Node, m: &Map<String, Value>) -> String {
    let mut out = String::new();
    let mut prop = |k: &str, v: String| {
        let _ = writeln!(out, "{k}: {v};");
    };

    let (w, h) = node
        .bbox
        .map_or((0.0, 0.0), |r| (r.width() as f64, r.height() as f64));
    if node.bbox.is_some() {
        prop("width", px(w));
        prop("height", px(h));
    }

    if let Some(mode @ ("HORIZONTAL" | "VERTICAL")) = s(m, "layoutMode") {
        prop("display", "flex".into());
        prop(
            "flex-direction",
            if mode == "HORIZONTAL" {
                "row"
            } else {
                "column"
            }
            .into(),
        );
        if s(m, "layoutWrap") == Some("WRAP") {
            prop("flex-wrap", "wrap".into());
        }
        let justify = match s(m, "primaryAxisAlignItems").unwrap_or("MIN") {
            "CENTER" => "center",
            "MAX" => "flex-end",
            "SPACE_BETWEEN" => "space-between",
            _ => "flex-start",
        };
        prop("justify-content", justify.into());
        let align = match s(m, "counterAxisAlignItems").unwrap_or("MIN") {
            "CENTER" => "center",
            "MAX" => "flex-end",
            "BASELINE" => "baseline",
            _ => "flex-start",
        };
        prop("align-items", align.into());
        if let Some(gap) = f(m, "itemSpacing").filter(|g| *g != 0.0) {
            prop("gap", px(gap));
        }
        let pad = ["paddingTop", "paddingRight", "paddingBottom", "paddingLeft"]
            .map(|k| f(m, k).unwrap_or(0.0));
        if pad.iter().any(|p| *p != 0.0) {
            prop("padding", pad.map(px).join(" "));
        }
    }

    let is_text = node.kind == "TEXT";
    let fills: Vec<&Value> = arr(m, "fills").iter().filter(|p| is_visible(p)).collect();
    if is_text {
        if let Some(c) = fills.iter().rev().find_map(|p| solid_color(p)) {
            prop("color", c.css());
        }
    } else if !fills.is_empty() {
        // Figma lists paints bottom-up; CSS lists backgrounds top-down, and only
        // the bottom layer may be a plain colour.
        let layers: Vec<String> = fills
            .iter()
            .rev()
            .enumerate()
            .filter_map(|(i, p)| {
                if let Some(c) = solid_color(p) {
                    let bottom = i == fills.len() - 1;
                    Some(if bottom {
                        c.css()
                    } else {
                        format!("linear-gradient({0}, {0})", c.css())
                    })
                } else if p.get("type").and_then(Value::as_str) == Some("IMAGE") {
                    Some("url(/* image */)".into())
                } else {
                    gradient_css(p, w, h)
                }
            })
            .collect();
        if !layers.is_empty() {
            prop("background", layers.join(", "));
        }
    }

    let strokes: Vec<Rgba> = arr(m, "strokes")
        .iter()
        .filter(|p| is_visible(p))
        .filter_map(solid_color)
        .collect();
    if let (Some(c), Some(weight)) = (strokes.last(), f(m, "strokeWeight").filter(|w| *w > 0.0)) {
        let key = if s(m, "strokeAlign") == Some("OUTSIDE") {
            "outline"
        } else {
            "border"
        };
        prop(key, format!("{} solid {}", px(weight), c.css()));
    }

    if let Some(radii) = m.get("rectangleCornerRadii").and_then(Value::as_array) {
        let r: Vec<String> = radii.iter().filter_map(Value::as_f64).map(px).collect();
        prop("border-radius", r.join(" "));
    } else if let Some(r) = f(m, "cornerRadius").filter(|r| *r > 0.0) {
        prop("border-radius", px(r));
    }

    let effects: Vec<&Value> = arr(m, "effects").iter().filter(|e| is_visible(e)).collect();
    let shadows: Vec<String> = effects.iter().filter_map(|e| effect_shadow(e)).collect();
    if !shadows.is_empty() {
        prop("box-shadow", shadows.join(", "));
    }
    for e in &effects {
        let radius = e.get("radius").and_then(Value::as_f64).unwrap_or(0.0);
        match e.get("type").and_then(Value::as_str) {
            Some("LAYER_BLUR") => prop("filter", format!("blur({})", px(radius / 2.0))),
            Some("BACKGROUND_BLUR") => {
                prop("backdrop-filter", format!("blur({})", px(radius / 2.0)))
            }
            _ => {}
        }
    }

    if let Some(o) = f(m, "opacity").filter(|o| *o < 1.0) {
        prop("opacity", num(o));
    }
    if let Some(mode) = s(m, "blendMode").filter(|b| !matches!(*b, "PASS_THROUGH" | "NORMAL")) {
        prop("mix-blend-mode", mode.to_lowercase().replace('_', "-"));
    }

    if is_text && let Some(st) = m.get("style").and_then(Value::as_object) {
        if let Some(family) = s(st, "fontFamily") {
            prop("font-family", format!("\"{family}\""));
        }
        if let Some(size) = f(st, "fontSize") {
            prop("font-size", px(size));
        }
        if let Some(weight) = f(st, "fontWeight") {
            prop("font-weight", num(weight));
        }
        if st.get("italic").and_then(Value::as_bool) == Some(true) {
            prop("font-style", "italic".into());
        }
        match s(st, "lineHeightUnit") {
            Some("INTRINSIC_%") => {}
            _ => {
                if let Some(lh) = f(st, "lineHeightPx") {
                    prop("line-height", px(lh));
                }
            }
        }
        if let Some(ls) = f(st, "letterSpacing").filter(|l| *l != 0.0) {
            prop("letter-spacing", px(ls));
        }
        let align = match s(st, "textAlignHorizontal") {
            Some("CENTER") => Some("center"),
            Some("RIGHT") => Some("right"),
            Some("JUSTIFIED") => Some("justify"),
            _ => None,
        };
        if let Some(a) = align {
            prop("text-align", a.into());
        }
        let transform = match s(st, "textCase") {
            Some("UPPER") => Some("uppercase"),
            Some("LOWER") => Some("lowercase"),
            Some("TITLE") => Some("capitalize"),
            _ => None,
        };
        if let Some(t) = transform {
            prop("text-transform", t.into());
        }
        match s(st, "textDecoration") {
            Some("UNDERLINE") => prop("text-decoration", "underline".into()),
            Some("STRIKETHROUGH") => prop("text-decoration", "line-through".into()),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Rect, pos2, vec2};
    use serde_json::json;

    fn node(kind: &str, raw: Value) -> Node {
        Node {
            id: "1:1".into(),
            name: "n".into(),
            kind: kind.into(),
            visible: true,
            bbox: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(120.0, 40.0))),
            props: raw.to_string().into_boxed_str(),
            ..Node::default()
        }
    }

    #[test]
    fn number_formatting() {
        assert_eq!(num(12.0), "12");
        assert_eq!(num(12.345), "12.35");
        assert_eq!(num(-0.001), "0");
        assert_eq!(px(0.0), "0");
        assert_eq!(px(1.5), "1.5px");
    }

    #[test]
    fn colors() {
        let c = Rgba {
            r: 1.0,
            g: 0.5,
            b: 0.0,
            a: 1.0,
        };
        assert_eq!(c.hex(), "#FF8000");
        assert_eq!(c.css(), "#FF8000");
        assert_eq!(Rgba { a: 0.5, ..c }.css(), "rgba(255, 128, 0, 0.5)");
    }

    #[test]
    fn button_like_frame() {
        let n = node(
            "FRAME",
            json!({
                "layoutMode": "HORIZONTAL",
                "primaryAxisAlignItems": "CENTER",
                "counterAxisAlignItems": "CENTER",
                "itemSpacing": 8,
                "paddingTop": 10, "paddingRight": 16, "paddingBottom": 10, "paddingLeft": 16,
                "cornerRadius": 8,
                "fills": [{ "type": "SOLID", "color": { "r": 0, "g": 0, "b": 1, "a": 1 } }],
                "strokes": [{ "type": "SOLID", "color": { "r": 0, "g": 0, "b": 0, "a": 1 }, "opacity": 0.1 }],
                "strokeWeight": 1,
                "strokeAlign": "INSIDE",
                "effects": [{ "type": "DROP_SHADOW", "visible": true, "radius": 4, "spread": 0,
                              "offset": { "x": 0, "y": 2 }, "color": { "r": 0, "g": 0, "b": 0, "a": 0.25 } }]
            }),
        );
        let css = node_css(&n, &n.props());
        for line in [
            "width: 120px;",
            "display: flex;",
            "flex-direction: row;",
            "justify-content: center;",
            "gap: 8px;",
            "padding: 10px 16px 10px 16px;",
            "background: #0000FF;",
            "border: 1px solid rgba(0, 0, 0, 0.1);",
            "border-radius: 8px;",
            "box-shadow: 0 2px 4px 0 rgba(0, 0, 0, 0.25);",
        ] {
            assert!(css.contains(line), "missing `{line}` in:\n{css}");
        }
    }

    #[test]
    fn text_node() {
        let n = node(
            "TEXT",
            json!({
                "fills": [{ "type": "SOLID", "color": { "r": 0.2, "g": 0.2, "b": 0.2, "a": 1 } }],
                "style": { "fontFamily": "Inter", "fontSize": 14, "fontWeight": 600, "lineHeightPx": 20,
                           "letterSpacing": 0, "textAlignHorizontal": "CENTER", "textCase": "UPPER" }
            }),
        );
        let css = node_css(&n, &n.props());
        assert!(css.contains("color: #333333;"));
        assert!(css.contains("font-family: \"Inter\";"));
        assert!(css.contains("font-weight: 600;"));
        assert!(css.contains("line-height: 20px;"));
        assert!(css.contains("text-align: center;"));
        assert!(css.contains("text-transform: uppercase;"));
        assert!(!css.contains("background"));
    }

    #[test]
    fn linear_gradient_angle() {
        let p = json!({
            "type": "GRADIENT_LINEAR",
            "gradientHandlePositions": [{ "x": 0, "y": 0.5 }, { "x": 1, "y": 0.5 }, { "x": 0, "y": 1 }],
            "gradientStops": [
                { "position": 0, "color": { "r": 1, "g": 1, "b": 1, "a": 1 } },
                { "position": 1, "color": { "r": 0, "g": 0, "b": 0, "a": 1 } }
            ]
        });
        assert_eq!(
            gradient_css(&p, 100.0, 100.0).unwrap(),
            "linear-gradient(90deg, #FFFFFF 0%, #000000 100%)"
        );
    }

    #[test]
    fn stacked_solid_fills() {
        let n = node(
            "RECTANGLE",
            json!({ "fills": [
                { "type": "SOLID", "color": { "r": 1, "g": 1, "b": 1, "a": 1 } },
                { "type": "SOLID", "color": { "r": 0, "g": 0, "b": 0, "a": 1 }, "opacity": 0.5 }
            ]}),
        );
        assert!(node_css(&n, &n.props()).contains(
            "background: linear-gradient(rgba(0, 0, 0, 0.5), rgba(0, 0, 0, 0.5)), #FFFFFF;"
        ));
    }
}
