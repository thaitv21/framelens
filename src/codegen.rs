//! A compact layout tree of a screen or component, for AI agents writing code
//! from a design: only what code needs (structure, auto layout, sizes,
//! colours, text, components), with defaults left out and vector artwork
//! folded into `icon` leaves. Much smaller than the full node properties.

use serde_json::{Map, Value, json};

use crate::{
    css::{self, Rgba, arr, f, is_visible, num, s},
    model::{Document, NodeIdx},
};

/// Children listed by id when the node budget runs out.
const MAX_STUBS: usize = 50;

/// Limits of one tree.
pub struct TreeOpts {
    /// Levels below the root to include.
    pub depth: u32,
    /// Nodes in the whole tree; the rest are counted, not listed.
    pub max_nodes: usize,
    pub include_hidden: bool,
}

/// The tree under `idx`, plus how many nodes did not fit.
pub fn layout_tree(doc: &Document, idx: NodeIdx, opts: &TreeOpts) -> Value {
    let mut budget = opts.max_nodes.max(1);
    let mut omitted = 0usize;
    let tree = node(doc, idx, None, 0, opts, &mut budget, &mut omitted);
    let mut out = json!({ "root": tree });
    if omitted > 0 {
        out["omitted_nodes"] = json!(omitted);
        out["note"] = json!(
            "Some layers were left out. Where a node has `children_omitted`, call get_layout_tree on the ids in its \
             `omitted_children` (node budget reached) or on that node itself (depth reached)."
        );
    }
    out
}

/// Vector kinds that make up icons; LINE is a divider, not an icon.
const PATH_KINDS: [&str; 4] = ["VECTOR", "BOOLEAN_OPERATION", "STAR", "REGULAR_POLYGON"];

fn has_image_fill(doc: &Document, idx: NodeIdx) -> bool {
    arr(&doc.props(idx), "fills").iter().any(|p| {
        matches!(
            p.get("type").and_then(Value::as_str),
            Some("IMAGE" | "VIDEO")
        )
    })
}

/// Small vector artwork, drawn as one icon: a lone vector path, or a group
/// of vector paths (with plain shapes) and no text or images.
fn is_icon(doc: &Document, idx: NodeIdx) -> bool {
    let n = &doc.nodes[idx];
    let small = n
        .bbox
        .is_some_and(|b| b.width() <= 128.0 && b.height() <= 128.0);
    if !small || has_image_fill(doc, idx) {
        return false;
    }
    if PATH_KINDS.contains(&n.kind.as_str()) {
        return true;
    }
    if n.children.is_empty()
        || !matches!(
            n.kind.as_str(),
            "GROUP" | "FRAME" | "INSTANCE" | "COMPONENT"
        )
    {
        return false;
    }
    let mut stack = n.children.clone();
    let mut seen = 0;
    let mut paths = 0;
    while let Some(c) = stack.pop() {
        seen += 1;
        if seen > 200 || has_image_fill(doc, c) {
            return false;
        }
        let k = doc.nodes[c].kind.as_str();
        if PATH_KINDS.contains(&k) {
            paths += 1;
        } else if matches!(k, "RECTANGLE" | "ELLIPSE" | "LINE") {
            // Shapes alone make cards and dividers, not icons.
        } else if matches!(k, "GROUP" | "FRAME") {
            stack.extend(&doc.nodes[c].children);
        } else {
            return false;
        }
    }
    paths > 0
}

/// First visible solid colour of the vectors inside an icon (fill, else stroke).
fn icon_color(doc: &Document, idx: NodeIdx) -> Option<Rgba> {
    let mut stack = vec![idx];
    while let Some(i) = stack.pop() {
        let n = &doc.nodes[i];
        if !n.visible {
            continue;
        }
        if i != idx {
            let props = doc.props(i);
            for key in ["fills", "strokes"] {
                if let Some(c) = arr(&props, key)
                    .iter()
                    .filter(|p| is_visible(p))
                    .rev()
                    .find_map(css::solid_color)
                {
                    return Some(c);
                }
            }
        }
        stack.extend(n.children.iter().rev());
    }
    None
}

