# User guide

This guide covers the Framelens window in detail. For installation and a quick tour, see the [README](../README.md).

- [Canvas](#canvas)
- [Layer panel](#layer-panel)
- [Properties panel](#properties-panel)
- [Translation](#translation)
- [Menu bar and toolbar](#menu-bar-and-toolbar)
- [Moving files between computers](#moving-files-between-computers)
- [Large files](#large-files)
- [Settings](#settings)

## Canvas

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

- **Redlines.** Select a layer, then hover another one: the distances between them are drawn on the canvas.
- **Auto layout overlay.** Padding (pink) and gaps (hatched) of the selected auto layout frame, or of the frame laying
  out the selected layer, with their values. Gaps are measured, so `space-between` shows real distances. ⇧S hides and
  shows it.
- **Previews.** Until a page is rendered, frames are shown as wireframes built from the file JSON, and inspecting
  already works. **Render previews** in the banner at the top of the canvas (one API call per page) downloads every
  top-level frame of the page as SVG; they are then rasterized locally at the current zoom. The banner shows while
  frames on the current page have no preview.

## Layer panel

- **Pages** at the top: the current page is ticked, divider pages (`----`) are drawn as lines, and for large files a
  hollow dot marks pages whose layers are not loaded yet. Click the header to fold the list into the current page's
  name; drag its lower edge to resize it.
- **Layers** below, one 24 px row per layer on a fixed grid (chevron, icon, name), so names line up at every depth and
  long names end in "…" (full name on hover). Icons show the node type, auto layout direction (rows / columns / grid)
  and components in purple; hidden layers are dimmed with an eye-off mark.
- The selection fills its row and shades its children; when it is inside a collapsed layer, that layer is shaded.
  Hovering a layer on the canvas outlines its row.
- **Find** (⌘F, Ctrl+F outside macOS): layers of the current page whose name (or its translation) contains the text,
  with the match highlighted and the two parent names for context; a node id such as `12:34` jumps straight to it. Esc
  clears.
- Buttons: **Collapse all** and **Reveal selection**. Alt+click a chevron to open or close a whole subtree.

| Key (after clicking a layer) | Action |
|---|---|
| ↑ / ↓, Home / End | Previous / next, first / last layer |
| → / ← | Expand, go to first child / collapse, go to parent |
| ⌥→ / ⌥← | Expand / collapse the whole subtree |
| Enter | Zoom to the layer |

The tree is virtualized and cached: only visible rows are drawn, and the row list is rebuilt only when expansion, the
page or the loaded layers change, so pages with 100k+ layers stay smooth.

## Properties panel

- **Header** (always visible): icon and name (with its translation), chips for type, size and id, the path of parent
  layers, a **HEX / RGB / HSL** switch for every color, and buttons to copy a link to the layer in Figma and its CSS.
- **Click any value to copy it** ("Copied" confirms; right-click for more). Sizes copy with units, colors in the chosen
  format, padding as a CSS shorthand.
- **Layout**: X/Y and W/H as field pairs, with Fixed / Hug / Fill sizing; rotation in degrees; constraints, min/max.
- **Auto layout**: a diagram of padding and gap with alignment, plus direction, gap, padding and axes with their CSS.
- **Fill / Stroke / Effects**: swatches (checkerboard under transparency), gradient preview bar with each stop and the
  CSS angle, image fills, shadow and blur values as copyable chips; hidden paints are dimmed.
- **Text**: a one-line font summary, size/weight and line-height/letter-spacing (also in em), mixed-style runs, and the
  text content (and its translation) in a scrollable card.
- **Component**: main component, variant values and typed component properties; **Variables** lists bound variables.
- **CSS** with syntax colors, one declaration per line (click to copy one); **Raw JSON** with a line filter, drawn only
  where visible.

Bound variables show a small hexagon next to the value they control. Section folding is remembered while the app runs.

## Translation

Designs are often written in the designer's language. **View > Translate Text** (or ⇧T on the canvas) shows layer
names and text in the language picked in **View > Translate To** (English by default):

- Canvas: each visible text layer is covered by its translation, on a pale yellow label sized to the layer.
- Layer tree: translated names; hover a row for the original.
- Inspector: translated name above the original, and the text content with its translation and a copy button.

Target languages: English, Vietnamese, Simplified and Traditional Chinese, Japanese, Korean, Thai, Indonesian, French,
German, Spanish, Portuguese and Russian.

Translation is off by default. When it is on, text is sent to Google Translate (its public web endpoint, no key) in
batches, in the background, and every result is cached in `translations/<language>.json` in the cache directory, so
each string is translated once across all files. For English, only text with non-ASCII letters (CJK, Thai, …) is sent;
names that are already English or just numbers cost nothing. Strings without letters and strings longer than 2,000
bytes of UTF-8 (about 650 CJK or Thai characters) are never sent. This is not a Figma API call. Do not enable it for
designs whose text must not leave your machine.

## Menu bar and toolbar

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

On other platforms the same commands are on an in-window toolbar (Open, Refresh, Recent, Token, Export, Import,
Translate and a ⚙ menu for appearance and the MCP server).

The status bar shows background work in progress, the open file's version and fetch time, the API call counter and,
when the MCP server is running, its address (click to copy it).

## Moving files between computers

**File > Export…** packs the open file into a `.framelens` bundle; **File > Import…**, dropping the bundle on the window,
or `framelens path/to/file.framelens` unpacks it into the cache and opens it. The receiver needs no Figma token and
uses no API calls. Sending the Figma link works too, but then the receiver fetches everything again with their own
token and access.

### Bundle format

A bundle is a plain ZIP (entries stored as is, since they are already gzipped):

```
manifest.json          format version, file key, name, Figma version, fetch and export time, loaded pages
document.json.gz       the file (the skeleton for large files)
pages/*.json.gz        layers of the pages loaded on the exporting computer
svg/*.svgz             frame previews (optional: unticked, the bundle is much smaller but pages must be rendered again)
translations/<l>.json  cached translations of this file's text
```

It never contains the Figma token, but anyone who gets it can view the design, even without access in Figma. Exact
layer SVGs fetched through MCP (`get_node_svg` with `allow_api: true`) are not included.

Importing treats bundles as untrusted: only the entry names above are extracted, sizes are capped, and the file key is
validated before it becomes a folder name. A bundle older than the copy already cached asks before replacing it. The
same version is merged (the receiver keeps pages and previews they already had).

## Large files

Figma refuses to return very large files in one response (`400 Request too large`). When that happens Framelens
switches to a partial mode for that file:

| Action | API calls |
|---|---|
| First open: the refused full request + a skeleton (`depth=2`: pages and top-level frames) | 2 |
| **Load layers** for a page (`?ids=<top-level nodes>`, halved automatically while still too large) | 1 or more |
| Refresh (goes straight to the skeleton; loaded pages are kept if the version is unchanged) | 1 |

Top-level frames of every page are inspectable from the skeleton; deeper layers appear once their page is loaded.
Pages whose layers are not loaded yet are marked with a hollow dot in the page list.

After a Refresh, previews are kept if the file version did not change, and cleared if it did.

## Settings

Preferences are kept in `settings.json` in the platform config directory (macOS:
`~/Library/Application Support/dev.framelens.framelens/`), next to the saved token:

| Key | Default | Meaning |
|---|---|---|
| `theme` | `"system"` | `"system"`, `"light"` or `"dark"` |
| `mcp` | `true` | Run the MCP server |
| `mcp_port` | `3850` | MCP server port |

An invalid value falls back to its default without resetting the others. The translation switch and language are
stored separately, in `translations/settings.json` in the cache directory.
