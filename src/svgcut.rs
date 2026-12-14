//! One layer's SVG out of its frame's cached SVG, without an API call.
//!
//! Frames rendered with `svg_include_node_id` mark each element with
//! `data-node-id`: the layer's element is taken out exactly, with the
//! `<defs>` it uses (gradients, clip paths) and its wrapping groups. Older
//! renders have no ids: the frame SVG is cropped to the layer's bounds, which
//! also keeps anything drawn behind it.

use anyhow::{Context, Result, bail};
use egui::Rect;

use crate::css::num;

pub struct Cut {
    pub svg: String,
    /// Only the layer itself (not a crop of the frame).
    pub exact: bool,
}

/// `node` and `frame` in canvas coordinates; the frame SVG spans `frame`.
pub fn cut(frame_svg: &str, frame: Rect, node: Rect, node_id: &str) -> Result<Cut> {
    let doc = roxmltree::Document::parse_with_options(
        frame_svg,
        roxmltree::ParsingOptions {
            allow_dtd: false,
            ..Default::default()
        },
    )
    .context("cached SVG is not valid XML")?;
    let root = doc.root_element();
    if root.tag_name().name() != "svg" {
        bail!("cached file is not an SVG");
    }
    let (vb_x, vb_y, vb_w, vb_h) = view_box(root).context("SVG has no size")?;
    let (fw, fh) = (
        frame.width().max(f32::EPSILON) as f64,
        frame.height().max(f32::EPSILON) as f64,
    );
    let (sx, sy) = (vb_w / fw, vb_h / fh);
    let x = vb_x + (node.min.x - frame.min.x) as f64 * sx;
    let y = vb_y + (node.min.y - frame.min.y) as f64 * sy;
    let (w, h) = (node.width() as f64, node.height() as f64);
    let open = root_tag(frame_svg, root, x, y, w * sx, h * sy, w, h);

    // Ids may come as `12:34` (API) or `12-34` (URLs).
    let wanted = node_id.replace(':', "-");
    let target = doc.descendants().find(|n| {
        n.is_element()
            && n.attribute("data-node-id")
                .is_some_and(|v| v.replace(':', "-") == wanted)
            // A copy inside a mask, clip path or pattern draws nothing alone.
            && !n.ancestors().skip(1).any(|a| {
                matches!(
                    a.tag_name().name(),
                    "defs" | "mask" | "clipPath" | "pattern" | "symbol" | "marker"
                )
            })
    });
    if let Some(el) = target.filter(|el| *el != root) {
        let body = &frame_svg[el.range()];
        // Only the parents' transforms place the layer; their opacity,
        // filters, masks and clips belong to the parents, not to it.
        let mut text = String::from(body);
        for a in el
            .ancestors()
            .skip(1)
            .filter(|a| a.is_element() && *a != root)
        {
            if let Some(t) = a.attribute("transform") {
                text = format!("<g transform=\"{}\">{text}</g>", xml_escape_attr(t));
            }
        }
        let defs = referenced_defs(frame_svg, &doc, &text);
        let mut svg = open;
        if !defs.is_empty() {
            svg += "<defs>";
            svg += &defs;
            svg += "</defs>";
        }
        svg += &text;
        svg += "</svg>";
        return Ok(Cut { svg, exact: true });
    }

    // Crop: the frame's elements that overlap the layer (and the defs they
    // use), seen through the layer's bounds. Elsewhere-only artwork, such as
    // big embedded images, is left out.
    if let Some(fragment) = overlapping_children(
        frame_svg,
        root,
        (vb_x, vb_y, vb_w, vb_h),
        (x, y, w * sx, h * sy),
    ) {
        let defs = referenced_defs(frame_svg, &doc, &fragment);
        let mut svg = open;
        if !defs.is_empty() {
            svg += "<defs>";
            svg += &defs;
            svg += "</defs>";
        }
        svg += &fragment;
        svg += "</svg>";
        return Ok(Cut { svg, exact: false });
    }
    let inner_start = start_tag(frame_svg, root).len() + root.range().start;
    let inner_end = frame_svg[..root.range().end]
        .rfind("</")
        .filter(|&e| e >= inner_start)
        .unwrap_or(inner_start);
    let svg = format!("{open}{}</svg>", &frame_svg[inner_start..inner_end]);
    Ok(Cut { svg, exact: false })
}