fn short_kind(kind: &str) -> &str {
    match kind {
        "FRAME" => "frame",
        "GROUP" => "group",
        "SECTION" => "section",
        "COMPONENT" => "component",
        "COMPONENT_SET" => "component_set",
        "INSTANCE" => "instance",
        "TEXT" => "text",
        "RECTANGLE" => "rect",
        "ELLIPSE" => "ellipse",
        "LINE" => "line",
        "VECTOR" | "STAR" | "REGULAR_POLYGON" | "BOOLEAN_OPERATION" => "vector",
        "CANVAS" => "page",
        other => other,
    }
}

fn r2(v: f64) -> Value {
    json!((v * 100.0).round() / 100.0)
}

fn color_value(c: Rgba) -> Value {
    json!(c.css())
}

/// Visible fills as CSS-ish values: colours, gradients, "image".
fn fills(m: &Map<String, Value>, w: f64, h: f64) -> Option<Value> {
    let out: Vec<Value> = arr(m, "fills")
        .iter()
        .filter(|p| is_visible(p))
        .rev() // topmost first
        .filter_map(|p| {
            if let Some(c) = css::solid_color(p) {
                Some(color_value(c))
            } else if p.get("type").and_then(Value::as_str) == Some("IMAGE") {
                Some(json!("image"))
            } else {
                css::gradient_css(p, w, h).map(Value::from)
            }
        })
        .collect();
    match out.len() {
        0 => None,
        1 => out.into_iter().next(),
        _ => Some(Value::Array(out)),
    }
}

