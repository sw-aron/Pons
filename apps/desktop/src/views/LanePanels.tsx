// The lane view's M5 panels: handoff note, scope, protected-path approval,
// secret findings, and checkpoints with undo.

import { useState } from "react";
import {
  api, actorLabel, isAgent, short, splitList, timeAgo,
  type HandoffNote, type LaneScope, type Review, type SecretFinding,
} from "../api";
import { confirmDialog, ErrorBox, Spinner, useAction, usePoll } from "../ui";

// ---------- handoff note ----------

/** What the last session left for the next one, shown first. */
export function NoteCard({ repo, lane, note, onChanged }: { repo: string; lane: string; note: HandoffNote | null | undefined; onChanged: () => void }) {
  const [editing, setEditing] = useState<string | null>(null);
  const action = useAction();
  const save = () =>
    action.run("save", async () => {
      const text = (editing ?? "").trim();
      if (text) await api.noteSet(repo, lane, text);
      else await api.noteClear(repo, lane);
      setEditing(null);
      onChanged();
    });
  const clear = async () => {
    if (!(await confirmDialog("Remove this lane's handoff note?", "Remove"))) return;
    void action.run("clear", async () => { await api.noteClear(repo, lane); onChanged(); });
  };

  if (!note && editing === null) {
    return (
      <button className="btn ghost small" style={{ marginTop: 10 }} onClick={() => setEditing("")}>
        ＋ Add handoff note
      </button>
    );
  }
  return (
    <div className="card note-card" style={{ marginTop: 14 }}>
      <div className="card-head">
        <span className="grow">Handoff note</span>
        {note && editing === null && (
          <>
            <span className={`faint small-text ${isAgent(note.actor) ? "acc-text" : ""}`} style={{ fontWeight: 400 }}>
              {actorLabel(note.actor)} · {timeAgo(note.updated_at)}
              {note.change_id && <> · change <span className="mono">{short(note.change_id)}</span></>}
            </span>
            <button className="btn ghost small" onClick={() => setEditing(note.text)}>Edit</button>
            <button className="btn ghost small" disabled={!!action.busy} onClick={() => void clear()}>Clear</button>
          </>
        )}
      </div>
      <div className="card-body">
        {editing === null ? (
          <div className="note-text">{note?.text}</div>
        ) : (
          <>
            <textarea className="textarea" rows={4} autoFocus value={editing} onChange={(e) => setEditing(e.target.value)}
              placeholder="What's done, what's next, gotchas"
              onKeyDown={(e) => { if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) void save(); if (e.key === "Escape") setEditing(null); }} />
            <div className="row" style={{ justifyContent: "flex-end", marginTop: 8 }}>
              <button className="btn small" onClick={() => setEditing(null)}>Cancel</button>
              <button className="btn primary small" disabled={!!action.busy} onClick={() => void save()}>
                {action.busy === "save" && <Spinner />} Save note
              </button>
            </div>
          </>
        )}
        <ErrorBox error={action.error} />
      </div>
    </div>
  );
}

// ---------- scope ----------

/** The lane's scope as a chip; click to edit. */
export function ScopeChip({ repo, lane, scope, onChanged }: { repo: string; lane: string; scope: LaneScope | null | undefined; onChanged: () => void }) {
  const [open, setOpen] = useState(false);
  const label = scope?.globs.length ? scope.globs.join(", ") : "any path";
  return (
    <>
      <button className={`chip ${scope?.globs.length ? "acc" : ""}`} style={{ cursor: "pointer" }} onClick={() => setOpen(!open)}
        title={scope?.globs.length ? `This lane may only change ${label}. Click to edit.` : "No scope: this lane may change anything. Click to set one."}>
        {scope?.exclusive ? "🔒 " : ""}scope: <span className="mono ellipsis" style={{ maxWidth: 240 }}>{label}</span> ✎
      </button>
      {open && <ScopeEditor repo={repo} lane={lane} scope={scope} onDone={() => { setOpen(false); onChanged(); }} onCancel={() => setOpen(false)} />}
    </>
  );
}