fn is_drawable(n: &roxmltree::Node) -> bool {
    n.is_element()
        && !matches!(
            n.tag_name().name(),
            "defs"
                | "style"
                | "title"
                | "desc"
                | "metadata"
                | "clipPath"
                | "mask"
                | "linearGradient"
                | "radialGradient"
                | "pattern"
                | "filter"
                | "symbol"
                | "marker"
        )
}

/// Groups are descended into; everything else is a leaf.
fn is_container(n: &roxmltree::Node) -> bool {
    matches!(n.tag_name().name(), "g" | "a" | "switch")
}

/// The frame's drawable elements whose drawn bounds overlap `crop` (view box
/// units), keeping the groups around them. Bounds come from resvg after
/// tagging each element with an id. `None` when the SVG cannot be laid out.
fn overlapping_children(
    src: &str,
    root: roxmltree::Node,
    (vb_x, vb_y, vb_w, vb_h): (f64, f64, f64, f64),
    (cx, cy, cw, ch): (f64, f64, f64, f64),
) -> Option<String> {
    // Every drawable element outside <defs>, in document order.
    let mut elements = Vec::new();
    let mut stack: Vec<roxmltree::Node> = root.children().filter(is_drawable).collect();
    stack.reverse();
    while let Some(n) = stack.pop() {
        elements.push(n);
        if is_container(&n) {
            let mut kids: Vec<_> = n.children().filter(is_drawable).collect();
            kids.reverse();
            stack.extend(kids);
        }
        if elements.len() > 50_000 {
            return None;
        }
    }
    elements.sort_by_key(|n| n.range().start);
    // Tag elements that have no id, so resvg reports their bounds by id.
    let mut tagged = String::with_capacity(src.len() + elements.len() * 24);
    let mut ids = std::collections::HashMap::new();
    let mut last = 0;
    for (i, e) in elements.iter().enumerate() {
        let id = match e.attribute("id") {
            Some(id) => id.to_owned(),
            None => {
                let at = e.range().start + 1 + qualified_name(src, *e).len();
                tagged.push_str(&src[last..at]);
                let id = format!("__framelens_cut_{i}");
                tagged.push_str(&format!(" id=\"{id}\""));
                last = at;
                id
            }
        };
        ids.insert(e.range().start, id);
    }
    tagged.push_str(&src[last..]);
    let tree = resvg::usvg::Tree::from_data(
        tagged.as_bytes(),
        &resvg::usvg::Options::default(),
        &resvg::usvg::Resolvers::default(),
    )
    .ok()?;
    // Bounds are in the tree's pixel space; the crop is in view box units.
    let (tx, ty) = (
        tree.size().width() as f64 / vb_w,
        tree.size().height() as f64 / vb_h,
    );
    let left = (cx - vb_x) * tx;
    let top = (cy - vb_y) * ty;
    let crop = (left, top, left + cw * tx, top + ch * ty);
    let mut bounds = std::collections::HashMap::new();
    let mut walk: Vec<&resvg::usvg::Node> = tree.root().children().iter().collect();
    while let Some(n) = walk.pop() {
        if !n.id().is_empty()
            && let Some(b) = n.abs_stroke_bounding_box()
        {
            bounds.entry(n.id().to_owned()).or_insert(b);
        }
        if let resvg::usvg::Node::Group(g) = n {
            walk.extend(g.children());
        }
    }
    let overlaps = |id: &str| {
        bounds.get(id).is_some_and(|b| {
            (b.right() as f64) >= crop.0
                && (b.left() as f64) <= crop.2
                && (b.bottom() as f64) >= crop.1
                && (b.top() as f64) <= crop.3
        })
    };
    fn emit(
        src: &str,
        node: roxmltree::Node,
        ids: &std::collections::HashMap<usize, String>,
        overlaps: &dyn Fn(&str) -> bool,
        out: &mut String,
    ) {
        for child in node.children().filter(is_drawable) {
            if is_container(&child) {
                // Kept when anything inside is (resvg may fold a group away).
                let mut inner = String::new();
                emit(src, child, ids, overlaps, &mut inner);
                if !inner.is_empty() {
                    out.push_str(start_tag(src, child));
                    out.push_str(&inner);
                    out.push_str(&format!("</{}>", qualified_name(src, child)));
                }
            } else if ids.get(&child.range().start).is_some_and(|id| overlaps(id)) {
                out.push_str(&src[child.range()]);
            }
        }
    }
    let mut out = String::new();
    emit(src, root, &ids, &overlaps, &mut out);
    Some(out)
}

