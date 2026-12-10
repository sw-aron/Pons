import assert from 'node:assert/strict';
import { test } from 'node:test';
import { useModules } from './testModules.mjs';

useModules({});
const {
  accessChips, authLabel, authValue, connectionState, grantConfirm, grantOptions, nameProblem, needsSignIn,
  projectConnections, projectLine, removeConfirm, removedText, secretOf, signInLabel, signInOutcome, signInTimedOut,
  suggestName, urlProblem, waitText, revokeConfirm, revokeAccess, connectionKey, ConnectionChecks, runCheck,
} = await import('./mcpConnectionRules.ts');

const REPO = '/Users/you/code/demo';
const OTHER = '/Users/you/code/site';
const repos = [
  { path: REPO, name: 'demo', added_at: 0 },
  { path: OTHER, name: 'site', added_at: 0 },
];
const conn = (over) => ({
  name: 'docs', url: 'https://mcp.example.com/mcp', transport: 'http', auth: 'oauth', global: false, repos: [REPO],
  created_at: 0, oauth: { issuer: 'https://auth.example.com', signed_in_at: 0, expires_at: null, refreshable: true, expired: false },
  in_scope: null, status: 'ready', status_text: 'connected',
  ...over,
});
const at = 1_000_000;

test('the status says connected, expired, never signed in or unreachable', () => {
  assert.equal(connectionState(conn({})).label, 'connected');
  assert.equal(connectionState(conn({}), { check: 'ok', tools: 7, checked_at: at }).label, 'connected · 7 tools');
  assert.equal(connectionState(conn({}), { check: 'ok', tools: 1, checked_at: at }).label, 'connected · 1 tool');
  const expired = connectionState(conn({ status: 'expired', status_text: 'expired: sign in again' }));
  assert.deepEqual([expired.key, expired.label, expired.tone], ['expired', 'expired: sign in again', 'bad']);
  const never = connectionState(conn({ status: 'signed_out', oauth: null }));
  assert.deepEqual([never.key, never.label], ['signed_out', 'never signed in']);
  const down = connectionState(conn({}), {
    check: 'unreachable', error: "couldn't reach the MCP connection docs: unreachable: the connection was refused", checked_at: at,
  });
  assert.deepEqual([down.key, down.label, down.tone], ['unreachable', 'unreachable', 'bad']);
  assert.match(down.detail, /connection was refused/);
  // A refresh refused during the check: expired, whatever the (older) list said.
  assert.equal(connectionState(conn({}), { check: 'not_ready', error: 'expired: sign in again', checked_at: at }).key, 'expired');
  assert.equal(connectionState(conn({}), { check: 'refused', error: 'x', checked_at: at }).label, 'token refused: sign in again');
  assert.equal(connectionState(conn({ auth: 'secret:DOCS_TOKEN', oauth: null }), { check: 'refused', checked_at: at }).label, 'token refused');
  assert.equal(connectionState(conn({}), { check: 'error', error: 'the MCP connection docs returned error -32601', checked_at: at }).key, 'error');
});

test('a sign-in waiting for the browser comes before anything else', () => {
  const waiting = { name: 'docs', sign_in: 'pending', url: 'https://auth.example.com/authorize', expires_at: at + 600 };
  const s = connectionState(conn({ status: 'expired' }), { check: 'unreachable', checked_at: at }, waiting);
  assert.deepEqual([s.key, s.tone], ['signing_in', 'wait']);
  // A finished one doesn't change the status.
  assert.equal(connectionState(conn({}), null, { name: 'docs', sign_in: 'connected' }).key, 'connected');
});

test('a bearer connection whose secret is gone says how to set it', () => {
  const c = conn({ auth: 'secret:DOCS_TOKEN', oauth: null, status: 'missing_secret', status_text: "its secret DOCS_TOKEN isn't set" });
  const s = connectionState(c);
  assert.equal(s.label, "its secret DOCS_TOKEN isn't set");
  assert.match(s.detail, /pons secret set DOCS_TOKEN/);
  assert.equal(signInLabel(c), null);
  assert.equal(needsSignIn(c), false);
});