fn node(
    doc: &Document,
    idx: NodeIdx,
    parent: Option<NodeIdx>,
    depth: u32,
    opts: &TreeOpts,
    budget: &mut usize,
    omitted: &mut usize,
) -> Value {
    *budget = budget.saturating_sub(1);
    let n = &doc.nodes[idx];
    let props = doc.props(idx);
    let m = &*props;
    let icon = depth > 0 && is_icon(doc, idx);
    let mut v = Map::new();
    v.insert("id".into(), json!(n.id));
    v.insert("name".into(), json!(n.name));
    v.insert(
        "type".into(),
        json!(if icon { "icon" } else { short_kind(&n.kind) }),
    );
    if !n.visible {
        v.insert("hidden".into(), json!(true));
    }

    let (w, h) = n
        .bbox
        .map_or((0.0, 0.0), |b| (b.width() as f64, b.height() as f64));
    if n.bbox.is_some() {
        v.insert("size".into(), json!([r2(w), r2(h)]));
    }
    // Radians in the REST API; `size` above is the rotated bounding box.
    if let Some(r) = f(m, "rotation")
        .map(f64::to_degrees)
        .filter(|d| num(*d) != "0")
    {
        v.insert("rotation".into(), r2(r));
    }
    // Cell of a child of a grid auto layout.
    if parent.is_some_and(|p| s(&doc.props(p), "layoutMode") == Some("GRID")) {
        let mut cell = Map::new();
        for (k, name) in [
            ("gridRowAnchorIndex", "row"),
            ("gridColumnAnchorIndex", "column"),
            ("gridRowSpan", "row_span"),
            ("gridColumnSpan", "column_span"),
        ] {
            if let Some(x) = f(m, k) {
                cell.insert(name.into(), r2(x));
            }
        }
        if !cell.is_empty() {
            v.insert("grid_cell".into(), Value::Object(cell));
        }
    }
    let parent_auto = parent.is_some_and(|p| doc.nodes[p].auto_layout);
    let absolute = s(m, "layoutPositioning") == Some("ABSOLUTE");
    // In an auto layout parent, position comes from the flow.
    if let (Some(b), Some(p)) = (n.bbox, parent)
        && (!parent_auto || absolute)
        && let Some(pb) = doc.nodes[p].bbox
    {
        v.insert(
            "pos".into(),
            json!([
                r2((b.min.x - pb.min.x) as f64),
                r2((b.min.y - pb.min.y) as f64)
            ]),
        );
    }
    if absolute {
        v.insert("absolute".into(), json!(true));
    }
    let sizing = |k| s(m, k).map(|x| x.to_lowercase());
    if let (Some(sw), Some(sh)) = (
        sizing("layoutSizingHorizontal"),
        sizing("layoutSizingVertical"),
    ) {
        if sw != "fixed" || sh != "fixed" {
            v.insert("sizing".into(), json!([sw, sh]));
        }
    } else if f(m, "layoutGrow") == Some(1.0) {
        v.insert("grow".into(), json!(1));
    }

    if n.auto_layout && !icon {
        let mut l = Map::new();
        let mode = s(m, "layoutMode").unwrap_or("");
        l.insert(
            "dir".into(),
            json!(match mode {
                "HORIZONTAL" => "row",
                "VERTICAL" => "column",
                _ => "grid",
            }),
        );
        let gap_key = if mode == "GRID" {
            "gridColumnGap"
        } else {
            "itemSpacing"
        };
        if s(m, "primaryAxisAlignItems") == Some("SPACE_BETWEEN") {
            l.insert("justify".into(), json!("space-between"));
        } else if let Some(g) = f(m, gap_key).filter(|g| *g != 0.0) {
            l.insert("gap".into(), r2(g));
        }
        let pad = ["paddingTop", "paddingRight", "paddingBottom", "paddingLeft"]
            .map(|k| f(m, k).unwrap_or(0.0));
        if pad.iter().any(|p| *p != 0.0) {
            l.insert(
                "padding".into(),
                json!(pad.map(|p| (p * 100.0).round() / 100.0)),
            );
        }
        match s(m, "primaryAxisAlignItems") {
            Some("CENTER") => {
                l.insert("justify".into(), json!("center"));
            }
            Some("MAX") => {
                l.insert("justify".into(), json!("end"));
            }
            _ => {}
        }
        match s(m, "counterAxisAlignItems") {
            Some("CENTER") => {
                l.insert("align".into(), json!("center"));
            }
            Some("MAX") => {
                l.insert("align".into(), json!("end"));
            }
            Some("BASELINE") => {
                l.insert("align".into(), json!("baseline"));
            }
            _ => {}
        }
        if s(m, "layoutWrap") == Some("WRAP") {
            l.insert("wrap".into(), json!(true));
            if let Some(g) = f(m, "counterAxisSpacing") {
                l.insert("row_gap".into(), r2(g));
            }
        }
        if mode == "GRID" {
            for (k, name) in [
                ("gridColumnCount", "columns"),
                ("gridRowCount", "rows"),
                ("gridRowGap", "row_gap"),
            ] {
                if let Some(x) = f(m, k) {
                    l.insert(name.into(), r2(x));
                }
            }
        }
        v.insert("layout".into(), Value::Object(l));
    }

    if n.kind != "TEXT" {
        if icon && PATH_KINDS.contains(&n.kind.as_str()) {
            // A lone path: its fill is the icon colour.
            if let Some(fill) = fills(m, w, h) {
                v.insert("color".into(), fill);
            }
        } else {
            if let Some(fill) = fills(m, w, h) {
                v.insert("fill".into(), fill);
            }
            if icon && let Some(c) = icon_color(doc, idx) {
                v.insert("color".into(), color_value(c));
            }
        }
    }
    if !icon {
        let strokes: Vec<Rgba> = arr(m, "strokes")
            .iter()
            .filter(|p| is_visible(p))
            .filter_map(css::solid_color)
            .collect();
        if let (Some(c), Some(sw)) = (strokes.last(), f(m, "strokeWeight").filter(|w| *w > 0.0)) {
            let align = s(m, "strokeAlign").unwrap_or("INSIDE").to_lowercase();
            v.insert(
                "stroke".into(),
                json!(format!("{}px {} {}", num(sw), align, c.css())),
            );
            // Borders on some sides only: widths for top, right, bottom, left.
            if let Some(ind) = m.get("individualStrokeWeights").and_then(Value::as_object) {
                let side = |k| f(ind, k).unwrap_or(0.0);
                v.insert(
                    "stroke_widths".into(),
                    json!([side("top"), side("right"), side("bottom"), side("left")]),
                );
            }
        }
        if let Some(r) = m.get("rectangleCornerRadii").and_then(Value::as_array) {
            v.insert("radius".into(), Value::Array(r.clone()));
        } else if let Some(r) = f(m, "cornerRadius").filter(|r| *r > 0.0) {
            v.insert("radius".into(), r2(r));
        }
        let effects: Vec<String> = arr(m, "effects")
            .iter()
            .filter(|e| is_visible(e))
            .filter_map(css::effect_css)
            .map(|(p, val)| format!("{p}: {val}"))
            .collect();
        if !effects.is_empty() {
            v.insert("effects".into(), json!(effects));
        }
    }
    if let Some(o) = f(m, "opacity").filter(|o| *o < 0.999) {
        v.insert("opacity".into(), r2(o));
    }
    if m.get("clipsContent").and_then(Value::as_bool) == Some(true) && !icon {
        v.insert("clip".into(), json!(true));
    }

    if n.kind == "TEXT" {
        let mut t = Map::new();
        if let Some(chars) = s(m, "characters") {
            let shown: String = chars.chars().take(500).collect();
            t.insert("content".into(), json!(shown));
            if chars.chars().count() > 500 {
                t.insert("truncated".into(), json!(true));
            }
        }
        if let Some(st) = m.get("style").and_then(Value::as_object) {
            let mut font = Map::new();
            if let Some(fam) = s(st, "fontFamily") {
                font.insert("family".into(), json!(fam));
            }
            if let Some(sz) = f(st, "fontSize") {
                font.insert("size".into(), r2(sz));
            }
            if let Some(wt) = f(st, "fontWeight") {
                font.insert("weight".into(), r2(wt));
            }
            if s(st, "lineHeightUnit") != Some("INTRINSIC_%")
                && let Some(lh) = f(st, "lineHeightPx")
            {
                font.insert("line_height".into(), r2(lh));
            }
            if let Some(ls) = f(st, "letterSpacing").filter(|l| *l != 0.0) {
                font.insert("letter_spacing".into(), r2(ls));
            }
            if st.get("italic").and_then(Value::as_bool) == Some(true) {
                font.insert("italic".into(), json!(true));
            }
            t.insert("font".into(), Value::Object(font));
            for (k, name) in [
                ("textAlignHorizontal", "align"),
                ("textCase", "case"),
                ("textDecoration", "decoration"),
                ("textAutoResize", "resize"),
            ] {
                if let Some(x) = s(st, k).filter(|x| !matches!(*x, "LEFT" | "ORIGINAL" | "NONE")) {
                    t.insert(name.into(), json!(x.to_lowercase()));
                }
            }
        }
        if let Some(c) = arr(m, "fills")
            .iter()
            .filter(|p| is_visible(p))
            .rev()
            .find_map(css::solid_color)
        {
            t.insert("color".into(), color_value(c));
        }
        if let Some(name) = m
            .get("styles")
            .and_then(|st| st.get("text"))
            .and_then(Value::as_str)
            .and_then(|id| doc.styles.get(id))
        {
            t.insert("style".into(), json!(name));
        }
        if arr(m, "characterStyleOverrides")
            .iter()
            .any(|x| x.as_u64().is_some_and(|x| x != 0))
        {
            t.insert("mixed_styles".into(), json!(true));
        }
        v.insert("text".into(), Value::Object(t));
    }

    if let Some(cid) = s(m, "componentId") {
        let mut c = Map::new();
        if let Some(name) = doc.components.get(cid) {
            c.insert("name".into(), json!(name));
        }
        // Variants are named "State=Hover, Size=L": the set is the component to find.
        if let Some(set) = doc.component_set_name(cid) {
            c.insert("set".into(), json!(set));
        }
        if let Some(props) = m.get("componentProperties").and_then(Value::as_object) {
            let p: Map<String, Value> = props
                .iter()
                .map(|(k, v)| {
                    (
                        k.split('#').next().unwrap_or(k).to_owned(),
                        v.get("value").cloned().unwrap_or(Value::Null),
                    )
                })
                .collect();
            if !p.is_empty() {
                c.insert("props".into(), Value::Object(p));
            }
        }
        if !c.is_empty() {
            v.insert("component".into(), Value::Object(c));
        }
    }
    if icon {
        v.insert("svg".into(), json!(format!("get_node_svg {}", n.id)));
        return Value::Object(v);
    }

    let kids: Vec<NodeIdx> = n
        .children
        .iter()
        .copied()
        .filter(|&c| opts.include_hidden || doc.nodes[c].visible)
        .collect();
    if kids.is_empty() {
        return Value::Object(v);
    }
    if depth >= opts.depth {
        let count = subtree_count(doc, &kids, opts.include_hidden);
        *omitted += count;
        v.insert("children_omitted".into(), json!(count));
        return Value::Object(v);
    }
    let mut children = Vec::new();
    for (i, &c) in kids.iter().enumerate() {
        if *budget == 0 {
            let count = subtree_count(doc, &kids[i..], opts.include_hidden);
            *omitted += count;
            v.insert("children_omitted".into(), json!(count));
            // Ids of the children left out, so they can be asked for next.
            let stubs: Vec<Value> = kids[i..]
                .iter()
                .take(MAX_STUBS)
                .map(|&c| {
                    let k = &doc.nodes[c];
                    json!({ "id": k.id, "name": k.name, "type": short_kind(&k.kind) })
                })
                .collect();
            v.insert("omitted_children".into(), json!(stubs));
            break;
        }
        children.push(node(doc, c, Some(idx), depth + 1, opts, budget, omitted));
    }
    v.insert("children".into(), Value::Array(children));
    Value::Object(v)
}