fn view_box(root: roxmltree::Node) -> Option<(f64, f64, f64, f64)> {
    if let Some(vb) = root.attribute("viewBox") {
        let v: Vec<f64> = vb
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse().ok())
            .collect();
        if let [x, y, w, h] = v[..]
            && w > 0.0
            && h > 0.0
        {
            return Some((x, y, w, h));
        }
    }
    let dim = |k| {
        root.attribute(k)
            .and_then(|v| v.trim_end_matches("px").parse::<f64>().ok())
    };
    Some((0.0, 0.0, dim("width")?, dim("height")?))
}

/// The element's start tag exactly as written (`<g clip-path="…">`).
fn start_tag<'a>(src: &'a str, node: roxmltree::Node) -> &'a str {
    let s = node.range().start;
    let bytes = src.as_bytes();
    let mut quote = None;
    let mut i = s;
    while i < node.range().end {
        let c = bytes[i];
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'>' => {
                // `<path …/>` is self-closing: as a wrapper it never occurs.
                return &src[s..=i];
            }
            None => {}
        }
        i += 1;
    }
    &src[s..node.range().end]
}

/// `svg:g` or `g`, as written in the source.
fn qualified_name<'a>(src: &'a str, node: roxmltree::Node) -> &'a str {
    let tag = &src[node.range().start + 1..];
    let end = tag
        .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
        .unwrap_or(tag.len());
    &tag[..end]
}

/// `<svg …>` with the layer's view box and size, other attributes kept.
#[allow(clippy::too_many_arguments)]
fn root_tag(
    src: &str,
    root: roxmltree::Node,
    x: f64,
    y: f64,
    vw: f64,
    vh: f64,
    w: f64,
    h: f64,
) -> String {
    let tag = start_tag(src, root);
    let mut out = format!(
        "<svg width=\"{}\" height=\"{}\" viewBox=\"{} {} {} {}\"",
        num(w),
        num(h),
        num(x),
        num(y),
        num(vw),
        num(vh)
    );
    for (name, value) in attributes(tag) {
        if !matches!(name, "width" | "height" | "viewBox") {
            out += &format!(" {name}={value}");
        }
    }
    out += ">";
    out
}

/// (name, quoted value) pairs of a start tag.
fn attributes(tag: &str) -> Vec<(&str, &str)> {
    let b = tag.as_bytes();
    let mut i = tag.find(|c: char| c.is_whitespace()).unwrap_or(tag.len());
    let mut out = Vec::new();
    while i < b.len() {
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < b.len() && !matches!(b[i], b'=' | b'>' | b'/') && !(b[i] as char).is_whitespace()
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'=' {
            break;
        }
        i += 1;
        while i < b.len() && (b[i] as char).is_whitespace() {
            i += 1;
        }
        if i >= b.len() || !matches!(b[i], b'"' | b'\'') {
            break;
        }
        let q = b[i];
        let value_start = i;
        i += 1;
        while i < b.len() && b[i] != q {
            i += 1;
        }
        let value_end = (i + 1).min(b.len());
        out.push((name, &tag[value_start..value_end]));
        i = value_end;
    }
    out
}