test('auth reads as OAuth or the secret holding the bearer token', () => {
  assert.equal(authLabel('oauth'), 'OAuth');
  assert.equal(authLabel('secret:DOCS_TOKEN'), 'Bearer · DOCS_TOKEN');
  assert.equal(secretOf('secret:DOCS_TOKEN'), 'DOCS_TOKEN');
  assert.equal(secretOf('oauth'), null);
  assert.equal(authValue('oauth', 'IGNORED'), 'oauth');
  assert.equal(authValue('secret', 'DOCS_TOKEN'), 'secret:DOCS_TOKEN');
  assert.equal(authValue('secret', ''), null);
});

test('only OAuth connections offer signing in, as the main button when it is needed', () => {
  assert.equal(signInLabel(conn({ status: 'signed_out', oauth: null })), 'Sign in');
  assert.equal(signInLabel(conn({ status: 'expired' })), 'Sign in again');
  assert.equal(signInLabel(conn({})), 'Sign in again');
  assert.equal(needsSignIn(conn({ status: 'signed_out' })), true);
  assert.equal(needsSignIn(conn({})), false);
  assert.equal(needsSignIn(conn({}), { check: 'refused', checked_at: at }), true);
  assert.equal(needsSignIn(conn({}), { check: 'unreachable', checked_at: at }), false);
});

