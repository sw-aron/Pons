// A small Markdown renderer for chat text: headings, paragraphs, lists,
// quotes, fenced code, tables, inline code, bold, italic and links. It builds
// React elements (never raw HTML), so model output can't inject markup.

import { useState, type ReactNode } from "react";
import { needsPassword } from "./passwordRules";
import { ExternalLink } from "./ui";

/** What a chat can do with a shell code block (#147); Copy is always there. */
export interface CodeActions {
  /** Run the command in this chat as the person (`!`). */
  run?: (command: string) => void;
  /** The other computer `run` runs it on (L117). */
  runOn?: string;
  /** Open the person's terminal app in the chat's directory with the command. */
  openInTerminal?: (command: string) => void;
}

const SHELL_LANGS = new Set(["sh", "bash", "zsh", "fish", "shell", "console", "shell-session", "terminal", "shellsession"]);
// Commands an unlabeled block may start with and still count as shell.
const COMMON_COMMANDS = new Set([
  "npm", "npx", "pnpm", "yarn", "bun", "bunx", "node", "deno", "cargo", "rustup", "git", "gh", "pons", "brew", "make",
  "cd", "ls", "cat", "open", "python", "python3", "pip", "pip3", "uv", "go", "docker", "kubectl", "curl", "xcrun",
  "xcodebuild", "swift", "expo", "eas", "jj", "mkdir", "rm", "cp", "mv", "export", "source", "sudo", "tauri",
]);
const PROMPT = /^\s*[$%❯]\s+/;

/** Whether a fenced block holds shell commands (Run here and Open in Terminal show on those). */
export function isShellBlock(lang: string, text: string): boolean {
  const l = lang.toLowerCase();
  if (SHELL_LANGS.has(l)) return true;
  if (l) return false;
  const lines = text.trim().split("\n");
  if (!lines[0] || lines.length > 6) return false;
  if (PROMPT.test(lines[0])) return true;
  const first = lines[0].trim().split(/\s+/)[0].replace(/^(\w+=\S*\s*)+/, "");
  return COMMON_COMMANDS.has(first) || first.startsWith("./");
}

/** The command(s) in a shell block: with `$ ` prompts, only the prompted lines (prompt stripped), else all of it. */
export function commandOf(text: string): string {
  const lines = text.replace(/\s+$/, "").split("\n");
  const prompted = lines.filter((l) => PROMPT.test(l));
  if (prompted.length) return prompted.map((l) => l.replace(PROMPT, "")).join("\n");
  return lines.join("\n").trim();
}

function CodeBlock({ lang, text, actions }: { lang: string; text: string; actions?: CodeActions }) {
  const [copied, setCopied] = useState(false);
  const shell = isShellBlock(lang, text);
  // Run here has no terminal to type a password into (L135): Open in Terminal only.
  const runnable = shell && !needsPassword(commandOf(text));
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(shell ? commandOf(text) : text);
      setCopied(true);
      setTimeout(() => setCopied(false), 1200);
    } catch { /* clipboard unavailable: the text is selectable */ }
  };
  // A header row (language left, actions right) over a divider, then the code,
  // so the buttons never cover it.
  const label = lang || (shell ? "shell" : "code");
  return (
    <div className="md-code-block">
      <div className="md-code-head">
        <span className="md-code-lang">{label}</span>
        <span className="grow" />
        <div className="md-code-actions">
        <button type="button" className="btn small code-action" onClick={() => void copy()}>{copied ? "Copied" : "Copy"}</button>
        {runnable && actions?.run && (
          <button type="button" className="btn small code-action" title={`Run it ${actions.runOn ? `on ${actions.runOn}` : "here"} as you, with your full access (never in the agents' sandbox), in this chat's directory`}
            onClick={() => actions.run!(commandOf(text))}>{actions.runOn ? `Run on ${actions.runOn}` : "Run here"}</button>
        )}
        {shell && actions?.openInTerminal && (
          <button type="button" className="btn small code-action" title={runnable ? "Open your terminal in this chat's directory and run it there" : "It asks for a password, so it runs in your terminal (in this chat's directory)"}
            onClick={() => actions.openInTerminal!(commandOf(text))}>Open in Terminal</button>
        )}
        </div>
      </div>
      <pre className="md-pre" data-lang={lang || undefined}>{text}</pre>
    </div>
  );
}

