import assert from 'node:assert/strict';
import { test } from 'node:test';
import { useModules } from './testModules.mjs';

useModules({});
const {
  groupConnectors, scopeLabel, statusChip, runningSignIn, endedSignIn, signInOutcome, anyRunning, nameProblem, urlProblem,
  suggestName, removeConfirm, signOutConfirm, requestState, serverRef, cardServer,
} = await import('./connectorRules.ts');

const server = (over) => ({
  name: 'github', client: 'claude', scope: 'user', project: null, transport: 'http', url: 'https://api.example.com/mcp/',
  enabled: true, status: 'needs_sign_in', status_text: 'Needs sign-in', can_sign_in: true, can_remove: true, ...over,
});
const signIn = (over) => ({
  id: 1, client: 'claude', name: 'github', scope: 'user', state: 'running', started_at: 10, by: 'human:me', ...over,
});
const list = (connectors, sign_ins = []) => ({ connectors, clients: [], sign_ins });

test('servers group by name and place, user scope first, CLIs in order', () => {
  const groups = groupConnectors(list([
    server({ name: 'slack', client: 'codex' }),
    server({ name: 'figma', scope: 'local', project: '/work/app' }),
    server({ client: 'codex' }),
    server({}),
    server({ name: 'claude.ai Figma', scope: 'other', url: null }),
  ]));
  assert.deepEqual(groups.map((g) => g.name), ['github', 'slack', 'claude.ai Figma', 'figma']);
  assert.deepEqual(groups[0].entries.map((e) => e.client), ['claude', 'codex']);
  assert.equal(groups[0].url, 'https://api.example.com/mcp/');
  assert.equal(scopeLabel(groups[3]), 'Only in app');
  assert.equal(scopeLabel(groups[2]), 'claude.ai or a plugin');
  assert.deepEqual(groupConnectors(null), []);
});

test('different addresses and scopes never share a row or client key', () => {
  const groups = groupConnectors(list([
    server({}),
    server({ client: 'codex', url: 'https://different.example/mcp' }),
    server({ scope: 'local', project: '/work/app' }),
    server({ scope: 'project', project: '/work/app' }),
  ]));
  assert.equal(groups.length, 4);
  assert.ok(groups.every((g) => g.entries.length === 1));
});

test('status chips: a running sign-in first, then the status', () => {
  assert.deepEqual(statusChip(server({ status: 'connected' })), { tone: 'ok', label: 'Connected' });
  assert.deepEqual(statusChip(server({})), { tone: 'warn', label: 'Needs sign-in' });
  assert.deepEqual(statusChip(server({ status: 'unknown' })), { tone: 'idle', label: 'Not checked' });
  assert.equal(statusChip(server({}), signIn({})).tone, 'wait');
});

test('sign-ins are matched by CLI, name, scope and project', () => {
  const l = list([], [
    signIn({ id: 3, state: 'failed', finished_at: 50, error: 'the browser sign-in timed out' }),
    signIn({ id: 2, client: 'codex' }),
    signIn({ id: 1, scope: 'local', project: '/p' }),
  ]);
  const at = (client, scope, project) => ({ client, scope, project });
  assert.equal(runningSignIn(l, 'github', at('claude', 'user', null)), undefined);
  assert.equal(runningSignIn(l, 'github', at('codex', 'user', null)).id, 2);
  assert.equal(runningSignIn(l, 'github', at('claude', 'local', '/p')).id, 1);
  // The same project's .mcp.json server is another server.
  assert.equal(runningSignIn(l, 'github', at('claude', 'project', '/p')), undefined);
  assert.equal(endedSignIn(l, 'github', at('claude', 'user', null), 40).id, 3);
  assert.equal(endedSignIn(l, 'github', at('claude', 'user', null), 60), undefined);
  assert.deepEqual(serverRef(server({ scope: 'local', project: '/p' })), at('claude', 'local', '/p'));
  assert.deepEqual(cardServer({ servers: [at('codex', 'user', null), at('claude', 'local', '/p')] }, 'claude'), at('claude', 'local', '/p'));
  assert.equal(cardServer({}, 'claude'), null);
  assert.ok(anyRunning(l));
  assert.ok(!anyRunning(list([])));
});

test('outcomes are words, never anything the CLI printed', () => {
  assert.deepEqual(signInOutcome(signIn({ state: 'signed_in' })), { ok: true, text: 'Signed in to github for Claude Code.' });
  const failed = signInOutcome(signIn({ state: 'failed', client: 'codex', error: 'the CLI doesn\'t have a server by that name' }));
  assert.equal(failed.ok, false);
  assert.match(failed.text, /Codex didn't work: the CLI doesn't have/);
  assert.match(signInOutcome(signIn({ state: 'timed_out' })).text, /in time/);
});

test('the add form checks what pons connector add checks', () => {
  assert.equal(nameProblem('github'), null);
  assert.ok(nameProblem(''));
  assert.ok(nameProblem('-x'));
  assert.ok(nameProblem('a b'));
  assert.equal(urlProblem('https://mcp.example.com/mcp'), null);
  assert.equal(urlProblem('http://localhost:8080/mcp'), null);
  assert.ok(urlProblem('http://example.com/mcp'));
  assert.match(urlProblem('https://me:tok@example.com/'), /token/);
  assert.ok(urlProblem('example.com'));
  assert.equal(suggestName('https://mcp.linear.app/sse'), 'linear');
  assert.equal(suggestName('https://api.githubcopilot.com/mcp/'), 'githubcopilot');
});

test('confirmations name the server and the CLIs', () => {
  assert.match(removeConfirm('linear', ['claude', 'codex']), /Remove linear from Claude Code and Codex\?/);
  assert.match(signOutConfirm('github', 'codex'), /Sign out of github in Codex\?/);
});

test('request cards: open with what is left, then their outcome', () => {
  const r = {
    id: 4, name: 'github', clients: ['claude', 'codex'], reason: 'r', repo: '/r', status: 'open', asked_by: 'agent:main-chat',
    created_at: 0, expires_at: 100,
    attempts: [
      { client: 'claude', state: 'signed_in', at: 1 },
      { client: 'codex', state: 'failed', error: 'the sign-in was declined or cancelled in the browser', at: 2 },
    ],
  };
  const open = requestState(r, 50);
  assert.equal(open.open, true);
  assert.deepEqual(open.left, ['codex']);
  assert.match(open.lastError, /^Codex: the sign-in was declined/);
  assert.equal(requestState(r, 100).outcome, 'Expired: nobody signed in in time.');
  assert.equal(requestState({ ...r, status: 'signed_in' }, 50).outcome, 'Signed in to github.');
  assert.equal(requestState({ ...r, status: 'declined' }, 50).outcome, 'Dismissed.');
  assert.equal(requestState(undefined, 50).open, false);
});
