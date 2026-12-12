import assert from 'node:assert/strict';
import { test } from 'node:test';
import { approvalDetail, decisionsCount, literal, machineWaiting, matchesApproval, timeLeft, waitingItems as itemsAt, waitingSecrets as secretsAt } from './waitingRules.ts';

const waitingItems = (projects, labels, answered) => itemsAt(projects, labels, answered, (_repo, at) => at);
const waitingSecrets = (projects, labels, answered) => secretsAt(projects, labels, answered, (_repo, at) => at);

const approval = (id, more = {}) => ({
  id, category: 'tool', tool: 'Bash', input: {}, summary: '', requester: 'chat', lane: null,
  created_at: 1000, expires_at: 2000, status: 'pending', ...more,
});

test('the same id in two projects, or asked again, is never the same approval', () => {
  const projects = [
    { repo: '/a', name: 'a', approvals: [approval(1), approval(1, { created_at: 5, expires_at: 1500 })] },
    { repo: '/b', name: 'b', approvals: [approval(1), approval(1, { requester: 'agent', lane: 'x' })] },
    { repo: '@machine:n1:/a', name: 'a', approvals: [approval(1)] },
    { repo: '/broken', name: 'broken', approvals: [], error: 'its folder is missing' },
  ];
  const items = waitingItems(projects, new Map([['/b', 'b · work']]), new Set());
  assert.equal(new Set(items.map((i) => i.key)).size, 5);
  assert.equal(items[0].approval.created_at, 5, 'soonest to expire first');
  assert.equal(items.find((i) => i.repo === '/b').project, 'b · work');
  // Answering one hides only that one.
  const left = waitingItems(projects, new Map(), new Set([items[0].key]));
  assert.deepEqual(left.map((i) => i.key), items.slice(1).map((i) => i.key));
  assert.equal(waitingItems([{ repo: '/a', name: 'a', approvals: [approval(1, { status: 'expired' })] }], new Map(), new Set()).length, 0);
});

test('what waits on another computer is kept apart from what waits here', () => {
  const said = [
    { repo: '/a', name: 'a', approvals: [approval(1)] },
    { repo: '@general', name: 'General', approvals: [approval(1)] },
    { repo: '/gone', name: 'gone', approvals: [], error: 'its folder is missing' },
  ];
  const there = machineWaiting('nMini', said);
  assert.deepEqual(there.map((p) => p.repo), ['@machine:nMini:/a', '@machine:nMini:@general', '@machine:nMini:/gone']);
  assert.equal(there[2].error, 'its folder is missing');
  const items = waitingItems([...said, ...there.map((p) => ({ ...p, machine: 'Mac mini' }))], new Map(), new Set());
  assert.equal(new Set(items.map((i) => i.key)).size, 4);
  assert.deepEqual(items.filter((i) => i.machine).map((i) => i.repo).sort(), ['@machine:nMini:/a', '@machine:nMini:@general']);
  // Answering it there leaves the same one here.
  const key = items.find((i) => i.repo === '@machine:nMini:/a').key;
  const left = waitingItems([...said, ...there], new Map(), new Set([key]));
  assert.deepEqual(left.map((i) => i.repo).sort(), ['/a', '@general', '@machine:nMini:@general']);
});

test('the soonest comes first by how long each has, whatever the clocks say', () => {
  const left = { '/here': 8, '@machine:nFast:/a': 5, '@machine:nSlow:/a': 12, '@machine:nOld:/a': Infinity, '@machine:nOld:/b': Infinity, '@machine:nFast:/gone': 0 };
  const projects = Object.keys(left).reverse().map((repo) => ({ repo, name: 'a', approvals: [approval(1, { expires_at: repo.includes('nFast') ? 9e12 : 2000 })] }));
  const items = itemsAt(projects, new Map(), new Set(), (repo) => left[repo]);
  assert.deepEqual(items.map((i) => i.repo), Object.keys(left).slice(0, 5).sort((a, b) => left[a] - left[b] || (a < b ? -1 : 1)));
  // The approval is as it was said: when it was asked goes with the answer.
  assert.deepEqual(items.map((i) => i.approval.created_at), [1000, 1000, 1000, 1000, 1000]);
});

