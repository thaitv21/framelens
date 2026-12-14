//! In-memory document: the Figma file JSON flattened into an arena of nodes.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    fmt,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use egui::{Pos2, Rect, pos2, vec2};
use serde::{
    Deserialize,
    de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value, value::RawValue};

pub type NodeIdx = usize;

/// Auto layout direction of a frame (`layoutMode`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum LayoutDir {
    #[default]
    None,
    Horizontal,
    Vertical,
    Grid,
}

/// A node's parsed properties.
pub type Props = Arc<Map<String, Value>>;

/// Parsed property maps kept around for the inspector, overlays and canvas.
const PROPS_CACHE: usize = 16;

#[derive(Default)]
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
    /// `layoutMode` is `HORIZONTAL`, `VERTICAL` or `GRID`.
    pub auto_layout: bool,
    pub layout: LayoutDir,
    /// `layoutPositioning: ABSOLUTE` (outside its auto layout parent's flow).
    pub absolute: bool,
    /// `characters` of a `TEXT` node (kept apart for translation).
    pub text: Option<Box<str>>,
    /// Every property except `children`, as compact JSON object text.
    ///
    /// Parsed `serde_json::Value` trees take about ten times the memory of the
    /// JSON itself, and large files hold hundreds of thousands of nodes, so
    /// properties are parsed only when needed: see [`Document::props`].
    pub(crate) props: Box<str>,
}

impl Node {
    /// Parses the node's properties.
    pub fn props(&self) -> Map<String, Value> {
        serde_json::from_str(&self.props).unwrap_or_default()
    }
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
    /// Component id -> component name (a variant's name is "Prop=Value, …").
    pub components: HashMap<String, String>,
    /// Component set id -> set name ("Button").
    pub component_sets: HashMap<String, String>,
    /// Component id -> its component set id, for variants.
    pub component_set_of: HashMap<String, String>,
    /// Built from a skeleton: only pages in `loaded_pages` have their layers.
    pub partial: bool,
    pub loaded_pages: HashSet<NodeIdx>,
    /// Recently parsed property maps, most recent last.
    props_cache: Mutex<Vec<(NodeIdx, Props)>>,
}

