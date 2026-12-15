import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { test } from 'node:test';
import ts from 'typescript';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { progressLines } from './progressRules.ts';

const item = (overrides = {}) => ({
  id: 'run:one', kind: 'lane_agent', what: 'Worker in lane X', started_at: 0,
  elapsed: 420, last_activity_at: 380_000, last_activity: 'pons_test', state: 'quiet',
  observed_at: 420_000, show_after_secs: 120, stalled_after_secs: 600, ...overrides,
});

test('progress lines wait for show-after, then count on the host clock', () => {
  assert.deepEqual(progressLines(undefined), []);
  assert.deepEqual(progressLines([item({ elapsed: 119 })]), []);
  assert.equal(progressLines([item({ elapsed: 119 })], 1000).length, 1);
  assert.equal(progressLines([item()])[0].text, 'Worker in lane X · 7 min · last: pons_test 40 s ago');
  assert.equal(progressLines([item()], 10_000)[0].text, 'Worker in lane X · 7 min · last: pons_test 50 s ago');
  assert.equal(progressLines([item()], 680_000)[0].text, 'Worker in lane X · 18 min · looks stalled: no activity for 12 min');
  assert.equal(progressLines([item({ last_activity_at: 420_000 })])[0].stalled, false);
  assert.equal(progressLines([item()], -1000)[0].text, progressLines([item()])[0].text);
});

test('desktop renders one real status line per visible pending item, and clears completed items', async () => {
  const url = new URL('./views/ProgressRows.tsx', import.meta.url).href;
  const hook = registerHooks({
    resolve(specifier, context, next) {
      if (context.parentURL === url && specifier === '../progressRules') return next('../progressRules.ts', context);
      return next(specifier, context);
    },
    load(target, context, next) {
      if (target === url) return { format: 'module', source: ts.transpileModule(readFileSync(new URL(target), 'utf8'), {
        compilerOptions: { jsx: ts.JsxEmit.ReactJSX, module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
      }).outputText, shortCircuit: true };
      return next(target, context);
    },
  });
  try {
    const { ProgressRows } = await import(url);
    const render = (items) => renderToStaticMarkup(createElement(ProgressRows, { items }));
    assert.equal(render([]), '');
    assert.equal(render([item({ elapsed: 119 })]), '');
    const html = render([item(), item({ id: 'reply:1', kind: 'project_reply', what: 'Project <A> · message 1', elapsed: 720, observed_at: 720_000, last_activity_at: 0 })]);
    assert.match(html, /aria-label="Pending work"/);
    assert.match(html, /Worker in lane X · 7 min · last: pons_test 40 s ago/);
    assert.match(html, /Project &lt;A&gt; · message 1 · 12 min · looks stalled: no activity for 12 min/);
    assert.equal(render([]), '');
  } finally { hook.deregister(); }
});

test('phone uses exactly the desktop progress timing and text rules', () => {
  assert.equal(readFileSync(new URL('./progressRules.ts', import.meta.url), 'utf8'), readFileSync(new URL('../../mobile/lib/progressRules.ts', import.meta.url), 'utf8'));
});
