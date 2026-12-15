//! MCP server on localhost: AI agents (Claude Code, Cursor, …) can read the
//! file open in Framelens, the current selection, node properties and CSS,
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
    api,
    cache::{self, Cache, Meta},
    codegen, config, css,
    model::{Document, NodeIdx},
    progress::log,
    render, svgcut,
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
            .name("framelens-mcp".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if stop2.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = conn else { continue };
                    let (view, cache, stop) = (view.clone(), cache.clone(), stop2.clone());
                    let _ = thread::Builder::new()
                        .name("framelens-mcp-conn".into())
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
        // A bracketed IPv6 host keeps its colons: `[::1]:5173`.
        let host = match host.strip_prefix('[') {
            Some(rest) => rest.split(']').next().map_or("", |h| h),
            None => host.split([':', '/']).next().unwrap_or(""),
        };
        matches!(host, "localhost" | "127.0.0.1" | "::1")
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
                "capabilities": { "tools": {}, "prompts": {} },
                "serverInfo": { "name": "framelens", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS
            }))
        }
        "ping" => Ok(json!({})),
        "prompts/list" => Ok(json!({ "prompts": prompt_definitions() })),
        "prompts/get" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            get_prompt(name, &args).map_err(|e| (-32602, e))
        }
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

/// Sent to clients on `initialize`: what the server is and how to turn a
/// design into code with it.
const INSTRUCTIONS: &str = "Framelens is a local, read-only viewer of Figma files; these tools read the file the \
user has open in it (no Figma API call, except get_node_svg with allow_api). Node ids look like `12:34`; the user's \
current selection is the default target.