/// Ids an SVG fragment refers to: `url(#id)` and `href="#id"`.
fn references(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(p) = rest.find('#') {
        let before = &rest[..p];
        let after = &rest[p + 1..];
        let is_ref =
            before.ends_with("url(") || before.ends_with("href=\"") || before.ends_with("href='");
        if is_ref {
            let end = after.find([')', '"', '\'']).unwrap_or(after.len());
            let id = &after[..end];
            if !id.is_empty() && !out.contains(&id) {
                out.push(id);
            }
        }
        rest = after;
    }
    out
}

/// Source text of every element the fragment needs from elsewhere in the
/// document (transitively), in document order.
fn referenced_defs(src: &str, doc: &roxmltree::Document, fragment: &str) -> String {
    let by_id: std::collections::HashMap<&str, roxmltree::Node> = doc
        .descendants()
        .filter(|n| n.is_element())
        .filter_map(|n| Some((n.attribute("id")?, n)))
        .collect();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut queue: Vec<String> = Vec::new();
    for r in references(fragment) {
        if seen.insert(r.to_owned()) {
            queue.push(r.to_owned());
        }
    }
    let mut found: Vec<roxmltree::Node> = Vec::new();
    while let Some(id) = queue.pop() {
        let Some(&el) = by_id.get(id.as_str()) else {
            continue;
        };
        found.push(el);
        for r in references(&src[el.range()]) {
            if seen.insert(r.to_owned()) {
                queue.push(r.to_owned());
            }
        }
    }
    found.sort_by_key(|n| n.range().start);
    found.dedup();
    // Drop elements nested inside another found one (already included).
    let mut out = String::new();
    let mut last_end = 0;
    for el in found {
        if el.range().start < last_end {
            continue;
        }
        out += &src[el.range()];
        last_end = el.range().end;
    }
    out
}

