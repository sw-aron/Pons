import assert from 'node:assert/strict';
import { test } from 'node:test';
import { nextAgents, setupLeft, setupView, wantsTailscale } from './generalSetupRules.ts';

const cli = (installed, signed_in = null) => ({ installed, signed_in, command: 'x' });
const ready = cli(true, true), out = cli(true, false), gone = cli(false);
const agents = (o = {}) => ({ os: 'macos', agents_run: true, used: false, home: '/', claude: ready, codex: gone, ...o });
const view = (a, o = {}) => setupView({ agents: a, tailscale: 'ready', skipped: false, done: false, open: false, ...o });

test('a new computer gets the page until a chat provider is ready', () => {
  assert.equal(view(agents({ claude: gone })), 'setup');
  assert.equal(view(agents({ claude: out })), 'setup');
  assert.equal(view(agents({ claude: gone, codex: ready })), 'chat');
  assert.equal(view(agents()), 'chat');
  assert.equal(view(agents({ codex: out })), 'chat');
});

test('what is not known never hides the chat', () => {
  assert.equal(view(null), 'chat');
  assert.equal(view(agents({ claude: cli(true, null) })), 'chat');
  assert.equal(view(agents(), { tailscale: null }), 'chat');
  assert.equal(view(agents(), { tailscale: null, open: true }), 'chat');
});

test('Tailscale is a first-setup step that can be skipped', () => {
  for (const tailscale of ['missing', 'signed_out']) {
    assert.equal(view(agents(), { tailscale }), 'setup');
    assert.equal(view(agents(), { tailscale, skipped: true }), 'chat');
    assert.equal(view(agents(), { tailscale, done: true }), 'chat');
    assert.equal(view(agents({ used: true }), { tailscale }), 'chat');
  }
  // Skipping it doesn't skip Claude Code.
  assert.equal(view(agents({ claude: gone }), { tailscale: 'missing', skipped: true }), 'setup');
});

test('a stopped Tailscale takes nothing away, but an open page waits for it', () => {
  assert.equal(view(agents(), { tailscale: 'stopped' }), 'chat');
  assert.equal(view(agents(), { tailscale: 'stopped', open: true }), 'setup');
  assert.equal(view(agents(), { tailscale: 'stopped', open: true, skipped: true }), 'chat');
});

test('a chat with history stays, with a notice', () => {
  for (const claude of [gone, out]) assert.equal(view(agents({ used: true, claude })), 'notice');
});

test('remembered readiness keeps the chat when an agent disappears or signs out', () => {
  for (const claude of [gone, out]) {
    assert.equal(view(agents({ claude }), { done: true, tailscale: 'missing' }), 'notice');
  }
});

test('a stale history check cannot undo observed use', () => {
  const next = nextAgents(agents({ used: true }), agents({ claude: out }));
  assert.equal(next.used, true);
  assert.equal(view(next, { tailscale: 'missing' }), 'notice');
});

test('on Windows only Tailscale is left to do', () => {
  const windows = { agents: agents({ agents_run: false, claude: gone }), skipped: false, done: false, open: true };
  for (const [tailscale, left] of [['missing', true], ['ready', false]]) {
    assert.equal(setupView({ ...windows, tailscale }), 'setup');
    assert.equal(setupLeft({ ...windows, tailscale }), left);
  }
  assert.equal(setupLeft({ ...windows, tailscale: 'missing', skipped: true }), false);
});

test('Tailscale is only looked for when it matters', () => {
  const wants = (a, o = {}) => wantsTailscale({ agents: a, done: false, skipped: false, ...o });
  assert.equal(wants(agents()), true);
  assert.equal(wants(agents({ used: true })), false);
  assert.equal(wants(agents(), { done: true }), false);
  assert.equal(wants(agents(), { skipped: true }), false);
  assert.equal(wants(null), false);
});

test('a check that could not tell does not undo signed out', () => {
  const prev = agents({ claude: out });
  assert.equal(nextAgents(prev, agents({ claude: cli(true, null) })).claude.signed_in, false);
  assert.equal(nextAgents(prev, agents()).claude.signed_in, true);
  // One that never can tell isn't a step nobody can finish.
  assert.equal(nextAgents(agents({ claude: gone }), agents({ claude: cli(true, null) })).claude.signed_in, null);
});