function ScopeEditor({ repo, lane, scope, onDone, onCancel }: { repo: string; lane: string; scope: LaneScope | null | undefined; onDone: () => void; onCancel: () => void }) {
  const [globs, setGlobs] = useState((scope?.globs ?? []).join("\n"));
  const [exclusive, setExclusive] = useState(scope?.exclusive ?? false);
  const action = useAction();
  const save = () =>
    action.run("save", async () => {
      const list = splitList(globs);
      if (list.length) await api.laneScope(repo, lane, { set: list, exclusive });
      else await api.laneScope(repo, lane, { clear: true });
      onDone();
    });
  return (
    <div className="card scope-editor">
      <div className="card-body" style={{ display: "flex", flexDirection: "column", gap: 8 }}>
        <label className="field">
          <span>Paths this lane may change <span className="faint">(one glob per line; empty = anything)</span></span>
          <textarea className="textarea mono" rows={3} autoFocus value={globs} onChange={(e) => setGlobs(e.target.value)} placeholder={"src/auth/**\ndocs/*.md"} />
        </label>
        <label className="row small-text" style={{ gap: 6 }}>
          <input type="checkbox" checked={exclusive} onChange={(e) => setExclusive(e.target.checked)} />
          Exclusive: lock these paths so no other lane's exclusive scope may overlap
        </label>
        <ErrorBox error={action.error} />
        <div className="row" style={{ justifyContent: "flex-end" }}>
          <button className="btn small" onClick={onCancel}>Cancel</button>
          <button className="btn primary small" disabled={!!action.busy} onClick={() => void save()}>
            {action.busy && <Spinner />} {splitList(globs).length ? "Save scope" : "Remove scope"}
          </button>
        </div>
      </div>
    </div>
  );
}

// ---------- scope / protected paths blockers ----------

/** Out-of-scope files and protected files, with the human-only Approve button. */
export function RulesPanel({ repo, lane, review, onChanged }: { repo: string; lane: string; review: Review; onChanged: () => void }) {
  const action = useAction();
  const outOfScope = review.out_of_scope ?? [];
  const protectedFiles = review.protected_files ?? [];
  if (!outOfScope.length && !protectedFiles.length) return null;

  const approve = async () => {
    const ok = await confirmDialog(
      `Approve the protected changes in "${lane}" as yourself?\n\n${protectedFiles.join("\n")}\n\n` +
        "Your approval covers exactly this version. Any further edit, or syncing onto a newer trunk, needs a new approval.",
      "Approve",
    );
    if (!ok) return;
    void action.run("approve", async () => { await api.approve(repo, lane, review); onChanged(); });
  };

  return (
    <div className="section" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
      {outOfScope.length > 0 && (
        <div className="banner">
          <span className="status">!</span>
          <div className="grow">
            <b>Out of scope</b>
            <div className="muted small-text">
              This lane may only change <span className="mono">{review.scope?.globs.join(", ")}</span>. Revert these files or widen the scope.
            </div>
            <ul className="mono small-text">{outOfScope.map((f) => <li key={f}>{f}</li>)}</ul>
          </div>
        </div>
      )}
      {protectedFiles.length > 0 && (
        <div className={`banner ${review.approval ? "acc" : ""}`}>
          <span className="status">{review.approval ? "✓" : "!"}</span>
          <div className="grow">
            <b>{review.approval ? "Protected changes approved" : "Needs a person's approval"}</b>
            <div className="muted small-text">
              {review.approval
                ? `Approved by ${actorLabel(review.approval.actor)} ${timeAgo(review.approval.created_at)}, for this exact version.`
                : "These paths are protected in trunk's pons.toml. Only a person can approve them; agents can't."}
            </div>
            <ul className="mono small-text">{protectedFiles.map((f) => <li key={f}>{f}</li>)}</ul>
            <ErrorBox error={action.error} />
          </div>
          {!review.approval && (
            <button className="btn primary small" disabled={!!action.busy} onClick={() => void approve()}>
              {action.busy === "approve" && <Spinner />} Approve…
            </button>
          )}
        </div>
      )}
    </div>
  );
}

// ---------- secret findings ----------

export const findingKey = (f: SecretFinding) => `${f.path}:${f.line}`;