test('access is every repo or each repo by its sidebar name, and grants offer the rest', () => {
  assert.deepEqual(accessChips(conn({}), repos).map((c) => [c.label, c.repo, c.all]), [['demo', REPO, false]]);
  // A repo Pons no longer lists still shows, by its folder.
  assert.deepEqual(accessChips(conn({ repos: ['/Users/you/old/thing'] }), repos).map((c) => c.label), ['thing']);
  assert.deepEqual(accessChips(conn({ global: true, repos: [] }), repos).map((c) => [c.label, c.all]), [['every repo', true]]);
  assert.deepEqual(grantOptions(conn({}), repos).map((o) => o.label), ['site', 'every repo']);
  assert.deepEqual(grantOptions(conn({ repos: [] }), repos).map((o) => o.value), [REPO, OTHER, '*']);
  assert.deepEqual(grantOptions(conn({ global: true }), repos), []);
  const every = grantOptions(conn({}), repos).find((o) => o.all);
  assert.match(grantConfirm('docs', every), /every repo's chats and agents \(and the general chat\)/);
  assert.match(grantConfirm('docs', grantOptions(conn({}), repos)[0]), /^Let site's chats and agents use docs\?/);
});

test('names and addresses are checked like the store checks them', () => {
  assert.equal(nameProblem(''), null);
  assert.equal(nameProblem('docs-2'), null);
  assert.match(nameProblem('2docs'), /lowercase letter/);
  assert.match(nameProblem('my_docs'), /'-' only/);
  assert.match(nameProblem('pons'), /Pons's own/);
  assert.match(nameProblem('a'.repeat(41)), /At most 40/);
  assert.equal(urlProblem(''), null);
  assert.equal(urlProblem('https://mcp.example.com/mcp'), null);
  assert.equal(urlProblem('http://localhost:8080/mcp'), null);
  assert.equal(urlProblem('http://127.0.0.1:9/mcp'), null);
  assert.equal(urlProblem('http://[::1]:9/mcp'), null);
  assert.match(urlProblem('http://mcp.example.com/mcp'), /https/);
  assert.match(urlProblem('https://user:pw@mcp.example.com/mcp'), /No user or password/);
  assert.match(urlProblem('mcp.example.com'), /full https:\/\//);
  assert.match(urlProblem('ws://mcp.example.com'), /isn't an MCP transport/);
  assert.equal(suggestName('https://mcp.example.com/mcp'), 'example');
  assert.equal(suggestName('https://docs.example.com/mcp'), 'example');
  assert.equal(suggestName('http://localhost:8080/mcp'), 'localhost');
  assert.equal(suggestName('not a url'), '');
  assert.equal(nameProblem(suggestName('https://mcp.example.com/mcp')), null);
});

test('removing says it signs out and revokes where it can', () => {
  assert.match(removeConfirm(conn({})), /revokes the sign-in where the server offers that/);
  assert.doesNotMatch(removeConfirm(conn({ oauth: null, status: 'signed_out' })), /revokes/);
  assert.match(removeConfirm(conn({ auth: 'secret:DOCS_TOKEN', oauth: null })), /The secret DOCS_TOKEN stays in your keychain/);
  assert.equal(removedText('docs', { removed: true, tokens: 'revoked' }), 'Removed docs; its sign-in was revoked and deleted.');
  assert.equal(
    removedText('docs', { removed: true, tokens: 'deleted', note: 'the server has no revocation endpoint' }),
    'Removed docs; its sign-in was deleted (the server has no revocation endpoint).',
  );
  assert.equal(removedText('docs', { removed: true, tokens: 'none' }), 'Removed docs.');
  assert.equal(removedText('docs', { removed: false }), 'There was no MCP connection named docs.');
});

test('a sign-in waits, then says connected or why not', () => {
  const waiting = { name: 'docs', sign_in: 'pending', url: 'https://auth.example.com/authorize', expires_at: at + 600 };
  assert.equal(signInOutcome(waiting), null);
  assert.match(waitText(waiting, at), /10 minutes left/);
  assert.match(waitText(waiting, at + 550), /1 minute left/);
  assert.match(waitText(waiting, at + 601), /expired; start again/);
  assert.equal(signInTimedOut(waiting, at + 600), false);
  assert.equal(signInTimedOut(waiting, at + 606), true);
  assert.deepEqual(signInOutcome({ name: 'docs', sign_in: 'connected' }), { ok: true, text: 'Signed in to docs.' });
  assert.deepEqual(signInOutcome({ name: 'docs', sign_in: 'failed', error: 'access_denied' }),
    { ok: false, text: 'Signing in to docs failed: access_denied.' });
  assert.equal(signInOutcome({ name: 'docs', sign_in: 'none' }).ok, false);
});

test("a project's line lists the connections it gets, read-only", () => {
  const list = [
    conn({ in_scope: true }),
    conn({ name: 'tracker', in_scope: true, status: 'expired', status_text: 'expired: sign in again' }),
    conn({ name: 'search', in_scope: false }),
    conn({ name: 'everywhere', global: true, repos: [], in_scope: true }),
  ];
  const rows = projectConnections(list, false);
  assert.deepEqual(rows.map((r) => [r.name, r.ready]), [['docs', true], ['tracker', false], ['everywhere', true]]);
  assert.equal(projectLine(rows), 'MCP: docs, tracker (expired: sign in again), everywhere');
  // The general chat isn't a repo: every-repo connections only.
  assert.deepEqual(projectConnections(list, true).map((r) => r.name), ['everywhere']);
  assert.equal(projectLine([]), '');
});


test('taking access away asks first, and only a yes calls the API', async () => {
  const everyRepo = accessChips(conn({ global: true, repos: [] }), repos)[0];
  const one = accessChips(conn({}), repos)[0];
  const all = revokeConfirm('docs', everyRepo);
  assert.match(all.message, /every repo's access to docs/i);
  assert.match(all.message, /general chat/);
  assert.match(all.message, /again one by one/);
  assert.equal(all.ok, 'Take away from every repo');
  assert.match(revokeConfirm('docs', one).message, /^Take demo's access to docs away\?/);

  for (const [chip, answer] of [[everyRepo, false], [everyRepo, true], [one, false], [one, true]]) {
    const asked = [];
    const calls = [];
    const ran = await revokeAccess(
      'docs',
      chip,
      async (message, ok) => { asked.push([message, ok]); return answer; },
      async (repo, all) => { calls.push([repo, all]); },
    );
    assert.equal(ran, answer);
    assert.deepEqual(asked, [[revokeConfirm('docs', chip).message, revokeConfirm('docs', chip).ok]]);
    assert.deepEqual(calls, answer ? [[chip.repo, chip.all]] : [], `${chip.key} ${answer}`);
  }
});

/** A check whose answer the test gives when it likes. */
function deferredAsk() {
  const asked = [];
  const ask = (name) => new Promise((resolve, reject) => asked.push({ name, resolve, reject }));
  return { asked, ask };
}
const failed = (err) => ({ check: 'error', error: String(err), checked_at: at });

test('a check belongs to the connection, not its name', () => {
  const oauth = conn({ created_at: 100 });
  const bearer = conn({ url: 'https://other.example.com/mcp', auth: 'secret:DOCS_TOKEN', oauth: null, created_at: 200 });
  assert.notEqual(connectionKey(oauth), connectionKey(bearer));
  assert.equal(connectionKey(oauth), connectionKey({ ...oauth, status: 'expired' }));
  // Even the same address and auth, added again, is another connection.
  assert.notEqual(connectionKey(oauth), connectionKey({ ...oauth, created_at: 101 }));
});

test('a connection replaced under its name is checked again, and the old answer is dropped', async () => {
  const checks = new ConnectionChecks();
  const { asked, ask } = deferredAsk();
  let changes = 0;
  const changed = () => { changes += 1; };
  const old = conn({ created_at: 100 });
  const replaced = conn({ url: 'http://127.0.0.1:9/mcp', auth: 'secret:DOCS_TOKEN', oauth: null, created_at: 200 });

  // The old one, checked and connected with 7 tools.
  const first = runCheck(checks, old, ask, changed, failed);
  assert.equal(checks.checking(connectionKey(old)), true);
  // A second click while one is under way asks nothing more.
  await runCheck(checks, old, ask, changed, failed);
  assert.equal(asked.length, 1);
  asked[0].resolve({ check: 'ok', tools: 7, checked_at: at });
  await first;
  assert.deepEqual(checks.result(connectionKey(old)), { check: 'ok', tools: 7, checked_at: at });

  // Removed and added again under the same name: the list now has only the new one.
  assert.equal(checks.keepOnly([connectionKey(replaced)]), true);
  assert.equal(checks.result(connectionKey(replaced)), null);
  assert.equal(checks.unchecked(connectionKey(replaced)), true, 'the new endpoint gets its own check');
  const second = runCheck(checks, replaced, ask, changed, failed);
  assert.equal(asked.length, 2);
  asked[1].resolve({ check: 'unreachable', error: "couldn't reach the MCP connection docs", checked_at: at });
  await second;
  assert.equal(checks.result(connectionKey(replaced)).check, 'unreachable');
  assert.equal(connectionState(replaced, checks.result(connectionKey(replaced))).key, 'unreachable');
  assert.equal(checks.result(connectionKey(old)), null);
  assert.ok(changes >= 4);
});

test('an answer that comes back after removal, replacement or a newer check is dropped', async () => {
  const checks = new ConnectionChecks();
  const { asked, ask } = deferredAsk();
  const old = conn({ created_at: 100 });
  const replaced = conn({ url: 'https://other.example.com/mcp', created_at: 200 });

  // Removed on the page while its check is under way.
  const removed = runCheck(checks, old, ask, () => {}, failed);
  checks.forget(connectionKey(old));
  assert.equal(checks.checking(connectionKey(old)), false);
  asked[0].resolve({ check: 'ok', tools: 7, checked_at: at });
  await removed;
  assert.equal(checks.result(connectionKey(old)), null);

  // Replaced (the list reloaded without it) while its check is under way.
  const stale = runCheck(checks, old, ask, () => {}, failed);
  checks.keepOnly([connectionKey(replaced)]);
  const fresh = runCheck(checks, replaced, ask, () => {}, failed);
  asked[2].resolve({ check: 'refused', error: 'x', checked_at: at });
  await fresh;
  asked[1].resolve({ check: 'ok', tools: 7, checked_at: at });
  await stale;
  assert.equal(checks.result(connectionKey(old)), null);
  assert.equal(checks.result(connectionKey(replaced)).check, 'refused');

  // Removed and the same connection's key checked again: the first answer is still stale.
  const before = runCheck(checks, replaced, ask, () => {}, failed);
  checks.forget(connectionKey(replaced));
  const after = runCheck(checks, replaced, ask, () => {}, failed);
  asked[4].resolve({ check: 'ok', tools: 2, checked_at: at });
  await after;
  asked[3].resolve({ check: 'ok', tools: 9, checked_at: at });
  await before;
  assert.equal(checks.result(connectionKey(replaced)).tools, 2);
});

test('a failed check is kept as an error, and recovers on the next check', async () => {
  const checks = new ConnectionChecks();
  const { asked, ask } = deferredAsk();
  const c = conn({});
  const first = runCheck(checks, c, ask, () => {}, failed);
  asked[0].reject('ponsd isn\'t running');
  await first;
  assert.deepEqual(checks.result(connectionKey(c)), { check: 'error', error: "ponsd isn't running", checked_at: at });
  assert.equal(checks.unchecked(connectionKey(c)), false, 'not asked again by itself');
  const again = runCheck(checks, c, ask, () => {}, failed);
  assert.equal(checks.result(connectionKey(c)), null, 'the old result goes while checking');
  asked[1].resolve({ check: 'ok', tools: 3, checked_at: at });
  await again;
  assert.equal(connectionState(c, checks.result(connectionKey(c))).label, 'connected · 3 tools');
});
