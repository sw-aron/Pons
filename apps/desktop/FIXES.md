# Client fixes

> Moved to GitHub Issues: label `type: ux` + `area: desktop`
> (https://github.com/sw-aron/Pons/issues?q=label%3A%22type%3A+ux%22).
> This file is kept for history; add new items as issues.

The list of fixes for the Pons app, from hands-on testing. Newest at the top.
Check an item off when it ships.

## Open

- [ ] **Keep tool noise out of agent output.** Claude Code's warnings about
  `~/.claude/settings.json` permission rules showed up at the top of the
  agent's output. Show the agent's answer on its own and put warnings (stderr)
  in a collapsed section.
- [ ] **Window controls inside the app.** Draw the close, minimize and
  fullscreen buttons inside the app's own space (macOS overlay title bar,
  `titleBarStyle: "Overlay"`, with the sidebar starting under the traffic
  lights) instead of a separate system title bar.
- [ ] **Subtler borders, like T3 Code.** Lower the contrast of every border
  (the sidebar edge, top bar, cards, buttons and the diff), and use fewer of
  them. Prefer spacing and background shade over lines.
- [ ] **Say why a button is disabled.** "Test & land" was greyed out with no
  explanation (the lane had no changes since it last landed). Disabled actions
  need a reason next to them, e.g. "Nothing to land yet: edit files in this
  lane (Reveal)". The empty-lane state should also lead with what to do next.
- [ ] **Hide stale check results on an empty lane.** A check result from an
  earlier run on the same empty version still showed (the agent's "nothing to
  test" fail), which reads like a current failure. Show results only when the
  lane has changes, or label them with when they ran.
- [ ] **Tell projects with the same name apart.** Two repos both named "repo"
  (/tmp/m3/repo and /tmp/pons-m4/repo) looked identical in the sidebar. Show
  the parent folder (e.g. "repo · pons-m4") when names clash, and the full
  path on hover.
- [ ] **Make "no remote" useful.** The chip hides the authority switch and the
  Fetch/Push buttons, so they seemed missing. Say what's going on ("No git
  remote: Fetch and Push need one") and offer a way to add a remote.
- [ ] **Offer Push right after a local-mode landing.** Landing under local
  authority just says "Landed on main at …", and Push lives on the project
  page. Say "not pushed to origin yet" and put a Push button in the message.
  Also refresh the remote chip right after any land, instead of waiting for
  its 15-second poll.

## Done

(nothing yet)