/** Likely secrets in the added lines; tick false positives to waive them at land. */
export function SecretFindings({ findings, waived, setWaived }: {
  findings: SecretFinding[];
  waived: string[];
  setWaived: (w: string[]) => void;
}) {
  if (!findings.length) return null;
  const toggle = async (key: string) => {
    if (waived.includes(key)) return setWaived(waived.filter((k) => k !== key));
    const ok = await confirmDialog(
      `Waive the finding at ${key}? Only do this for a false positive (a fixture, an example). It will land as is.`,
      "Waive",
    );
    if (ok) setWaived([...waived, key]);
  };
  return (
    <div className="section">
      <h3 className="section-title">
        Possible secrets <span className="faint">· block landing unless waived</span>
      </h3>
      <div className="list">
        {findings.map((f) => {
          const key = findingKey(f);
          const isWaived = waived.includes(key);
          return (
            <div className="list-row" key={key}>
              <span className="status">{isWaived ? "–" : "!"}</span>
              <span className="mono grow ellipsis">{key}</span>
              <span className="small-text muted">{f.kind}</span>
              <span className="chip mono" title="Redacted; the value is never shown">{f.redacted}</span>
              <button className={`btn small ${isWaived ? "" : "ghost"}`} onClick={() => void toggle(key)}>
                {isWaived ? "Waived ✓" : "Waive…"}
              </button>
            </div>
          );
        })}
      </div>
      {waived.length > 0 && (
        <div className="faint small-text" style={{ marginTop: 6 }}>
          {waived.length} waived for the next land. Nothing is stored until you land.
        </div>
      )}
    </div>
  );
}

// ---------- checkpoints ----------

/** Earlier states of the lane's change, with Undo. */
export function Checkpoints({ repo, lane, version, onChanged }: { repo: string; lane: string; version: string; onChanged: () => void }) {
  const [open, setOpen] = useState(false);
  const list = usePoll(() => (open ? api.checkpoints(repo, lane) : Promise.resolve(null)), [repo, lane, open, version]);
  const action = useAction();
  const [notice, setNotice] = useState<string | null>(null);
  const undo = (to: string | null) =>
    action.run(to ?? "last", async () => {
      const out = await api.undo(repo, lane, to);
      setNotice(
        `Restored ${short(out.restored, 10)}${out.has_conflict ? ", with conflicts against newer trunk changes" : ""}. ` +
          "Undo again to flip back.",
      );
      onChanged();
      await list.reload();
    });
  const checkpoints = list.data?.checkpoints ?? [];
  return (
    <div className="section" data-tour="checkpoints">
      <div className="row">
        <h3 className="section-title grow clickable-title" style={{ margin: 0 }} onClick={() => setOpen(!open)}>
          <span className="faint">{open ? "▾" : "▸"}</span> Checkpoints
          <span className="faint" style={{ fontWeight: 400 }}> · every snapshot of this change, newest first</span>
        </h3>
        <button className="btn small" disabled={!!action.busy} onClick={() => void undo(null)} title="Go back to the most recent state whose files differ from now">
          {action.busy === "last" && <Spinner />} Undo last change
        </button>
      </div>
      {notice && <div className="banner acc small-text" style={{ marginTop: 8 }}>{notice}</div>}
      <ErrorBox error={action.error} />
      {open && (
        <div className="list" style={{ marginTop: 8 }}>
          {!list.data && !list.error && <div className="list-row"><Spinner /></div>}
          {list.error && <div className="list-row"><ErrorBox error={list.error} /></div>}
          {list.data && checkpoints.length === 0 && <div className="list-row faint">No checkpoints yet.</div>}
          {checkpoints.map((c) => (
            <div className="list-row" key={c.commit_id}>
              <span className={`dot ${c.current ? "acc" : ""}`} />
              <span className="mono small-text faint" style={{ width: 80 }}>{short(c.commit_id, 8)}</span>
              <div className="grow">
                <div className="ellipsis">{c.summary || "no file changes"}</div>
                <div className="faint small-text ellipsis">
                  {c.files.length} {c.files.length === 1 ? "file" : "files"} · {c.operation}
                </div>
              </div>
              <span className="faint small-text">{timeAgo(c.time)}</span>
              {c.current ? (
                <span className="chip acc">now</span>
              ) : (
                <button className="btn ghost small" disabled={!!action.busy} onClick={() => void undo(c.commit_id)}>
                  {action.busy === c.commit_id && <Spinner />} Restore
                </button>
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
