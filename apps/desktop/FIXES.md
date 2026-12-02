# Client fixes

> Moved to GitHub Issues: label `type: ux` + `area: desktop`
> (https://github.com/sw-aron/Pons/issues?q=label%3A%22type%3A+ux%22).
> This file is kept for history; add new items as issues.

The list of fixes for the Pons app, from hands-on testing. Newest at the top.
Check an item off when it ships.

## Open

(nothing; new items go in as GitHub issues)

## Done

Shipped in branch `28-ux-polish` (#28 to #35):

- [x] **Keep tool noise out of agent output** (#35). The agent's answer is
  shown on its own; stderr warnings sit in a collapsed section
  (`agent_log` now also returns `answer`, `activity` and `stderr`).
- [x] **Window controls inside the app** (#28). macOS overlay title bar with
  the traffic lights in the sidebar; the sidebar's top row and the top bar
  drag the window. Other platforms keep normal decorations.
- [x] **Subtler borders, like T3 Code** (#29). Fainter border tokens (light
  and dark), no sidebar/tree/footer lines, borderless chips and banners,
  shade instead of lines on card and diff headers.
- [x] **Say why a button is disabled** (#30). A reason under the lane's
  actions ("Nothing to land yet: edit files in this lane (Reveal) …"),
  tooltips on the other disabled buttons, and an empty-lane "what next" box.
- [x] **Hide stale check results on an empty lane** (#31). Hidden (with a
  note) when the lane has no changes; results now say when they ran.
- [x] **Tell projects with the same name apart** (#32). "repo · pons-m4" when
  names clash, full path on hover.
- [x] **Make "no remote" useful** (#33). "No git remote" chip and an
  "Add remote…" form (new `pons add-remote` / `pons_add_remote`).
- [x] **Offer Push right after a local-mode landing** (#34). "Not pushed to
  origin yet" with a Push button in the landing message; the remote chip
  refreshes right after any land, push or publish.
