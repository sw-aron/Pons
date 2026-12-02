// Small shared pieces: polling, async actions, status marks, the diff viewer.

import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { api, errorText, type CheckResult, type CheckStatus, type IssueRef, type PublishState } from "./api";

/** Load data, and reload it every `intervalMs` while mounted (0 = never). */
export function usePoll<T>(load: () => Promise<T>, deps: unknown[], intervalMs = 0) {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const loadRef = useRef(load);
  loadRef.current = load;
  const seq = useRef(0);

  const reload = useCallback(async () => {
    const mine = ++seq.current;
    try {
      const value = await loadRef.current();
      if (mine === seq.current) {
        setData(value);
        setError(null);
      }
    } catch (err) {
      if (mine === seq.current) setError(errorText(err));
    } finally {
      if (mine === seq.current) setLoading(false);
    }
  }, []);

  useEffect(() => {
    setLoading(true);
    setData(null);
    void reload();
    if (!intervalMs) return;
    const id = setInterval(() => void reload(), intervalMs);
    return () => clearInterval(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);

  return { data, error, loading, reload };
}

/** Run one action at a time, remembering which one is running and its error. */
export function useAction() {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const run = useCallback(async <T,>(name: string, fn: () => Promise<T>): Promise<T | undefined> => {
    setBusy(name);
    setError(null);
    try {
      return await fn();
    } catch (err) {
      setError(errorText(err));
      return undefined;
    } finally {
      setBusy(null);
    }
  }, []);
  return { busy, error, setError, run };
}

export function StatusMark({ status }: { status: CheckStatus | "none" }) {
  const symbol = { pass: "✓", fail: "✕", error: "!", none: "–" }[status];
  return <span className={`status ${status}`}>{symbol}</span>;
}

export function Spinner() {
  return <span className="spinner" />;
}

export function ErrorBox({ error }: { error: string | null }) {
  if (!error) return null;
  return <div className="error">{error}</div>;
}

export function Empty({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="empty">
      <div>
        <h3>{title}</h3>
        {children}
      </div>
    </div>
  );
}

export function Logo({ size = 18 }: { size?: number }) {
  return (
    <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden>
      <rect width="24" height="24" rx="6" fill="var(--text)" />
      <path d="M5.5 15.5a6.5 6.5 0 0 1 13 0" fill="none" stroke="var(--acc)" strokeWidth="2.4" />
      <path d="M4.5 15.8h15" stroke="var(--acc)" strokeWidth="2.4" />
    </svg>
  );
}

export function CheckList({ checks, configured }: { checks: CheckResult[]; configured: string[] }) {
  const [open, setOpen] = useState<string | null>(null);
  const names = configured.length ? configured : checks.map((c) => c.name);
  return (
    <div className="list">
      {names.map((name) => {
        const result = checks.find((c) => c.name === name);
        return (
          <div key={name}>
            <div
              className={`list-row ${result?.output ? "clickable" : ""}`}
              onClick={() => result?.output && setOpen(open === name ? null : name)}
            >
              <StatusMark status={result?.status ?? "none"} />
              <span style={{ fontWeight: 500 }}>{name}</span>
              <span className="faint small-text">{result ? result.tester : "not run on this version"}</span>
              <span className="grow ellipsis muted small-text">{result?.summary}</span>
              {result && <span className="faint small-text">{(result.duration_ms / 1000).toFixed(1)}s</span>}
            </div>
            {open === name && result?.output && <pre className="log">{result.output}</pre>}
          </div>
        );
      })}
    </div>
  );
}

interface DiffLine {
  kind: "add" | "del" | "ctx" | "hunk";
  text: string;
  old?: number;
  new?: number;
}
interface DiffFile {
  path: string;
  lines: DiffLine[];
  added: number;
  deleted: number;
}

export function parseDiff(diff: string): DiffFile[] {
  const files: DiffFile[] = [];
  let file: DiffFile | null = null;
  let oldNo = 0;
  let newNo = 0;
  for (const line of diff.split("\n")) {
    if (line.startsWith("diff --git ")) {
      const m = line.match(/ b\/(.*)$/);
      file = { path: m ? m[1] : line, lines: [], added: 0, deleted: 0 };
      files.push(file);
      continue;
    }
    if (!file) continue;
    if (line.startsWith("@@")) {
      const m = line.match(/@@ -(\d+)(?:,\d+)? \+(\d+)/);
      oldNo = m ? Number(m[1]) : 0;
      newNo = m ? Number(m[2]) : 0;
      file.lines.push({ kind: "hunk", text: line });
    } else if (line.startsWith("+++") || line.startsWith("---") || line.startsWith("index ") ||
      line.startsWith("new file") || line.startsWith("deleted file") || line.startsWith("similarity") ||
      line.startsWith("rename ") || line.startsWith("old mode") || line.startsWith("new mode")) {
      continue;
    } else if (line.startsWith("+")) {
      file.lines.push({ kind: "add", text: line.slice(1), new: newNo++ });
      file.added++;
    } else if (line.startsWith("-")) {
      file.lines.push({ kind: "del", text: line.slice(1), old: oldNo++ });
      file.deleted++;
    } else if (line.startsWith(" ")) {
      file.lines.push({ kind: "ctx", text: line.slice(1), old: oldNo++, new: newNo++ });
    } else if (line.startsWith("Binary files")) {
      file.lines.push({ kind: "hunk", text: "Binary file changed" });
    }
  }
  return files;
}

export function DiffView({ diff, truncated }: { diff: string; truncated?: boolean }) {
  const files = parseDiff(diff);
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  if (!files.length) return <div className="faint">No changes yet.</div>;
  return (
    <div>
      {files.map((f) => (
        <div className="diff-file" key={f.path} id={`diff-${f.path}`}>
          <div className="diff-file-head" onClick={() => setCollapsed({ ...collapsed, [f.path]: !collapsed[f.path] })}>
            <span className="faint">{collapsed[f.path] ? "▸" : "▾"}</span>
            <span className="grow ellipsis">{f.path}</span>
            <span className="stat-add">+{f.added}</span>
            <span className="stat-del">−{f.deleted}</span>
          </div>
          {!collapsed[f.path] && (
            <table className="diff-table">
              <tbody>
                {f.lines.map((l, i) =>
                  l.kind === "hunk" ? (
                    <tr className="hunk" key={i}>
                      <td colSpan={4}>{l.text}</td>
                    </tr>
                  ) : (
                    <tr className={l.kind} key={i}>
                      <td className="ln">{l.old ?? ""}</td>
                      <td className="ln">{l.new ?? ""}</td>
                      <td className="sign">{l.kind === "add" ? "+" : l.kind === "del" ? "−" : " "}</td>
                      <td className="code">{l.text}</td>
                    </tr>
                  ),
                )}
              </tbody>
            </table>
          )}
        </div>
      ))}
      {truncated && <div className="faint small-text" style={{ marginTop: 8 }}>Diff cut short. Open the lane to see everything.</div>}
    </div>
  );
}

// Confirmation dialogs. The macOS webview Tauri uses silently answers "no" to
// `window.confirm`, so we draw our own. Call `confirmDialog(...)` anywhere;
// <ConfirmHost /> (mounted once in App) shows it.
interface ConfirmRequest {
  message: string;
  ok: string;
  resolve: (yes: boolean) => void;
}
let showConfirm: ((req: ConfirmRequest) => void) | null = null;

export function confirmDialog(message: string, ok = "Continue"): Promise<boolean> {
  return new Promise((resolve) => {
    if (showConfirm) showConfirm({ message, ok, resolve });
    else resolve(window.confirm(message));
  });
}

export function ConfirmHost() {
  const [req, setReq] = useState<ConfirmRequest | null>(null);
  useEffect(() => {
    showConfirm = setReq;
    return () => {
      showConfirm = null;
    };
  }, []);
  useEffect(() => {
    if (!req) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") answer(false);
      if (e.key === "Enter") answer(true);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });
  if (!req) return null;
  const answer = (yes: boolean) => {
    req.resolve(yes);
    setReq(null);
  };
  return (
    <div className="modal-backdrop" onClick={() => answer(false)}>
      <div className="modal" role="dialog" aria-modal="true" onClick={(e) => e.stopPropagation()}>
        <p>{req.message}</p>
        <div className="row" style={{ justifyContent: "flex-end", marginTop: 16 }}>
          <button className="btn" onClick={() => answer(false)}>Cancel</button>
          <button className="btn primary" autoFocus onClick={() => answer(true)}>{req.ok}</button>
        </div>
      </div>
    </div>
  );
}

/** A web link (pull request, issue) that opens in the browser, also inside Tauri. */
export function ExternalLink({ url, children, className }: { url: string; children: ReactNode; className?: string }) {
  return (
    <a
      href={url}
      className={className}
      onClick={(e) => {
        e.preventDefault();
        e.stopPropagation();
        void api.openUrl(url);
      }}
      title={url}
    >
      {children}
    </a>
  );
}

/** The issue a lane works on, with its labels. */
export function IssueChips({ issue }: { issue: IssueRef }) {
  const label = `${issue.key} ${issue.title}`;
  return (
    <>
      {issue.url ? (
        <ExternalLink url={issue.url} className={`chip ${issue.state === "open" ? "acc" : ""}`}>
          <span className="mono">{issue.key}</span> <span className="ellipsis" style={{ maxWidth: 260 }}>{issue.title}</span>
        </ExternalLink>
      ) : (
        <span className={`chip ${issue.state === "open" ? "acc" : ""}`} title={label}>
          <span className="mono">{issue.key}</span> <span className="ellipsis" style={{ maxWidth: 260 }}>{issue.title}</span>
        </span>
      )}
      {issue.state === "closed" && <span className="chip">closed</span>}
      {issue.labels.map((l) => <span key={l} className="chip">{l}</span>)}
    </>
  );
}

const PUBLISH_LABEL: Record<PublishState, string> = {
  unpublished: "not published",
  checks_pending: "waiting on CI",
  checks_failed: "CI failed",
  blocked: "blocked",
  merged: "merged",
};

/** Where a landing stands on its way to the remote (PR mode). */
export function PublishChip({ state, url, number, detail }: { state: PublishState; url?: string | null; number?: number | null; detail?: string | null }) {
  const strong = state === "checks_failed" || state === "blocked";
  const text = (
    <>
      {state === "checks_pending" && <span className="dot pulse" />}
      {number ? `#${number} · ` : ""}{PUBLISH_LABEL[state]}
    </>
  );
  const cls = `chip ${strong ? "strong" : state === "merged" ? "acc" : ""}`;
  return url ? (
    <ExternalLink url={url} className={cls}>{text}</ExternalLink>
  ) : (
    <span className={cls} title={detail ?? undefined}>{text}</span>
  );
}
