# Architecture

How Framelens is put together: modules, the on-disk cache, rendering and memory. For building and testing, see
[development.md](development.md).

Framelens is a single native binary written in Rust: [egui/eframe](https://github.com/emilk/egui) for the UI,
[resvg](https://github.com/linebender/resvg) to rasterize SVG previews, and a blocking REST client on background
threads for the Figma API. On macOS it adds a native menu bar ([muda](https://github.com/tauri-apps/muda),
objc2) and allocator tuning.

## Modules

| Module | Role |
|---|---|
| `app` | Application state, top bar and status bar, glue between panels and background jobs |
| `figma_url` | Parse file URLs, branch URLs and `node-id` |
| `api` | Blocking REST client; readable errors for 403/404/429 |
| `bundle` | `.framelens` export and import |
| `cache` | On-disk gzipped cache, atomic writes, legacy migration, API call counter |
| `config` | Config and cache locations, token, settings, migration from the former name |
| `jobs` | Background threads for fetching and parsing (UI never blocks) |
| `progress` | Progress of background jobs and the `framelens.log` file |
| `model` | File JSON flattened into a node arena; hit testing |
| `render` | SVG rasterization worker pool; base + detail tiles |
| `canvas` | Viewport, tile scheduling, overlays, redlines |
| `layers` / `inspector` | Left and right panels |
| `css` / `measure` / `spacing` | CSS generation, redline distances, auto layout padding/gap areas |
| `codegen` | Compact layout tree for AI agents (MCP `get_layout_tree`) |
| `svgcut` | One layer's SVG cut out of its frame's cached SVG (MCP `get_node_svg`) |
| `mem` | Debounced return of freed heap to the OS |
| `translate` | Batched translation through Google Translate, cached per language |
| `mcp` | MCP server (Streamable HTTP on localhost) |
| `style` | Light and dark palettes, spacing |
| `menu` | Native macOS menu bar (File > Open Recent, …) |
| `icon` | App icon: `assets/icon.svg` rasterized at startup for the window, Dock and About panel |
| `fonts` | Platform UI/monospace fonts (`FRAMELENS_FONT` / `FRAMELENS_MONO_FONT` override) |

## Cache layout

Platform cache directory (macOS: `~/Library/Caches/dev.framelens.framelens`), overridable with `FRAMELENS_CACHE_DIR`:

```
files/<file_key>/document.json.gz       # GET /v1/files response, gzipped
files/<file_key>/meta.json              # name, version, fetch time
files/<file_key>/svg/<node>.svgz        # one gzipped SVG per top-level frame
files/<file_key>/svg/nodes/<node>.svgz  # exact layer SVGs fetched through MCP get_node_svg (allow_api)
files/<file_key>/pages/*.json.gz        # large files only: per-page layer chunks
framelens.log                           # API requests, statuses, timings and Figma's error messages
usage.json                              # API call counter for the current month
translations/<language>.json            # cached translations (source text -> translation)
translations/settings.json              # translation on/off and target language
```

Delete a folder under `files/` to forget a file. Layer JSON shrinks about 7x when gzipped; SVGs less, because embedded
bitmaps are already compressed. Caches written uncompressed by older builds are converted on the next open, with no API
calls.

The config directory (macOS: `~/Library/Application Support/dev.framelens.framelens`) holds the `token` (saved with
`0600` permissions) and `settings.json`.

## API usage

| Action | API calls |
|---|---|
| Open a file that is already cached | 0 |
| Open an uncached file / **Refresh** (`GET /v1/files/:key`) | 1 |
| **Render previews** for one page (`GET /v1/images/:key?format=svg`) | 1 per page, batched (very large pages may need more than one) |
| Downloading the rendered SVGs (CDN links) | 0 |

Previews are requested with `svg_include_node_id`, so every element carries its layer id; this is what lets MCP cut out
exact layer SVGs later without another call. Large files use a partial mode (a `depth=2` skeleton, then pages loaded
with `?ids=`, halving the batch while Figma still answers `400 Request too large`); see
[Large files](user-guide.md#large-files).

The counter in the status bar ("API calls this month") is tracked locally in `usage.json`.

## Rendering

Rendering keeps two tiles per visible frame: a small whole-frame tile that is always shown, so panning never reveals
blank areas, and a detail tile of only the visible region at the current zoom, re-rendered ~120 ms after
panning/zooming stops. Rasterization runs on a small worker pool, off the UI thread.

## Memory

Measured on a large file (one 139 MB page of layers, 52 rendered frames): about 390 MB footprint as soon as it has
loaded, down from about 2 GB before these measures. Idle CPU is 0%, MCP server included.

- Node properties are kept as compact JSON text and parsed only for the node being inspected or drawn (a small cache of
  recent ones). Parsed `serde_json::Value` trees take about ten times the memory of the JSON. The file is streamed
  straight into the node arena, so no `Value` tree of the whole file is built either.
- Parsed SVG trees are kept in an LRU cache bounded by total SVG size (32 MB), not by count.
- After loading and rendering bursts, freed heap is handed back to the OS (`mem::request_trim`), so Activity Monitor
  shows what is actually in use.
- On macOS the allocator's cache of freed large blocks is turned off (`MallocLargeCache=0`, set by the app re-executing
  itself once at startup, same pid). Otherwise the blocks freed while parsing stay in the footprint for a minute or two
  (about 700 MB instead of 390 MB), out of reach of the trim above. A `MallocLargeCache` value already set in the
  environment is respected.

Loading a 100+ MB page still peaks around 1.4 GB briefly while it is parsed.

## App icon

`assets/icon.svg` is the only source: a glass lens resting on the corner of a frame and magnifying it ("frame" +
"lens"), on a blue-to-indigo rounded square, with a solid white rim so the lens still reads at Dock and Finder sizes.
It is rendered with resvg at startup (window and Dock icon, About panel), so editing the SVG is enough. It is original
artwork and deliberately does not use Figma's logo.
