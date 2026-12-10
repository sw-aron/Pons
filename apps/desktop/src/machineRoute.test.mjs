import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { GENERAL, generalProject, isGeneral, isRemote, machineRepo, OPS, parseRepo, repoFolder, routeCommand } from './machineRoute.ts';

const PATH = '/Users/you/code/demo';
const REF = machineRepo('nMini:1', PATH);

test('a ref keeps machine and path apart from a local project at the same path', () => {
  assert.notEqual(REF, PATH);
  assert.notEqual(REF, machineRepo('nOther', PATH));
  assert.deepEqual(parseRepo(REF), { machine: 'nMini:1', path: PATH });
  assert.deepEqual(parseRepo(PATH), { machine: null, path: PATH });
  assert.deepEqual(parseRepo(machineRepo('n1', 'C:\\code\\demo')), { machine: 'n1', path: 'C:\\code\\demo' });
  assert.equal(repoFolder(machineRepo('n1', 'C:\\code\\demo\\')), 'demo');
  for (const bad of ['@machine:', '@machine:n1', '@machine:n1:', '@machine::/x']) assert.throws(() => parseRepo(bad));
});

test('local commands pass through untouched', () => {
  assert.equal(routeCommand('pons', { repo: PATH, request: { method: 'lanes' } }), null);
  assert.equal(routeCommand('repos', {}), null);
  assert.equal(routeCommand('pons', { repo: '@general', request: { method: 'chat_status' } }), null);
});

test('requests go to the machine with its own path', () => {
  const request = { method: 'chat_send', params: { text: 'hi' } };
  assert.deepEqual(routeCommand('pons', { repo: REF, request }),
    { machine: 'nMini:1', command: 'machine_pons', args: { machine: 'nMini:1', repo: PATH, request } });
});

const THERE = machineRepo('nMini:1', GENERAL);

test('General on another computer is asked there, and only there', () => {
  for (const repo of [GENERAL, THERE]) assert.ok(isGeneral(repo));
  for (const repo of [PATH, REF, '/x/@general', machineRepo('n1', '/@general')]) assert.ok(!isGeneral(repo));
  for (const method of ['chat_open', 'chat_log', 'chat_send', 'chat_stop', 'chat_unsend', 'chat_run', 'chat_answer', 'chat_decision_answer',
    'chat_reset', 'chat_sessions', 'chat_attachment', 'chat_mode', 'general_unwatch', 'general_waiting']) {
    const request = { method, params: {} };
    assert.deepEqual(routeCommand('pons', { repo: THERE, request }),
      { machine: 'nMini:1', command: 'machine_pons', args: { machine: 'nMini:1', repo: GENERAL, request } });
    assert.equal(routeCommand('pons', { repo: GENERAL, request }), null);
  }
  // What the computer itself is asked doesn't name a project.
  assert.deepEqual(routeCommand('agent_options', { repo: THERE }).args, { machine: 'nMini:1', name: 'agent_options', args: {} });
  // It has no lanes.
  for (const command of ['agent_start', 'agent_send', 'land_tested', 'test']) assert.throws(() => routeCommand(command, { repo: THERE, lane: 'x' }));
  // Its files and terminal aren't here.
  for (const command of ['open_in_terminal', 'reveal', 'chat_attachment_preview']) assert.throws(() => routeCommand(command, { repo: THERE, path: '/x' }));
});

