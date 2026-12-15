# MCP reference

Framelens serves the file it has open to AI agents (Claude Code, Cursor, …) over the
[Model Context Protocol](https://modelcontextprotocol.io). Agents see what is cached on your computer: the open file,
the current selection, node properties and CSS, and frame previews. The only Figma API call any tool can make is
`get_node_svg` with `allow_api: true`.

- [Connecting a client](#connecting-a-client)
- [Security](#security)
- [Tools](#tools)
- [Layout tree format](#layout-tree-format)
- [Exact and cropped SVGs](#exact-and-cropped-svgs)
- [Workflow, prompt and skill](#workflow-prompt-and-skill)

## Connecting a client

The server starts with the app (unless turned off) at:

```
http://127.0.0.1:3850/mcp
```

It uses the MCP **Streamable HTTP** transport and answers every JSON-RPC request with a plain JSON response: no
server-sent events and no sessions. The status bar shows the address; click it to copy it.

Claude Code:

```bash
claude mcp add --transport http framelens http://127.0.0.1:3850/mcp
```

Other clients that support Streamable HTTP servers can use the same URL; register it under the name `framelens` so
tool and prompt names match this page.

- **Turn it off or on:** **Framelens > MCP Server** on macOS, or the ⚙ menu on other platforms.
- **Change the port:** set `mcp_port` in `settings.json` in the config directory (see
  [Settings](user-guide.md#settings)).
- Tools need a file open in Framelens (except `list_cached_files`), and most default to the current selection.

## Security

The server listens on the loopback interface only, and rejects any request whose `Origin` header is not `localhost`,
`127.0.0.1` or `[::1]`, so web pages open in your browser cannot read designs through it. It has no authentication of
its own: any local program can reach it while it runs. Turn it off when you do not need it.

## Tools

Node ids look like `12:34`; ids copied from Figma URLs (`12-34`) work too. Values are in CSS pixels.

### `get_current_file`

The file open in Framelens: file key, name, version, last modified time, URL, pages (with whether their layers are
loaded and their number of top-level frames), the current page and a summary of the selection. No arguments.

### `get_selection`

The selected layer: id, name, type, path, text, visibility, bounds (relative to its frame and absolute), CSS, auto
layout properties, sizing and constraints, component (id, name, set), styles, and its children.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `depth` | integer 0–6 | 2 | Child levels to include |
| `raw` | boolean | false | Also include every Figma property of the node (large) |

At most 200 children are listed per node; the rest are counted.

### `get_node`

The same as `get_selection` for any layer.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `node_id` | string | required | Node id |
| `depth` | integer 0–6 | 1 | Child levels to include |
| `raw` | boolean | false | Also include every Figma property of the node (large) |

### `search_nodes`

Layers whose name or text contains `query` (case-insensitive), with their id, name, type, path and text.

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `query` | string | required | Text to look for |
| `type` | string | any | Only this node type, e.g. `TEXT`, `FRAME`, `INSTANCE` |
| `all_pages` | boolean | false | Search all loaded pages instead of the current one |
| `limit` | integer 1–500 | 50 | Maximum results (the response says when it was truncated) |

### `get_node_image`

A PNG of a layer, cut from its top-level frame's cached SVG preview. Needs the page's previews rendered in Framelens
(**Render previews**, one API call per page).

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `node_id` | string | selection | Node id |
| `scale` | number 0.25–4 | 2 | Pixels per design pixel, capped at 2048 px per side |

### `get_layout_tree`

A compact tree of a screen or component for writing code: structure, auto layout, sizes, positions outside auto
layout, fills, strokes, radius, effects as CSS, text with font and color, component names and props. Defaults are
left out, hidden layers are skipped, and vector artwork is folded into `icon` leaves. It is about 10× smaller than
`get_node`. See [Layout tree format](#layout-tree-format).

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `node_id` | string | selection | Root of the tree |
| `depth` | integer 0–12 | 6 | Levels to include |
| `max_nodes` | integer 1–3000 | 400 | Nodes to include; the rest are counted |
| `include_hidden` | boolean | false | Include hidden layers |

### `get_node_svg`

SVG markup of a layer (icons, illustrations) to use in code. See [Exact and cropped SVGs](#exact-and-cropped-svgs).

| Argument | Type | Default | Meaning |
|---|---|---|---|
| `node_id` | string | selection | Node id |
| `allow_api` | boolean | false | Fetch the exact SVG from Figma if the cache cannot give it (1 API call, needs the token) |

The response starts with a note saying where the SVG came from. SVGs larger than 2 MB are not returned; use
`get_node_image` instead.

### `list_cached_files`

Files cached on this computer: file key, name, version, when it was fetched and whether it is a large (partial) file.
Open one in the app to inspect it. No arguments.

## Layout tree format

`get_layout_tree` returns `{ "root": <node> }`, compact (not pretty-printed) to save tokens. Each node has `id`,
`name` and `type`, plus only the fields that apply:

| Field | Meaning |
|---|---|
| `type` | `frame`, `group`, `section`, `component`, `component_set`, `instance`, `text`, `rect`, `ellipse`, `line`, `vector`, `page`, `icon`, or the Figma type for others |
| `hidden` | `true` for hidden layers (only with `include_hidden`) |
| `size` | `[width, height]` (the rotated bounding box when rotated) |
| `rotation` | Degrees |
| `pos` | `[x, y]` relative to the parent, when not placed by auto layout |
| `absolute` | `true` for absolutely positioned children of an auto layout |
| `sizing` | `[horizontal, vertical]`: `fill`, `hug` or `fixed` (left out when both are fixed) |
| `grow` | `1` when the layer grows along its parent's auto layout (only when `sizing` is not available) |
| `grid_cell` | `row`, `column`, `row_span`, `column_span` for children of a grid auto layout |
| `layout` | Auto layout: `dir` (`row`, `column`, `grid`), `gap`, `padding` `[top, right, bottom, left]`, `justify` (`center`, `end`, `space-between`), `align` (`center`, `end`, `baseline`), `wrap`, `row_gap`, and `columns` / `rows` for grids |
| `fill` | Visible fills as CSS colors, gradients or `"image"` (a list when there are several, topmost first) |
| `color` | Icon color (for `icon` leaves) |
| `stroke` | `"<width>px <inside/center/outside> <color>"` |
| `stroke_widths` | `[top, right, bottom, left]` when sides differ |
| `radius` | Corner radius, or one value per corner |
| `effects` | Shadows and blurs as CSS declarations |
| `opacity` | Layer opacity when below 1 |
| `clip` | `true` when the frame clips its content |
| `text` | `content` (first 500 characters, `truncated` if longer), `font` (`family`, `size`, `weight`, `line_height`, `letter_spacing`, `italic`), `align`, `case`, `decoration`, `resize`, `color`, `style` (text style name), `mixed_styles` |
| `component` | `name`, `set` (the component set, for variants) and `props` (component property values) |
| `svg` | On `icon` leaves: the `get_node_svg` call that returns the artwork |
| `children` | Child nodes |
| `children_omitted` | Number of descendants left out (depth or node budget reached) |
| `omitted_children` | `{id, name, type}` of children left out when the node budget ran out (up to 50) |

An `icon` is small vector artwork (at most 128 × 128): a lone vector path, or a group of vector paths and plain shapes
with no text or images. When layers were left out, the result also has `omitted_nodes` and a `note`: call
`get_layout_tree` again on the ids listed in `omitted_children`, or on a node with `children_omitted`.

## Exact and cropped SVGs

`get_node_svg` needs no API call when the layer can be cut out of its frame's cached SVG preview:

- **Exact.** Previews rendered by current versions of Framelens mark every element with its layer id
  (`svg_include_node_id`), so the layer's element is cut out exactly, with the `<defs>` it uses (gradients, clip
  paths) and its wrapping groups.
- **Cropped.** Older previews have no ids, so the frame is cropped to the layer (keeping only the elements that
  overlap it, which may include a background).

The response says which one it is. With `allow_api: true`, a layer that cannot be cut out exactly is fetched from
Figma as an exact vector (one API call, counted in the status bar) and cached in `files/<file_key>/svg/nodes/`, so
asking again is free. These per-layer SVGs are not included in exported bundles.

## Workflow, prompt and skill

The server sends connected agents instructions with this workflow when they connect:

1. `get_selection` (or `get_current_file`, then `search_nodes`) to find the layer to build.
2. `get_layout_tree` on it for the structure, auto layout, sizes, colors, text and components; call it again on a
   child id when it reports omitted layers.
3. `get_node_image` to see what it must look like.
4. `get_node_svg` for each `icon` leaf and other vector artwork instead of redrawing it.
5. Write the code in the project's own framework and conventions: auto layout becomes flex/stack layouts rather than
   absolute positions, and the project's components and design tokens are reused.
6. Compare the result with `get_node_image` and fix differences.

`get_node` with `raw: true` gives every Figma property of one layer when the tree is not enough.

### Prompt: `implement_design`

The same workflow is offered as an MCP prompt. In Claude Code, type `/mcp__framelens__implement_design`. Optional
arguments:

| Argument | Meaning |
|---|---|
| `framework` | Framework and styling to use, e.g. "React + Tailwind" (default: what the project uses) |
| `node_id` | Layer to build (default: the selection in Framelens) |
| `target` | File or folder to write the code to |

### Skill template for frontend repositories

[`skills/implement-from-framelens/SKILL.md`](../skills/implement-from-framelens/SKILL.md) is a Claude Code skill that
encodes the same workflow plus a **Team conventions** section (framework, styling, design tokens, component library,
icon folder, naming). Copy it into a frontend repository and fill in the TODO lines. From a clone of this repository:

```bash
mkdir -p <frontend-repo>/.claude/skills && cp -r skills/implement-from-framelens <frontend-repo>/.claude/skills/
```

If you installed with `cargo install`, there is no local copy; download the file instead:

```bash
mkdir -p <frontend-repo>/.claude/skills/implement-from-framelens
curl -fsSL https://raw.githubusercontent.com/thaitv21/framelens/master/skills/implement-from-framelens/SKILL.md \
  -o <frontend-repo>/.claude/skills/implement-from-framelens/SKILL.md
```

Agents working in that repository then follow the team's conventions whenever they build UI from Framelens. Lines left
as TODO are inferred from the code.

## Previous name

An MCP client registered under the app's former name (Figma Lite) keeps working, since the address is the same.
Re-register it as `framelens` if you like; see [Migrating from Figma Lite](migrating-from-figma-lite.md).
