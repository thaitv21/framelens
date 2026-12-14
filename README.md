# Framelens

A lightweight, read-only Figma viewer and inspector for developers, written in Rust (egui + resvg).
It does one job: look at a design and read the properties of its layers. It does not edit anything.

- **Local-first.** A file is fetched once and cached on disk. Re-opening it is offline and costs no API calls.
- **On-demand API use.** Every call is explicit (Open of an uncached file, Refresh, Render previews) and counted in the status bar.
- **Sharp at any zoom.** Frames are downloaded as SVG and rasterized locally for the current zoom level.
- **Dev-focused inspector.** Position, size, auto layout, fills, strokes, effects, typography, component props, bound variables, generated CSS and raw JSON.
- **Redlines.** Select a layer, hover another one: distances are drawn on the canvas.
- **Auto layout overlay.** Padding (pink) and gaps (hatched) of the selected auto layout frame, or of the frame
  laying out the selected layer, with their values. Gaps are measured, so `space-between` shows real distances.
- **Translation.** Layer names and text shown in your language (see below).
- **MCP server.** AI agents read the open file and selection over localhost (see below).
- **Export / import.** Pack a cached file into one `.framelens` bundle and open it on another computer with no token
  and no API calls (see below).
- **Light, dark or system theme**, and a native macOS menu bar.

## Formerly Figma Lite

The app was called Figma Lite. On first start, Framelens moves the old settings, token and cache
(`dev.figma-lite.figma-lite` folders) to its own, so nothing is fetched or entered again. Bundles exported as
`.figlite` still import, and the old `FIGMA_LITE_*` environment variables still work. An MCP client registered under
the old name keeps working (same address); re-register it as `framelens` if you like.

## Build and run

```bash
cargo run --release
```

Open a file directly:

```bash
cargo run --release -- "https://www.figma.com/design/<FILE_KEY>/<name>?node-id=1-2"
```

The `node-id` part is optional; when present, the node is selected and zoomed to.

### Token

Create a personal access token in Figma (Settings → Security → Personal access tokens) with read access to file content, then either:

- set `FIGMA_TOKEN` in the environment (takes priority), or
- paste it in the app's **Token** dialog. It is saved with `0600` permissions in the platform config directory
  (macOS: `~/Library/Application Support/dev.framelens.framelens/token`).

## API budget

| Action | API calls |
|---|---|
| Open a file that is already cached | 0 |
| Open an uncached file / **Refresh** (`GET /v1/files/:key`) | 1 |
| **Render previews** for one page (`GET /v1/images/:key?format=svg`) | 1 per page, batched (very large pages may need more than one) |
| Downloading the rendered SVGs (CDN links) | 0 |

Inspecting works without previews: until a page is rendered, frames are shown as wireframes built from the JSON.

### Large files

Figma refuses to return very large files in one response (`400 Request too large`). When that happens the app
switches to a partial mode for that file:

| Action | API calls |
|---|---|
| First open: the refused full request + a skeleton (`depth=2`: pages and top-level frames) | 2 |
| **Load layers** for a page (`?ids=<top-level nodes>`, halved automatically while still too large) | 1 or more |
| Refresh (goes straight to the skeleton; loaded pages are kept if the version is unchanged) | 1 |

Top-level frames of every page are inspectable from the skeleton; deeper layers appear once their page is loaded.
After a Refresh, previews are kept if the file version did not change, and cleared if it did.

The counter in the status bar ("API calls this month") is tracked locally by this app.

## Canvas controls

| Input | Action |
|---|---|
| Drag | Pan |
| Scroll / trackpad | Pan |
| Pinch, ⌘/Ctrl + scroll | Zoom around the pointer |
| Click | Select the deepest layer under the pointer |
| Double-click (canvas or layer tree) | Zoom to that layer |
| ⇧1 / ⇧2 / ⇧0 | Fit page / fit selection / 100% |
| ⇧S | Toggle the auto layout spacing overlay |
| ⇧T | Toggle translations |
| Esc | Select parent |

## Layer panel

