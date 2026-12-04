// Attachment reference tokens (#156). Pasting, dropping or attaching a file
// in a chat composer puts a token at the cursor: `[Image #1]` for images,
// `[File #2: name.pdf]` for anything else, numbered by the attachment's
// place in the message (1-based, images and files share the count). The
// daemon labels each attachment with the same token when it hands the
// message to the agent, so "look at [Image #1]" means something there.
//
// Pure string functions, shared by the desktop and phone composers and the
// transcripts that render tokens as links.

/** What a token needs to know about an attachment. */
export interface RefFile {
  name: string;
  mime: string;
}

/** The token for the attachment at 1-based position `n`. */
export function attachmentToken(f: RefFile, n: number): string {
  if (f.mime.startsWith("image/")) return `[Image #${n}]`;
  // Brackets in a name would end the token early.
  const name = f.name.replace(/\[/g, "(").replace(/\]/g, ")").replace(/\s+/g, " ").trim();
  return `[File #${n}: ${name || "file"}]`;
}

/**
 * Insert the tokens for `added` (numbered from `first`) at `at`, with a
 * space on either side where the text has none. Returns the new text and
 * where the caret goes (after the tokens and their trailing space).
 */
export function insertTokens(text: string, at: number, added: RefFile[], first: number): { text: string; caret: number } {
  if (!added.length) return { text, caret: at };
  const pos = Math.max(0, Math.min(at, text.length));
  const before = text.slice(0, pos);
  const after = text.slice(pos);
  const tokens = added.map((f, i) => attachmentToken(f, first + i)).join(" ");
  const head = `${before}${before && !/\s$/.test(before) ? " " : ""}${tokens}`;
  const tail = /^\s/.test(after) ? after : ` ${after}`;
  return { text: head + tail, caret: head.length + 1 };
}

function escape(s: string) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * Rewrite the tokens of `files` in `text` after the list changes: `keep[i]`
 * says whether `files[i]` stays. Kept tokens are renumbered by their new
 * place; dropped ones are deleted with one of the spaces around them.
 */
export function renumber(text: string, files: RefFile[], keep: boolean[]): string {
  const tokens = files.map((f, i) => attachmentToken(f, i + 1));
  const index = new Map<string, number>();
  tokens.forEach((t, i) => { if (!index.has(t)) index.set(t, i); });
  if (!index.size) return text;
  const newNumber: (number | null)[] = [];
  let n = 0;
  for (let i = 0; i < files.length; i++) newNumber.push(keep[i] ? ++n : null);
  const alternation = [...index.keys()].sort((a, b) => b.length - a.length).map(escape).join("|");
  const re = new RegExp(`( ?)(${alternation})( ?)`, "g");
  return text.replace(re, (_m, pre: string, token: string, post: string) => {
    const i = index.get(token)!;
    const to = newNumber[i];
    if (to === null) return pre && post ? " " : "";
    return `${pre}${attachmentToken(files[i], to)}${post}`;
  });
}

/** The text after removing the attachment at `index` (its chip's ✕). */
export function removeAttachmentToken(text: string, files: RefFile[], index: number): string {
  return renumber(text, files, files.map((_, i) => i !== index));
}

/**
 * After the person edits the text: attachments whose token was in `prev` and
 * isn't in `next` are dropped. Returns null when nothing was dropped, else
 * which attachments stay and the text with the rest renumbered.
 */
export function syncAttachmentTokens(prev: string, next: string, files: RefFile[]): { keep: boolean[]; text: string } | null {
  const keep = files.map((f, i) => {
    const t = attachmentToken(f, i + 1);
    return !prev.includes(t) || next.includes(t);
  });
  if (keep.every(Boolean)) return null;
  return { keep, text: renumber(wholeTokens(prev, next, files), files, keep) };
}

/**
 * A token is one unit: an edit that cuts into one (a backspace after
 * `[Image #1]`) removes all of it, along with one of the spaces around it,
 * instead of leaving `[Image #1` behind. The edit is found as the one changed
 * span between `prev` and `next`.
 */
function wholeTokens(prev: string, next: string, files: RefFile[]): string {
  let start = 0;
  const max = Math.min(prev.length, next.length);
  while (start < max && prev[start] === next[start]) start++;
  let end = 0;
  while (end < max - start && prev[prev.length - 1 - end] === next[next.length - 1 - end]) end++;
  let from = start;
  let to = prev.length - end;
  const inserted = next.slice(start, next.length - end);
  const tokens = files.map((f, i) => attachmentToken(f, i + 1));
  let cut = false;
  for (const t of tokens) {
    for (let at = prev.indexOf(t); at >= 0; at = prev.indexOf(t, at + 1)) {
      const tokEnd = at + t.length;
      // Overlaps the edit, or the edit sits strictly inside it.
      if (at < to && tokEnd > from || (from === to && at < from && from < tokEnd)) {
        from = Math.min(from, at);
        to = Math.max(to, tokEnd);
        cut = true;
      }
    }
  }
  if (!cut) return next;
  let before = prev.slice(0, from);
  const after = prev.slice(to);
  if (!inserted && (/\s$/.test(before) || !before) && /^\s/.test(after)) before = before.replace(/\s$/, "");
  const joined = before + inserted + (!inserted && !before ? after.replace(/^\s/, "") : after);
  return joined;
}

/** A piece of a message: plain text, or a token naming attachment `n`. */
export type TokenPart = string | { token: string; n: number; image: boolean };

/** Split a message into text and tokens (for rendering tokens as links). */
export function splitAttachmentTokens(text: string): TokenPart[] {
  const parts: TokenPart[] = [];
  const re = /\[(Image|File) #(\d+)(?:: [^\]\n]*)?\]/g;
  let last = 0;
  for (let m = re.exec(text); m; m = re.exec(text)) {
    if (m.index > last) parts.push(text.slice(last, m.index));
    parts.push({ token: m[0], n: Number(m[2]), image: m[1] === "Image" });
    last = m.index + m[0].length;
  }
  if (last < text.length) parts.push(text.slice(last));
  return parts;
}