impl Document {
    /// Parses the body of `GET /v1/files/:key`.
    ///
    /// Deeply nested files exceed serde_json's default recursion limit, so it is
    /// disabled; callers parse on a thread with a large stack.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let p = parse_file(bytes).context("invalid JSON in Figma file")?;
        let root = p.root.context("Figma file response has no `document`")?;
        let mut doc = Document {
            name: p.name,
            version: p.version,
            last_modified: p.last_modified,
            nodes: p.nodes,
            by_id: HashMap::new(),
            pages: Vec::new(),
            styles: p.styles,
            components: p.components,
            component_sets: p.component_sets,
            component_set_of: p.component_set_of,
            partial: false,
            loaded_pages: HashSet::new(),
            props_cache: Mutex::default(),
        };
        doc.by_id.reserve(doc.nodes.len());
        for (i, n) in doc.nodes.iter().enumerate() {
            doc.by_id.insert(n.id.clone(), i);
        }
        doc.pages = doc.nodes[root]
            .children
            .iter()
            .copied()
            .filter(|&i| doc.nodes[i].kind == "CANVAS")
            .collect();
        if doc.pages.is_empty() {
            anyhow::bail!("Figma file has no pages");
        }
        Ok(doc)
    }

    #[cfg(test)]
    pub fn from_value(value: Value) -> Result<Self> {
        Self::parse(&serde_json::to_vec(&value)?)
    }

    /// The component set ("Button") of a variant component id, if any.
    pub fn component_set_name(&self, component_id: &str) -> Option<&str> {
        let set = self.component_set_of.get(component_id)?;
        self.component_sets.get(set).map(String::as_str)
    }

    /// The properties of a node, parsed on first use and briefly cached.
    pub fn props(&self, idx: NodeIdx) -> Props {
        let mut cache = self.props_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = cache.iter().position(|(i, _)| *i == idx) {
            let hit = cache.remove(pos);
            let props = hit.1.clone();
            cache.push(hit);
            return props;
        }
        let props = Arc::new(self.nodes[idx].props());
        if cache.len() >= PROPS_CACHE {
            cache.remove(0);
        }
        cache.push((idx, props.clone()));
        props
    }

    /// Whether the layers of `page` are available (always, unless partial).
    pub fn page_loaded(&self, page: NodeIdx) -> bool {
        !self.partial || self.loaded_pages.contains(&page)
    }

    /// Adds a `GET /v1/files/:key?ids=…` response to a skeleton document: the
    /// listed top-level nodes get their full properties and subtrees.
    pub fn graft(&mut self, bytes: &[u8]) -> Result<()> {
        let mut p = parse_file(bytes).context("invalid page JSON")?;
        self.styles.extend(p.styles.drain());
        self.components.extend(p.components.drain());
        self.component_sets.extend(p.component_sets.drain());
        self.component_set_of.extend(p.component_set_of.drain());
        self.props_cache
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        let Some(root) = p.root else {
            return Ok(());
        };
        self.nodes.reserve(p.nodes.len());
        let canvases = std::mem::take(&mut p.nodes[root].children);
        for c in canvases {
            let Some(&page) = self.by_id.get(&p.nodes[c].id) else {
                continue;
            };
            self.loaded_pages.insert(page);
            for t in std::mem::take(&mut p.nodes[c].children) {
                match self.by_id.get(&p.nodes[t].id).copied() {
                    // A skeleton node: replace it in place, keeping its index.
                    Some(idx) => {
                        let parent = self.nodes[idx].parent.unwrap_or(page);
                        self.adopt(&mut p.nodes, t, parent, Some(idx));
                    }
                    None => {
                        let idx = self.adopt(&mut p.nodes, t, page, None);
                        self.nodes[page].children.push(idx);
                    }
                }
            }
        }
        Ok(())
    }

    /// Moves the subtree rooted at `from[root]` into this document under
    /// `parent`, either into slot `into` or appended. Returns its index.
    fn adopt(
        &mut self,
        from: &mut [Node],
        root: NodeIdx,
        parent: NodeIdx,
        into: Option<NodeIdx>,
    ) -> NodeIdx {
        let top = match into {
            Some(i) => i,
            None => {
                self.nodes.push(Node::default());
                self.nodes.len() - 1
            }
        };
        // Iterative: page subtrees can be very deep.
        let mut stack = vec![(root, parent, top)];
        while let Some((src, parent, dst)) = stack.pop() {
            let mut node = std::mem::take(&mut from[src]);
            node.parent = Some(parent);
            let kids = std::mem::take(&mut node.children);
            let first = self.nodes.len();
            self.nodes
                .extend(std::iter::repeat_with(Node::default).take(kids.len()));
            node.children = (first..first + kids.len()).collect();
            self.by_id.insert(node.id.clone(), dst);
            self.nodes[dst] = node;
            for (i, k) in kids.into_iter().enumerate() {
                stack.push((k, dst, first + i));
            }
        }
        top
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

/// A Figma file (or `?ids=` response) flattened into a node arena.
#[derive(Default)]
struct Parsed {
    name: String,
    version: String,
    last_modified: String,
    styles: HashMap<String, String>,
    components: HashMap<String, String>,
    component_sets: HashMap<String, String>,
    component_set_of: HashMap<String, String>,
    nodes: Vec<Node>,
    root: Option<NodeIdx>,
}

/// Streams the JSON straight into the arena: no `Value` tree of the whole
/// file is ever built, which keeps peak memory near the size of the input.
fn parse_file(bytes: &[u8]) -> Result<Parsed> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    de.disable_recursion_limit();
    let mut parsed = Parsed::default();
    FileSeed(&mut parsed).deserialize(&mut de)?;
    de.end().context("trailing data after JSON")?;
    Ok(parsed)
}

/// An object key, borrowed from the input when it has no escapes.
struct Key<'de>(Cow<'de, str>);

impl<'de> Deserialize<'de> for Key<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Key<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a string key")
            }
            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Key<'de>, E> {
                Ok(Key(Cow::Borrowed(v)))
            }
            fn visit_str<E>(self, v: &str) -> Result<Key<'de>, E> {
                Ok(Key(Cow::Owned(v.to_owned())))
            }
            fn visit_string<E>(self, v: String) -> Result<Key<'de>, E> {
                Ok(Key(Cow::Owned(v)))
            }
        }
        d.deserialize_str(V)
    }
}

