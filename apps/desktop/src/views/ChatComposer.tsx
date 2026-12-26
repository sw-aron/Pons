// The chat composer (#104), shared by the main chat and lane agent chats:
// a textarea ("Ask anything. @ files, / commands"), attachment chips, and a
// bottom row with the paperclip, the model and effort picker, and Send,
// which turns into a round Stop while a turn runs. Enter sends (queued or
// written to the live turn while one runs), Shift+Enter is a new line.
//
// Attachments come from the paperclip (the system file picker), dropping
// files (Tauri gives paths; the browser gives File objects) or pasting
// images and files. `@` completes the repo's (or lane's) files.
//
// A message starting with `!` is a shell command (#147): Enter runs it as
// the person in the chat's directory instead of sending it to the agent.
//
// Each attachment puts a reference token at the cursor (#156): `[Image #1]`
// or `[File #2: name.pdf]`, numbered by its place in the message. Chips and
// tokens stay in step: removing a chip deletes its token, deleting a token
// drops its attachment, and the rest renumber. The daemon tells the agent
// which file each token means.

import { useEffect, useLayoutEffect, useMemo, useRef, useState, type MutableRefObject } from "react";
import {
  api, errorText, inTauri, type ApprovalMode, type AttachmentInput, type ChatAttachment, type ChatStatus, type SendExtras,
} from "../api";
import type { Suggestions } from "../chatTurns";
import type { RepoMachine } from "../machines";
import { Spinner } from "../ui";
import { ModelPicker, type ModelChoice } from "./ModelPicker";
import { insertTokens, removeAttachmentToken, renumber, syncAttachmentTokens } from "../../../../packages/pons-client/src/attachmentRefs";
import { ApprovalModePicker } from "./ApprovalMode";

/** The most one attachment may be (the backend checks too). */
export const ATTACHMENT_MAX_BYTES = 10 * 1024 * 1024;
/** The most a message's files may be together on another computer: a request there is at most 4 MB, and base64 adds a third. */
const REMOTE_MAX_BYTES = 2.8 * 1024 * 1024;
const MAX_FILES = 10;
const MENTION_ROWS = 8;
/** The tallest the textarea gets, in px, before it scrolls (as in styles.css). */
const INPUT_MAX = 220;

const TEXT_ONLY = "This chat accepts text only.";

interface Pending {
  key: string;
  name: string;
  mime: string;
  size: number | null;
  input: AttachmentInput;
  /** A data URL thumbnail for images read in the webview. */
  preview?: string;
}

export interface ComposerProps {
  followUps?: Suggestions | null;
  thread?: boolean;
  repo: string;
  /** The lane whose files `@` completes (null: the repo's trunk). */
  lane: string | null;
  draftKey: string;
  noun: string;
  status: ChatStatus | null;
  canClearQueue: boolean;
  /** The model and effort a turn uses when the chat has none of its own. */
  defaults: { model: string | null; effort: string | null };
  onSend: (text: string, extras: SendExtras) => Promise<boolean>;
  onStop: (clearQueue: boolean) => void;
  /** Run a `!` command (#147); without it, `!` is sent as text. */
  onRun?: (command: string) => Promise<boolean>;
  /** Where `!` commands run, shown while typing one. */
  runDir?: string | null;
  /** The approval mode chip (#144; the main chat only). */
  mode?: ApprovalModeProps | null;
  /** Set to what the panel can do to the composer (Edit on a queued message, #183). */
  handle?: MutableRefObject<ComposerHandle | null>;
  /** The other computer the chat is on (L117): files go as bytes, and nothing is sent while it's away. */
  machine?: RepoMachine | null;
  /** Only text can be sent: no files, no choice of model. */
  textOnly?: boolean;
}

/** Lets the panel put an unsent message back in the composer (#183). */
export interface ComposerHandle {
  isEmpty: () => boolean;
  /** Replace the text and attachments (the message's own, already stored; `bytes` when they're stored on another computer). */
  fill: (text: string, attachments: ChatAttachment[], bytes?: AttachmentInput[]) => void;
}

export interface ApprovalModeProps {
  mode: ApprovalMode;
  chosen: ApprovalMode | null;
  fallback: ApprovalMode;
  onChange: (mode: ApprovalMode | "default") => Promise<void>;
}

