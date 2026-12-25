import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import { after, test } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createServer } from 'vite';

// Load the real TSX, including the link and shell safety helpers, without a webview.
const server = await createServer({
  root: fileURLToPath(new URL('..', import.meta.url)),
  server: { middlewareMode: true, hmr: false, ws: false, watch: null },
  optimizeDeps: { noDiscovery: true },
});
after(() => server.close());
const { Markdown, commandOf } = await server.ssrLoadModule('/src/markdown.tsx');
const actions = { run() {}, openInTerminal() {} };
const render = text => renderToStaticMarkup(createElement(Markdown, { text, actions }));

test('nested steps preserve continuation paragraphs, numbering and heading levels', () => {
  const html = render([
    '# Outcome', '## Steps', '3. Build', '   - Desktop', '     - macOS', '   - Mobile',
    '', '   Keep the logs.', '', '4. Deploy', '- Roll back if needed.',
  ].join('\n'));
  assert.match(html, /<h3>Outcome<\/h3><h4>Steps<\/h4><ol start="3">/);
  assert.match(html, /Build<\/p><ul><li>.*Desktop<\/p><ul><li>.*macOS/);
  assert.match(html, /Mobile<\/p><\/div><\/li><\/ul><p>Keep the logs\.<\/p><\/div><\/li><li>.*Deploy/);
  assert.match(html, /<\/ol><ul><li>.*Roll back/);
});

test('tables retain escaped separators, links are restricted, raw HTML stays inert', () => {
  const html = render('A | B\n--- | ---\nleft\\|right | `a|b`\n\n[ok](https://example.org) [bad](javascript:alert) <script>alert(1)</script>');
  assert.match(html, /class="md-table-wrap".*<td>left\|right<\/td><td><code class="md-code">a\|b/);
  assert.match(html, /href="https:\/\/example.org"/);
  assert.doesNotMatch(html, /href="javascript:|<script>/);
  assert.match(html, /&lt;script&gt;/);
});

test('streamed fences allow copying but wait for closure before exposing shell actions', () => {
  const partial = '1. Check\n   ```sh\n   $ git status ' + 'x'.repeat(400);
  const closed = partial + '\n   ```';
  const html = render(partial);
  assert.match(html, /md-pre.*x{400}/);
  assert.match(html, />Copy</);
  assert.doesNotMatch(html, /Run here|Open in Terminal/);
  assert.doesNotMatch(render(partial + '\n   ```sh'), /Run here|Open in Terminal/);
  assert.match(render(closed), /Run here.*Open in Terminal/);
  assert.equal(commandOf('$ git status\noutput'), 'git status');
  const privileged = render('```sh\nsudo port install foo\n```');
  assert.doesNotMatch(privileged, /Run here/);
  assert.match(privileged, /Open in Terminal/);
});
