# Development

Framelens needs Rust 1.95 or newer (2024 edition; egui/eframe 0.38 require 1.95). Dependencies are built with
optimizations even in dev builds, because rasterizing SVGs unoptimized is far too slow.

```bash
cargo run              # dev build
cargo run --release    # release build
cargo test
cargo clippy --all-targets
cargo fmt --check
```

The code layout is described in [architecture.md](architecture.md).

[`.github/workflows/ci.yml`](../.github/workflows/ci.yml) runs the same checks (`cargo fmt --check`, clippy with
warnings as errors, `cargo test`) on a macOS runner for every push to `master` and every pull request.

## Packaging the macOS app

```bash
rustup target add aarch64-apple-darwin x86_64-apple-darwin   # once
scripts/bundle-macos.sh
```

The script builds release binaries for Apple silicon and Intel, joins them with `lipo`, renders `AppIcon.icns` from
`assets/icon.svg` (with `examples/render_icon.rs`), writes `Info.plist` (bundle id `dev.framelens.framelens`, version
from `Cargo.toml`, macOS 11 or newer), signs the bundle ad hoc and zips it. The output is `dist/Framelens.app` and
`dist/Framelens-<version>-macos-universal.zip` with its SHA-256 next to it.

The bundle is not notarized (that needs a paid Apple Developer ID), so users must allow it once in System Settings →
Privacy & Security, as the README explains. A Finder launch has no terminal environment: `FIGMA_TOKEN` and the other
variables below are not set, so the token comes from the Token window.

## Releasing

[`.github/workflows/release.yml`](../.github/workflows/release.yml) does the release on a macOS runner. Bump `version`
in `Cargo.toml`, commit, then push a matching tag:

```bash
git tag -a v0.2.0 -m "Framelens 0.2.0"
git push origin v0.2.0
```

The workflow checks that the tag matches `Cargo.toml`, runs the tests, runs `scripts/bundle-macos.sh` and publishes the
zip and its SHA-256 to the release for that tag. It creates the release, with install notes and notes generated from
the commits, or adds the files to a release you already drafted. Running the workflow by hand (Actions → Release → Run
workflow) only builds, and keeps the zip as a workflow artifact for a quick check.

## Environment variables

| Variable | Effect |
|---|---|
| `FIGMA_TOKEN` | Figma personal access token; takes priority over the saved token |
| `FRAMELENS_CACHE_DIR` | Use this directory instead of the platform cache directory |
| `FRAMELENS_SCREENSHOT` | Save a screenshot to this PNG path once loading settles, then exit |
| `FRAMELENS_API_BASE` | Point the API client at another base URL, e.g. a mock of the Figma API |
| `FRAMELENS_FONT` / `FRAMELENS_MONO_FONT` | Path to a font file for the UI / monospace text |

The `FRAMELENS_*` variables in this table also accept their former `FIGMA_LITE_*` names (see
[Migrating from Figma Lite](migrating-from-figma-lite.md)). Empty values are ignored.

## Checking the UI without a token

`FRAMELENS_SCREENSHOT=out.png` makes the app save a screenshot once loading settles and exit. Combined with
`FRAMELENS_CACHE_DIR` pointing at a prepared cache, this lets you check the UI without a token:

```bash
FRAMELENS_CACHE_DIR=/path/to/prepared-cache FRAMELENS_SCREENSHOT=out.png cargo run --release -- <FILE_KEY>
```

## Testing against a mock Figma API

`FRAMELENS_API_BASE` points the client at a mock of the Figma API (e.g. `http://127.0.0.1:8765/v1`). Run the
large-file flow test against it by name:

```bash
FRAMELENS_API_BASE=http://127.0.0.1:8765/v1 cargo test large_file_flow -- --ignored
```

A plain `cargo test -- --ignored` also runs `real_bundle_round_trip` (below), which fails unless its own variables are
set. `FRAMELENS_TEST_CACHE` sets the scratch cache directory the test uses (default: a temporary directory).

No mock server ships with the repository; you need to write a small one. The test checks exact API call counts, so
the mock must behave like this:

- It serves the file key `DemoFile0000000001` under `GET /files/:key` relative to the base URL.
- The full file request (no query) is refused with HTTP 400 and a message containing "Request too large", for
  example `{"status": 400, "err": "Request too large"}`. The app then fetches the skeleton with `depth=2`.
- The `depth=2` answer is a normal Figma file response with at least two pages; the first page holds three
  top-level frames.
- A request with `ids=` naming all three frames is refused the same way; requests with one or two ids are answered.
  One of those answers contains node `20:4` named `Label`, which must not be in the `depth=2` skeleton.
- Fetching the skeleton again (the test's Refresh) returns the same `version`.

The test expects 2 API calls after the first open, 5 after loading the first page (one refused request, then 1 + 2
frames), 5 after re-opening from the cache and 6 after the refresh.

A second ignored test, `real_bundle_round_trip`, exports a real cached file and imports it into a scratch cache. It
reads `FRAMELENS_REAL_CACHE` (a cache directory), `FRAMELENS_REAL_KEY` (a file key in it) and `FRAMELENS_REAL_OUT`
(an output directory):

```bash
FRAMELENS_REAL_CACHE=<cache-dir> FRAMELENS_REAL_KEY=<FILE_KEY> FRAMELENS_REAL_OUT=<out-dir> \
  cargo test real_bundle -- --ignored
```

## Diagnostics

`framelens.log` in the cache directory records API requests, statuses, timings and Figma's error messages, plus MCP
server events. It never contains the token.