test('an answer that makes no sense is not shown', () => {
  for (const bad of [null, undefined, 'x', {}, [null], [7], [{}], [{ repo: '', name: 'a', approvals: [] }], [{ repo: '/a', name: 'a' }],
    [{ repo: '/a', approvals: [] }], [{ repo: '@machine:nOther:/a', name: 'a', approvals: [approval(1)] }]]) {
    assert.deepEqual(machineWaiting('nMini', bad), [], JSON.stringify(bad));
  }
  const some = machineWaiting('nMini', [{ repo: '/a', name: 'a', error: 7, approvals: [approval(1), null, {}, approval('2'), approval(3, { summary: null })] }]);
  assert.deepEqual(some, [{ repo: '@machine:nMini:/a', name: 'a', approvals: [approval(1)] }]);
});

test('the Decisions count covers everything, and says what blocks work', () => {
  assert.equal(decisionsCount(0, 0), null);
  assert.equal(decisionsCount(0, 3), '3');
  assert.equal(decisionsCount(2, 0), '2 waiting');
  assert.equal(decisionsCount(2, 3), '2 of 5 waiting');
});

test('the time left shows in the last ten minutes', () => {
  const at = timeLeft;
  assert.equal(at(Infinity), null);
  assert.equal(at(10 * 60_000 + 1), null);
  assert.equal(at(10 * 60_000), '10 min left');
  assert.equal(at(61_000), '2 min left');
  assert.equal(at(59_000), 'Under a minute left');
  assert.equal(at(0), 'Expiring');
});

test("an agent's text can't hide or reorder anything", () => {
  assert.equal(literal('rm \u202Ecod.exe\u200B\u0007'), 'rm ⟨U+202E⟩cod.exe⟨U+200B⟩⟨U+0007⟩');
  assert.equal(literal('a\r\n\tb <b>é 👩🏽‍💻</b>'), 'a\n\tb <b>é 👩🏽‍💻</b>');
});

