//! Redline distances between the selected node and the hovered node.

use egui::{Pos2, Rect, pos2};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measure {
    pub from: Pos2,
    pub to: Pos2,
    pub value: f32,
}

/// Distances from `selected` to `hovered`, in canvas coordinates.
///
/// - One inside the other: padding on all four sides.
/// - Apart: horizontal and/or vertical gap.
/// - Partially overlapping: nothing.
pub fn measure(selected: Rect, hovered: Rect) -> Vec<Measure> {
    let (inner, outer) = if hovered.contains_rect(selected) {
        (selected, hovered)
    } else if selected.contains_rect(hovered) {
        (hovered, selected)
    } else {
        return gaps(selected, hovered);
    };

    let c = inner.center();
    [
        (pos2(outer.left(), c.y), pos2(inner.left(), c.y)),
        (pos2(inner.right(), c.y), pos2(outer.right(), c.y)),
        (pos2(c.x, outer.top()), pos2(c.x, inner.top())),
        (pos2(c.x, inner.bottom()), pos2(c.x, outer.bottom())),
    ]
    .into_iter()
    .filter_map(line)
    .collect()
}

fn gaps(a: Rect, b: Rect) -> Vec<Measure> {
    let mut out = Vec::new();
    let y = overlap_mid(a.top(), a.bottom(), b.top(), b.bottom()).unwrap_or(a.center().y);
    if a.right() <= b.left() {
        out.extend(line((pos2(a.right(), y), pos2(b.left(), y))));
    } else if b.right() <= a.left() {
        out.extend(line((pos2(b.right(), y), pos2(a.left(), y))));
    }
    let x = overlap_mid(a.left(), a.right(), b.left(), b.right()).unwrap_or(a.center().x);
    if a.bottom() <= b.top() {
        out.extend(line((pos2(x, a.bottom()), pos2(x, b.top()))));
    } else if b.bottom() <= a.top() {
        out.extend(line((pos2(x, b.bottom()), pos2(x, a.top()))));
    }
    out
}

fn overlap_mid(a0: f32, a1: f32, b0: f32, b1: f32) -> Option<f32> {
    let (lo, hi) = (a0.max(b0), a1.min(b1));
    (lo <= hi).then_some((lo + hi) / 2.0)
}

fn line((from, to): (Pos2, Pos2)) -> Option<Measure> {
    let value = from.distance(to);
    (value > 0.01).then_some(Measure { from, to, value })
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(x, y), vec2(w, h))
    }

    #[test]
    fn padding_inside_parent() {
        let m = measure(r(10.0, 20.0, 30.0, 40.0), r(0.0, 0.0, 100.0, 100.0));
        let v: Vec<f32> = m.iter().map(|m| m.value).collect();
        assert_eq!(v, vec![10.0, 60.0, 20.0, 40.0]);
    }

    #[test]
    fn same_result_when_hovering_child() {
        let a = measure(r(0.0, 0.0, 100.0, 100.0), r(10.0, 20.0, 30.0, 40.0));
        assert_eq!(a.len(), 4);
    }

    #[test]
    fn horizontal_gap() {
        let m = measure(r(0.0, 0.0, 10.0, 10.0), r(25.0, 5.0, 10.0, 10.0));
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].value, 15.0);
        assert_eq!(m[0].from, pos2(10.0, 7.5));
    }

    #[test]
    fn diagonal_gap_has_both_axes() {
        let m = measure(r(0.0, 0.0, 10.0, 10.0), r(20.0, 30.0, 10.0, 10.0));
        let v: Vec<f32> = m.iter().map(|m| m.value).collect();
        assert_eq!(v, vec![10.0, 20.0]);
    }

    #[test]
    fn partial_overlap_is_empty() {
        assert!(measure(r(0.0, 0.0, 10.0, 10.0), r(5.0, 5.0, 10.0, 10.0)).is_empty());
    }
}
