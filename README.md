# Figma Lite

A lightweight, read-only Figma viewer and inspector for developers, written in Rust (egui + resvg).
It does one job: look at a design and read the properties of its layers. It does not edit anything.

- **Local-first.** A file is fetched once and cached on disk. Re-opening it is offline and costs no API calls.
- **On-demand API use.** Every call is explicit (Open of an uncached file, Refresh, Render previews) and counted in the status bar.
- **Sharp at any zoom.** Frames are downloaded as SVG and rasterized locally for the current zoom level.
- **Dev-focused inspector.** Position, size, auto layout, fills, strokes, effects, typography, component props, bound variables, generated CSS and raw JSON.
- **Redlines.** Select a layer, hover another one: distances are drawn on the canvas.
- **Auto layout overlay.** Padding (pink) and gaps (hatched) of the selected auto layout frame, or of the frame
  laying out the selected layer, with their values. Gaps are measured, so `space-between` shows real distances.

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
  (macOS: `~/Library/Application Support/dev.figma-lite.figma-lite/token`).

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

## Translation

Designs are often written in the designer's language. **文A Translate** in the toolbar (or ⇧T on the canvas) shows
layer names and text in the language picked next to it (English by default):

- Canvas: each visible text layer is covered by its translation, on a pale yellow label sized to the layer.
- Layer tree: translated names; hover a row for the original.
- Inspector: translated name above the original, and the text content with its translation and a copy button.

Text is sent to Google Translate (its public web endpoint, no key) in batches, in the background, and every result is
cached in `translations/<language>.json`, so each string is translated once across all files. For English, only text with
non-ASCII letters (CJK, Thai, …) is sent; names that are already English or just numbers cost nothing. This is not a
Figma API call. Do not enable it for designs whose text must not leave your machine.

## Menu bar (macOS)

| Item | Action |
|---|---|
| File > Open URL… (⌘O) | Focus the URL field |
| File > Open Recent | Re-open a cached file (no API call) |
| File > Refresh from Figma (⌘R) | Re-fetch the open file (1 API call) |
| File > Figma Token… | Set or replace the token |

On other platforms the same actions are on the toolbar (Open, Refresh, Recent, Token).

## Cache layout

Platform cache directory (macOS: `~/Library/Caches/dev.figma-lite.figma-lite`), overridable with `FIGMA_LITE_CACHE_DIR`:

```
files/<file_key>/document.json.gz  # GET /v1/files response, gzipped
files/<file_key>/meta.json         # name, version, fetch time
files/<file_key>/svg/<node>.svgz   # one gzipped SVG per top-level frame
files/<file_key>/pages/*.json.gz   # large files only: per-page layer chunks
figma-lite.log                   # API requests, statuses, timings and Figma's error messages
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
| `cache` | On-disk gzipped cache, atomic writes, legacy migration, API call counter |
| `jobs` | Background threads for fetching and parsing (UI never blocks) |
| `model` | File JSON flattened into a node arena; hit testing |
| `render` | SVG rasterization worker pool; base + detail tiles |
| `canvas` | Viewport, tile scheduling, overlays, redlines |
| `layers` / `inspector` | Left and right panels |
| `css` / `measure` / `spacing` | CSS generation, redline distances, auto layout padding/gap areas |
| `mem` | Debounced return of freed heap to the OS |
| `translate` | Batched translation through Google Translate, cached per language |
| `menu` | Native macOS menu bar (File > Open Recent, …) |
| `fonts` | Platform UI/monospace fonts (`FIGMA_LITE_FONT` / `FIGMA_LITE_MONO_FONT` override) |

## Memory

Measured on a large file (one 139 MB page of layers, 49 rendered frames): about 0.5 GB footprint, down from about
2 GB before these measures.

- Node properties are kept as compact JSON text and parsed only for the node being inspected or drawn (a small cache of
  recent ones). Parsed `serde_json::Value` trees take about ten times the memory of the JSON. The file is streamed
  straight into the node arena, so no `Value` tree of the whole file is built either.
- Parsed SVG trees are kept in an LRU cache bounded by total SVG size (32 MB), not by count.
- After loading and rendering bursts, freed heap is handed back to the OS (`mem::request_trim`), so Activity Monitor
  shows what is actually in use.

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

## Development

```bash
cargo test
cargo clippy --all-targets
```

`FIGMA_LITE_SCREENSHOT=out.png` makes the app save a screenshot once loading settles and exit. Combined with
`FIGMA_LITE_CACHE_DIR` pointing at a prepared cache, this lets you check the UI without a token.

`FIGMA_LITE_API_BASE` points the client at a mock of the Figma API (e.g. `http://127.0.0.1:8765/v1`);
`cargo test -- --ignored` then runs the large-file flow test against it.