test('the card has what the summary cut short', () => {
  const detail = (tool, input, summary = '', category = 'tool') => approvalDetail({ category, tool, input, summary });
  const text = (blocks) => blocks.map((b) => [b.label, ...b.lines.map((l) => l.sign + l.text)].join('|')).join(' ');
  assert.match(text(detail('Bash', { command: 'ls', description: 'x' }, 'run `ls`')), /^Command\|ls With\|/);
  const long = `echo ${'a'.repeat(300)}`;
  assert.equal(text(detail('Bash', { command: long }, `run \`${long.slice(0, 200)}…\``)), `Command|${long}`);
  assert.match(text(detail('Bash', { command: 'ls', dangerouslyDisableSandbox: true }, 'run `ls`')), /dangerouslyDisableSandbox/);
  assert.match(text(detail('Edit', { file_path: '/x', old_string: 'a\nb', new_string: 'c' })), /^Change\|-a\|-b\|\+c Full request\|.*file_path/);
  assert.match(text(detail('Write', { file_path: '/x', content: 'hi' })), /^New contents\|\+hi Full request\|.*file_path/);
  assert.match(text(detail('pons_land', { lane: 'x', error: 'a.env:1 (token)' }, '', 'secrets')), /^Why it needs you\|a.env:1 \(token\) With\|.*lane/);
  assert.match(text(detail('WebFetch', { url: 'https://x' })), /Details\|\{\|.*https:\/\/x/);
  assert.equal(text(detail('AskUserQuestion', { questions: [] }, '', 'question')), '');
  assert.equal(text(detail('X', null)), '');
});

test('significant whitespace and edit targets survive misleading summaries', () => {
  const command = 'echo safe\nrm important';
  const blocks = approvalDetail({ category: 'tool', tool: 'Bash', input: { command }, summary: `run \`${command}\`` });
  assert.deepEqual(blocks[0].lines.map((l) => l.text), ['echo safe', 'rm important']);
  const file_path = '/a/'.repeat(150) + 'credentials';
  const input = { file_path, old_string: 'false', new_string: 'true', replace_all: true };
  const edit = approvalDetail({ category: 'tool', tool: 'Edit', input, summary: 'edit /a/…' });
  assert.deepEqual(JSON.parse(edit.at(-1).lines.map((l) => l.text).join('\n')), input);
});

test('stale transcript rows cannot borrow a new request timestamp, and expired lists clear offline', () => {
  const a = approval(1);
  const e = { ...a, kind: 'approval_request', seq: 1, ts: a.created_at + 1 };
  assert.equal(matchesApproval(e, a), true);
  assert.equal(matchesApproval(e, undefined), false);
  assert.equal(matchesApproval(e, { ...a, created_at: e.ts + 1 }), false);
  assert.equal(matchesApproval(e, { ...a, input: { command: 'another command' } }), false);
  assert.equal(matchesApproval(e, { ...a, status: 'allowed' }), false);
  assert.deepEqual(itemsAt([{ repo: '/a', name: 'a', approvals: [a] }], new Map(), new Set(), () => 0), []);
});

const secret = (id, more = {}) => ({
  id, name: 'STRIPE_KEY', reason: 'deploy', repo: '/a', lane: null, scope: 'chat', status: 'open', asked_by: 'agent:main-chat',
  created_at: 1000, expires_at: 2000, ...more,
});

test('secret requests wait in General too, from main chats and lanes, each its own', () => {
  const projects = [
    { repo: '/a', name: 'a', approvals: [approval(1)], secret_requests: [secret(1), secret(2, { lane: 'deploy', scope: 'lane', created_at: 900 })] },
    { repo: '/b', name: 'b', approvals: [], secret_requests: [secret(1)] },
    { repo: '@general', name: 'General', approvals: [] },
    { repo: '/c', name: 'c', approvals: [], secret_requests: [secret(3, { status: 'saved' }), secret(4, { expires_at: 0 })] },
  ];
  const list = waitingSecrets(projects, new Map([['/b', 'b · work']]), new Set());
  assert.deepEqual(list.map((s) => [s.repo, s.request.id]), [['/a', 2], ['/a', 1], ['/b', 1]], 'open ones, oldest first');
  assert.equal(new Set(list.map((s) => s.key)).size, 3, 'the same id in two projects is two requests');
  assert.equal(list[2].project, 'b · work');
  assert.equal(list[0].request.lane, 'deploy');
  // Kept apart from approvals: the same id there is another thing.
  assert.ok(!waitingItems(projects, new Map(), new Set()).some((i) => list.some((s) => s.key === i.key)));
  // Answering one here hides only that one.
  assert.deepEqual(waitingSecrets(projects, new Map(), new Set([list[1].key])).map((s) => s.key), [list[0].key, list[2].key]);
  // One with no expiry stays until it's answered.
  assert.equal(waitingSecrets([{ repo: '/a', name: 'a', approvals: [], secret_requests: [secret(5, { expires_at: null })] }], new Map(), new Set()).length, 1);
});

test('secret requests from another computer are checked like its approvals', () => {
  const there = machineWaiting('nMini', [{
    repo: '/a', name: 'a', approvals: [],
    secret_requests: [secret(1), null, {}, secret('2'), secret(3, { scope: 'everyone' }), secret(4, { name: 7 }), secret(5, { lane: 3 }), secret(6, { lane: 'x', scope: 'lane' })],
  }, { repo: '/b', name: 'b', approvals: [], secret_requests: 'nope' }]);
  assert.deepEqual(there[0].secret_requests.map((r) => r.id), [1, 6]);
  assert.equal(there[0].repo, '@machine:nMini:/a');
  assert.equal(there[1].secret_requests, undefined);
  const list = waitingSecrets(there.map((p) => ({ ...p, machine: 'Mac mini' })), new Map(), new Set());
  assert.deepEqual(list.map((s) => [s.repo, s.machine]), [['@machine:nMini:/a', 'Mac mini'], ['@machine:nMini:/a', 'Mac mini']]);
});
