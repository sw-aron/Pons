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

The browser preview can show the update toast: open it with
`?simulate-update`, or run `window.ponsSimulateUpdate("0.2.0")` in the
console.

## Updates and notifications

Release builds update themselves (checked every minute; a toast offers a
one-click restart) once the owner has set up the signing key; debug builds
never check. While open, the app also shows desktop notifications when an
agent finishes, a check fails, a lane is ready, an approval is needed, a lane
lands or the queue fails; choose which in Settings (or `pons notify`). See
"Desktop notifications" and "Auto-update" in docs/SPEC.md.

## Look

Two colors only, a neutral gray and a blue accent, in shades. Layout follows
T3 Code for now; a custom look comes later.
