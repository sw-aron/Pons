// Just enough Markdown for chat replies: paragraphs, bullet and numbered
// lists, headings, tables, fenced code, `inline code` and **bold**. Everything else
// shows as text. Code blocks get Copy, and shell blocks Run here (#147:
// runs on the Mac as a `!` command; Open in Terminal is desktop-only).
import { Fragment, useState, type ReactNode } from "react";
import { Pressable, ScrollView, Share, StyleSheet, Text, View } from "react-native";
import { mono, space, useTheme, type Theme } from "../lib/theme";

function inline(text: string, t: Theme, key: string): ReactNode[] {
  const out: ReactNode[] = [];
  const re = /(`[^`]+`|\*\*[^*]+\*\*)/g;
  let last = 0;
  let m: RegExpExecArray | null;
  let i = 0;
  while ((m = re.exec(text))) {
    if (m.index > last) out.push(text.slice(last, m.index));
    const tok = m[0];
    if (tok.startsWith("`")) {
      out.push(
        <Text key={`${key}-${i++}`} style={{ fontFamily: mono, fontSize: 13, backgroundColor: t.raised, color: t.text }}>
          {tok.slice(1, -1)}
        </Text>,
      );
    } else {
      out.push(
        <Text key={`${key}-${i++}`} style={{ fontWeight: "700" }}>
          {tok.slice(2, -2)}
        </Text>,
      );
    }
    last = m.index + tok.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}

// Same rule as the desktop (apps/desktop/src/markdown.tsx).
const SHELL_LANGS = new Set(["sh", "bash", "zsh", "fish", "shell", "console", "shell-session", "terminal", "shellsession"]);
// Commands an unlabeled block may start with and still count as shell.
const COMMON_COMMANDS = new Set([
  "npm", "npx", "pnpm", "yarn", "bun", "bunx", "node", "deno", "cargo", "rustup", "git", "gh", "pons", "brew", "make",
  "cd", "ls", "cat", "open", "python", "python3", "pip", "pip3", "uv", "go", "docker", "kubectl", "curl", "xcrun",
  "xcodebuild", "swift", "expo", "eas", "jj", "mkdir", "rm", "cp", "mv", "export", "source", "sudo", "tauri",
]);
const PROMPT = /^\s*[$%❯]\s+/;

/** Whether a fenced block holds shell commands (Run here shows on those). */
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

// Blocks that ask for a password get no Run here (L135/#246): it has no
// terminal to read one from. Same rule as apps/desktop/src/passwordRules.ts.
const PASSWORD_COMMANDS = new Set(["sudo", "su", "doas", "passwd"]);
const PREFIXES = new Set(["exec", "time", "command", "nohup", "env", "then", "do", "else", "!"]);

