//! MCP server on localhost: AI agents (Claude Code, Cursor, …) can read the
//! file open in Figma Lite, the current selection, node properties and CSS,
//! and frame renders, without any Figma API call.
//!
//! Transport: MCP "Streamable HTTP" at `http://127.0.0.1:<port>/mcp`, answering
//! each JSON-RPC request with a plain JSON response (no server-sent events).
//! It listens on the loopback interface only and refuses browser requests
//! from other origins, so web pages cannot read designs through it.

use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};

use crate::{
    cache::{self, Cache, Meta},
    css,
    model::{Document, NodeIdx},
    progress::log,
    render,
};

const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_BODY: usize = 4 << 20;
const MAX_CHILDREN: usize = 200;
const MAX_IMAGE_PX: f32 = 2048.0;

/// What the app is showing, shared with the server threads.
#[derive(Clone)]
pub struct View {
    pub key: String,
    pub meta: Meta,
    pub doc: Arc<Document>,
    pub page: NodeIdx,
    pub selected: Option<NodeIdx>,
}

pub type SharedView = Arc<Mutex<Option<View>>>;

pub struct McpServer {
    pub port: u16,
    stop: Arc<AtomicBool>,
}

impl McpServer {
    /// Listens on `127.0.0.1:port`.
    pub fn start(port: u16, view: SharedView, cache: Cache) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .with_context(|| format!("MCP server: cannot listen on localhost:{port}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        thread::Builder::new()
            .name("figma-lite-mcp".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if stop2.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = conn else { continue };
                    let (view, cache, stop) = (view.clone(), cache.clone(), stop2.clone());
                    let _ = thread::Builder::new()
                        .name("figma-lite-mcp-conn".into())
                        .spawn(move || {
                            if let Err(e) = serve(stream, &view, &cache, &stop) {
                                log(&format!("mcp: connection error: {e}"));
                            }
                        });
                }
            })?;
        log(&format!("mcp: listening on http://127.0.0.1:{port}/mcp"));
        Ok(Self { port, stop })
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop so it sees the flag and frees the port.
        let _ = TcpStream::connect_timeout(
            &(Ipv4Addr::LOCALHOST, self.port).into(),
            Duration::from_millis(200),
        );
        log("mcp: stopped");
    }
}

// --- HTTP -------------------------------------------------------------------

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(reader: &mut impl BufRead) -> io::Result<Option<Request>> {
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad request line",
        ));
    };
    let (method, path) = (
        method.to_owned(),
        target.split('?').next().unwrap_or("/").to_owned(),
    );
    let mut headers = HashMap::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if len > MAX_BODY {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "body too large"));
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body)?;
    Ok(Some(Request {
        method,
        path,
        headers,
        body,
    }))
}

