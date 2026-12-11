//! In-memory document: the Figma file JSON flattened into an arena of nodes.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use egui::{Pos2, Rect, pos2, vec2};
use serde::Deserialize;
use serde_json::{Map, Value};

pub type NodeIdx = usize;

pub struct Node {
    pub id: String,
    pub name: String,
    /// Figma node type, e.g. `FRAME`, `TEXT`, `INSTANCE`.
    pub kind: String,
    pub visible: bool,
    /// `absoluteBoundingBox` in canvas coordinates.
    pub bbox: Option<Rect>,
    pub parent: Option<NodeIdx>,
    pub children: Vec<NodeIdx>,
    /// Every property of the node except `children`.
    pub raw: Map<String, Value>,
}

pub struct Document {
    pub name: String,
    pub version: String,
    pub last_modified: String,
    pub nodes: Vec<Node>,
    pub by_id: HashMap<String, NodeIdx>,
    /// `CANVAS` nodes, in file order.
    pub pages: Vec<NodeIdx>,
    /// Style id -> style name.
    pub styles: HashMap<String, String>,
    /// Component id -> component name.
    pub components: HashMap<String, String>,
}

impl Document {
    /// Parses the body of `GET /v1/files/:key`.
    ///
    /// Deeply nested files exceed serde_json's default recursion limit, so it is
    /// disabled; callers parse on a thread with a large stack.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut de = serde_json::Deserializer::from_slice(bytes);
        de.disable_recursion_limit();
        let value = Value::deserialize(&mut de).context("invalid JSON in Figma file")?;
        de.end().context("trailing data after Figma file JSON")?;
        Self::from_value(value)
    }

    pub fn from_value(value: Value) -> Result<Self> {
        let Value::Object(mut top) = value else {
            bail!("unexpected Figma file response (not an object)");
        };
        let document = top
            .remove("document")
            .context("Figma file response has no `document`")?;

        let mut doc = Document {
            name: str_of(&top, "name"),
            version: str_of(&top, "version"),
            last_modified: str_of(&top, "lastModified"),
            nodes: Vec::new(),
            by_id: HashMap::new(),
            pages: Vec::new(),
            styles: name_map(top.get("styles")),
            components: name_map(top.get("components")),
        };
        let root = doc.push(document, None);
        doc.pages = doc.nodes[root]
            .children
            .iter()
            .copied()
            .filter(|&i| doc.nodes[i].kind == "CANVAS")
            .collect();
        if doc.pages.is_empty() {
            bail!("Figma file has no pages");
        }
        Ok(doc)
    }

    fn push(&mut self, value: Value, parent: Option<NodeIdx>) -> NodeIdx {
        let mut raw = match value {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let children = match raw.remove("children") {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        };
        let idx = self.nodes.len();
        let node = Node {
            id: str_of(&raw, "id"),
            name: str_of(&raw, "name"),
            kind: str_of(&raw, "type"),
            visible: raw.get("visible").and_then(Value::as_bool).unwrap_or(true),
            bbox: raw.get("absoluteBoundingBox").and_then(parse_rect),
            parent,
            children: Vec::with_capacity(children.len()),
            raw,
        };
        self.by_id.insert(node.id.clone(), idx);
        self.nodes.push(node);
        for child in children {
            let c = self.push(child, Some(idx));
            self.nodes[idx].children.push(c);
        }
        idx
    }

    /// The page (`CANVAS`) that contains `idx`.
    pub fn page_of(&self, mut idx: NodeIdx) -> Option<NodeIdx> {
        loop {
            if self.nodes[idx].kind == "CANVAS" {
                return Some(idx);
            }
            idx = self.nodes[idx].parent?;
        }
    }

    /// Ancestors of `idx`, nearest first (excluding `idx` itself).
    pub fn ancestors(&self, idx: NodeIdx) -> impl Iterator<Item = NodeIdx> + '_ {
        std::iter::successors(self.nodes[idx].parent, |&p| self.nodes[p].parent)
    }

    /// Bounds of all visible top-level nodes of a page.
    pub fn page_bounds(&self, page: NodeIdx) -> Option<Rect> {
        self.nodes[page]
            .children
            .iter()
            .filter(|&&c| self.nodes[c].visible)
            .filter_map(|&c| self.nodes[c].bbox)
            .reduce(|a, b| a.union(b))
    }

    /// Deepest visible node under `p` (canvas coordinates), honouring paint order.
    pub fn hit_test(&self, page: NodeIdx, p: Pos2) -> Option<NodeIdx> {
        let mut best = None;
        let mut list = &self.nodes[page].children;
        'descend: loop {
            for &c in list.iter().rev() {
                let n = &self.nodes[c];
                if n.visible && n.bbox.is_some_and(|r| r.contains(p)) {
                    best = Some(c);
                    list = &n.children;
                    continue 'descend;
                }
            }
            return best;
        }
    }

    /// Bounds of the frame-like ancestor that Figma measures X/Y against,
    /// or `None` when the node sits directly on the canvas.
    pub fn reference_bounds(&self, idx: NodeIdx) -> Option<Rect> {
        self.ancestors(idx)
            .take_while(|&a| self.nodes[a].kind != "CANVAS")
            .find(|&a| !matches!(self.nodes[a].kind.as_str(), "GROUP" | "BOOLEAN_OPERATION"))
            .and_then(|a| self.nodes[a].bbox)
    }
}

