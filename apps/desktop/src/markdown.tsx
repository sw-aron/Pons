// A small Markdown renderer for chat text: headings, paragraphs, lists,
// quotes, fenced code, tables, inline code, bold, italic and links. It builds
// React elements (never raw HTML), so model output can't inject markup.

import type { ReactNode } from "react";
import { ExternalLink } from "./ui";

type Block =
  | { kind: "p"; text: string }
  | { kind: "h"; level: number; text: string }
  | { kind: "code"; lang: string; text: string }
  | { kind: "quote"; text: string }
  | { kind: "list"; ordered: boolean; start: number; items: string[] }
  | { kind: "table"; head: string[]; rows: string[][] }
  | { kind: "hr" };

const LIST_ITEM = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/;

function splitRow(line: string): string[] {
  return line.trim().replace(/^\|/, "").replace(/\|$/, "").split("|").map((c) => c.trim());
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
      while (i < lines.length && !lines[i].trim().startsWith(fence[1])) body.push(lines[i++]);
      i++;
      blocks.push({ kind: "code", lang: fence[2], text: body.join("\n") });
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
    if (line.includes("|") && i + 1 < lines.length && /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/.test(lines[i + 1])) {
      const head = splitRow(line);
      const rows: string[][] = [];
      i += 2;
      while (i < lines.length && lines[i].includes("|") && lines[i].trim()) rows.push(splitRow(lines[i++]));
      blocks.push({ kind: "table", head, rows });
      continue;
    }
    const li = line.match(LIST_ITEM);
    if (li) {
      const ordered = /\d/.test(li[2]);
      const indent = li[1].length;
      const items: string[] = [];
      while (i < lines.length) {
        const m = lines[i].match(LIST_ITEM);
        if (m && m[1].length <= indent + 1) { items.push(m[3]); i++; continue; }
        // Continuation lines (and nested items) join the current item.
        if (lines[i].trim() && (/^\s+/.test(lines[i]) || m) && items.length) {
          items[items.length - 1] += "\n" + lines[i].trim();
          i++;
          continue;
        }
        break;
      }
      blocks.push({ kind: "list", ordered, start: ordered ? parseInt(li[2], 10) : 1, items });
      continue;
    }
    const body: string[] = [];
    while (
      i < lines.length && lines[i].trim() && !/^\s*(```|~~~|#{1,6}\s|>)/.test(lines[i]) && !LIST_ITEM.test(lines[i])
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

export function Markdown({ text, className }: { text: string; className?: string }) {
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
            return <pre key={i} className="md-pre" data-lang={b.lang || undefined}>{b.text}</pre>;
          case "quote":
            return <blockquote key={i}><Markdown text={b.text} /></blockquote>;
          case "hr":
            return <hr key={i} />;
          case "list": {
            const items = b.items.map((it, j) => <li key={j}><Markdown text={it} className="md-tight" /></li>);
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
