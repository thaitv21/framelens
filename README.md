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
| Esc | Select parent |

## Cache layout

Platform cache directory (macOS: `~/Library/Caches/dev.figma-lite.figma-lite`), overridable with `FIGMA_LITE_CACHE_DIR`:

```
files/<file_key>/document.json   # raw GET /v1/files response
files/<file_key>/meta.json       # name, version, fetch time
files/<file_key>/svg/<node>.svg  # one SVG per top-level frame
usage.json                       # API call counter for the current month
```

Delete a folder under `files/` to forget a file.

## Architecture

| Module | Role |
|---|---|
| `figma_url` | Parse file URLs, branch URLs and `node-id` |
| `api` | Blocking REST client; readable errors for 403/404/429 |
| `cache` | On-disk cache, atomic writes, API call counter |
| `jobs` | Background threads for fetching and parsing (UI never blocks) |
| `model` | File JSON flattened into a node arena; hit testing |
| `render` | SVG rasterization worker pool; base + detail tiles |
| `canvas` | Viewport, tile scheduling, overlays, redlines |
| `layers` / `inspector` | Left and right panels |
| `css` / `measure` / `spacing` | CSS generation, redline distances, auto layout padding/gap areas |
| `fonts` | Platform UI/monospace fonts (`FIGMA_LITE_FONT` / `FIGMA_LITE_MONO_FONT` override) |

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