fn respond(
    stream: &mut TcpStream,
    status: &str,
    content_type: Option<&str>,
    body: &[u8],
) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n", body.len());
    if let Some(ct) = content_type {
        head.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    head.push_str("Cache-Control: no-store\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

/// Browsers send `Origin`; only local pages may talk to the server.
fn origin_allowed(origin: Option<&String>) -> bool {
    origin.is_none_or(|o| {
        let host = o
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        let host = host.split([':', '/']).next().unwrap_or("");
        matches!(host, "localhost" | "127.0.0.1" | "[::1]")
    })
}

/// Idle keep-alive connections are dropped after this, so a stopped server
/// lets go of its clients promptly.
const IDLE: Duration = Duration::from_secs(5);

fn serve(stream: TcpStream, view: &SharedView, cache: &Cache, stop: &AtomicBool) -> io::Result<()> {
    stream.set_read_timeout(Some(IDLE))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut out = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    loop {
        let req = match read_request(&mut reader) {
            Ok(Some(r)) => r,
            Ok(None) => break,
            // Idle keep-alive connection: close it.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(e) => return Err(e),
        };
        // Turned off in the app: answer nothing more on old connections.
        if stop.load(Ordering::SeqCst) {
            respond(&mut out, "503 Service Unavailable", None, b"")?;
            break;
        }
        let keep_alive = !req
            .headers
            .get("connection")
            .is_some_and(|c| c.eq_ignore_ascii_case("close"));
        if !origin_allowed(req.headers.get("origin")) {
            respond(&mut out, "403 Forbidden", None, b"")?;
        } else if req.path != "/mcp" && req.path != "/" {
            respond(&mut out, "404 Not Found", None, b"")?;
        } else {
            match req.method.as_str() {
                "POST" => match serde_json::from_slice::<Value>(&req.body) {
                    Err(_) => {
                        let e = error_response(Value::Null, -32700, "Parse error");
                        respond(
                            &mut out,
                            "400 Bad Request",
                            Some("application/json"),
                            &serde_json::to_vec(&e)?,
                        )?;
                    }
                    Ok(body) => match handle_jsonrpc(body, view, cache) {
                        Some(reply) => respond(
                            &mut out,
                            "200 OK",
                            Some("application/json"),
                            &serde_json::to_vec(&reply)?,
                        )?,
                        None => respond(&mut out, "202 Accepted", None, b"")?,
                    },
                },
                // No server-initiated messages: no SSE stream, no sessions.
                "GET" | "DELETE" => respond(&mut out, "405 Method Not Allowed", None, b"")?,
                _ => respond(&mut out, "405 Method Not Allowed", None, b"")?,
            }
        }
        if !keep_alive {
            break;
        }
    }
    Ok(())
}

// --- JSON-RPC ---------------------------------------------------------------

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// `None` when nothing is to be sent back (only notifications).
fn handle_jsonrpc(body: Value, view: &SharedView, cache: &Cache) -> Option<Value> {
    match body {
        Value::Array(batch) => {
            let replies: Vec<Value> = batch
                .into_iter()
                .filter_map(|m| handle_message(m, view, cache))
                .collect();
            (!replies.is_empty()).then_some(Value::Array(replies))
        }
        m => handle_message(m, view, cache),
    }
}

fn handle_message(msg: Value, view: &SharedView, cache: &Cache) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    // Notifications (no id) and responses get no reply.
    let id = id?;
    let result = match method {
        "initialize" => {
            let asked = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let version = PROTOCOL_VERSIONS
                .iter()
                .find(|v| **v == asked)
                .unwrap_or(&PROTOCOL_VERSIONS[0]);
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "figma-lite", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Reads the Figma file open in Figma Lite (a local, read-only viewer). \
                    Start with get_selection or get_current_file; node ids look like `12:34`. \
                    Tools never call the Figma API."
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            Ok(match call_tool(name, &args, view, cache) {
                Ok(content) => json!({ "content": content }),
                Err(e) => json!({
                    "content": [{ "type": "text", "text": format!("{e:#}") }],
                    "isError": true
                }),
            })
        }
        _ => Err((-32601, format!("Method not found: {method}"))),
    };
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err((code, message)) => error_response(id, code, &message),
    })
}