- **Pages** at the top: the current page is ticked, divider pages (`----`) are drawn as lines, and for large files a
  hollow dot marks pages whose layers are not loaded yet. Click the header to fold the list into the current page's
  name; drag its lower edge to resize it.
- **Layers** below, one 24 px row per layer on a fixed grid (chevron, icon, name), so names line up at every depth and
  long names end in "…" (full name on hover). Icons show the node type, auto layout direction (rows / columns / grid)
  and components in purple; hidden layers are dimmed with an eye-off mark.
- The selection fills its row and shades its children; when it is inside a collapsed layer, that layer is shaded.
  Hovering a layer on the canvas outlines its row.
- **Find** (⌘F): layers of the current page whose name (or its translation) contains the text, with the match
  highlighted and the two parent names for context; a node id such as `12:34` jumps straight to it. Esc clears.
- Buttons: **Collapse all** and **Reveal selection**. Alt+click a chevron to open or close a whole subtree.

| Key (after clicking a layer) | Action |
|---|---|
| ↑ / ↓, Home / End | Previous / next, first / last layer |
| → / ← | Expand, go to first child / collapse, go to parent |
| ⌥→ / ⌥← | Expand / collapse the whole subtree |
| Enter | Zoom to the layer |

The tree is virtualized and cached: only visible rows are drawn, and the row list is rebuilt only when expansion,
the page or the loaded layers change, so pages with 100k+ layers stay smooth.

## Properties panel

- **Header** (always visible): icon and name (with its translation), chips for type, size and id, the path of parent
  layers, a **HEX / RGB / HSL** switch for every colour, and buttons to copy a link to the layer in Figma and its CSS.
- **Click any value to copy it** ("Copied" confirms; right-click for more). Sizes copy with units, colours in the
  chosen format, padding as a CSS shorthand.
- **Layout**: X/Y and W/H as field pairs, with Fixed / Hug / Fill sizing; rotation in degrees; constraints, min/max.
- **Auto layout**: a diagram of padding and gap with alignment, plus direction, gap, padding and axes with their CSS.
- **Fill / Stroke / Effects**: swatches (checkerboard under transparency), gradient preview bar with each stop and the
  CSS angle, image fills, shadow and blur values as copyable chips; hidden paints are dimmed.
- **Text**: a one-line font summary, size/weight and line-height/letter-spacing (also in em), mixed-style runs, and the
  text content (and its translation) in a scrollable card.
- **Component**: main component, variant values and typed component properties; **Variables** lists bound variables.
- **CSS** with syntax colours, one declaration per line (click to copy one); **Raw JSON** with a line filter, drawn only
  where visible.

Bound variables show a small hexagon next to the value they control. Section folding is remembered while the app runs.

## Translation

Designs are often written in the designer's language. **View > Translate Text** (or ⇧T on the canvas) shows layer
names and text in the language picked in **View > Translate To** (English by default):

- Canvas: each visible text layer is covered by its translation, on a pale yellow label sized to the layer.
- Layer tree: translated names; hover a row for the original.
- Inspector: translated name above the original, and the text content with its translation and a copy button.

Text is sent to Google Translate (its public web endpoint, no key) in batches, in the background, and every result is
cached in `translations/<language>.json`, so each string is translated once across all files. For English, only text with
non-ASCII letters (CJK, Thai, …) is sent; names that are already English or just numbers cost nothing. This is not a
Figma API call. Do not enable it for designs whose text must not leave your machine.

## Menu bar (macOS)

On macOS every command is in the menu bar and the window has no toolbar:

| Item | Action |
|---|---|
| Framelens > Figma Token… | Set or replace the token |
| Framelens > MCP Server | Start or stop the MCP server |
| File > Open URL… (⌘O) | Open a file by URL or key |
| File > Open Recent | Re-open a cached file (no API call) |
| File > Refresh from Figma (⌘R) | Re-fetch the open file (1 API call) |
| File > Export… (⌘E) | Save the open file as a `.framelens` bundle |
| File > Import… (⌘I) | Add a `.framelens` bundle to the cache and open it |
| View > Translate Text, Translate To | Translation on/off and its language |
| View > Appearance | System, Light or Dark |

On Windows and Linux the same commands are on an in-window toolbar. Preferences are kept in `settings.json` in the
config directory.

