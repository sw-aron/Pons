import assert from 'node:assert/strict';
import { test } from 'node:test';
import { useModules } from './testModules.mjs';

useModules({});
const { diskBanner, keepDismissal } = await import('./diskGuardRules.ts');

const G = 1_000_000_000;
const volume = (over) => ({
  volume: '1', places: [{ path: '/Users/x/.pons/lanes', kind: 'lanes' }], total: 1000 * G, free: 200 * G,
  warn_below: 30 * G, act_below: 15 * G, level: 'ok', reclaimable: null, reclaimable_lanes: 0,
  reclaimable_by_hand: 0, ...over,
});
const report = (volumes, over = {}) => ({
  settings: { enabled: true, warn_percent: 15, warn_gb: 30, act_percent: 8, act_gb: 15 },
  level: volumes.some((v) => v.level === 'act') ? 'act' : volumes.some((v) => v.level === 'warn') ? 'warn' : 'ok',
  volumes, starts_refused: false, starts_overridden: false, checked_at: 0, ...over,
});

test('nothing to say while there is room, or when the guard is off', () => {
  assert.equal(diskBanner(report([volume({})])), null);
  assert.equal(diskBanner(null), null);
  const off = report([volume({ level: 'warn', free: 20 * G })]);
  off.settings.enabled = false;
  assert.equal(diskBanner(off), null);
});

test('below the warning line it says what finished lanes would free', () => {
  const b = diskBanner(report([volume({}), volume({ volume: '2', level: 'warn', free: 22 * G, reclaimable: 41 * G, reclaimable_lanes: 6 })]));
  assert.equal(b.tone, 'warn');
  assert.equal(b.title, 'Disk space is low');
  assert.match(b.detail, /^22 GB free on the volume holding \/Users\/x\/\.pons\/lanes\./);
  assert.match(b.detail, /would free 41 GB \(6 lanes\)/);
  assert.equal(b.clean, true);
  assert.equal(b.override, null);
  assert.equal(b.key, '2|warn');
});

test('below the action line starts are paused until the owner overrides', () => {
  const v = volume({ level: 'act', free: 9 * G, reclaimable: 0 });
  const paused = diskBanner(report([v], { starts_refused: true }));
  assert.equal(paused.title, 'Disk space is critically low: agent starts are paused');
  assert.equal(paused.override, 'start');
  assert.equal(paused.clean, false);
  assert.match(paused.detail, /No finished lane has build output to delete/);
  const r = report([v], { starts_overridden: true });
  r.settings.starts_allowed_until = 1_900_000_000;
  const overridden = diskBanner(r);
  assert.equal(overridden.title, 'Disk space is critically low');
  assert.equal(overridden.override, 'end');
  assert.match(overridden.detail, /Agents start anyway until \d\d:\d\d\./);
});

test('a dismissal lasts one streak: it resets once space recovers or the level changes', () => {
  const warn = diskBanner(report([volume({ level: 'warn', free: 20 * G })]));
  const act = diskBanner(report([volume({ level: 'act', free: 9 * G })]));
  const ok = diskBanner(report([volume({})]));
  // Still the same banner: stays dismissed.
  assert.equal(keepDismissal(warn.key, warn), warn.key);
  // Space recovered: forgotten, so the next warn shows again.
  assert.equal(keepDismissal(warn.key, ok), null);
  // Worse (or better) on the same volume: shown again.
  assert.equal(keepDismissal(warn.key, act), null);
  assert.equal(keepDismissal(null, warn), null);
});