#[derive(Deserialize)]
struct Named {
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "componentSetId")]
    set: Option<String>,
}

/// `{ id: { name, … } }` -> id -> name (the id when unnamed).
fn name_map(m: Option<HashMap<String, Named>>) -> HashMap<String, String> {
    m.unwrap_or_default()
        .into_iter()
        .map(|(id, n)| {
            let name = n.name.unwrap_or_else(|| id.clone());
            (id, name)
        })
        .collect()
}

struct FileSeed<'a>(&'a mut Parsed);

impl<'de> DeserializeSeed<'de> for FileSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for FileSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a Figma file object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let p = self.0;
        while let Some(Key(key)) = map.next_key()? {
            match &*key {
                "document" => {
                    p.root = Some(map.next_value_seed(NodeSeed {
                        nodes: &mut p.nodes,
                        parent: None,
                    })?);
                }
                "name" => p.name = map.next_value::<Option<String>>()?.unwrap_or_default(),
                "version" => p.version = map.next_value::<Option<String>>()?.unwrap_or_default(),
                "lastModified" => {
                    p.last_modified = map.next_value::<Option<String>>()?.unwrap_or_default();
                }
                "styles" => p.styles = name_map(map.next_value()?),
                "components" => {
                    let all: Option<HashMap<String, Named>> = map.next_value()?;
                    for (id, c) in all.unwrap_or_default() {
                        if let Some(set) = c.set.filter(|s| !s.is_empty()) {
                            p.component_set_of.insert(id.clone(), set);
                        }
                        let name = c.name.unwrap_or_else(|| id.clone());
                        p.components.insert(id, name);
                    }
                }
                "componentSets" => p.component_sets = name_map(map.next_value()?),
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

/// One node object: pushed to the arena before its children (pre-order).
struct NodeSeed<'a> {
    nodes: &'a mut Vec<Node>,
    parent: Option<NodeIdx>,
}

impl<'de> DeserializeSeed<'de> for NodeSeed<'_> {
    type Value = NodeIdx;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<NodeIdx, D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for NodeSeed<'_> {
    type Value = NodeIdx;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a Figma node object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<NodeIdx, A::Error> {
        let idx = self.nodes.len();
        self.nodes.push(Node {
            visible: true,
            parent: self.parent,
            ..Node::default()
        });
        let mut props = String::from("{");
        let mut children = Vec::new();
        while let Some(Key(key)) = map.next_key()? {
            if key == "children" {
                children = map.next_value_seed(ChildrenSeed {
                    nodes: &mut *self.nodes,
                    parent: idx,
                })?;
                continue;
            }
            let raw: &'de RawValue = map.next_value()?;
            let text = raw.get();
            let n = &mut self.nodes[idx];
            match &*key {
                "id" => n.id = json_str(text),
                "name" => n.name = json_str(text),
                "type" => n.kind = json_str(text),
                "visible" => n.visible = text != "false",
                "absoluteBoundingBox" => {
                    n.bbox = serde_json::from_str::<Value>(text)
                        .ok()
                        .as_ref()
                        .and_then(parse_rect);
                }
                "layoutMode" => {
                    n.layout = match json_str(text).as_str() {
                        "HORIZONTAL" => LayoutDir::Horizontal,
                        "VERTICAL" => LayoutDir::Vertical,
                        "GRID" => LayoutDir::Grid,
                        _ => LayoutDir::None,
                    };
                    n.auto_layout = n.layout != LayoutDir::None;
                }
                "layoutPositioning" => n.absolute = json_str(text) == "ABSOLUTE",
                "characters" => n.text = Some(json_str(text).into_boxed_str()),
                _ => {}
            }
            if props.len() > 1 {
                props.push(',');
            }
            props.push_str(&serde_json::to_string(&*key).unwrap_or_default());
            props.push(':');
            props.push_str(text);
        }
        props.push('}');
        let n = &mut self.nodes[idx];
        n.props = props.into_boxed_str();
        n.children = children;
        Ok(idx)
    }
}