export function Composer(props: ComposerProps) {
  const { repo, lane, draftKey, noun, status, canClearQueue, defaults, onSend, onStop, onRun, runDir, mode, handle, machine, textOnly } = props;
  const away = machine?.away ?? null;
  const picker = useRef<HTMLInputElement>(null);
  const [text, setText] = useState(() => readDraft(draftKey));
  const [files, setFiles] = useState<Pending[]>([]);
  const [choice, setChoice] = useState<ModelChoice>({ model: null, effort: null });
  const [sending, setSending] = useState(false);
  const [note, setNote] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  const area = useRef<HTMLTextAreaElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const running = !!status?.running;
  const shell = !!onRun && text.trimStart().startsWith("!");
  // The latest text and files, for the async attach paths (paste reads files
  // first) that must number tokens against what's there by then.
  const latest = useRef({ text, files });
  latest.current = { text, files };

  useEffect(() => { writeDraft(draftKey, text); }, [draftKey, text]);
  if (handle) {
    handle.current = {
      isEmpty: () => !latest.current.text.trim() && !latest.current.files.length,
      fill: (nextText, attachments, bytes) => {
        // Its tokens ([Image #1]…) already match the attachments' order.
        const nextFiles: Pending[] = attachments.map((a, i) => ({
          key: key(), name: a.name, mime: a.mime, size: a.size, input: bytes ? bytes[i] : { path: a.path, name: a.name, mime: a.mime },
          preview: bytes && a.mime.startsWith("image/") ? `data:${a.mime};base64,${bytes[i].data}` : undefined,
        }));
        latest.current = { text: nextText, files: nextFiles };
        setText(nextText);
        setFiles(nextFiles);
        setNote(null);
        for (const f of nextFiles) {
          if (!f.mime.startsWith("image/") || !f.input.path) continue;
          api.attachmentPreview(repo, f.input.path).then(
            (url) => setFiles((all) => all.map((x) => (x.key === f.key ? { ...x, preview: url } : x))),
            () => {},
          );
        }
        requestAnimationFrame(() => {
          const el = area.current;
          if (!el) return;
          el.focus();
          el.setSelectionRange(nextText.length, nextText.length);
          setCaret(nextText.length);
        });
      },
    };
  }
  // Fit the textarea to its text. Measuring collapses it for a moment; the
  // box keeps its height meanwhile, or the transcript above would grow, have
  // its scroll position clamped, and end up scrolled up once the box is back.
  const fit = () => {
    const el = area.current;
    if (!el || !box.current) return;
    const at = el.scrollTop;
    box.current.style.minHeight = `${box.current.offsetHeight}px`;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, INPUT_MAX)}px`;
    el.scrollTop = at;
    box.current.style.minHeight = "";
  };
  useLayoutEffect(fit, [text]);
  // A new width wraps the text differently.
  useLayoutEffect(() => {
    if (!area.current) return;
    let width = area.current.clientWidth;
    const watch = new ResizeObserver(([e]) => {
      const w = e.target.clientWidth;
      if (w !== width) { width = w; fit(); }
    });
    watch.observe(area.current);
    return () => watch.disconnect();
  }, []);
  useEffect(() => {
    // Setup can finish behind the first-run tour. Mounting its chat must
    // not move typing or Enter out of the tour (or another modal).
    if (!document.querySelector('[aria-modal="true"]')) area.current?.focus();
  }, []);

  const model = choice.model ?? status?.model ?? defaults.model;
  const effort = choice.effort !== null ? choice.effort || null : status?.effort ?? defaults.effort;

  const add = (incoming: Pending[]) => {
    setNote(null);
    const tooBig = incoming.find((f) => f.size !== null && f.size > ATTACHMENT_MAX_BYTES);
    if (tooBig) setNote(`${tooBig.name} is ${mb(tooBig.size!)}; attachments can be at most ${mb(ATTACHMENT_MAX_BYTES)}.`);
    let ok = incoming.filter((f) => f.size === null || f.size <= ATTACHMENT_MAX_BYTES);
    const prev = latest.current.files;
    if (prev.length + ok.length > MAX_FILES) {
      setNote(`A message takes at most ${MAX_FILES} attachments.`);
      ok = ok.slice(0, Math.max(0, MAX_FILES - prev.length));
    }
    if (machine && [...prev, ...ok].reduce((n, f) => n + (f.size ?? 0), 0) > REMOTE_MAX_BYTES) {
      setNote(`Files for a chat on ${machine.name} can be at most ${mb(REMOTE_MAX_BYTES)} together.`);
      return;
    }
    if (!ok.length) return;
    const el = area.current;
    const cur = latest.current.text;
    const at = el ? el.selectionStart : cur.length;
    const next = insertTokens(cur, at, ok, prev.length + 1);
    const files = [...prev, ...ok];
    latest.current = { text: next.text, files };
    setFiles(files);
    setText(next.text);
    requestAnimationFrame(() => {
      area.current?.setSelectionRange(next.caret, next.caret);
      setCaret(next.caret);
    });
  };
  const removeFile = (k: string) => {
    const { text: cur, files: prev } = latest.current;
    const i = prev.findIndex((f) => f.key === k);
    if (i < 0) return;
    const nextText = removeAttachmentToken(cur, prev, i);
    const nextFiles = prev.filter((f) => f.key !== k);
    latest.current = { text: nextText, files: nextFiles };
    setFiles(nextFiles);
    setText(nextText);
  };
  const onTextChange = (value: string) => {
    const { text: prevText, files: prev } = latest.current;
    const synced = prev.length ? syncAttachmentTokens(prevText, value, prev) : null;
    if (!synced) { setText(value); return; }
    const nextFiles = prev.filter((_, i) => synced.keep[i]);
    latest.current = { text: synced.text, files: nextFiles };
    setFiles(nextFiles);
    setText(synced.text);
    // Renumbering can shift the text before the caret.
    const before = value.slice(0, area.current?.selectionStart ?? value.length);
    const at = renumber(before, prev, synced.keep).length;
    requestAnimationFrame(() => { area.current?.setSelectionRange(at, at); setCaret(at); });
  };
  const addFileObjects = async (list: File[]) => {
    if (!list.length) return;
    const read = await Promise.all(list.map(async (f, i): Promise<Pending> => {
      const name = f.name || `pasted-${Date.now()}${i ? `-${i}` : ""}.${(f.type.split("/")[1] ?? "bin").replace("jpeg", "jpg")}`;
      if (f.size > ATTACHMENT_MAX_BYTES) return { key: key(), name, mime: f.type, size: f.size, input: {} };
      const url = await dataUrl(f);
      const data = url.slice(url.indexOf(",") + 1);
      return {
        key: key(), name, mime: f.type || "application/octet-stream", size: f.size,
        input: { name, mime: f.type || undefined, data },
        preview: f.type.startsWith("image/") ? url : undefined,
      };
    }));
    add(read);
  };
  const addPaths = (paths: string[]) => {
    add(paths.map((path) => {
      const name = path.split("/").pop() || path;
      return { key: key(), name, mime: mimeOf(name), size: null, input: { path } };
    }));
  };

  // Files dropped on the window (Tauri hands over paths, not File objects).
  useEffect(() => {
    if (!inTauri) return;
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    const inside = (p: { x: number; y: number }) => {
      const r = box.current?.closest(".chat")?.getBoundingClientRect();
      const s = window.devicePixelRatio || 1;
      return !!r && p.x / s >= r.left && p.x / s <= r.right && p.y / s >= r.top && p.y / s <= r.bottom;
    };
    void import("@tauri-apps/api/webview").then(({ getCurrentWebview }) =>
      getCurrentWebview().onDragDropEvent((e) => {
        const p = e.payload;
        if (p.type === "leave") { setDragging(false); return; }
        if (!box.current?.offsetParent) return;
        if (p.type === "enter" || p.type === "over") setDragging(inside(p.position));
        else if (p.type === "drop") {
          setDragging(false);
          if (!inside(p.position)) return;
          // A path here means nothing there, and the webview can't read it.
          if (textOnly) setNote(TEXT_ONLY);
          else if (machine) setNote(`Use the paperclip or paste to attach files to a chat on ${machine.name}.`);
          else addPaths(p.paths);
        }
      })).then((u) => { if (cancelled) u(); else unlisten = u; }, () => {});
    return () => { cancelled = true; unlisten?.(); };
  }, []); // eslint-disable-line react-hooks/exhaustive-deps

  const pickFiles = async () => {
    if (machine) { picker.current?.click(); return; }
    try {
      const paths = await api.pickFiles("Attach files");
      addPaths(paths);
    } catch (err) { setNote(errorText(err)); }
    area.current?.focus();
  };

  const submit = async () => {
    const msg = text.trim();
    if ((!msg && !files.length) || sending || away) return;
    if (shell && onRun) {
      const command = msg.slice(1).trim();
      if (!command) return;
      if (files.length) { setNote("Attachments can't go with a ! command."); return; }
      setSending(true);
      setNote(null);
      setText("");
      if (!(await onRun(command))) setText(text);
      setSending(false);
      area.current?.focus();
      return;
    }
    setSending(true);
    setNote(null);
    const extras: SendExtras = {};
    if (files.length) extras.attachments = files.map((f) => f.input);
    if (choice.subscription) extras.subscription = choice.subscription;
    if (choice.model) extras.model = choice.model;
    if (choice.effort !== null) extras.effort = choice.effort;
    const keep = { text, files };
    // Thread sends can outlive this view. Keep the draft until the daemon
    // acknowledges it and never submit again just because the chat reopened.
    if (!props.thread) setText("");
    setFiles([]);
    const ok = await onSend(msg, extras);
    if (ok) {
      if (props.thread) {
        setText("");
        if (readDraft(draftKey) === keep.text) writeDraft(draftKey, "");
      }
      setChoice({ model: null, effort: null });
    }
    else { setText(keep.text); setFiles(keep.files); }
    setSending(false);
    area.current?.focus();
  };

  // ---- @ mentions ----
  const [caret, setCaret] = useState(0);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [dismissed, setDismissed] = useState<number | null>(null);
  const repoFiles = useRepoFiles(repo, lane, !textOnly && text.includes("@"));
  const mention = useMemo(() => {
    if (textOnly) return null;
    const before = text.slice(0, caret);
    const m = before.match(/(^|\s)@([^\s@]*)$/);
    if (!m) return null;
    const start = before.length - m[2].length - 1;
    if (dismissed === start) return null;
    const q = m[2].toLowerCase();
    const list = (repoFiles ?? [])
      .map((f) => ({ f, score: score(f.toLowerCase(), q) }))
      .filter((x) => x.score >= 0)
      .sort((a, b) => a.score - b.score || a.f.length - b.f.length)
      .slice(0, MENTION_ROWS)
      .map((x) => x.f);
    return { start, query: m[2], list };
  }, [text, caret, repoFiles, dismissed]);
  useEffect(() => { setMentionIndex(0); }, [mention?.query]);

  const insertMention = (path: string) => {
    if (!mention) return;
    const end = mention.start + 1 + mention.query.length;
    const next = `${text.slice(0, mention.start)}@${path} ${text.slice(end)}`;
    const at = mention.start + path.length + 2;
    setText(next);
    requestAnimationFrame(() => {
      area.current?.setSelectionRange(at, at);
      setCaret(at);
    });
  };

  const onKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (mention && (repoFiles === null || mention.list.length)) {
      const n = mention.list.length;
      if (e.key === "ArrowDown" && n) { e.preventDefault(); setMentionIndex((i) => (i + 1) % n); return; }
      if (e.key === "ArrowUp" && n) { e.preventDefault(); setMentionIndex((i) => (i - 1 + n) % n); return; }
      if ((e.key === "Enter" || e.key === "Tab") && n && !e.shiftKey) {
        e.preventDefault();
        insertMention(mention.list[mentionIndex] ?? mention.list[0]);
        return;
      }
      if (e.key === "Escape") { e.preventDefault(); setDismissed(mention.start); return; }
    }
    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      void submit();
    }
  };

  const { followUps } = props;
  const dismissalKey = `pons.chat.suggestions:${draftKey}`;
  const [dismissedReply, setDismissedReply] = useState(() => {
    try { return sessionStorage.getItem(dismissalKey); } catch { return null; }
  });
  const reply = followUps && `${status?.session_id}:${followUps.seq}`;
  const dismissSuggestions = () => {
    if (!reply) return;
    setDismissedReply(reply);
    try { sessionStorage.setItem(dismissalKey, reply); } catch { /* this mount only */ }
    area.current?.focus();
  };
  const canSend = (shell ? text.trim().length > 1 : !!text.trim() || files.length > 0) && !sending && !away;
  const placeholder = running && status?.live
    ? `Message ${noun} (it sees this at its next step)`
    : running ? `Message ${noun} (queued until this turn ends)` : textOnly ? "Ask anything" : `Ask anything. @ files, / commands${onRun ? ", ! to run a command" : ""}`;

  return (
    <div ref={box} className={`chat-composer ${dragging ? "dragging" : ""} ${shell ? "shell" : ""}`}
      onDragOver={(e) => { if (!inTauri && e.dataTransfer.types.includes("Files")) { e.preventDefault(); setDragging(true); } }}
      onDragLeave={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node)) setDragging(false); }}
      onDrop={(e) => {
        if (inTauri) return;
        e.preventDefault();
        setDragging(false);
        if (textOnly) setNote(TEXT_ONLY);
        else void addFileObjects(Array.from(e.dataTransfer.files));
      }}>
      {followUps && reply !== dismissedReply && !text && !files.length && !sending && (
        <div role="group" aria-label="Suggested follow-ups" className="row" style={{ flexWrap: "wrap", marginBottom: 8 }}>
          {followUps.items.map((item) => (
            <button type="button" key={item} className="btn small" onClick={() => {
              if (latest.current.text || latest.current.files.length) return;
              setText(item);
              dismissSuggestions();
            }}>{item}</button>
          ))}
          <button type="button" className="btn ghost small" onClick={dismissSuggestions}>Dismiss suggestions</button>
        </div>
      )}
      {mention && (repoFiles === null || mention.list.length > 0) && (
        <div className="mention-menu" role="listbox">
          {repoFiles === null && <div className="faint small-text mention-empty"><Spinner /> Loading files…</div>}
          {mention.list.map((f, i) => (
            <button key={f} type="button" role="option" aria-selected={i === mentionIndex}
              className={`mention-row ${i === mentionIndex ? "active" : ""}`}
              onMouseDown={(e) => { e.preventDefault(); insertMention(f); }}
              onMouseEnter={() => setMentionIndex(i)}>
              <span className="mono ellipsis">{f.split("/").pop()}</span>
              <span className="faint small-text ellipsis mention-dir">{f.includes("/") ? f.slice(0, f.lastIndexOf("/")) : ""}</span>
            </button>
          ))}
        </div>
      )}
      {files.length > 0 && (
        <div className="composer-files">
          {files.map((f, i) => (
            <span key={f.key} className="attachment-chip" title={f.input.path ?? f.name}>
              {f.preview ? <img src={f.preview} alt="" className="attachment-thumb" /> : <PaperclipIcon size={12} />}
              <span className="faint mono">#{i + 1}</span>
              <span className="ellipsis">{f.name}</span>
              {f.size !== null && <span className="faint">{size(f.size)}</span>}
              <button type="button" className="chip-x" title={`Remove ${f.name}`}
                onClick={() => removeFile(f.key)}>✕</button>
            </span>
          ))}
        </div>
      )}
      <textarea
        autoFocus={props.thread}
        readOnly={props.thread && sending}
        ref={area}
        className="chat-input"
        rows={1}
        placeholder={placeholder}
        value={text}
        onChange={(e) => { onTextChange(e.target.value); setCaret(e.target.selectionStart); setDismissed(null); }}
        onSelect={(e) => setCaret(e.currentTarget.selectionStart)}
        onKeyDown={onKeyDown}
        onPaste={(e) => {
          const pasted = Array.from(e.clipboardData.files);
          if (pasted.length) {
            e.preventDefault();
            if (textOnly) setNote(TEXT_ONLY);
            else void addFileObjects(pasted);
          }
        }}
      />
      {note && <div className="composer-note small-text">{note}</div>}
      {shell && (
        <div className="composer-note small-text faint ellipsis" title={runDir ?? undefined}>
          Runs as you{status?.sandboxed ? ", outside the sandbox" : ""}{machine ? ` on ${machine.name}` : ""}{runDir ? ` in ${runDir}` : ""}. Its output shows here and goes with {noun}'s next turn.
        </div>
      )}
      <div className="chat-composer-bar">
        {!textOnly && (
          <button type="button" className="composer-tool icon" title={machine ? "Attach files (or paste them)" : "Attach files (or drop or paste them)"}
            onClick={() => void pickFiles()}>
            <PaperclipIcon size={15} />
          </button>
        )}
        {machine && (
          <input ref={picker} type="file" multiple hidden
            onChange={(e) => { void addFileObjects(Array.from(e.target.files ?? [])); e.target.value = ""; area.current?.focus(); }} />
        )}
        <span className="grow" />
        {running && status && status.queued > 0 && (
          <span className="faint small-text">{status.queued} queued</span>
        )}
        {running && canClearQueue && status && status.queued > 0 && (
          <button type="button" className="btn ghost small" onClick={() => onStop(true)}>Stop and drop queue</button>
        )}
        {status?.sandboxed && (
          <span className="faint small-text" title="This chat runs in the sandbox (Settings › Agents)">Sandboxed</span>
        )}
        {mode && (choice.subscription === "codex" && status?.backend !== "codex" ? <span title="Switching to GPT starts in Ask mode">Ask</span> : <ApprovalModePicker {...mode} />)}
        {!textOnly && <ModelPicker repo={repo} model={model} effort={effort} codex={!lane} subscription={choice.subscription ?? status?.backend}
          onChange={(c) => setChoice((prev) => ({
            subscription: c.subscription ?? prev.subscription,
            model: c.model !== undefined ? c.model : prev.model,
            effort: c.effort !== undefined ? c.effort : prev.effort,
          }))} />}
        {running && !shell && !away ? (
          <button type="button" className="send-btn stop" title="Stop the running turn" aria-label="Stop" onClick={() => onStop(false)}>
            <span className="stop-square" />
          </button>
        ) : (
          <button type="button" className="send-btn" title={away ? `${machine!.name} is ${away}` : shell ? "Run (Enter)" : "Send (Enter)"} aria-label={shell ? "Run" : "Send"}
            disabled={!canSend} onClick={() => void submit()}>
            {sending ? <Spinner /> : (
              <svg width="14" height="14" viewBox="0 0 16 16" aria-hidden="true">
                <path d="M8 13V3.5M3.8 7.5 8 3.3l4.2 4.2" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
              </svg>
            )}
          </button>
        )}
      </div>
    </div>
  );
}

export function PaperclipIcon({ size: px = 14 }: { size?: number }) {
  return (
    <svg width={px} height={px} viewBox="0 0 16 16" aria-hidden="true">
      <path d="M13.2 7.6 8.1 12.7a3.3 3.3 0 0 1-4.7-4.7l5.4-5.4a2.2 2.2 0 0 1 3.1 3.1L6.6 11a1.1 1.1 0 0 1-1.6-1.6l4.8-4.8"
        fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

/** The repo's (or lane's) files, loaded once `want` is true. */
function useRepoFiles(repo: string, lane: string | null, want: boolean): string[] | null {
  const [files, setFiles] = useState<string[] | null>(null);
  const loaded = useRef<string | null>(null);
  useEffect(() => {
    const k = `${repo}\n${lane ?? ""}`;
    if (!want || loaded.current === k) return;
    loaded.current = k;
    setFiles(null);
    api.files(repo, lane).then((l) => setFiles(l.files), () => { loaded.current = null; setFiles([]); });
  }, [repo, lane, want]);
  return files;
}

/** Lower is better; -1 doesn't match. Name matches beat path matches. */
function score(path: string, q: string): number {
  if (!q) return path.split("/").length;
  const name = path.slice(path.lastIndexOf("/") + 1);
  if (name.startsWith(q)) return 0;
  if (name.includes(q)) return 1;
  if (path.includes(q)) return 2;
  let i = 0;
  for (const c of path) if (c === q[i]) i++;
  return i === q.length ? 3 : -1;
}

let counter = 0;
function key() { return `a${Date.now()}-${counter++}`; }

function dataUrl(f: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const r = new FileReader();
    r.onload = () => resolve(String(r.result));
    r.onerror = () => reject(r.error);
    r.readAsDataURL(f);
  });
}

function mimeOf(name: string): string {
  const ext = name.split(".").pop()?.toLowerCase() ?? "";
  return ({ png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", gif: "image/gif", webp: "image/webp", svg: "image/svg+xml", pdf: "application/pdf" } as Record<string, string>)[ext]
    ?? "application/octet-stream";
}

function mb(n: number) { return `${(n / (1024 * 1024)).toFixed(1)} MB`; }
export function size(n: number) {
  return n < 1024 ? `${n} B` : n < 1024 * 1024 ? `${Math.round(n / 1024)} KB` : mb(n);
}

// An unsent draft survives switching tabs (per-viewer convenience only).
export function readDraft(key: string): string {
  try { return sessionStorage.getItem(`pons.chat.draft:${key}`) ?? ""; } catch { return ""; }
}
function writeDraft(key: string, text: string) {
  try { sessionStorage.setItem(`pons.chat.draft:${key}`, text); } catch { /* not remembered */ }
}