## Moving files between computers

**File > Export…** packs the open file into a `.framelens` bundle; **File > Import…**, dropping the bundle on the window,
or `framelens path/to/file.framelens` unpacks it into the cache and opens it. The receiver needs no Figma token and
uses no API calls. Sending the Figma link works too, but then the receiver fetches everything again with their own
token and access.

A bundle is a plain ZIP (entries stored as is, since they are already gzipped):

```
manifest.json          format version, file key, name, Figma version, fetch and export time, loaded pages
document.json.gz       the file (the skeleton for large files)
pages/*.json.gz        layers of the pages loaded on the exporting computer
svg/*.svgz             frame previews (optional: unticked, the bundle is much smaller but pages must be rendered again)
translations/<l>.json  cached translations of this file's text
```

It never contains the Figma token, but anyone who gets it can view the design, even without access in Figma.
Importing treats bundles as untrusted: only the entry names above are extracted, sizes are capped, and a bundle older
than the copy already cached asks before replacing it. The same version is merged (the receiver keeps pages and
previews they already had).

## MCP server

Framelens serves the file it has open to AI agents (Claude Code, Cursor, …) over MCP at
`http://127.0.0.1:3850/mcp` (Streamable HTTP, JSON responses). Agents see what is cached: the only Figma API call
is `get_node_svg` with `allow_api: true` (one call per layer, then cached). The status bar shows the address (click to
copy it).

```bash
claude mcp add --transport http framelens http://127.0.0.1:3850/mcp
```

| Tool | Returns |
|---|---|
| `get_current_file` | File name, version, pages (and whether their layers are loaded), current page, selection |
| `get_selection` | The selected layer: bounds, text, CSS, auto layout, component, styles, children (`depth`, `raw`) |
| `get_node` | The same for any `node_id` (`12:34`, or `12-34` from a URL) |
| `search_nodes` | Layers whose name or text contains `query`, optionally by `type` and across pages |
| `get_node_image` | A PNG of a layer, cut from its frame's cached preview (`scale`, max 2048 px) |
| `get_layout_tree` | A compact tree of a screen or component for writing code: auto layout, sizes, fills, radius, effects as CSS, text and fonts, components; defaults left out, hidden layers skipped, vector artwork folded into `icon` leaves. About 10× smaller than `get_node` |
| `get_node_svg` | SVG markup of a layer (icons, illustrations) taken from the cached preview; `allow_api: true` fetches the exact vector from Figma (1 API call) and caches it |
| `list_cached_files` | Files cached on this computer |

A typical request to an agent: "implement the layer selected in Framelens as a React component" — it reads the
structure with `get_layout_tree`, looks at `get_node_image`, and takes icons from `get_node_svg`.

`get_node_svg` needs no API call when the layer can be cut out of its frame's cached SVG. Previews rendered from now on
mark every element with its layer id, so layers are cut out exactly; older previews have no ids, so the frame is
cropped to the layer (keeping only the elements that overlap it, which may include a background). The response says
which one it is.

