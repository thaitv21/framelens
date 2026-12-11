//! Padding and gap areas of an auto layout frame, for the canvas overlay.

use egui::{Rect, pos2};
use serde_json::Value;

use crate::{
    css::{f, s},
    model::{Document, NodeIdx},
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub rect: Rect,
    pub value: f32,
}

#[derive(Debug, Default, PartialEq)]
pub struct Spacing {
    pub paddings: Vec<Area>,
    pub gaps: Vec<Area>,
}

pub fn is_auto_layout(doc: &Document, idx: NodeIdx) -> bool {
    matches!(
        s(&doc.nodes[idx].raw, "layoutMode"),
        Some("HORIZONTAL" | "VERTICAL" | "GRID")
    )
}

/// Padding bands and the measured gaps between in-flow children of an auto
/// layout frame (canvas coordinates). `None` if the node has no auto layout.
pub fn spacing(doc: &Document, idx: NodeIdx) -> Option<Spacing> {
    let n = &doc.nodes[idx];
    let m = &n.raw;
    let mode = s(m, "layoutMode").filter(|_| is_auto_layout(doc, idx))?;
    let b = n.bbox?;
    let pad = |k| f(m, k).unwrap_or(0.0) as f32;
    let (pt, pr, pb, pl) = (
        pad("paddingTop"),
        pad("paddingRight"),
        pad("paddingBottom"),
        pad("paddingLeft"),
    );

    let mut out = Spacing::default();
    let mut push_pad = |rect: Rect, value: f32| {
        if value > 0.0 && rect.width() > 0.0 && rect.height() > 0.0 {
            out.paddings.push(Area { rect, value });
        }
    };
    push_pad(Rect::from_min_max(b.min, pos2(b.right(), b.top() + pt)), pt);
    push_pad(
        Rect::from_min_max(pos2(b.left(), b.bottom() - pb), b.max),
        pb,
    );
    push_pad(
        Rect::from_min_max(
            pos2(b.left(), b.top() + pt),
            pos2(b.left() + pl, b.bottom() - pb),
        ),
        pl,
    );
    push_pad(
        Rect::from_min_max(
            pos2(b.right() - pr, b.top() + pt),
            pos2(b.right(), b.bottom() - pb),
        ),
        pr,
    );

    if mode == "GRID" {
        return Some(out);
    }
    let horizontal = mode == "HORIZONTAL";
    let wrap = s(m, "layoutWrap") == Some("WRAP");
    let content = Rect::from_min_max(
        pos2(b.left() + pl, b.top() + pt),
        pos2(b.right() - pr, b.bottom() - pb),
    );

    let mut flow: Vec<Rect> = n
        .children
        .iter()
        .map(|&c| &doc.nodes[c])
        .filter(|c| {
            c.visible && c.raw.get("layoutPositioning").and_then(Value::as_str) != Some("ABSOLUTE")
        })
        .filter_map(|c| c.bbox)
        .collect();
    if !wrap {
        // Children order is the flow order, but sort defensively (e.g. reversed stacks).
        flow.sort_by(|a, b| {
            let (x, y) = if horizontal {
                (a.left(), b.left())
            } else {
                (a.top(), b.top())
            };
            x.total_cmp(&y)
        });
    }

    for pair in flow.windows(2) {
        let (a, c) = (pair[0], pair[1]);
        let rect = if horizontal {
            if c.left() <= a.right()
                || (wrap && !overlaps(a.top(), a.bottom(), c.top(), c.bottom()))
            {
                continue;
            }
            let (top, bottom) = if wrap {
                (a.top().min(c.top()), a.bottom().max(c.bottom()))
            } else {
                (content.top(), content.bottom())
            };
            Rect::from_min_max(pos2(a.right(), top), pos2(c.left(), bottom))
        } else {
            if c.top() <= a.bottom()
                || (wrap && !overlaps(a.left(), a.right(), c.left(), c.right()))
            {
                continue;
            }
            let (left, right) = if wrap {
                (a.left().min(c.left()), a.right().max(c.right()))
            } else {
                (content.left(), content.right())
            };
            Rect::from_min_max(pos2(left, a.bottom()), pos2(right, c.top()))
        };
        let value = if horizontal {
            rect.width()
        } else {
            rect.height()
        };
        if value > 0.01 && rect.width() > 0.0 && rect.height() > 0.0 {
            out.gaps.push(Area { rect, value });
        }
    }
    Some(out)
}