/** Whether any command in `command` needs a password. */
export function needsPassword(command: string): boolean {
  for (const part of command.split(/\n|&&|\|\||[;|&(){}`]|\$\(/)) {
    const words = part.trim().split(/\s+/).filter(Boolean);
    let i = 0;
    while (i < words.length && (/^\w+=/.test(words[i]) || PREFIXES.has(words[i]))) i++;
    const word = words[i];
    if (word && PASSWORD_COMMANDS.has(word.replace(/^.*\//, ""))) return true;
  }
  return false;
}

async function copy(text: string): Promise<boolean> {
  try {
    // expo-clipboard is native: builds made before #147 don't have it, so
    // fall back to the share sheet (which has Copy).
    const Clipboard = require("expo-clipboard") as typeof import("expo-clipboard");
    await Clipboard.setStringAsync(text);
    return true;
  } catch {
    await Share.share({ message: text });
    return false;
  }
}

export interface CodeActions {
  /** Run a shell block as a `!` command in this chat. */
  run?: (command: string) => Promise<void>;
}

function CodeBlock({ lang, code, actions }: { lang: string; code: string; actions?: CodeActions }) {
  const t = useTheme();
  const [note, setNote] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const shell = isShellBlock(lang, code);
  const runnable = shell && !needsPassword(commandOf(code));
  const flash = (text: string) => {
    setNote(text);
    setTimeout(() => setNote(null), 2000);
  };
  const run = async () => {
    if (!actions?.run) return;
    setBusy(true);
    try {
      await actions.run(commandOf(code));
      flash("Running on your Mac");
    } catch (e) {
      flash(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <View style={s.codeWrap}>
      <ScrollView horizontal style={[s.code, { backgroundColor: t.raised, borderColor: t.border }]}>
        <Text selectable style={{ fontFamily: mono, fontSize: 12, lineHeight: 18, color: t.text }}>
          {code}
        </Text>
      </ScrollView>
      <View style={s.codeActions}>
        {note && <Text numberOfLines={1} style={[s.codeNote, { color: t.text3 }]}>{note}</Text>}
        <Pressable accessibilityRole="button" hitSlop={6} onPress={() => void copy(shell ? commandOf(code) : code).then((ok) => ok && flash("Copied"))}>
          <Text style={[s.codeAction, { color: t.accText }]}>Copy</Text>
        </Pressable>
        {runnable && actions?.run && (
          <Pressable accessibilityRole="button" hitSlop={6} disabled={busy} onPress={() => void run()} style={{ opacity: busy ? 0.45 : 1 }}>
            <Text style={[s.codeAction, { color: t.accText }]}>Run here</Text>
          </Pressable>
        )}
      </View>
    </View>
  );
}

// Tables: same rules as the desktop.
const LIST_ITEM = /^\s*([-*•]|\d+[.)])\s+(.*)$/;
const BLOCK_START = /^\s*(```|~~~|#{1,4}\s|>)/;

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

/** Columns sized to their text; a table wider than the message scrolls sideways. */
function Table({ head, rows, color }: { head: string[]; rows: string[][]; color: string }) {
  const t = useTheme();
  const all = [head, ...rows];
  const widths = head.map((_, c) => {
    const longest = Math.max(...all.map((r) => r[c].replace(/\*\*|`/g, "").length));
    return Math.min(Math.max(longest * 8 + 2 * space.sm, 64), 220);
  });
  return (
    <ScrollView horizontal style={[s.table, { borderColor: t.border }]}>
      <View>
        {all.map((row, r) => (
          <View key={r} style={[s.row, r > 0 && { borderTopWidth: StyleSheet.hairlineWidth, borderTopColor: t.border }]}>
            {row.map((cell, c) => (
              <Text key={c} selectable style={[s.cell, { width: widths[c], color }, r === 0 && { fontWeight: "700" }]}>
                {inline(cell, t, `t${r}-${c}`)}
              </Text>
            ))}
          </View>
        ))}
      </View>
    </ScrollView>
  );
}

export function Markdown({ text, color, actions }: { text: string; color?: string; actions?: CodeActions }) {
  const t = useTheme();
  const fg = color ?? t.text;
  const blocks: ReactNode[] = [];
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  let para: string[] = [];
  let k = 0;
  const flush = () => {
    if (para.length) {
      blocks.push(
        <Text key={k++} selectable style={[s.p, { color: fg }]}>
          {inline(para.join(" "), t, `p${k}`)}
        </Text>,
      );
      para = [];
    }
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const fence = /^\s*(```+|~~~+)\s*(.*)$/.exec(line);
    if (fence) {
      flush();
      const lang = fence[2].trim();
      const code: string[] = [];
      i++;
      while (i < lines.length && !lines[i].trim().startsWith(fence[1])) code.push(lines[i++]);
      blocks.push(<CodeBlock key={k++} lang={lang} code={code.join("\n")} actions={actions} />);
      continue;
    }
    if (isTableStart(lines, i)) {
      flush();
      const { head, rows, next } = readTable(lines, i);
      blocks.push(<Table key={k++} head={head} rows={rows} color={fg} />);
      i = next - 1;
      continue;
    }
    const bullet = LIST_ITEM.exec(line);
    const heading = /^#{1,4}\s+(.*)$/.exec(line);
    if (bullet) {
      flush();
      const marker = /\d/.test(bullet[1]) ? bullet[1] : "•";
      blocks.push(
        <View key={k++} style={s.li}>
          <Text style={[s.p, { color: t.text3, width: marker.length > 1 ? 22 : 14 }]}>{marker}</Text>
          <Text selectable style={[s.p, { color: fg, flex: 1 }]}>
            {inline(bullet[2], t, `l${k}`)}
          </Text>
        </View>,
      );
    } else if (heading) {
      flush();
      blocks.push(
        <Text key={k++} selectable style={[s.p, { color: fg, fontWeight: "700" }]}>
          {inline(heading[1], t, `h${k}`)}
        </Text>,
      );
    } else if (line.trim() === "") {
      flush();
    } else {
      para.push(line.trim());
    }
  }
  flush();
  return <View style={s.wrap}>{blocks.map((b, i) => <Fragment key={i}>{b}</Fragment>)}</View>;
}

const s = StyleSheet.create({
  wrap: { gap: space.sm },
  p: { fontSize: 15, lineHeight: 22 },
  li: { flexDirection: "row", gap: 4, paddingLeft: 2 },
  code: { borderRadius: 8, borderWidth: StyleSheet.hairlineWidth, padding: space.sm },
  table: { flexGrow: 0, borderRadius: 8, borderWidth: StyleSheet.hairlineWidth },
  row: { flexDirection: "row" },
  cell: { fontSize: 14, lineHeight: 20, paddingHorizontal: space.sm, paddingVertical: 5 },
  codeWrap: { gap: 4 },
  codeActions: { flexDirection: "row", justifyContent: "flex-end", alignItems: "center", gap: space.md },
  codeAction: { fontSize: 13, fontWeight: "600" },
  codeNote: { fontSize: 12, flexShrink: 1 },
});
