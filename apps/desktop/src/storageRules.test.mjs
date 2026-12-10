import assert from 'node:assert/strict';
import { test } from 'node:test';
import { useModules } from './testModules.mjs';

useModules({});
const {
  addSizes, agoText, cleanAllConfirm, laneActions, laneState, measuringText, removeConfirm, removeFinishedError, removeRefusal,
  sizeDetail, sizeText, volumeRows,
} = await import('./storageRules.ts');

const G = 1_000_000_000;
const size = (bytes, own) => ({ bytes, own, entries: 1 });
const lane = (over) => ({
  lane: 'parser-fix', path: '/Users/x/.pons/lanes/r/parser-fix', intent: 'Fix the parser', status: 'landed',
  last_activity: 0,
  sizes: {
    measured_at: 0, change_id: 'c', source: size(2 * G, 0.1 * G), build: size(18 * G, 18 * G), private: size(40_000, 40_000),
  },
  would_free: size(18 * G, 18 * G),
  ...over,
});

test('sizes say "up to" unless every block is the files\' own', () => {
  assert.equal(sizeText(size(18 * G, 18 * G)), '18 GB');
  assert.equal(sizeText(size(2 * G, 0.1 * G)), 'up to 2.0 GB');
  // A file system that can't tell (no `own`): always an upper bound.
  assert.equal(sizeText(size(5 * G)), 'up to 5.0 GB');
  assert.equal(sizeText(null), '–');
  assert.equal(sizeDetail(size(18 * G, 18 * G)), '');
  assert.match(sizeDetail(size(2 * G, 0.1 * G)), /^At least 100 MB is only here/);
  assert.match(sizeDetail(size(5 * G)), /can't say how many are shared/);
  assert.deepEqual(addSizes(size(1, 1), size(2, 2)), { bytes: 3, own: 3, entries: 2 });
  assert.equal(addSizes(size(1, 1), size(2)).own, undefined);
  // Hard links kept elsewhere: "up to", and the tooltip says deleting frees none of them.
  const linked = { bytes: G, own: 0, entries: 1, shared: G };
  assert.match(sizeText(linked), /^up to /);
  assert.match(sizeDetail(linked), /another name \(a hard link\) outside/);
  assert.equal(addSizes(linked, size(1, 1)).shared, G);
  assert.equal('shared' in addSizes(size(1, 1), size(2, 2)), false);
});

test('only a landed lane nothing is using may be cleaned or removed', () => {
  assert.deepEqual(laneActions(lane({})), { clean: true, remove: true, why: null });
  const open = laneActions(lane({ status: 'open', blocked: "it hasn't landed", would_free: undefined }));
  assert.deepEqual(open, { clean: false, remove: false, why: "Not from here: it hasn't landed." });
  const busy = lane({ busy: 'an agent is running in it', blocked: 'an agent is running in it', would_free: undefined });
  assert.equal(laneActions(busy).remove, false);
  assert.equal(laneState(busy).state, 'busy');
  assert.equal(laneState(lane({})).state, 'landed');
  assert.equal(laneState(lane({ status: 'open' })).state, 'open');
  // Landed with nothing to delete: removing is still offered.
  const empty = laneActions(lane({ would_free: size(0, 0) }));
  assert.deepEqual(empty, { clean: false, remove: true, why: 'No build output to delete.' });
  // Not measured yet: stage 1's dry run will say.
  assert.equal(laneActions(lane({ sizes: undefined, would_free: undefined })).clean, true);
});

test('removing checks the lane afresh and says exactly what goes', () => {
  const skipped = { dry_run: true, bytes: 0, lanes: [{ lane: 'parser-fix', path: '', status: 'skipped', reason: 'it has unlanded work (2 files)', items: [], bytes: 0 }] };
  assert.equal(removeRefusal(skipped, 'parser-fix'), "Lane parser-fix can't be removed from here: it has unlanded work (2 files).");
  const fine = { dry_run: true, bytes: 0, lanes: [{ lane: 'parser-fix', path: '', status: 'nothing', items: [], bytes: 0 }] };
  assert.equal(removeRefusal(fine, 'parser-fix'), null);
  assert.match(removeRefusal({ dry_run: true, bytes: 0, lanes: [] }, 'parser-fix'), /couldn't be checked/);

  const text = removeConfirm(lane({}), '/Users/x/.pons/private/abc');
  assert.match(text, /^Remove lane "parser-fix"\? Its folder \/Users\/x\/\.pons\/lanes\/r\/parser-fix is deleted/);
  assert.match(text, /\(up to 20 GB: source up to 2\.0 GB, build output 18 GB\)/);
  assert.match(text, /private notes \(\.pons-private, 40 KB\) move to \/Users\/x\/\.pons\/private\/abc\/parser-fix-<time>\//);
  assert.match(text, /if they can't be archived, nothing is removed/);
  const unmeasured = removeConfirm(lane({ sizes: undefined }), '/a');
  assert.match(unmeasured, /is deleted\. It has landed/);
  assert.match(unmeasured, /Anything in its \.pons-private folder moves to \/a\/parser-fix-<time>\//);
});

test('cleaning every finished lane lists what goes in each project, or why nothing does', () => {
  const report = (lanes) => ({ dry_run: true, bytes: lanes.reduce((n, l) => n + l.bytes, 0), lanes });
  const dry = [
    { name: 'pons', report: report([{ lane: 'a', path: '', status: 'would_clean', items: [{ path: 'target/debug', bytes: 3 * G }], bytes: 3 * G }]) },
    { name: 'web', report: report([{ lane: 'b', path: '', status: 'skipped', reason: 'its preview is running', items: [], bytes: 0 }]) },
  ];
  const { text } = cleanAllConfirm(dry);
  assert.match(text, /^Delete 3\.0 GB of build output from finished lanes\? pons\/a\/target\/debug \(3\.0 GB\)\./);
  assert.match(text, /\.pons-private folder stay/);
  assert.match(text, /Left alone: web\/b \(its preview is running\)\.$/);
  const none = cleanAllConfirm([dry[1]]);
  assert.equal(none.text, null);
  assert.equal(none.none, 'Nothing to delete. Left alone: web/b (its preview is running).');
  assert.equal(cleanAllConfirm([]).none, 'No finished lane has build output to delete.');
});

test('volumes show free space and the disk guard\'s lines', () => {
  const guard = {
    settings: { enabled: true, warn_percent: 15, warn_gb: 30, act_percent: 8, act_gb: 15 },
    level: 'warn', starts_refused: false, starts_overridden: false, checked_at: 0,
    volumes: [{
      volume: '1', places: [{ path: '/Users/x/.pons/lanes', kind: 'lanes' }, { path: '/Users/x/code/pons', kind: 'main_checkout', repo: 'pons' }],
      total: 1000 * G, free: 212 * G, warn_below: 30 * G, act_below: null, level: 'ok', reclaimable: null, reclaimable_lanes: 0, reclaimable_by_hand: 0,
    }],
  };
  const [row] = volumeRows(guard);
  assert.equal(row.free, '212 GB free of 1.0 TB (21%)');
  assert.equal(row.lines, "Warns below 30 GB, doesn't clean");
  assert.equal(row.where, '/Users/x/.pons/lanes, pons checkout');
  guard.settings.enabled = false;
  assert.equal(volumeRows(guard)[0].lines, 'The disk guard is off.');
  assert.deepEqual(volumeRows(null), []);
});

test('times and measuring are said plainly', () => {
  const now = 1_800_000_000_000;
  assert.equal(agoText(now / 1000 - 5, now), 'just now');
  assert.equal(agoText(now / 1000 - 600, now), '10 min ago');
  assert.equal(agoText(now / 1000 - 3 * 3600, now), '3 h ago');
  assert.equal(agoText(now / 1000 - 86400, now), '1 day ago');
  assert.equal(agoText(0, now), '–');
  const base = { repo: '/r', measuring: false, lanes: [], total: size(0, 0), reclaimable: size(0, 0), trash_path: '', archive_path: '', archive_all_path: '', auto_clean: true };
  assert.equal(measuringText({ ...base }), 'Not measured yet.');
  assert.equal(measuringText({ ...base, measuring: true, measuring_lane: 'a' }), 'Measuring a…');
  assert.equal(measuringText({ ...base, measured_at: 1 }), null);
});

test('an older ponsd that does not know lane_remove_finished asks to update Pons; nothing else is reworded', () => {
  const old = 'bad request: unknown variant `lane_remove_finished`, expected one of `ping`, `lane_remove`';
  const said = removeFinishedError(old);
  assert.match(said, /^Update Pons on this computer/);
  assert.match(said, /nothing was removed/);
  assert.ok(said.includes(old), said);
  // The CLI's client already said it: not said twice.
  const fromClient = 'Update Pons on this computer: … ponsd v0.2.18 couldn\'t read this request (ponsd said: unknown variant `lane_remove_finished`)';
  assert.equal(removeFinishedError(fromClient), fromClient);
  const refused = "lane parser-fix wasn't removed: it has unlanded changes";
  assert.equal(removeFinishedError(refused), refused);
});