fn overlaps(a0: f32, a1: f32, b0: f32, b1: f32) -> bool {
    a0.max(b0) < a1.min(b1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bbox(x: f32, y: f32, w: f32, h: f32) -> Value {
        json!({ "x": x, "y": y, "width": w, "height": h })
    }

    fn doc(frame: Value) -> Document {
        Document::from_value(json!({
            "name": "t",
            "document": { "id": "0:0", "type": "DOCUMENT", "children": [
                { "id": "0:1", "type": "CANVAS", "children": [frame] }
            ]}
        }))
        .unwrap()
    }

    #[test]
    fn vertical_stack_paddings_and_gaps() {
        let d = doc(json!({
            "id": "1:1", "type": "FRAME", "absoluteBoundingBox": bbox(0.0, 0.0, 200.0, 200.0),
            "layoutMode": "VERTICAL", "itemSpacing": 10,
            "paddingTop": 20, "paddingRight": 16, "paddingBottom": 0, "paddingLeft": 16,
            "children": [
                { "id": "1:2", "type": "RECTANGLE", "absoluteBoundingBox": bbox(16.0, 20.0, 168.0, 40.0) },
                { "id": "1:3", "type": "RECTANGLE", "absoluteBoundingBox": bbox(16.0, 70.0, 168.0, 40.0) },
                { "id": "1:4", "type": "RECTANGLE", "visible": false, "absoluteBoundingBox": bbox(16.0, 110.0, 168.0, 5.0) },
                { "id": "1:5", "type": "RECTANGLE", "layoutPositioning": "ABSOLUTE", "absoluteBoundingBox": bbox(0.0, 0.0, 10.0, 10.0) },
                { "id": "1:6", "type": "RECTANGLE", "absoluteBoundingBox": bbox(16.0, 120.0, 168.0, 40.0) }
            ]
        }));
        let sp = spacing(&d, d.by_id["1:1"]).unwrap();
        let pads: Vec<f32> = sp.paddings.iter().map(|a| a.value).collect();
        assert_eq!(pads, vec![20.0, 16.0, 16.0]); // top, left, right (bottom is 0)
        assert_eq!(
            sp.paddings[0].rect,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(200.0, 20.0))
        );
        let gaps: Vec<f32> = sp.gaps.iter().map(|a| a.value).collect();
        assert_eq!(gaps, vec![10.0, 10.0]);
        // Gaps span the content box across the stack.
        assert_eq!(
            sp.gaps[0].rect,
            Rect::from_min_max(pos2(16.0, 60.0), pos2(184.0, 70.0))
        );
    }

    #[test]
    fn horizontal_space_between_reports_measured_gap() {
        let d = doc(json!({
            "id": "1:1", "type": "FRAME", "absoluteBoundingBox": bbox(0.0, 0.0, 300.0, 40.0),
            "layoutMode": "HORIZONTAL", "primaryAxisAlignItems": "SPACE_BETWEEN",
            "children": [
                { "id": "1:3", "type": "TEXT", "absoluteBoundingBox": bbox(250.0, 10.0, 50.0, 20.0) },
                { "id": "1:2", "type": "TEXT", "absoluteBoundingBox": bbox(0.0, 10.0, 50.0, 20.0) }
            ]
        }));
        let sp = spacing(&d, d.by_id["1:1"]).unwrap();
        assert!(sp.paddings.is_empty());
        assert_eq!(sp.gaps.len(), 1);
        assert_eq!(sp.gaps[0].value, 200.0);
        assert_eq!(
            sp.gaps[0].rect,
            Rect::from_min_max(pos2(50.0, 0.0), pos2(250.0, 40.0))
        );
    }

    #[test]
    fn wrap_skips_line_breaks() {
        let d = doc(json!({
            "id": "1:1", "type": "FRAME", "absoluteBoundingBox": bbox(0.0, 0.0, 100.0, 100.0),
            "layoutMode": "HORIZONTAL", "layoutWrap": "WRAP",
            "children": [
                { "id": "1:2", "type": "RECTANGLE", "absoluteBoundingBox": bbox(0.0, 0.0, 40.0, 40.0) },
                { "id": "1:3", "type": "RECTANGLE", "absoluteBoundingBox": bbox(50.0, 0.0, 40.0, 40.0) },
                { "id": "1:4", "type": "RECTANGLE", "absoluteBoundingBox": bbox(0.0, 50.0, 40.0, 40.0) }
            ]
        }));
        let sp = spacing(&d, d.by_id["1:1"]).unwrap();
        assert_eq!(sp.gaps.len(), 1);
        assert_eq!(sp.gaps[0].value, 10.0);
    }

    #[test]
    fn plain_frame_has_no_spacing() {
        let d = doc(
            json!({ "id": "1:1", "type": "FRAME", "absoluteBoundingBox": bbox(0.0, 0.0, 10.0, 10.0) }),
        );
        assert!(spacing(&d, d.by_id["1:1"]).is_none());
    }
}
