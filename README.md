# Pompom

Blank Tauri 2 app with vanilla TypeScript and Vite.

## Run

Requires macOS 11+, Node.js 22.18+, Rust 1.89+, and Xcode command-line tools.

```sh
npm ci
npm run desktop
```

Opens an empty desktop window. `npm run dev` serves the frontend in a browser.

## Checks

```sh
npm run check
npm run build
cargo fmt --manifest-path src-tauri/Cargo.toml -- --check
cargo test --manifest-path src-tauri/Cargo.toml
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
```

## Package

```sh
npm run tauri -- build
```

Unsigned macOS bundles are written to `src-tauri/target/release/bundle/`.
