# Reference Board

Infinite-canvas reference board. Rust · egui/eframe 0.38 · rkyv (scenes) · serde+TOML (config) · `image` (decoding).

    cargo run --release            # optionally: cargo run --release -- board.rboard pic.png

## Controls
| Input | Action |
|---|---|
| Left mouse on image | select + move (snaps to other images' edges; hold **Ctrl** to disable) |
| Corner / edge handles | resize, aspect ratio preserved (hold **Shift** to stretch freely) |
| Circle above the top edge | rotate (hold **Shift** for 15° steps) |
| Right (or middle) mouse drag | pan |
| Scroll | zoom at cursor |
| Drop files on the window | import images (a dropped `.rboard` opens the scene) |
| `Ctrl+Z` · `Ctrl+Shift+Z` / `Ctrl+Y` | undo · redo (moves, resizes, rotations, add, delete, duplicate; 100 steps) |
| `Del` · `Ctrl+D` · `F` · `Ctrl+0` | delete · duplicate · zoom to fit · reset view |
| `Ctrl+O/S/Shift+S/I/E` | open · save · save as · import · export atlas |

## Files
- `*.rboard` – scene: rkyv archive (8-byte magic + payload). Images are stored as their original encoded bytes, so saving never recompresses anything.
- Config – `config.toml` in the OS config dir (`directories`): recent files, snap on/off + threshold, dot spacing, import size cap, atlas scale, max atlas side, zoom speed, rotation step.
- Atlas export – scene AABB (rotation included) rendered to PNG/WebP at `atlas_scale` px per world unit (clamped to `atlas_max_side`), plus `<name>.json` with each item's rect inside the atlas.

## Layout
`src/main.rs` app/canvas/gizmos · `src/scene.rs` rkyv format + decoding · `src/export.rs` atlas rasteriser (has tests) · `src/config.rs` serde config.

## Wayland note
winit's native Wayland backend has no file drag-and-drop, so on Linux the app runs through XWayland by default (`force_x11 = true` in `config.toml`). Set it to `false` for native Wayland; use File → Import Image there.

## Releases / CI
`.github/workflows/build.yml` runs the tests, then builds Linux, Windows and macOS (arm64 + x86_64) binaries and uploads them as artifacts; pushing a tag like `v0.1.0` also publishes them as a GitHub release.
Release profile: `opt-level = 3`, fat LTO, `codegen-units = 1`, `panic = "abort"`, stripped symbols. Linux links with mold in CI. Trimmed deps: eframe uses `glow` (no wgpu/accesskit), `image` only builds the formats the import dialog lists, and `rfd` uses XDG portals only.
To use mold locally: `RUSTFLAGS="-C link-arg=-fuse-ld=mold" cargo build --release`.

## Web version (GitHub Pages)
`.github/workflows/pages.yml` builds the app for `wasm32-unknown-unknown` with [trunk](https://trunkrs.dev) and deploys it on every push to `main`.
One-time setup: repo **Settings → Pages → Build and deployment → Source: GitHub Actions**.
Local preview: `rustup target add wasm32-unknown-unknown && cargo install trunk && trunk serve --release`.

Differences in the browser: no config file or recent files (defaults every session), *Save Scene* downloads `board.rboard` (open it again with File → Open or by dropping it on the canvas), and atlas export downloads the image and then the `.json` as a second file. Atlas size is capped at 4096 px.
