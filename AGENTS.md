# Glint

Layout: `crates/glint-{overlay,ocr,translate}` (cross-platform Rust libs), `src-tauri` (Windows-only Tauri shell), `ui` (Svelte 5 + TS).

Verification:
- `cargo fmt --all -- --check`
- `cargo clippy -p glint-translate --all-targets --locked -- -D warnings`
- `cargo test -p glint-translate -p glint-overlay --locked`
- `cargo test -p glint-ocr --lib --test dylib --locked`
- `npm --prefix ui run check && npm --prefix ui run build && npm --prefix ui test`
- `node scripts/check-contracts.mjs --check-dist`