/// Escapes a value read back from the XML parser for an attribute.
fn xml_escape_attr(v: &str) -> String {
    v.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};
    use resvg::usvg;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(x, y), vec2(w, h))
    }

    fn parses(svg: &str) -> usvg::Tree {
        usvg::Tree::from_data(
            svg.as_bytes(),
            &usvg::Options::default(),
            &usvg::Resolvers::default(),
        )
        .unwrap_or_else(|e| panic!("invalid SVG ({e}):\n{svg}"))
    }

    #[test]
    fn crops_frames_without_ids() {
        let frame = r##"<svg width="100" height="100" viewBox="0 0 100 100" fill="none" xmlns="http://www.w3.org/2000/svg">
<rect x="10" y="20" width="20" height="30" fill="#FF0000"/></svg>"##;
        let c = cut(
            frame,
            rect(1000.0, 500.0, 100.0, 100.0),
            rect(1010.0, 520.0, 20.0, 30.0),
            "1:2",
        )
        .unwrap();
        assert!(!c.exact);
        assert!(c.svg.starts_with(r#"<svg width="20" height="30" viewBox="10 20 20 30" fill="none" xmlns="http://www.w3.org/2000/svg">"#), "{}", c.svg);
        assert!(c.svg.contains("#FF0000") && c.svg.ends_with("</svg>"));
        let t = parses(&c.svg);
        assert_eq!((t.size().width(), t.size().height()), (20.0, 30.0));
    }

    #[test]
    fn crop_keeps_only_overlapping_elements_and_their_defs() {
        let frame = r##"<svg width="200" height="100" viewBox="0 0 200 100" fill="none" xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink">
<rect x="0" y="0" width="200" height="100" fill="#111"/>
<path d="M10 10H30V30H10Z" fill="url(#g1)"/>
<rect x="150" y="50" width="40" height="40" fill="url(#pattern0)"/>
<defs>
  <linearGradient id="g1"><stop stop-color="#F00"/><stop offset="1" stop-color="#00F"/></linearGradient>
  <pattern id="pattern0" patternContentUnits="objectBoundingBox" width="1" height="1"><use xlink:href="#image0" transform="scale(0.01)"/></pattern>
  <image id="image0" width="100" height="100" xlink:href="data:image/png;base64,HUGE"/>
</defs></svg>"##;
        let c = cut(
            frame,
            rect(0.0, 0.0, 200.0, 100.0),
            rect(10.0, 10.0, 20.0, 20.0),
            "1:9",
        )
        .unwrap();
        assert!(!c.exact);
        assert!(
            c.svg.contains("M10 10H30V30H10Z") && c.svg.contains("id=\"g1\""),
            "{}",
            c.svg
        );
        assert!(
            c.svg.contains("#111"),
            "background behind the layer is kept"
        );
        assert!(
            !c.svg.contains("HUGE") && !c.svg.contains("pattern0"),
            "{}",
            c.svg
        );
        assert!(
            !c.svg.contains("__framelens_cut"),
            "temporary ids do not leak"
        );
        parses(&c.svg);
    }

    #[test]
    fn extracts_marked_layer_with_its_defs_and_groups() {
        let frame = r##"<svg width="200" height="100" viewBox="0 0 200 100" fill="none" xmlns="http://www.w3.org/2000/svg">
<g opacity="0.5" transform="translate(0 0)">
  <g data-node-id="1:2" clip-path="url(#clip0)"><path d="M10 10H40V40H10Z" fill="url(#paint0)"/></g>
</g>
<rect data-node-id="1:3" x="100" y="0" width="50" height="50" fill="#00FF00"/>
<defs>
  <clipPath id="clip0"><rect x="10" y="10" width="30" height="30"/></clipPath>
  <linearGradient id="paint0" x1="0" y1="0" x2="1" y2="1" gradientUnits="objectBoundingBox">
    <stop stop-color="#000"/><stop offset="1" stop-color="#FFF"/></linearGradient>
  <linearGradient id="unused"><stop/></linearGradient>
</defs></svg>"##;
        let c = cut(
            frame,
            rect(0.0, 0.0, 200.0, 100.0),
            rect(10.0, 10.0, 30.0, 30.0),
            "1:2",
        )
        .unwrap();
        assert!(c.exact);
        let s = &c.svg;
        assert!(s.contains(r#"viewBox="10 10 30 30""#), "{s}");
        assert!(s.contains("id=\"clip0\"") && s.contains("id=\"paint0\""));
        assert!(!s.contains("unused") && !s.contains("#00FF00"), "{s}");
        assert!(
            !s.contains("opacity"),
            "parent opacity is not the layer's: {s}"
        );
        assert!(
            s.contains(r#"<g transform="translate(0 0)">"#),
            "parent transform kept: {s}"
        );
        parses(s);
        // Dashed ids (as in URLs) work too.
        assert!(
            cut(
                frame,
                rect(0.0, 0.0, 200.0, 100.0),
                rect(100.0, 0.0, 50.0, 50.0),
                "1-3"
            )
            .unwrap()
            .exact
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(
            references(r##"<g clip-path="url(#a)"><use href="#b"/><x fill="#FFF"/></g>"##),
            ["a", "b"]
        );
        assert_eq!(
            attributes(r#"<svg width="1" fill='none' xmlns="x">"#),
            [("width", "\"1\""), ("fill", "'none'"), ("xmlns", "\"x\"")]
        );
        assert!(
            cut(
                "not xml",
                rect(0.0, 0.0, 1.0, 1.0),
                rect(0.0, 0.0, 1.0, 1.0),
                "1:1"
            )
            .is_err()
        );
        // External entities are not expanded.
        let xxe = r#"<!DOCTYPE svg [<!ENTITY x SYSTEM "file:///etc/passwd">]><svg width="1" height="1">&x;</svg>"#;
        assert!(
            cut(
                xxe,
                rect(0.0, 0.0, 1.0, 1.0),
                rect(0.0, 0.0, 1.0, 1.0),
                "1:1"
            )
            .is_err()
        );
    }
}
