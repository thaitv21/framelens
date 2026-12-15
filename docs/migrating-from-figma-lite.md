# Migrating from Figma Lite

Framelens was previously called Figma Lite. Nothing needs to be done by hand when upgrading:

- **Settings, token and cache.** On first start, Framelens moves the old `dev.figma-lite.figma-lite` config and cache
  folders to its own (`dev.framelens.framelens`), so nothing is fetched or entered again. The move happens only when
  the new folders do not exist yet; existing Framelens folders are never overwritten.
- **Bundles.** Bundles exported as `.figlite` still import, like `.framelens` bundles.
- **Environment variables.** The old `FIGMA_LITE_*` variables (`FIGMA_LITE_CACHE_DIR`, `FIGMA_LITE_SCREENSHOT`,
  `FIGMA_LITE_API_BASE`, `FIGMA_LITE_FONT`, `FIGMA_LITE_MONO_FONT`) still work. When both are set, the `FRAMELENS_*`
  name wins.
- **MCP clients.** A client registered under the old name keeps working, since the address is the same. Re-register
  it as `framelens` if you like, so tool and prompt names match the documentation:

  ```bash
  claude mcp add --transport http framelens http://127.0.0.1:3850/mcp
  ```