The server also tells connected agents this workflow (read the tree, look at the image, take icons as SVG, reuse
the project's components and tokens, compare), and offers it as an MCP prompt: in Claude Code, type
`/mcp__framelens__implement_design` (optional arguments: framework, node_id, target).

### Skill template for frontend repositories

[`skills/implement-from-framelens/SKILL.md`](skills/implement-from-framelens/SKILL.md) is a Claude Code skill that
encodes the same workflow plus a **Team conventions** section (framework, styling, design tokens, component library,
icon folder, naming). Copy it into a frontend repository and fill in the TODO lines:

```bash
mkdir -p <frontend-repo>/.claude/skills && cp -r skills/implement-from-framelens <frontend-repo>/.claude/skills/
```

Agents working in that repository then follow the team's conventions whenever they build UI from Framelens. Lines
left as TODO are inferred from the code.

It listens on the loopback interface only and rejects requests whose `Origin` is not localhost, so web pages cannot
read designs through it. Turn it off in **Framelens > MCP Server**; change the port with `mcp_port` in `settings.json`.

## Cache layout

Platform cache directory (macOS: `~/Library/Caches/dev.framelens.framelens`), overridable with `FRAMELENS_CACHE_DIR`:

```
files/<file_key>/document.json.gz  # GET /v1/files response, gzipped
files/<file_key>/meta.json         # name, version, fetch time
files/<file_key>/svg/<node>.svgz   # one gzipped SVG per top-level frame
files/<file_key>/pages/*.json.gz   # large files only: per-page layer chunks
framelens.log                   # API requests, statuses, timings and Figma's error messages
usage.json                       # API call counter for the current month
translations/<language>.json     # cached translations (source text -> translation)
```

Delete a folder under `files/` to forget a file. Layer JSON shrinks about 7x when gzipped; SVGs less, because embedded
bitmaps are already compressed. Caches written uncompressed by older builds are converted on the next open, with no
API calls.

## Architecture

| Module | Role |
|---|---|
| `figma_url` | Parse file URLs, branch URLs and `node-id` |
| `api` | Blocking REST client; readable errors for 403/404/429 |
| `bundle` | `.framelens` export and import |
| `cache` | On-disk gzipped cache, atomic writes, legacy migration, API call counter |
| `jobs` | Background threads for fetching and parsing (UI never blocks) |
| `model` | File JSON flattened into a node arena; hit testing |
| `render` | SVG rasterization worker pool; base + detail tiles |
| `canvas` | Viewport, tile scheduling, overlays, redlines |
| `layers` / `inspector` | Left and right panels |
| `css` / `measure` / `spacing` | CSS generation, redline distances, auto layout padding/gap areas |
| `mem` | Debounced return of freed heap to the OS |
| `translate` | Batched translation through Google Translate, cached per language |
| `mcp` | MCP server (Streamable HTTP on localhost) |
| `style` | Light and dark palettes, spacing |
| `menu` | Native macOS menu bar (File > Open Recent, …) |
| `icon` | App icon: `assets/icon.svg` rasterized at startup for the window, Dock and About panel |
| `fonts` | Platform UI/monospace fonts (`FRAMELENS_FONT` / `FRAMELENS_MONO_FONT` override) |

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
  itself once at startup, same pid). Otherwise the blocks freed while parsing stay in the footprint for a minute or
  two (about 700 MB instead of 390 MB), out of reach of the trim above.

Loading a 100+ MB page still peaks around 1.4 GB briefly while it is parsed.

## Rendering

Rendering keeps two tiles per visible frame: a small whole-frame tile that is always shown, and a detail tile of only
the visible region at the current zoom, re-rendered ~120 ms after panning/zooming stops.

## Limitations

- Read-only by design. No comments, prototypes or Dev Mode annotations.
- Previews are Figma's SVG export: some effects (background blur, newer effects such as noise or progressive blur) can
  differ slightly from the Figma canvas. Raster image fills stay raster.
- Instances of the same component are inspected from the file JSON; library components from other files show their
  id when the name is not in this file.
- The generated CSS is a starting point, not a layout engine (no positioning).

## App icon

`assets/icon.svg` is the only source: a glass lens resting on the corner of a frame and magnifying it ("frame" +
"lens"), on a blue-to-indigo rounded square, with a solid white rim so the lens still reads at Dock and Finder sizes.
It is rendered with resvg at startup (window and Dock icon, About panel), so editing the SVG is enough. It is original
artwork and deliberately does not use Figma's logo.

## Development

```bash
cargo test
cargo clippy --all-targets
```

`FRAMELENS_SCREENSHOT=out.png` makes the app save a screenshot once loading settles and exit. Combined with
`FRAMELENS_CACHE_DIR` pointing at a prepared cache, this lets you check the UI without a token.

`FRAMELENS_API_BASE` points the client at a mock of the Figma API (e.g. `http://127.0.0.1:8765/v1`);
`cargo test -- --ignored` then runs the large-file flow test against it.

## License

Licensed under the [Apache License, Version 2.0](LICENSE).

Framelens is an independent project. It is not affiliated with, endorsed by or sponsored by Figma, Inc. "Figma" is a
trademark of Figma, Inc., used here only to say which files the app reads.