struct ChildrenSeed<'a> {
    nodes: &'a mut Vec<Node>,
    parent: NodeIdx,
}

impl<'de> DeserializeSeed<'de> for ChildrenSeed<'_> {
    type Value = Vec<NodeIdx>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Vec<NodeIdx>, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ChildrenSeed<'_> {
    type Value = Vec<NodeIdx>;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an array of nodes")
    }
    fn visit_unit<E>(self) -> Result<Vec<NodeIdx>, E> {
        Ok(Vec::new())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<NodeIdx>, A::Error> {
        let mut out = Vec::new();
        while let Some(c) = seq.next_element_seed(NodeSeed {
            nodes: &mut *self.nodes,
            parent: Some(self.parent),
        })? {
            out.push(c);
        }
        Ok(out)
    }
}

fn json_str(text: &str) -> String {
    serde_json::from_str(text).unwrap_or_default()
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
        assert!(!d.props(boxi).contains_key("children"));
        assert!(d.nodes[d.by_id["1:1"]].children.len() == 2);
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
    fn variants_know_their_component_set() {
        let d = Document::from_value(json!({
            "components": { "5:1": { "name": "State=Hover", "componentSetId": "5:0" }, "6:1": { "name": "Icon" } },
            "componentSets": { "5:0": { "name": "Button" } },
            "document": { "id": "0:0", "type": "DOCUMENT", "children": [{ "id": "0:1", "type": "CANVAS", "children": [] }] }
        }))
        .unwrap();
        assert_eq!(d.components["5:1"], "State=Hover");
        assert_eq!(d.component_set_name("5:1"), Some("Button"));
        assert_eq!(d.component_set_name("6:1"), None);
    }

    #[test]
    fn graft_fills_skeleton_pages() {
        // Skeleton: pages and top-level frames without children (depth=2).
        let mut d = Document::from_value(json!({
            "name": "big", "version": "7",
            "document": { "id": "0:0", "type": "DOCUMENT", "children": [
                { "id": "0:1", "name": "A", "type": "CANVAS", "children": [
                    { "id": "1:1", "name": "Frame", "type": "FRAME",
                      "absoluteBoundingBox": { "x": 0, "y": 0, "width": 100, "height": 100 } }
                ]},
                { "id": "0:2", "name": "B", "type": "CANVAS", "children": [] }
            ]}
        }))
        .unwrap();
        d.partial = true;
        let a = d.by_id["0:1"];
        assert!(!d.page_loaded(a));

        let chunk = json!({
            "styles": { "S:9": { "name": "Text/Body" } },
            "document": { "id": "0:0", "type": "DOCUMENT", "children": [
                { "id": "0:1", "type": "CANVAS", "children": [
                    { "id": "1:1", "name": "Frame", "type": "FRAME", "layoutMode": "VERTICAL",
                      "absoluteBoundingBox": { "x": 0, "y": 0, "width": 100, "height": 100 },
                      "children": [
                        { "id": "1:2", "name": "Child", "type": "TEXT", "characters": "你好\n世界",
                          "absoluteBoundingBox": { "x": 10, "y": 10, "width": 20, "height": 20 } }
                      ] }
                ]}
            ]}
        });
        d.graft(&serde_json::to_vec(&chunk).unwrap()).unwrap();

        assert!(d.page_loaded(a));
        assert!(!d.page_loaded(d.by_id["0:2"]));
        let frame = d.by_id["1:1"];
        assert_eq!(frame, 2, "frame keeps its index");
        assert_eq!(d.props(frame)["layoutMode"], "VERTICAL");
        assert!(d.nodes[frame].auto_layout);
        assert_eq!(d.nodes[frame].layout, LayoutDir::Vertical);
        let child = d.by_id["1:2"];
        assert_eq!(d.nodes[frame].children, vec![child]);
        assert_eq!(d.nodes[child].parent, Some(frame));
        assert_eq!(d.page_of(child), Some(a));
        assert_eq!(d.nodes[child].text.as_deref(), Some("你好\n世界"));
        assert_eq!(d.hit_test(a, pos2(15.0, 15.0)), Some(child));
        assert_eq!(d.styles["S:9"], "Text/Body");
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
