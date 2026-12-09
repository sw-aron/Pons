import assert from 'node:assert/strict';
import { test } from 'node:test';
import { forNowLeft, generalOf, generals, homeChoices } from './generalHomeRules.ts';
import { GENERAL, machineRepo } from './machineRoute.ts';

const machine = (id, o = {}) => ({ id, name: id, this: false, online: true, state: 'connected', os: 'macos', one_general: true, general_home: false, ...o });
const book = machine('nBook', { this: true });
const mini = machine('nMini', { general_home: true });
const there = machineRepo('nMini', GENERAL);
const away = { online: false, state: 'offline' };

test('a computer on its own has its own General', () => {
  assert.equal(generalOf([book], null).repo, GENERAL);
  assert.equal(generalOf([], null).repo, GENERAL);
  // Nothing settled yet, or the others have an older Pons.
  assert.equal(generalOf([book, machine('nMini')], null).repo, GENERAL);
  const old = { id: 'nMini', name: 'nMini', this: false, online: true, state: 'connected', os: 'macos' };
  assert.equal(generalOf([book, old], null).repo, GENERAL);
  assert.deepEqual(homeChoices([book, old]), []);
});

test('it is not guessed before the computers are listed', () => {
  assert.equal(generalOf(null, null), null);
  assert.deepEqual(forNowLeft(null, { home: 'nMini', back: true }), { home: 'nMini', back: true });
});

test('every computer opens the one at its home', () => {
  assert.equal(generalOf([book, mini], null).repo, there);
  assert.equal(generalOf([{ ...book, general_home: true }, machine('nMini')], null).repo, GENERAL);
});

test('a home that is away stays the home', () => {
  for (const state of ['offline', 'connecting', 'refused']) {
    const g = generalOf([book, { ...mini, online: state !== 'offline', state }], null);
    assert.equal(g.repo, there, state);
    assert.equal(g.home.id, 'nMini');
  }
  // One that's kept out isn't.
  assert.equal(generalOf([book, { ...mini, state: 'excluded' }], null).repo, GENERAL);
  assert.equal(generalOf([book, { ...mini, removed: true }], null).repo, GENERAL);
});

test('this computer\'s for now, until asked to go back', () => {
  const forNow = { home: 'nMini', back: false };
  const off = [book, { ...mini, ...away }];
  assert.equal(generalOf(off, forNow).repo, GENERAL);
  assert.equal(generalOf(off, forNow).home.id, 'nMini');
  // It's back, but the person didn't ask: nothing changes under them.
  assert.equal(forNowLeft([book, mini], forNow), forNow);
  // They did.
  const back = { ...forNow, back: true };
  assert.equal(forNowLeft(off, back), back);
  assert.equal(forNowLeft([book, mini], back), null);
  // It's about that home, not the next one.
  const studio = machine('nStudio', { general_home: true });
  assert.equal(forNowLeft([book, machine('nMini'), studio], forNow), null);
  assert.equal(generalOf([book, machine('nMini'), studio], forNow).repo, machineRepo('nStudio', GENERAL));
});

test('every General that can be asked, once each, the one first', () => {
  const list = (machines, forNow = null) => generals(machines, generalOf(machines, forNow));
  assert.deepEqual(list(null), [{ repo: GENERAL, name: 'General' }]);
  assert.deepEqual(list([book]), [{ repo: GENERAL, name: 'General' }]);
  const here = { repo: GENERAL, name: 'General · This computer' };
  const minis = { repo: there, name: 'General · nMini' };
  assert.deepEqual(list([book, mini]), [minis, here]);
  assert.deepEqual(list([book, mini], { home: 'nMini', back: false }), [here, minis]);
  assert.deepEqual(list([{ ...book, general_home: true }, machine('nMini')]), [{ repo: GENERAL, name: 'General' }, minis]);
  // An older Pons has one of its own too.
  assert.deepEqual(list([book, machine('nMini', { one_general: false })]), [{ repo: GENERAL, name: 'General' }, minis]);
  // Not those that can't be asked, or run none.
  assert.deepEqual(list([book, { ...mini, ...away }, machine('nPc', { os: 'Windows' }), machine('nShared', { state: 'excluded' }),
    machine('nNo', { state: 'refused' }), machine('nNew', { state: 'connecting' }), machine('nGone', { removed: true })]), [here]);
  // Two with one name are still two.
  const twin = list([book, mini, machine('nTwin', { name: 'nMini' })]);
  assert.equal(new Set(twin.map((g) => g.repo)).size, 3);
});

test('where General can live', () => {
  const ids = (list) => homeChoices(list).map((m) => m.id);
  assert.deepEqual(ids([mini, book]), ['nBook', 'nMini']);
  assert.deepEqual(ids([book]), []);
  assert.deepEqual(ids([book, machine('nPc', { os: 'Windows' })]), []);
  assert.deepEqual(ids([book, mini, machine('nShared', { state: 'excluded' }), machine('nGone', { removed: true }), machine('nOld', { one_general: false })]), ['nBook', 'nMini']);
  // The home is listed whatever became of it, so that it can be changed.
  assert.deepEqual(ids([book, { ...mini, state: 'refused' }]), ['nBook', 'nMini']);
});