type Block =
  | { kind: "p"; text: string }
  | { kind: "h"; level: number; text: string }
  | { kind: "code"; lang: string; text: string; closed: boolean }
  | { kind: "quote"; text: string }
  | { kind: "list"; ordered: boolean; start: number; items: string[] }
  | { kind: "table"; head: string[]; rows: string[][] }
  | { kind: "hr" };

const LIST_ITEM = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/;

// Starts a block that ends a paragraph or table (besides a list).
const BLOCK_START = /^\s*(```|~~~|#{1,6}\s|>)/;

/** A table row's cells. A `|` that's escaped or inside `code` doesn't split. */
function splitRow(line: string): string[] {
  const cells = [""];
  const row = line.trim().replace(/^\|/, "");
  for (const [tok] of row.matchAll(/`[^`]*`|\\\||[\s\S]/g)) {
    if (tok === "|") cells.push("");
    else cells[cells.length - 1] += tok.replaceAll("\\|", "|");
  }
  if (cells.length > 1 && !cells[cells.length - 1].trim()) cells.pop();
  return cells.map((c) => c.trim());
}

/** A table starts at line `i`: a header row, then a separator row with as many cells (as on GitHub). */
function isTableStart(lines: string[], i: number): boolean {
  const sep = lines[i + 1];
  return lines[i].includes("|") && !!sep?.includes("|") && !LIST_ITEM.test(lines[i])
    && /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/.test(sep)
    && splitRow(lines[i]).length === splitRow(sep).length;
}

/** The table at line `i` (see isTableStart) and the line after it. Rows get as many cells as the header. */
function readTable(lines: string[], i: number): { head: string[]; rows: string[][]; next: number } {
  const head = splitRow(lines[i]);
  const rows: string[][] = [];
  let next = i + 2;
  while (next < lines.length && lines[next].includes("|") && !BLOCK_START.test(lines[next]) && !LIST_ITEM.test(lines[next])) {
    const cells = splitRow(lines[next++]);
    rows.push(head.map((_, c) => (c === head.length - 1 ? cells.slice(c).join(" | ") : cells[c] ?? "")));
  }
  return { head, rows, next };
}