// Every command the app has, as api.ts and previews.ts name them.
const source = ['api.ts', 'previews.ts'].map((f) => readFileSync(new URL(f, import.meta.url), 'utf8')).join('\n');
const commands = [...new Set([...source.matchAll(/\bcall(?:<[^()]*?>)?\(\s*"([a-z_]+)"/g)].map((m) => m[1]))];

test('no command aimed at a remote project ever runs here', () => {
  assert.ok(commands.length > 60, `found only ${commands.length} commands`);
  for (const command of commands) {
    for (const key of ['repo', 'path', 'dir', 'dest', 'start']) {
      const args = { [key]: REF, lane: 'x', confirm_human: true, request: { method: 'lanes' } };
      let routed;
      try { routed = routeCommand(command, args); } catch { continue; } // refused: fine
      assert.ok(routed, `${command} with a remote ${key} would run here`);
      assert.equal(routed.machine, 'nMini:1');
      assert.match(routed.command, /^machine_(pons|op)$/);
      assert.equal(isRemote(JSON.stringify(routed.args.repo ?? routed.args.args.repo).slice(1)), false);
      assert.equal(routed.args.repo ?? routed.args.args.repo, PATH);
    }
  }
  assert.throws(() => routeCommand('pons', { repo: PATH, request: { method: 'x', params: { repos: [REF] } } }));
});

// apps/daemon/tests/machines_app.rs sends the same ones to a real ponsd.
test('every op is sent as ponsd takes it', () => {
  const fixture = JSON.parse(readFileSync(new URL('machineRoute.fixture.json', import.meta.url), 'utf8'));
  for (const { command, args, op, sends } of fixture) {
    assert.deepEqual(routeCommand(command, { repo: REF, ...args }),
      { machine: 'nMini:1', command: 'machine_op', args: { machine: 'nMini:1', name: op, args: { repo: PATH, ...sends } } });
  }
  assert.deepEqual([...new Set(fixture.map((f) => f.command))].sort(), Object.keys(OPS).sort());
});

test('setting up General is about this computer', () => {
  assert.equal(routeCommand('agent_setup', { force: true }), null);
  assert.ok(commands.includes('agent_setup'));
  assert.throws(() => routeCommand('agent_setup', { repo: REF, force: true }));
});

test('what an op would silently drop is refused instead', () => {
  const at = { repo: REF, lane: 'x' };
  assert.throws(() => routeCommand('agent_send', { ...at, text: 'hi', attachments: [{ path: '/a' }] }));
  assert.throws(() => routeCommand('agent_send', { ...at, text: 'hi', model: 'opus' }));
  assert.throws(() => routeCommand('agent_start', { ...at, task: 't', issue: '#1' }));
  assert.throws(() => routeCommand('agent_start', { ...at, task: 't', withoutSandbox: true, confirmHuman: true }));
  assert.throws(() => routeCommand('land_tested', { ...at, allow_secrets: ['a:1'] }));
  assert.equal(routeCommand('land_tested', { ...at, allow_secrets: [] }).args.name, 'land_tested');
  assert.throws(() => routeCommand('approve', { ...at, confirm_human: false }));
});

test("General's tool calls link to the project they name, on whichever computer (L117)", () => {
  const machines = [
    { id: 'nBook', name: 'macbook', this: true, repos: [{ path: '/b/site', name: 'site' }] },
    { id: 'nMini', name: 'mini', repos: [{ path: '/m/api', name: 'api' }] },
    { id: 'nStudio', name: 'studio', repos: [{ path: '/s/app', name: 'app' }] },
  ];
  const here = GENERAL;
  const onMini = machineRepo('nMini', GENERAL);
  // A plain path or name is General's own computer's.
  assert.equal(generalProject(here, '/b/site', machines), '/b/site');
  assert.equal(generalProject(onMini, 'api', machines), machineRepo('nMini', '/m/api'));
  // A reference is the computer it names, by id or name, the project by path or name.
  assert.equal(generalProject(here, '@machine:nStudio:/s/app', machines), machineRepo('nStudio', '/s/app'));
  assert.equal(generalProject(onMini, '@machine:STUDIO:app', machines), machineRepo('nStudio', '/s/app'));
  // ...which may be this one.
  assert.equal(generalProject(onMini, '@machine:nBook:/b/site', machines), '/b/site');
  assert.equal(generalProject(onMini, '@machine:macbook:site', machines), '/b/site');
  // Nothing to link to.
  for (const name of [undefined, GENERAL, '@machine:nowhere:/x', '@machine:nMini:@general', '@machine:']) {
    assert.equal(generalProject(onMini, name, machines), undefined, name);
  }
  assert.equal(generalProject(here, '@machine:nStudio:/s/app', null), undefined);
});