To implement a design as code:
1. get_selection (or get_current_file, then search_nodes) to find the layer to build.
2. get_layout_tree on it: the structure, auto layout (dir, gap, padding, align, sizing fill/hug/fixed), sizes, \
colours, text and components, compactly. Call it again on a child id when it reports omitted layers.
3. get_node_image on it to see what it must look like (needs the page's previews rendered in Framelens).
4. get_node_svg for each `icon` leaf (and other vector artwork) instead of redrawing it; mention it when the \
response says it is a crop rather than the exact layer.
5. Write the code in the project's own framework and conventions: map auto layout to flex/stack layouts rather than \
absolute positions, reuse the project's components and design tokens for matching colours, spacing and text styles, \
and use instance component names (component.set for variants) to find existing components.
6. Compare the result with get_node_image and fix differences.
get_node (with raw: true) gives every Figma property of one layer when the tree is not enough. Values are in CSS pixels.";

fn prompt_definitions() -> Value {
    json!([{
        "name": "implement_design",
        "title": "Implement the selected design",
        "description": "Build the layer selected in Framelens (or a given node) as code in this project, following the Framelens workflow.",
        "arguments": [
            { "name": "framework", "description": "Framework and styling to use, e.g. \"React + Tailwind\" (default: what the project uses)", "required": false },
            { "name": "node_id", "description": "Layer to build (default: the selection in Framelens)", "required": false },
            { "name": "target", "description": "File or folder to write the code to", "required": false }
        ]
    }])
}

fn get_prompt(name: &str, args: &Map<String, Value>) -> Result<Value, String> {
    if name != "implement_design" {
        return Err(format!("Unknown prompt: {name}"));
    }
    let arg = |k: &str| {
        args.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let what = arg("node_id").map_or("the layer selected in Framelens".to_owned(), |id| {
        format!("the Framelens layer `{id}`")
    });
    let framework = arg("framework").map_or(
        "the framework, styling and conventions this project already uses".to_owned(),
        |f| format!("{f}, following this project's conventions"),
    );
    let target = arg("target").map_or(String::new(), |t| format!(" Put the code in `{t}`."));
    let text = format!(
        "Implement {what} as code using {framework}.{target}\n\n\
         Workflow (Framelens MCP tools):\n\
         1. get_layout_tree{node} for the structure, auto layout, sizes, colours, text and components.\n\
         2. get_node_image{node} to see the target look.\n\
         3. get_node_svg for each `icon` leaf; save the SVGs as icon files or components the way this project does.\n\
         4. Before writing, look for existing components (match instance component names) and design tokens \
         (colours, spacing, radius, text styles) in the project, and use them instead of raw values.\n\
         5. Build layouts with flex/stack containers from the auto layout data, not absolute positions, unless a layer \
         is marked absolute.\n\
         6. Compare the result with the image and fix differences. List any values you had to guess.",
        node = arg("node_id").map_or(String::new(), |id| format!(" (node_id `{id}`)")),
    );
    Ok(json!({
        "description": format!("Implement {what}"),
        "messages": [{ "role": "user", "content": { "type": "text", "text": text } }]
    }))
}

fn tool_definitions() -> Value {
    let node_id = json!({ "type": "string", "description": "Node id, e.g. `12:34` (`12-34` from URLs also works)" });
    json!([
        {
            "name": "get_current_file",
            "description": "The file open in Framelens: name, version, pages (and whether their layers are loaded), current page and selection.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "get_selection",
            "description": "The layer selected in Framelens: bounds, text, CSS, auto layout, component, and its children down to `depth`.",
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
            "description": "PNG of a layer, cut from its frame's cached preview. Needs the page's previews rendered in Framelens.",
            "inputSchema": { "type": "object", "properties": {
                "node_id": node_id,
                "scale": { "type": "number", "minimum": 0.25, "maximum": 4, "description": "Pixels per design pixel (default 2; capped at 2048 px per side)" }
            } }
        },
        {
            "name": "get_layout_tree",
            "description": "Compact layout tree of a screen or component for writing code: structure, auto layout (dir, gap, padding, align, sizing), sizes, positions outside auto layout, fills, strokes, radius, effects as CSS, text with font and colour, component names and props. Defaults are omitted, hidden layers skipped, and vector artwork folded into `icon` leaves (get their SVG with get_node_svg). Much smaller than get_node. Defaults to the selection.",
            "inputSchema": { "type": "object", "properties": {
                "node_id": node_id,
                "depth": { "type": "integer", "minimum": 0, "maximum": 12, "description": "Levels to include (default 6)" },
                "max_nodes": { "type": "integer", "minimum": 1, "maximum": 3000, "description": "Nodes to include (default 400); the rest are counted" },
                "include_hidden": { "type": "boolean" }
            } }
        },
        {
            "name": "get_node_svg",
            "description": "SVG markup of a layer (icons, illustrations) to use in code. Taken from the cached frame preview without an API call: exact when the preview marks layers, otherwise a crop of the frame (may include what is behind the layer; the response says which). allow_api: true fetches the exact vector from Figma (1 API call, needs the user's token) and caches it. Defaults to the selection.",
            "inputSchema": { "type": "object", "properties": {
                "node_id": node_id,
                "allow_api": { "type": "boolean", "description": "Fetch the exact SVG from Figma if the cache cannot give it (1 API call)" }
            } }
        },
        {
            "name": "list_cached_files",
            "description": "Files cached by Framelens (open one in the app to inspect it).",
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
        .context("No file is open in Framelens. Open one in the app first.")?;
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
                .context("Nothing is selected in Framelens. Click a layer first.")?;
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
                    .context("Pass `node_id` or select a layer in Framelens.")?,
            };
            let scale = args.get("scale").and_then(Value::as_f64).unwrap_or(2.0) as f32;
            let png = node_png(doc, &v.key, cache, idx, scale.clamp(0.25, 4.0))?;
            Ok(json!([
                { "type": "image", "data": base64(&png), "mimeType": "image/png" },
                { "type": "text", "text": format!("{} ({})", doc.nodes[idx].name, doc.nodes[idx].id) }
            ]))
        }
        "get_layout_tree" => {
            let idx = match args.get("node_id") {
                Some(_) => find(doc, args)?,
                None => v
                    .selected
                    .context("Pass `node_id` or select a layer in Framelens.")?,
            };
            let opts = codegen::TreeOpts {
                depth: int("depth", 6).min(12) as u32,
                max_nodes: int("max_nodes", 400).clamp(1, 3000) as usize,
                include_hidden: flag("include_hidden"),
            };
            // Compact JSON: this is about saving tokens.
            let tree = codegen::layout_tree(doc, idx, &opts);
            Ok(json!([{ "type": "text", "text": serde_json::to_string(&tree)? }]))
        }
        "get_node_svg" => {
            let idx = match args.get("node_id") {
                Some(_) => find(doc, args)?,
                None => v
                    .selected
                    .context("Pass `node_id` or select a layer in Framelens.")?,
            };
            let (svg, note) = node_svg(doc, &v.key, cache, idx, flag("allow_api"))?;
            if svg.len() > MAX_SVG {
                anyhow::bail!(
                    "The SVG is {} KB, too large to return; use get_node_image for a PNG instead.",
                    svg.len() / 1024
                );
            }
            Ok(json!([
                { "type": "text", "text": note },
                { "type": "text", "text": svg }
            ]))
        }
        _ => anyhow::bail!("Unknown tool: {name}"),
    }
}

/// SVG returned by get_node_svg, at most.
const MAX_SVG: usize = 2 << 20;

/// A layer's SVG and a note on where it came from: a previously fetched exact
/// SVG, the layer cut out of (or cropped from) its frame preview, or with
/// `allow_api` a fresh render from Figma.
fn node_svg(
    doc: &Document,
    key: &str,
    cache: &Cache,
    idx: NodeIdx,
    allow_api: bool,
) -> Result<(String, String)> {
    let n = &doc.nodes[idx];
    let label = format!("{} ({})", n.name, n.id);
    if let Ok(bytes) = cache::read_file(&cache.node_svg_path(key, &n.id)) {
        return Ok((
            String::from_utf8_lossy(&bytes).into_owned(),
            format!("Exact SVG of {label} (fetched from Figma earlier)."),
        ));
    }
    let crop = frame_cut(doc, key, cache, idx);
    if let Ok(c) = &crop
        && c.exact
    {
        return Ok((
            c.svg.clone(),
            format!("Exact SVG of {label}, from the cached preview."),
        ));
    }
    if allow_api {
        let token = config::load_token().map(|(t, _)| t).context(
            "No Figma token in Framelens; add one with Framelens > Figma Token… or omit allow_api.",
        )?;
        let client = api::Client::new(token)?;
        cache.record_api_call();
        log(&format!("mcp: fetching SVG of {} from Figma", n.id));
        let urls = client.svg_urls(key, std::slice::from_ref(&n.id))?;
        let url = urls
            .get(&n.id)
            .cloned()
            .flatten()
            .context("Figma rendered nothing for this layer (it may be empty or invisible).")?;
        let bytes = client.download(&url)?;
        cache.write_node_svg(key, &n.id, &bytes)?;
        return Ok((
            String::from_utf8_lossy(&bytes).into_owned(),
            format!("Exact SVG of {label}, fetched from Figma (1 API call) and cached."),
        ));
    }
    match crop {
        Ok(c) => Ok((
            c.svg,
            format!(
                "SVG of {label} cropped from its frame preview: it may include whatever is drawn behind \
                 the layer. Call again with allow_api: true for the exact vector (1 Figma API call, cached)."
            ),
        )),
        Err(e) => Err(e.context(
            "Call again with allow_api: true to fetch it from Figma (1 API call), or render the page's previews in Framelens.",
        )),
    }
}

/// The layer cut out of (or cropped from) its top-level frame's cached SVG.
fn frame_cut(doc: &Document, key: &str, cache: &Cache, idx: NodeIdx) -> Result<svgcut::Cut> {
    let page = doc.page_of(idx).context("node is not on a page")?;
    let top = std::iter::once(idx)
        .chain(doc.ancestors(idx))
        .find(|&a| doc.nodes[a].parent == Some(page))
        .context("node is a page")?;
    let frame = doc.nodes[top].bbox.context("frame has no bounds")?;
    let mut node = doc.nodes[idx].bbox.context("node has no bounds")?;
    // Lines have no width or height: make room for their stroke.
    let stroke = css::f(&doc.props(idx), "strokeWeight")
        .unwrap_or(1.0)
        .max(1.0) as f32;
    if node.width() < stroke {
        node = node.expand2(egui::vec2((stroke - node.width()) / 2.0, 0.0));
    }
    if node.height() < stroke {
        node = node.expand2(egui::vec2(0.0, (stroke - node.height()) / 2.0));
    }
    let bytes = cache::read_file(&cache.svg_path(key, &doc.nodes[top].id))
        .map_err(|_| anyhow::anyhow!("No preview for frame \"{}\" yet.", doc.nodes[top].name))?;
    let text = std::str::from_utf8(&bytes).context("cached SVG is not UTF-8")?;
    svgcut::cut(text, frame, node, &doc.nodes[idx].id)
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
            "set": doc.component_set_name(cid),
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
            "No preview for frame \"{}\" yet: open its page in Framelens and click \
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
        // A cache per call: tests run in parallel and write previews.
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("framelens-mcp-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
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
    fn layout_tree_and_node_svg_tools() {
        let (v, c) = shared();
        let tool = |name: &str, args: Value| {
            let r = handle_jsonrpc(
                json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":name,"arguments":args}}),
                &v,
                &c,
            )
            .unwrap();
            let content = r["result"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let texts: Vec<String> = content
                .iter()
                .filter_map(|x| x["text"].as_str().map(str::to_owned))
                .collect();
            (r["result"]["isError"].as_bool().unwrap_or(false), texts)
        };
        let (err, t) = tool("get_layout_tree", json!({"node_id": "1:1"}));
        assert!(!err, "{t:?}");
        let tree: Value = serde_json::from_str(&t[0]).unwrap();
        assert_eq!(tree["root"]["id"], "1:1");
        assert_eq!(
            tree["root"]["children"].as_array().unwrap().len(),
            1,
            "hidden 1:4 skipped"
        );

        // No preview yet and no API allowed: a clear error.
        let (err, t) = tool("get_node_svg", json!({"node_id": "1:3"}));
        assert!(err && t[0].contains("allow_api"), "{t:?}");
        // With the frame's preview cached: cropped to the layer.
        c.write_svg("KEY", "1:1", br##"<svg width="400" height="800" viewBox="0 0 400 800" xmlns="http://www.w3.org/2000/svg"><rect x="20" y="20" width="50" height="50" fill="#F00"/></svg>"##)
            .unwrap();
        let (err, t) = tool("get_node_svg", json!({"node_id": "1:3"}));
        assert!(!err, "{t:?}");
        assert!(t[0].contains("cropped"), "{}", t[0]);
        assert!(t[1].contains(r#"viewBox="20 20 50 50""#), "{}", t[1]);
    }

    #[test]
    fn implement_prompt() {
        let (v, c) = shared();
        let r = call(
            &v,
            &c,
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        );
        assert!(r["result"]["capabilities"]["prompts"].is_object());
        assert!(
            r["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("get_layout_tree")
        );
        let r = call(
            &v,
            &c,
            json!({"jsonrpc":"2.0","id":2,"method":"prompts/list"}),
        );
        assert_eq!(r["result"]["prompts"][0]["name"], "implement_design");
        let r = call(
            &v,
            &c,
            json!({"jsonrpc":"2.0","id":3,"method":"prompts/get",
            "params":{"name":"implement_design","arguments":{"framework":"Vue 3 + UnoCSS","node_id":"12:34"}}}),
        );
        let text = r["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap();
        assert!(
            text.contains("Vue 3 + UnoCSS") && text.contains("`12:34`"),
            "{text}"
        );
        let r = call(
            &v,
            &c,
            json!({"jsonrpc":"2.0","id":4,"method":"prompts/get","params":{"name":"nope"}}),
        );
        assert_eq!(r["error"]["code"], -32602);
    }

    #[test]
    fn origins() {
        assert!(origin_allowed(None));
        assert!(origin_allowed(Some(&"http://localhost:5173".into())));
        assert!(origin_allowed(Some(&"http://127.0.0.1".into())));
        assert!(origin_allowed(Some(&"http://[::1]:5173".into())));
        assert!(!origin_allowed(Some(&"http://[::2]:5173".into())));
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
