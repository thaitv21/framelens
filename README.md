<div align="center">

<img src="assets/icon.svg" width="128" alt="Framelens icon">

# Framelens

**A fast, read-only Figma viewer and inspector for developers.**

[![CI](https://github.com/thaitv21/framelens/actions/workflows/ci.yml/badge.svg)](https://github.com/thaitv21/framelens/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Built with Rust](https://img.shields.io/badge/built%20with-Rust-orange?logo=rust)](https://www.rust-lang.org)
[![Platform: macOS](https://img.shields.io/badge/platform-macOS-lightgrey?logo=apple)](#install)
[![Latest release](https://img.shields.io/github/v/release/thaitv21/framelens)](https://github.com/thaitv21/framelens/releases/latest)
[![MCP server](https://img.shields.io/badge/MCP-server-8A2BE2)](docs/mcp.md)

</div>

Framelens opens a Figma file, shows it on a zoomable canvas and lets you read the properties of every layer: sizes,
auto layout, colors, typography, components, variables and generated CSS. It does one job, looking at a design, and
does not edit anything.

It is built for developers who implement designs and want the numbers without a heavy browser tab, without Dev Mode,
and without spending Figma API calls every time they look at a file. It also serves the open file to AI coding agents
over [MCP](https://modelcontextprotocol.io) (the Model Context Protocol, which Claude Code, Cursor and similar tools use
to read outside data), so an agent can read the exact layout of the layer you selected.

- **Read-only.** Nothing is ever written back to Figma.
- **Local-first.** A file is fetched once and cached on disk. Re-opening it works offline and costs no API calls.
- **Few API calls.** Every call is explicit (opening an uncached file, Refresh, Render previews) and counted in the
  status bar.
- **Fast.** A native Rust app (egui + resvg): background loading, a virtualized layer tree that stays smooth with 100k+
  layers, and SVG previews rasterized locally at the current zoom.
- **Private.** Your token stays on your machine, the MCP server listens on localhost only, and nothing is sent anywhere
  else unless you turn on translation.

<!-- ![Framelens screenshot](docs/screenshot.png) -->

## Features

**Viewing**

- **Sharp at any zoom.** Frames are downloaded once as SVG and rasterized locally for the current zoom level.
- **Works before previews exist.** Until a page is rendered, frames are drawn as wireframes built from the file JSON.
- **Large files.** Files too large for Figma to return in one response open in a partial mode that loads layers page
  by page.
- **Light, dark or system theme**, and a native macOS menu bar.

**Inspecting**

- **Dev-focused properties panel.** Position, size, auto layout, fills, strokes, effects, typography, component props,
  bound variables, generated CSS and raw JSON. Click any value to copy it.
- **Redlines.** Select a layer, hover another one: distances are drawn on the canvas.
- **Auto layout overlay.** Padding (pink) and gaps (hatched) of the selected auto layout frame, or of the frame laying
  out the selected layer, with their values. Gaps are measured, so `space-between` shows real distances.
- **Fast layer tree.** Pages, layers, Find by name or node id, and full keyboard navigation.
- **Translation.** Layer names and text shown in your language, for designs written in another one.

**Sharing and automation**

- **MCP server.** AI agents (Claude Code, Cursor, …) read the open file and selection over localhost.
- **Export / import.** Pack a cached file into one `.framelens` bundle and open it on another computer with no token
  and no API calls.

## Getting started

### Install

**Download the app (macOS 11 or newer, Apple silicon and Intel).** Get `Framelens-<version>-macos-universal.zip` from
the [latest release](https://github.com/thaitv21/framelens/releases/latest), unzip it and move **Framelens.app** to
Applications.

The app is signed ad hoc but not notarized by Apple, so macOS blocks the first launch. Open it once, then go to
**System Settings → Privacy & Security** and click **Open Anyway**. Alternatively, clear the download flag in a
terminal:

```bash
xattr -dr com.apple.quarantine /Applications/Framelens.app
```

**Or build from source.** You need:

- **Rust 1.95 or newer** (the crate uses the 2024 edition, and egui/eframe 0.38 require Rust 1.95). Install it with
  [rustup](https://rustup.rs).
- **Xcode Command Line Tools** (`xcode-select --install`), for the C compiler and linker that Cargo uses on macOS.

```bash
cargo install --locked --git https://github.com/thaitv21/framelens
framelens
```

This puts a `framelens` binary in `~/.cargo/bin` (on your `PATH` after rustup); start it from a terminal. Or clone the
repository and run it from there:

```bash
git clone https://github.com/thaitv21/framelens
cd framelens
cargo run --release
```

`scripts/bundle-macos.sh` builds the same `Framelens.app` and zip as the release (see
[docs/development.md](docs/development.md#packaging-the-macos-app)).

**Platforms.** Framelens is developed on macOS, which is where the native menu bar and memory tuning live. On other
systems the code builds an in-window toolbar instead of the menu bar, but Windows and Linux are not supported platforms
yet; reports and fixes are welcome.

You also need **a Figma personal access token** with read access to file content (see below), except to open a
`.framelens` bundle.

### Add your Figma token

In Figma, open the account menu (your name, top left) → **Settings** → **Security** → **Personal access tokens** →
**Generate new token**. Pick an expiration and set **File content** to **Read-only** (API scope `file_content:read`);
no other scope is needed. Copy the token: Figma shows it only once. Then either:

- paste it in the **Figma access token** window, which opens by itself on first launch (later: **Framelens > Figma
  Token…**, or **Add token…** on the start screen), and click **Save**. It is saved with `0600` permissions in the
  platform config directory (macOS: `~/Library/Application Support/dev.framelens.framelens/token`), or
- set `FIGMA_TOKEN` in the environment. It takes priority over the saved token.

The token is only sent to the Figma API. It is never included in exported bundles.

### Open a file

Paste a Figma file URL or file key in **File > Open URL…** (⌘O), or pass it on the command line:

```bash
framelens "https://www.figma.com/design/<FILE_KEY>/<name>?node-id=1-2"
# the downloaded app:
/Applications/Framelens.app/Contents/MacOS/framelens "https://www.figma.com/design/<FILE_KEY>/<name>?node-id=1-2"
# or, from a clone:
cargo run --release -- "https://www.figma.com/design/<FILE_KEY>/<name>?node-id=1-2"
```

The `node-id` part is optional; when present, that layer is selected and zoomed to. `/file/`, `/proto/` and branch
URLs work too. Re-open a cached file at any time from **File > Open Recent**, with no API call.

The first open of a file costs one API call. To see real previews instead of wireframes, click **Render previews**
in the banner at the top of the canvas (one API call per page).

## Usage

### Canvas

| Input | Action |
|---|---|
| Drag | Pan |
| Scroll / trackpad | Pan |
| Pinch, ⌘/Ctrl + scroll | Zoom around the pointer |
| Click | Select the deepest layer under the pointer |
| Double-click (canvas or layer tree) | Zoom to that layer |
| Hover another layer | Show redline distances from the selection |

### Keyboard shortcuts

| Keys | Where | Action |
|---|---|---|
| ⇧1 / ⇧2 / ⇧0 | Canvas | Fit page / fit selection / 100% |
| ⇧S | Canvas | Toggle the auto layout spacing overlay |
| ⇧T | Canvas | Toggle translations |
| Esc | Canvas | Select parent |
| ⌘F (Ctrl+F) | Layer panel | Find layers; Esc clears |
| ↑ / ↓, Home / End | Layer tree | Previous / next, first / last layer |
| → / ← | Layer tree | Expand, go to first child / collapse, go to parent |
| ⌥→ / ⌥← | Layer tree | Expand / collapse the whole subtree |
| Enter | Layer tree | Zoom to the layer |
| ⌘O / ⌘R | macOS menu | Open URL / Refresh from Figma |
| ⌘E / ⌘I | macOS menu | Export / Import a `.framelens` bundle |

Layer tree keys work after clicking a layer in the tree.

### Layer panel

**Pages** sit on top of the **Layers** tree. Icons show the node type, auto layout direction and components; hidden
layers are dimmed. **Find** (⌘F) searches layer names and their translations on the current page, and a node id such
as `12:34` jumps straight to that layer. **Collapse all** and **Reveal selection** keep the tree tidy, and Alt+click on
a chevron opens or closes a whole subtree. See the [user guide](docs/user-guide.md#layer-panel) for every detail.

### Properties panel

The header shows the layer's name, type, size, id and parent path, a **HEX / RGB / HSL** switch for every color, and
buttons to copy a link to the layer in Figma and its CSS. Below it are Layout, Auto layout (with a padding and gap
diagram), Fill / Stroke / Effects, Text, Component, Variables, CSS and Raw JSON sections.

**Click any value to copy it**: sizes copy with units, colors in the chosen format, padding as a CSS shorthand.
Details are in the [user guide](docs/user-guide.md#properties-panel).

### Translation

Designs are often written in the designer's language. **View > Translate Text** (or ⇧T on the canvas) shows layer
names and text in the language picked in **View > Translate To** (English by default): on the canvas, in the layer
tree and in the properties panel. Translation is off until you turn it on.

> [!NOTE]
> When translation is on, text is sent to Google Translate (its public web endpoint, no key) in batches. Results are
> cached locally, so each string is sent once. This is not a Figma API call. Do not enable it for designs whose text
> must not leave your machine.

### Moving files between computers

**File > Export…** (⌘E) packs the open file into a `.framelens` bundle. On the other computer, **File > Import…**
(⌘I), dropping the bundle on the window, or `framelens path/to/file.framelens` adds it to the cache and opens it. The
receiver needs no Figma token and uses no API calls.

A bundle never contains your token, but anyone who gets it can view the design, even without access in Figma. See the
[bundle format](docs/user-guide.md#bundle-format) for what is inside and how imports are checked.

## Use with AI agents (MCP)

Framelens serves the file it has open to AI agents over [MCP](https://modelcontextprotocol.io) at
`http://127.0.0.1:3850/mcp`. Select a layer in Framelens and ask your agent to build it: the agent reads the layout,
looks at the rendered layer, and takes icons as SVG, all from the local cache. The status bar shows the address
(click to copy it).

Register it with Claude Code:

```bash
claude mcp add --transport http framelens http://127.0.0.1:3850/mcp
```

| Tool | Returns |
|---|---|
| `get_current_file` | File name, version, pages (and whether their layers are loaded), current page, selection |
| `get_selection` | The selected layer: bounds, text, CSS, auto layout, component, styles, children |
| `get_node` | The same for any `node_id` (`12:34`, or `12-34` from a URL) |
| `search_nodes` | Layers whose name or text contains `query`, optionally by `type` and across pages |
| `get_node_image` | A PNG of a layer, cut from its frame's cached preview |
| `get_layout_tree` | A compact tree of a screen or component for writing code, about 10× smaller than `get_node` |
| `get_node_svg` | SVG markup of a layer (icons, illustrations), from the cached preview or, on request, from Figma |
| `list_cached_files` | Files cached on this computer |

A typical request: "implement the layer selected in Framelens as a React component". The agent reads the structure
with `get_layout_tree`, looks at `get_node_image`, and takes icons from `get_node_svg`. Click **Render previews** on the
page first (one API call): `get_node_image` and `get_node_svg` cut their output from those previews.

- **Prompt.** The server offers this workflow as an MCP prompt. In Claude Code, type
  `/mcp__framelens__implement_design` (optional arguments: `framework`, `node_id`, `target`).
- **Skill template.** [`skills/implement-from-framelens`](skills/implement-from-framelens/SKILL.md) is a Claude Code
  skill with the same workflow plus a **Team conventions** section. From a clone of this repository, copy it into a
  frontend repository and fill in the TODO lines (after `cargo install`, download it as shown in the
  [MCP reference](docs/mcp.md#skill-template-for-frontend-repositories)):

  ```bash
  mkdir -p <frontend-repo>/.claude/skills && cp -r skills/implement-from-framelens <frontend-repo>/.claude/skills/
  ```

The tools never call the Figma API, except `get_node_svg` with `allow_api: true` (one call per layer, then cached).
The server listens on the loopback interface only and rejects requests from web pages that are not on localhost. Turn
it off in **Framelens > MCP Server**.

The full reference (every argument, layout tree fields, exact vs. cropped SVGs, other clients) is in
[docs/mcp.md](docs/mcp.md).

## API budget and privacy

Framelens spends Figma API calls only when you ask for them:

| Action | API calls |
|---|---|
| Open a file that is already cached | 0 |
| Open an uncached file / **Refresh** (`GET /v1/files/:key`) | 1 |
| **Render previews** for one page (`GET /v1/images/:key?format=svg`) | 1 per page, batched (very large pages may need more than one) |
| Downloading the rendered SVGs (CDN links) | 0 |
| Inspecting, searching, exporting, importing, other MCP tools | 0 |
| MCP `get_node_svg` with `allow_api: true` | 1 per layer, then cached |

Very large files need one extra call on first open and one or more per page whose layers you load; see
[Large files](docs/user-guide.md#large-files). The counter in the status bar ("API calls this month") is tracked
locally by the app.

What stays on your machine:

- The token, saved with `0600` permissions or read from `FIGMA_TOKEN`, and sent only to the Figma API.
- Cached files, previews and translations, in the platform cache directory (macOS:
  `~/Library/Caches/dev.framelens.framelens`). See the [cache layout](docs/architecture.md#cache-layout).
- Everything the MCP server returns: it only answers on `127.0.0.1` and refuses requests from non-local web pages.

Besides the Figma API and the CDN links it returns for rendered previews, the only network traffic is Google Translate,
and only while translation is turned on.

## Limitations

- Read-only by design. No comments, prototypes or Dev Mode annotations.
- Previews are Figma's SVG export: some effects (background blur, newer effects such as noise or progressive blur) can
  differ slightly from the Figma canvas. Raster image fills stay raster.
- Instances of the same component are inspected from the file JSON; library components from other files show their
  id when the name is not in this file.
- The generated CSS is a starting point, not a layout engine (no positioning).
- macOS is the only supported platform for now.

## Documentation

- [User guide](docs/user-guide.md): layer and properties panels, translation, menu bar, bundles, large files.
- [MCP reference](docs/mcp.md): tools, arguments, layout tree, prompt, skill template, client setup.
- [Architecture](docs/architecture.md): modules, cache layout, rendering, memory, app icon.
- [Development](docs/development.md): building, testing, environment variables, mock API.
- [Migrating from Figma Lite](docs/migrating-from-figma-lite.md): notes on the app's former name.

## Contributing

Issues and pull requests are welcome. Before sending a change, please run:

```bash
cargo build
cargo test
cargo clippy --all-targets
cargo fmt --check
```

See [docs/development.md](docs/development.md) for testing without a token and against a mock Figma API (not included;
the page describes what it must serve).

## License

Licensed under the [Apache License, Version 2.0](LICENSE).

Framelens is an independent project. It is not affiliated with, endorsed by or sponsored by Figma, Inc. "Figma" is a
trademark of Figma, Inc., used here only to say which files the app reads.