export function parseBlocks(src: string): Block[] {
  const lines = src.replace(/\r\n?/g, "\n").split("\n");
  const blocks: Block[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) { i++; continue; }
    const fence = line.match(/^\s*(```+|~~~+)\s*([\w+-]*)/);
    if (fence) {
      const body: string[] = [];
      i++;
      // A trailer such as ```sh inside a longer example is not a closing fence.
      const close = new RegExp(`^${fence[1][0]}{${fence[1].length},}$`);
      while (i < lines.length && !close.test(lines[i].trim())) body.push(lines[i++]);
      const closed = i < lines.length;
      if (closed) i++;
      blocks.push({ kind: "code", lang: fence[2], text: body.join("\n"), closed });
      continue;
    }
    const h = line.match(/^(#{1,6})\s+(.*?)\s*#*\s*$/);
    if (h) { blocks.push({ kind: "h", level: h[1].length, text: h[2] }); i++; continue; }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) { blocks.push({ kind: "hr" }); i++; continue; }
    if (/^\s*>/.test(line)) {
      const body: string[] = [];
      while (i < lines.length && /^\s*>/.test(lines[i])) body.push(lines[i++].replace(/^\s*>\s?/, ""));
      blocks.push({ kind: "quote", text: body.join("\n") });
      continue;
    }
    if (isTableStart(lines, i)) {
      const { head, rows, next } = readTable(lines, i);
      i = next;
      blocks.push({ kind: "table", head, rows });
      continue;
    }
    const li = line.match(LIST_ITEM);
    if (li) {
      const ordered = /\d/.test(li[2]);
      const indent = li[1].length;
      const items: string[] = [];
      while (i < lines.length) {
        const marker = lines[i].match(LIST_ITEM);
        if (!marker || marker[1].length !== indent || /\d/.test(marker[2]) !== ordered) break;
        // Reparse each item as Markdown. Strip only its marker's width,
        // retaining deeper indentation and blank lines between paragraphs.
        const contentAt = lines[i].length - marker[3].length;
        const body = [marker[3]];
        i++;
        while (i < lines.length) {
          const continuation = lines[i];
          const spaces = continuation.search(/\S/);
          if (spaces !== -1 && spaces <= indent) break;
          body.push(spaces === -1 ? "" : continuation.slice(Math.min(spaces, contentAt)));
          i++;
        }
        items.push(body.join("\n").trimEnd());
      }
      blocks.push({ kind: "list", ordered, start: ordered ? parseInt(li[2], 10) : 1, items });
      continue;
    }
    const body: string[] = [];
    while (
      i < lines.length && lines[i].trim() && !BLOCK_START.test(lines[i]) && !LIST_ITEM.test(lines[i])
      && !isTableStart(lines, i)
    ) body.push(lines[i++]);
    if (!body.length) body.push(lines[i++]);
    blocks.push({ kind: "p", text: body.join("\n") });
  }
  return blocks;
}

const INLINE = /(`+)([\s\S]*?)\1|\*\*([\s\S]+?)\*\*|__([\s\S]+?)__|\*([^*\s][^*]*?)\*|(?<![\w])_([^_\s][^_]*?)_(?![\w])|~~([\s\S]+?)~~|\[([^\]]+)\]\(([^)\s]+)(?:\s+"[^"]*")?\)|(https?:\/\/[^\s<>)\]]+[^\s<>)\].,;:!?'"])/g;

export function inline(text: string, onLink?: (href: string) => ReactNode | null): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  let key = 0;
  for (const m of text.matchAll(INLINE)) {
    const at = m.index ?? 0;
    if (at > last) pushText(out, text.slice(last, at), key++);
    if (m[1]) out.push(<code key={key++} className="md-code">{m[2]}</code>);
    else if (m[3] ?? m[4]) out.push(<strong key={key++}>{inline(m[3] ?? m[4], onLink)}</strong>);
    else if (m[5] ?? m[6]) out.push(<em key={key++}>{inline(m[5] ?? m[6], onLink)}</em>);
    else if (m[7]) out.push(<s key={key++}>{inline(m[7], onLink)}</s>);
    else if (m[8]) out.push(<Link key={key++} href={m[9]} onLink={onLink}>{inline(m[8], onLink)}</Link>);
    else if (m[10]) out.push(<Link key={key++} href={m[10]} onLink={onLink}>{m[10]}</Link>);
    last = at + m[0].length;
  }
  if (last < text.length) pushText(out, text.slice(last), key++);
  return out;
}

function pushText(out: ReactNode[], text: string, key: number) {
  // Single newlines inside a paragraph are line breaks in chat text.
  const parts = text.split("\n");
  parts.forEach((p, i) => {
    if (i) out.push(<br key={`${key}-br${i}`} />);
    if (p) out.push(p);
  });
}

function Link({ href, children, onLink }: { href: string; children: ReactNode; onLink?: (href: string) => ReactNode | null }) {
  const custom = onLink?.(href);
  if (custom) return <>{custom}</>;
  if (/^https?:\/\//.test(href)) return <ExternalLink url={href}>{children}</ExternalLink>;
  return <span className="md-link-text" title={href}>{children}</span>;
}

export function Markdown({ text, className, actions }: { text: string; className?: string; actions?: CodeActions }) {
  const blocks = parseBlocks(text);
  return (
    <div className={`md ${className ?? ""}`}>
      {blocks.map((b, i) => {
        switch (b.kind) {
          case "p":
            return <p key={i}>{inline(b.text)}</p>;
          case "h": {
            const Tag = (`h${Math.min(b.level + 2, 6)}`) as "h3" | "h4" | "h5" | "h6";
            return <Tag key={i}>{inline(b.text)}</Tag>;
          }
          case "code":
            return <CodeBlock key={i} lang={b.lang} text={b.text} actions={b.closed ? actions : undefined} />;
          case "quote":
            return <blockquote key={i}><Markdown text={b.text} actions={actions} /></blockquote>;
          case "hr":
            return <hr key={i} />;
          case "list": {
            const items = b.items.map((it, j) => <li key={j}><Markdown text={it} className="md-tight" actions={actions} /></li>);
            return b.ordered ? <ol key={i} start={b.start}>{items}</ol> : <ul key={i}>{items}</ul>;
          }
          case "table":
            return (
              <div key={i} className="md-table-wrap">
                <table className="plain md-table">
                  <thead><tr>{b.head.map((c, j) => <th key={j}>{inline(c)}</th>)}</tr></thead>
                  <tbody>{b.rows.map((r, j) => <tr key={j}>{r.map((c, k) => <td key={k}>{inline(c)}</td>)}</tr>)}</tbody>
                </table>
              </div>
            );
        }
      })}
    </div>
  );
}