fn subtree_count(doc: &Document, roots: &[NodeIdx], include_hidden: bool) -> usize {
    let mut stack = roots.to_vec();
    let mut n = 0;
    while let Some(i) = stack.pop() {
        if !include_hidden && !doc.nodes[i].visible {
            continue;
        }
        n += 1;
        stack.extend(&doc.nodes[i].children);
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc() -> Document {
        Document::parse(
            r#"{ "document": { "id": "0:0", "type": "DOCUMENT", "children": [
            { "id": "0:1", "name": "Page", "type": "CANVAS", "children": [
                { "id": "1:1", "name": "Card", "type": "FRAME", "layoutMode": "VERTICAL",
                  "itemSpacing": 8, "paddingTop": 16, "paddingRight": 16, "paddingBottom": 16, "paddingLeft": 16,
                  "counterAxisAlignItems": "CENTER", "cornerRadius": 12,
                  "fills": [{ "type": "SOLID", "color": { "r": 1, "g": 1, "b": 1, "a": 1 } }],
                  "absoluteBoundingBox": { "x": 0, "y": 0, "width": 200, "height": 120 },
                  "children": [
                    { "id": "1:2", "name": "Title", "type": "TEXT", "characters": "Hello",
                      "layoutSizingHorizontal": "FILL", "layoutSizingVertical": "HUG",
                      "style": { "fontFamily": "Inter", "fontSize": 16, "fontWeight": 600, "lineHeightPx": 24,
                                 "textAlignHorizontal": "LEFT" },
                      "fills": [{ "type": "SOLID", "color": { "r": 0, "g": 0, "b": 0, "a": 1 } }],
                      "absoluteBoundingBox": { "x": 16, "y": 16, "width": 168, "height": 24 } },
                    { "id": "1:3", "name": "Icon", "type": "GROUP",
                      "absoluteBoundingBox": { "x": 16, "y": 48, "width": 24, "height": 24 },
                      "children": [
                        { "id": "1:4", "name": "path", "type": "VECTOR",
                          "fills": [{ "type": "SOLID", "color": { "r": 1, "g": 0, "b": 0, "a": 1 } }],
                          "absoluteBoundingBox": { "x": 18, "y": 50, "width": 20, "height": 20 } } ] },
                    { "id": "1:5", "name": "Secret", "type": "RECTANGLE", "visible": false,
                      "absoluteBoundingBox": { "x": 0, "y": 0, "width": 10, "height": 10 } }
                  ] } ] } ] } }"#
                .as_bytes(),
        )
        .unwrap()
    }

    fn opts() -> TreeOpts {
        TreeOpts {
            depth: 6,
            max_nodes: 100,
            include_hidden: false,
        }
    }

    #[test]
    fn compact_tree_for_code() {
        let d = doc();
        let t = layout_tree(&d, d.by_id["1:1"], &opts());
        let root = &t["root"];
        assert_eq!(root["type"], "frame");
        assert_eq!(root["layout"]["dir"], "column");
        assert_eq!(root["layout"]["gap"], 8.0);
        assert_eq!(root["layout"]["padding"], json!([16.0, 16.0, 16.0, 16.0]));
        assert_eq!(root["layout"]["align"], "center");
        assert_eq!(root["radius"], 12.0);
        assert_eq!(root["fill"], "#FFFFFF");
        let kids = root["children"].as_array().unwrap();
        assert_eq!(kids.len(), 2, "hidden layer left out");
        let title = &kids[0];
        assert_eq!(title["text"]["content"], "Hello");
        assert_eq!(title["text"]["font"]["weight"], 600.0);
        assert_eq!(title["text"]["color"], "#000000");
        assert_eq!(title["sizing"], json!(["fill", "hug"]));
        assert!(
            title.get("pos").is_none(),
            "flow position inside auto layout"
        );
        assert!(
            title["text"].get("align").is_none(),
            "default left alignment omitted"
        );
        let icon = &kids[1];
        assert_eq!(icon["type"], "icon");
        assert_eq!(icon["color"], "#FF0000");
        assert!(icon.get("children").is_none());
        assert!(t.get("omitted_nodes").is_none());
    }

    #[test]
    fn icons_need_vector_paths_and_no_images() {
        let d = Document::parse(
            r##"{ "document": { "id": "0:0", "type": "DOCUMENT", "children": [
            { "id": "0:1", "type": "CANVAS", "children": [
              { "id": "1:1", "name": "Screen", "type": "FRAME", "absoluteBoundingBox": { "x": 0, "y": 0, "width": 400, "height": 400 }, "children": [
                { "id": "2:1", "name": "Avatar", "type": "GROUP", "absoluteBoundingBox": { "x": 0, "y": 0, "width": 40, "height": 40 }, "children": [
                  { "id": "2:2", "type": "ELLIPSE", "fills": [{ "type": "IMAGE", "imageRef": "abc" }],
                    "absoluteBoundingBox": { "x": 0, "y": 0, "width": 40, "height": 40 } },
                  { "id": "2:3", "type": "VECTOR", "absoluteBoundingBox": { "x": 30, "y": 30, "width": 8, "height": 8 } } ] },
                { "id": "3:1", "name": "Chip", "type": "FRAME", "absoluteBoundingBox": { "x": 0, "y": 50, "width": 60, "height": 24 }, "children": [
                  { "id": "3:2", "type": "RECTANGLE", "absoluteBoundingBox": { "x": 0, "y": 50, "width": 60, "height": 24 } } ] },
                { "id": "4:1", "name": "Divider", "type": "LINE", "strokeWeight": 1,
                  "strokes": [{ "type": "SOLID", "color": { "r": 0.9, "g": 0.9, "b": 0.9, "a": 1 } }],
                  "absoluteBoundingBox": { "x": 0, "y": 80, "width": 400, "height": 0 } },
                { "id": "5:1", "name": "Row", "type": "FRAME", "strokeWeight": 1, "rotation": 1.5707963,
                  "strokes": [{ "type": "SOLID", "color": { "r": 0, "g": 0, "b": 0, "a": 1 } }],
                  "individualStrokeWeights": { "top": 0, "right": 0, "bottom": 1, "left": 0 },
                  "absoluteBoundingBox": { "x": 0, "y": 90, "width": 400, "height": 40 } }
              ] } ] } ] } }"##
                .as_bytes(),
        )
        .unwrap();
        let t = layout_tree(&d, d.by_id["1:1"], &opts());
        let kids = t["root"]["children"].as_array().unwrap();
        let by_name = |n: &str| kids.iter().find(|k| k["name"] == n).unwrap();
        assert_eq!(
            by_name("Avatar")["type"],
            "group",
            "image inside: not an icon"
        );
        assert_eq!(by_name("Chip")["type"], "frame", "only shapes: not an icon");
        let line = by_name("Divider");
        assert_eq!(line["type"], "line");
        assert!(
            line["stroke"].as_str().unwrap().contains("#E6E6E6"),
            "{line}"
        );
        let row = by_name("Row");
        assert_eq!(row["stroke_widths"], json!([0.0, 0.0, 1.0, 0.0]));
        assert_eq!(row["rotation"], 90.0);
    }

    #[test]
    fn limits_are_reported() {
        let d = doc();
        let t = layout_tree(&d, d.by_id["1:1"], &TreeOpts { depth: 0, ..opts() });
        assert_eq!(t["root"]["children_omitted"], 3);
        assert_eq!(t["omitted_nodes"], 3);
        let t = layout_tree(
            &d,
            d.by_id["1:1"],
            &TreeOpts {
                max_nodes: 2,
                ..opts()
            },
        );
        assert_eq!(t["root"]["children"].as_array().unwrap().len(), 1);
        assert!(t["omitted_nodes"].as_u64().unwrap() >= 1);
        assert_eq!(
            t["root"]["omitted_children"][0]["id"], "1:3",
            "ids of the cut children"
        );
        let t = layout_tree(
            &d,
            d.by_id["1:1"],
            &TreeOpts {
                include_hidden: true,
                ..opts()
            },
        );
        assert_eq!(t["root"]["children"].as_array().unwrap().len(), 3);
    }
}
