# Pons app

The desktop app: lanes and reviews (GitHub Desktop), code with "who wrote
this and why" on every line (an editor, read-only for now), agents working in
their own lanes (T3 Code), and an inventory of shared agent assets.

Tauri 2: a Rust backend in `src-tauri/` and a React + TypeScript frontend in
`src/`. The backend is thin. Every action goes through `pons-api`, the same
layer as the CLI and MCP server, so the app can't do anything an agent can't.

## Run

```sh
npm install
npm run tauri dev
```

Build `Pons.app` (lands in `target/release/bundle/macos/`):

```sh
npm run tauri build -- --bundles app
```

`npm run dev` alone serves the UI in a browser with a built-in sample repo
(`src/mock.ts`), which is handy for working on the interface.

## Look

Two colors only, a neutral gray and a blue accent, in shades. Layout follows
T3 Code for now; a custom look comes later.
