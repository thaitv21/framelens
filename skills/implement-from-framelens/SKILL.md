---
name: implement-from-framelens
description: Build or update UI code from a design open in Framelens (the local Figma viewer) through its MCP tools. Use this whenever the user asks to implement, build, code, port or recreate a screen, component, section or icon from a design, Figma, Framelens or "the selected layer", or to make existing UI match the design (spacing, colours, typography, layout), even if they do not name Framelens or paste a Figma link.
---

# Implement UI from Framelens

Framelens shows a Figma file on this computer and serves it over MCP. Its tools are `get_selection`,
`get_current_file`, `search_nodes`, `get_layout_tree`, `get_node`, `get_node_image`, `get_node_svg` and
`list_cached_files`, prefixed by the name the server was registered under (usually `mcp__framelens__`). The user
picks a layer in Framelens; you turn it into code that fits this repository. The design data is exact, so the aim is
code that matches the design closely while reading like the rest of the codebase, not a pixel dump.

## Team conventions

Fill these in for this repository (delete the hints). When a line is left as `TODO`, infer it from the code instead.

- **Framework and language:** TODO (e.g. React 19 + TypeScript, Vue 3 `<script setup>`, Flutter, SwiftUI)
- **Styling:** TODO (e.g. Tailwind with `tailwind.config.ts` tokens, CSS Modules, styled-components)
- **Design tokens:** TODO (where colours, spacing, radius, shadows and text styles live, e.g. `src/theme/tokens.ts`)
- **Component library:** TODO (e.g. `src/components/ui/*`, an internal package, shadcn/ui)
- **Icons:** TODO (folder and format, e.g. `src/assets/icons/*.svg` imported with SVGR, or an icon component set)
- **File placement and naming:** TODO (e.g. `src/features/<feature>/components/PascalCase.tsx`)
- **Responsive rules:** TODO (breakpoints, which sizes are fluid)
- **Do not:** TODO (e.g. inline styles, new dependencies without asking, hard-coded colours)

## Workflow

1. **Find the layer.** Call `get_selection` (or `get_layout_tree` with no `node_id`, which uses the selection). If
   nothing is selected, ask the user to click the layer in Framelens, or use `get_current_file` and `search_nodes`
   to find it by name or text. If the user gave a Figma link, check with `get_current_file` that its `file_key`
   matches the link's file; if not, ask them to open that file in Framelens. If none of the tools exist under any
   prefix, or calls fail to connect, Framelens is not running: ask the user to open it with the file.
2. **Read the structure.** Call `get_layout_tree` on the layer. It is compact on purpose: structure, auto layout
   (`dir`, `gap`, `padding`, `justify`, `align`, `wrap`), `sizing` (fill / hug / fixed), sizes, fills, strokes,
   radius, effects as CSS, text with font and colour, and components. When a node reports `children_omitted`, call
   it again on the ids listed in its `omitted_children` (the node budget ran out) or on that node itself (the depth
   ran out), rather than raising the limits for the whole screen.
3. **Look at it.** Call `get_node_image` on the layer (and on tricky parts) so you know what the result must look
   like. It needs the page's previews rendered in Framelens; if it says there are none, ask the user to click
   "Render previews".
4. **Map onto what exists before writing anything.**
   - Instances name their component: `component.set` (e.g. "Button") for variants, whose `component.name` is the
     variant ("State=Hover, Size=L"), otherwise `component.name` (e.g. "Status bar - iPhone"). It usually corresponds
     to a component in this repository: search for it and reuse it, passing the variant props from `component.props`.
   - Match colours, spacing, radius, shadows and text styles to the design tokens. A text `style` name or a value
     that equals a token should use the token. Keep raw values only when nothing matches, and list them at the end.
5. **Get the artwork.** For each `icon` leaf, call `get_node_svg` with its id and add it the way this repository
   stores icons. If the response says the SVG is a crop (it can include the background behind the icon), clean it up
   or call again with `allow_api: true`; that costs the user one Figma API call, so do it only for icons you need.
6. **Write the code.**
   - Turn auto layout into flex or stack layouts: `dir` row/column, `gap`, `padding`, `justify`, `align`, `wrap`.
     `sizing` is `[horizontal, vertical]`: fill means stretch (on the parent's main axis `flex: 1`, on the cross axis
     `align-self: stretch`), hug means size to content, fixed means the given `size`.
     Use absolute positioning only for layers marked `absolute` or containers without auto layout.
   - Sizes and values are CSS pixels. Convert them to the project's units (rem, dp, pt) the way the codebase does.
   - Text: use `text.content` as the default copy, or the project's i18n keys if it localises strings.
   - Hidden layers are left out of the tree; do not recreate them unless asked.
7. **Check.** Compare what you built with `get_node_image` (run the app or story if you can) and fix differences
   in spacing, alignment, colour and typography.

## When you report back

Say which components and tokens you reused, which files you created or changed, which icons you added, and any
values you could not match to a token or had to guess (with the design value), so the user can review them quickly.

## Useful details

- Node ids look like `12:34`; ids from Figma URLs (`12-34`) work too.
- `get_node` with `raw: true` returns every Figma property of one layer when the tree is not enough (e.g. exact
  gradient stops or component property definitions); it is about ten times larger, so use it sparingly.
- Data comes from Framelens's cache. If the user says the design changed, ask them to click Refresh in Framelens.