fn tool_definitions() -> Value {
    let node_id = json!({ "type": "string", "description": "Node id, e.g. `12:34` (`12-34` from URLs also works)" });
    json!([
        {
            "name": "get_current_file",
            "description": "The file open in Figma Lite: name, version, pages (and whether their layers are loaded), current page and selection.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "get_selection",
            "description": "The layer selected in Figma Lite: bounds, text, CSS, auto layout, component, and its children down to `depth`.",
            "inputSchema": { "type": "object", "properties": {
                "depth": { "type": "integer", "minimum": 0, "maximum": 6, "description": "Child levels to include (default 2)" },
                "raw": { "type": "boolean", "description": "Also include every Figma property of the node (large)" }
            } }
        },
        {
            "name": "get_node",
            "description": "One layer by id: bounds, text, CSS, auto layout, component, and its children down to `depth`.",
            "inputSchema": { "type": "object", "required": ["node_id"], "properties": {
                "node_id": node_id,
                "depth": { "type": "integer", "minimum": 0, "maximum": 6, "description": "Child levels to include (default 1)" },
                "raw": { "type": "boolean", "description": "Also include every Figma property of the node (large)" }
            } }
        },
        {
            "name": "search_nodes",
            "description": "Find layers whose name or text contains `query` (case-insensitive) in the current page, or all loaded pages.",
            "inputSchema": { "type": "object", "required": ["query"], "properties": {
                "query": { "type": "string" },
                "type": { "type": "string", "description": "Only this node type, e.g. TEXT, FRAME, INSTANCE" },
                "all_pages": { "type": "boolean" },
                "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Default 50" }
            } }
        },
        {
            "name": "get_node_image",
            "description": "PNG of a layer, cut from its frame's cached preview. Needs the page's previews rendered in Figma Lite.",
            "inputSchema": { "type": "object", "properties": {
                "node_id": node_id,
                "scale": { "type": "number", "minimum": 0.25, "maximum": 4, "description": "Pixels per design pixel (default 2; capped at 2048 px per side)" }
            } }
        },
        {
            "name": "list_cached_files",
            "description": "Files cached by Figma Lite (open one in the app to inspect it).",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

// --- tools ------------------------------------------------------------------

fn call_tool(
    name: &str,
    args: &Map<String, Value>,
    view: &SharedView,
    cache: &Cache,
) -> Result<Value> {
    let text = |v: Value| -> Result<Value> {
        Ok(json!([{ "type": "text", "text": serde_json::to_string_pretty(&v)? }]))
    };
    if name == "list_cached_files" {
        let files: Vec<Value> = cache
            .recent()
            .into_iter()
            .map(|m| {
                json!({
                    "file_key": m.file_key, "name": m.name, "version": m.version,
                    "fetched": cache::ago(m.fetched_at), "large_file": m.partial
                })
            })
            .collect();
        return text(json!(files));
    }
    let v = view
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .context("No file is open in Figma Lite. Open one in the app first.")?;
    let doc = &*v.doc;
    let int = |k: &str, default: u64| args.get(k).and_then(Value::as_u64).unwrap_or(default);
    let flag = |k: &str| args.get(k).and_then(Value::as_bool).unwrap_or(false);
    match name {
        "get_current_file" => text(json!({
            "file_key": v.key,
            "name": v.meta.name,
            "version": v.meta.version,
            "last_modified": v.meta.last_modified,
            "url": format!("https://www.figma.com/design/{}", v.key),
            "pages": doc.pages.iter().map(|&p| json!({
                "id": doc.nodes[p].id,
                "name": doc.nodes[p].name,
                "layers_loaded": doc.page_loaded(p),
                "top_level_frames": doc.nodes[p].children.len(),
            })).collect::<Vec<_>>(),
            "current_page": { "id": doc.nodes[v.page].id, "name": doc.nodes[v.page].name },
            "selection": v.selected.map(|s| summary(doc, s)),
        })),
        "get_selection" => {
            let s = v
                .selected
                .context("Nothing is selected in Figma Lite. Click a layer first.")?;
            text(node_json(
                doc,
                s,
                int("depth", 2).min(6) as u32,
                flag("raw"),
            ))
        }
        "get_node" => {
            let idx = find(doc, args)?;
            text(node_json(
                doc,
                idx,
                int("depth", 1).min(6) as u32,
                flag("raw"),
            ))
        }
        "search_nodes" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .context("`query` is required")?
                .to_lowercase();
            let kind = args.get("type").and_then(Value::as_str);
            let limit = int("limit", 50).clamp(1, 500) as usize;
            let pages: Vec<NodeIdx> = if flag("all_pages") {
                doc.pages.clone()
            } else {
                vec![v.page]
            };
            let mut hits = Vec::new();
            let mut truncated = false;
            'pages: for page in pages {
                let mut stack: Vec<NodeIdx> =
                    doc.nodes[page].children.iter().rev().copied().collect();
                while let Some(i) = stack.pop() {
                    let n = &doc.nodes[i];
                    let matches = kind.is_none_or(|k| n.kind.eq_ignore_ascii_case(k))
                        && (n.name.to_lowercase().contains(&query)
                            || n.text
                                .as_deref()
                                .is_some_and(|t| t.to_lowercase().contains(&query)));
                    if matches {
                        if hits.len() == limit {
                            truncated = true;
                            break 'pages;
                        }
                        hits.push(summary(doc, i));
                    }
                    stack.extend(n.children.iter().rev());
                }
            }
            text(json!({ "count": hits.len(), "truncated": truncated, "nodes": hits }))
        }
        "get_node_image" => {
            let idx = match args.get("node_id") {
                Some(_) => find(doc, args)?,
                None => v
                    .selected
                    .context("Pass `node_id` or select a layer in Figma Lite.")?,
            };
            let scale = args.get("scale").and_then(Value::as_f64).unwrap_or(2.0) as f32;
            let png = node_png(doc, &v.key, cache, idx, scale.clamp(0.25, 4.0))?;
            Ok(json!([
                { "type": "image", "data": base64(&png), "mimeType": "image/png" },
                { "type": "text", "text": format!("{} ({})", doc.nodes[idx].name, doc.nodes[idx].id) }
            ]))
        }
        _ => anyhow::bail!("Unknown tool: {name}"),
    }
}

fn find(doc: &Document, args: &Map<String, Value>) -> Result<NodeIdx> {
    let id = args
        .get("node_id")
        .and_then(Value::as_str)
        .context("`node_id` is required")?
        .trim()
        .replace('-', ":");
    doc.by_id.get(&id).copied().with_context(|| {
        format!("No node `{id}` in this file (or its page's layers are not loaded yet).")
    })
}

fn rect_json(r: egui::Rect) -> Value {
    json!({ "x": round(r.min.x), "y": round(r.min.y), "width": round(r.width()), "height": round(r.height()) })
}

fn round(v: f32) -> f64 {
    (v as f64 * 100.0).round() / 100.0
}

/// Id, name, type and where it is.
fn summary(doc: &Document, idx: NodeIdx) -> Value {
    let n = &doc.nodes[idx];
    let mut path: Vec<&str> = doc
        .ancestors(idx)
        .map(|a| doc.nodes[a].name.as_str())
        .collect();
    path.pop(); // the DOCUMENT node
    path.reverse();
    let mut v = json!({ "id": n.id, "name": n.name, "type": n.kind, "path": path.join(" / ") });
    if let Some(t) = &n.text {
        v["text"] = json!(t);
    }
    v
}

fn node_json(doc: &Document, idx: NodeIdx, depth: u32, raw: bool) -> Value {
    let n = &doc.nodes[idx];
    let props = doc.props(idx);
    let m = &*props;
    let mut v = summary(doc, idx);
    v["visible"] = json!(n.visible);
    if let Some(b) = n.bbox {
        let origin = doc
            .reference_bounds(idx)
            .map_or(egui::Pos2::ZERO, |r| r.min);
        v["bounds"] = rect_json(b.translate(-origin.to_vec2()));
        v["absolute_bounds"] = rect_json(b);
    }
    v["css"] = json!(css::node_css(n, m));
    if n.auto_layout {
        let keys = [
            "layoutMode",
            "layoutWrap",
            "itemSpacing",
            "counterAxisSpacing",
            "paddingTop",
            "paddingRight",
            "paddingBottom",
            "paddingLeft",
            "primaryAxisAlignItems",
            "counterAxisAlignItems",
            "primaryAxisSizingMode",
            "counterAxisSizingMode",
        ];
        v["auto_layout"] = Value::Object(
            keys.iter()
                .filter_map(|k| m.get(*k).map(|x| ((*k).to_owned(), x.clone())))
                .collect(),
        );
    }
    for k in [
        "layoutSizingHorizontal",
        "layoutSizingVertical",
        "layoutPositioning",
        "constraints",
    ] {
        if let Some(x) = m.get(k) {
            v[k] = x.clone();
        }
    }
    if let Some(cid) = m.get("componentId").and_then(Value::as_str) {
        v["component"] = json!({
            "id": cid,
            "name": doc.components.get(cid).cloned().unwrap_or_default(),
        });
    }
    if let Some(styles) = m.get("styles").and_then(Value::as_object) {
        v["styles"] = Value::Object(
            styles
                .iter()
                .map(|(k, id)| {
                    let name = id
                        .as_str()
                        .and_then(|id| doc.styles.get(id))
                        .map_or(id.clone(), |n| json!(n));
                    (k.clone(), name)
                })
                .collect(),
        );
    }
    if raw {
        v["properties"] = Value::Object(m.clone());
    }
    if depth > 0 {
        let kids: Vec<Value> = n
            .children
            .iter()
            .take(MAX_CHILDREN)
            .map(|&c| node_json(doc, c, depth - 1, false))
            .collect();
        v["children"] = json!(kids);
        if n.children.len() > MAX_CHILDREN {
            v["children_truncated"] = json!(n.children.len());
        }
    } else if !n.children.is_empty() {
        v["child_count"] = json!(n.children.len());
    }
    v
}

/// Renders a node from its top-level frame's cached SVG.
fn node_png(doc: &Document, key: &str, cache: &Cache, idx: NodeIdx, scale: f32) -> Result<Vec<u8>> {
    let page = doc.page_of(idx).context("node is not on a page")?;
    let top = std::iter::once(idx)
        .chain(doc.ancestors(idx))
        .find(|&a| doc.nodes[a].parent == Some(page))
        .context("node is a page")?;
    let frame = doc.nodes[top].bbox.context("frame has no bounds")?;
    let region = doc.nodes[idx]
        .bbox
        .context("node has no bounds")?
        .intersect(frame);
    if region.width() <= 0.0 || region.height() <= 0.0 {
        anyhow::bail!("node is outside its frame");
    }
    let path = cache.svg_path(key, &doc.nodes[top].id);
    let data = cache::read_file(&path).map_err(|_| {
        anyhow::anyhow!(
            "No preview for frame \"{}\" yet: open its page in Figma Lite and click \
             Render previews (1 API call).",
            doc.nodes[top].name
        )
    })?;
    let tree = resvg::usvg::Tree::from_data(
        &data,
        &resvg::usvg::Options::default(),
        &resvg::usvg::Resolvers::default(),
    )
    .context("invalid cached SVG")?;
    let scale = scale.min(MAX_IMAGE_PX / region.width().max(region.height()));
    let (_, pixmap) = render::rasterize_pixmap(&tree, frame, region, scale);
    pixmap
        .map_err(anyhow::Error::msg)?
        .encode_png()
        .context("cannot encode PNG")
}

fn base64(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::tests::sample;
    use std::io::Read;

    fn shared() -> (SharedView, Cache) {
        let doc = Arc::new(sample());
        let view = View {
            key: "KEY".into(),
            meta: Meta {
                file_key: "KEY".into(),
                name: "Sample".into(),
                version: "1".into(),
                last_modified: String::new(),
                fetched_at: 0,
                partial: false,
            },
            selected: doc.by_id.get("1:3").copied(),
            page: doc.pages[0],
            doc,
        };
        let dir = std::env::temp_dir().join(format!("figma-lite-mcp-{}", std::process::id()));
        (Arc::new(Mutex::new(Some(view))), Cache::at(dir).unwrap())
    }

    fn call(view: &SharedView, cache: &Cache, msg: Value) -> Value {
        handle_jsonrpc(msg, view, cache).unwrap()
    }

    #[test]
    fn initialize_and_list_tools() {
        let (v, c) = shared();
        let r = call(
            &v,
            &c,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}),
        );
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert!(
            handle_jsonrpc(
                json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                &v,
                &c
            )
            .is_none()
        );
        let r = call(
            &v,
            &c,
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        );
        assert!(r["result"]["tools"].as_array().unwrap().len() >= 5);
        let r = call(&v, &c, json!({"jsonrpc":"2.0","id":3,"method":"nope"}));
        assert_eq!(r["error"]["code"], -32601);
    }

    #[test]
    fn selection_node_and_search() {
        let (v, c) = shared();
        let tool = |name: &str, args: Value| {
            let r = call(
                &v,
                &c,
                json!({"jsonrpc":"2.0","id":9,"method":"tools/call",
                "params":{"name":name,"arguments":args}}),
            );
            let text = r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned();
            (r["result"]["isError"].as_bool().unwrap_or(false), text)
        };
        let (err, sel) = tool("get_selection", json!({}));
        assert!(!err, "{sel}");
        let sel: Value = serde_json::from_str(&sel).unwrap();
        assert_eq!(sel["id"], "1:3");
        assert_eq!(sel["path"], "Page 1 / Screen / Group");
        // Relative to the frame, skipping the group.
        assert_eq!(sel["bounds"]["x"], 20.0);
        assert!(sel["css"].as_str().unwrap().contains("width: 50px"));

        let (_, node) = tool("get_node", json!({"node_id": "1-1", "depth": 2}));
        let node: Value = serde_json::from_str(&node).unwrap();
        assert_eq!(node["children"][0]["children"][0]["id"], "1:3");

        let (_, found) = tool("search_nodes", json!({"query": "box"}));
        assert!(found.contains("\"1:3\""));
        let (err, msg) = tool("get_node", json!({"node_id": "9:9"}));
        assert!(err && msg.contains("No node"));
        let (err, msg) = tool("get_node_image", json!({"node_id": "1:3"}));
        assert!(err && msg.contains("Render previews"), "{msg}");
    }

    #[test]
    fn origins() {
        assert!(origin_allowed(None));
        assert!(origin_allowed(Some(&"http://localhost:5173".into())));
        assert!(origin_allowed(Some(&"http://127.0.0.1".into())));
        assert!(!origin_allowed(Some(&"https://evil.example".into())));
        assert!(!origin_allowed(Some(
            &"http://localhost.evil.example".into()
        )));
    }

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn http_roundtrip() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let (v, c) = shared();
        let _server = McpServer::start(port, v, c).unwrap();
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        write!(
            s,
            "POST /mcp HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
        assert!(
            resp.ends_with(r#"{"id":1,"jsonrpc":"2.0","result":{}}"#),
            "{resp}"
        );

        // `Connection: close` is honoured even after a parse error.
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        write!(
            s,
            "POST /mcp HTTP/1.1\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{{x"
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 400"), "{resp}");
    }
}