fn str_of(m: &Map<String, Value>, key: &str) -> String {
    m.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn name_map(v: Option<&Value>) -> HashMap<String, String> {
    v.and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(id, v)| {
                    (
                        id.clone(),
                        v.get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(id)
                            .to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_rect(v: &Value) -> Option<Rect> {
    let f = |k: &str| v.get(k).and_then(Value::as_f64).map(|x| x as f32);
    Some(Rect::from_min_size(
        pos2(f("x")?, f("y")?),
        vec2(f("width")?, f("height")?),
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn sample() -> Document {
        let v = json!({
            "name": "Sample",
            "version": "42",
            "lastModified": "2026-12-01T00:00:00Z",
            "styles": { "S:1": { "name": "Brand/Primary", "styleType": "FILL" } },
            "components": {},
            "document": {
                "id": "0:0", "name": "Document", "type": "DOCUMENT",
                "children": [{
                    "id": "0:1", "name": "Page 1", "type": "CANVAS",
                    "children": [{
                        "id": "1:1", "name": "Screen", "type": "FRAME",
                        "absoluteBoundingBox": { "x": 0, "y": 0, "width": 400, "height": 800 },
                        "children": [
                            { "id": "1:2", "name": "Group", "type": "GROUP",
                              "absoluteBoundingBox": { "x": 10, "y": 10, "width": 100, "height": 100 },
                              "children": [
                                { "id": "1:3", "name": "Box", "type": "RECTANGLE",
                                  "absoluteBoundingBox": { "x": 20, "y": 20, "width": 50, "height": 50 } }
                              ] },
                            { "id": "1:4", "name": "Hidden", "type": "RECTANGLE", "visible": false,
                              "absoluteBoundingBox": { "x": 0, "y": 0, "width": 400, "height": 800 } }
                        ]
                    }]
                }]
            }
        });
        Document::from_value(v).unwrap()
    }

    #[test]
    fn builds_arena() {
        let d = sample();
        assert_eq!(d.name, "Sample");
        assert_eq!(d.pages.len(), 1);
        assert_eq!(d.nodes.len(), 6);
        let boxi = d.by_id["1:3"];
        assert_eq!(d.page_of(boxi), Some(d.pages[0]));
        assert!(!d.nodes[boxi].raw.contains_key("children"));
        assert_eq!(d.styles["S:1"], "Brand/Primary");
    }

    #[test]
    fn hit_test_finds_deepest_visible() {
        let d = sample();
        let page = d.pages[0];
        assert_eq!(d.hit_test(page, pos2(30.0, 30.0)), Some(d.by_id["1:3"]));
        assert_eq!(d.hit_test(page, pos2(105.0, 105.0)), Some(d.by_id["1:2"]));
        // The hidden full-size rectangle must not swallow hits.
        assert_eq!(d.hit_test(page, pos2(300.0, 300.0)), Some(d.by_id["1:1"]));
        assert_eq!(d.hit_test(page, pos2(-5.0, 0.0)), None);
    }

    #[test]
    fn reference_bounds_skip_groups() {
        let d = sample();
        assert_eq!(
            d.reference_bounds(d.by_id["1:3"]),
            d.nodes[d.by_id["1:1"]].bbox
        );
        assert_eq!(d.reference_bounds(d.by_id["1:1"]), None);
    }

    #[test]
    fn parse_handles_deep_nesting() {
        let mut node = json!({ "id": "9:0", "name": "leaf", "type": "RECTANGLE" });
        for i in 0..200 {
            node = json!({ "id": format!("9:{}", i + 1), "name": "g", "type": "GROUP", "children": [node] });
        }
        let file = json!({ "name": "deep", "document": { "id": "0:0", "type": "DOCUMENT",
            "children": [{ "id": "0:1", "type": "CANVAS", "children": [node] }] } });
        let bytes = serde_json::to_vec(&file).unwrap();
        let d = std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(move || Document::parse(&bytes).map(|d| d.nodes.len()))
            .unwrap()
            .join()
            .unwrap()
            .unwrap();
        assert_eq!(d, 203);
    }
}
