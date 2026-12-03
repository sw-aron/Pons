// The sidebar's top row: a search field that filters projects and lanes by
// name, the collapse-all toggle (#77), and an Add menu (like GitHub
// Desktop's): clone a repository, create a new one, or add one already on
// disk. Clone and create are `pons clone` / `pons create` (MCP pons_clone,
// pons_create); adding is `pons repos add` (pons_repo_add), or `pons init`
// when the folder isn't a Pons repo yet.

import { useEffect, useRef, useState, type ReactNode } from "react";
import { api, cloneDirName, errorText, joinPath } from "./api";
import { openMenuBelow } from "./contextMenu";
import { allCollapsed, collapse } from "./menus";
import { confirmDialog, DisabledReason, ErrorBox, Spinner, useAction } from "./ui";

/** Does `text` match the sidebar search? Case-insensitive, every word anywhere. */
export function matchesSearch(text: string, query: string): boolean {
  const hay = text.toLowerCase();
  return query
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
    .every((word) => hay.includes(word));
}

type Dialog = { kind: "clone" } | { kind: "create" } | { kind: "message"; title: string; text: string };

export function SidebarTopRow(props: {
  query: string;
  setQuery: (q: string) => void;
  repos: string[];
  collapsed: Record<string, boolean>;
  /** A repo was added (its root): reload the list and open it. */
  onAdded: (root: string) => void | Promise<void>;
  /** The full-page add form, for when the folder picker isn't available. */
  openAddPage: () => void;
}) {
  const { query, setQuery, repos } = props;
  const input = useRef<HTMLInputElement>(null);
  const [dialog, setDialog] = useState<Dialog | null>(null);
  const everyCollapsed = allCollapsed(props.collapsed, repos);

  // Cmd+K or Cmd+F (Ctrl elsewhere) focuses the search, from anywhere.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!(e.metaKey || e.ctrlKey) || e.altKey || e.shiftKey) return;
      if (e.key !== "k" && e.key !== "f") return;
      if (document.querySelector(".modal-backdrop")) return;
      e.preventDefault();
      input.current?.focus();
      input.current?.select();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const added = async (root: string) => {
    setDialog(null);
    setQuery("");
    await props.onAdded(root);
  };

  const addExisting = async () => {
    let path: string | null;
    try {
      path = await api.pickFolder(await api.defaultRepoDir(), "Add Existing Repository");
    } catch {
      props.openAddPage(); // no picker (an older backend): type the path instead
      return;
    }
    if (!path) return;
    try {
      const entry = await api.repoAdd(path);
      await added(entry.path);
    } catch (err) {
      const text = errorText(err);
      if (!text.includes("not inside a Pons repo")) {
        setDialog({ kind: "message", title: "Couldn't add that folder", text });
        return;
      }
      const name = path.replace(/\/+$/, "").split("/").pop() || path;
      const yes = await confirmDialog(
        `${name} isn't a Pons repo yet. Start Pons there? It runs git init if needed and leaves your files as they are.`,
        "Start Pons here",
      );
      if (!yes) return;
      try {
        const info = (await api.repoInit(path)) as { root: string };
        await added(info.root);
      } catch (e) {
        setDialog({ kind: "message", title: "Couldn't start Pons there", text: errorText(e) });
      }
    }
  };

  const openAddMenu = (anchor: HTMLElement) =>
    openMenuBelow(anchor, [
      { label: "Clone Repository…", onSelect: () => setDialog({ kind: "clone" }) },
      { label: "Create New Repository…", onSelect: () => setDialog({ kind: "create" }) },
      { label: "Add Existing Repository…", onSelect: () => void addExisting() },
    ]);

  return (
    <div className="side-search-row">
      <label className="side-search" title="Search projects and lanes (⌘K)">
        <svg width="13" height="13" viewBox="0 0 16 16" aria-hidden>
          <circle cx="7" cy="7" r="4.75" fill="none" stroke="currentColor" strokeWidth="1.5" />
          <path d="M10.5 10.5 14 14" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
        </svg>
        <input
          ref={input}
          type="text"
          placeholder="Search"
          aria-label="Search projects and lanes"
          spellCheck={false}
          autoComplete="off"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key !== "Escape") return;
            e.preventDefault();
            if (query) setQuery("");
            else input.current?.blur();
          }}
        />
        {query && (
          <button className="side-search-clear" title="Clear search (Esc)" aria-label="Clear search"
            onClick={() => { setQuery(""); input.current?.focus(); }}>
            ✕
          </button>
        )}
      </label>
      {repos.length > 1 && (
        <button
          className="icon-btn"
          title={everyCollapsed ? "Expand all projects" : "Collapse all projects"}
          aria-label={everyCollapsed ? "Expand all projects" : "Collapse all projects"}
          onClick={() => (everyCollapsed ? collapse.none(repos) : collapse.all(repos))}
        >
          {everyCollapsed ? "⊞" : "⊟"}
        </button>
      )}
      <button
        className="icon-btn"
        title="Add a repository"
        aria-label="Add a repository"
        aria-haspopup="menu"
        onClick={(e) => openAddMenu(e.currentTarget)}
      >
        <svg width="13" height="13" viewBox="0 0 16 16" aria-hidden>
          <path d="M8 2.5v11M2.5 8h11" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
        </svg>
      </button>
      {dialog?.kind === "clone" && <CloneDialog onClose={() => setDialog(null)} onDone={added} />}
      {dialog?.kind === "create" && <CreateDialog onClose={() => setDialog(null)} onDone={added} />}
      {dialog?.kind === "message" && (
        <Modal title={dialog.title} onClose={() => setDialog(null)}>
          <div className="error selectable">{dialog.text}</div>
          <div className="row" style={{ justifyContent: "flex-end", marginTop: 16 }}>
            <button className="btn primary" autoFocus onClick={() => setDialog(null)}>OK</button>
          </div>
        </Modal>
      )}
    </div>
  );
}

function Modal(props: { title: string; busy?: boolean; onClose: () => void; children: ReactNode }) {
  const { busy, onClose } = props;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !busy) onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [busy, onClose]);
  return (
    <div className="modal-backdrop" onClick={() => !busy && onClose()}>
      <div className="modal add-dialog" role="dialog" aria-modal="true" aria-label={props.title}
        onClick={(e) => e.stopPropagation()}>
        <h3 className="add-dialog-title">{props.title}</h3>
        {props.children}
      </div>
    </div>
  );
}

/** The parent folder for a new repo: defaults to ~/Developer (or home), "Choose…" opens the picker. */
function useParentFolder() {
  const [dir, setDir] = useState("");
  useEffect(() => {
    let live = true;
    void api.defaultRepoDir().then((d) => live && setDir((cur) => cur || d)).catch(() => {});
    return () => { live = false; };
  }, []);
  const choose = async () => {
    try {
      const picked = await api.pickFolder(dir || null, "Choose a folder");
      if (picked) setDir(picked);
    } catch {
      /* no picker: the path can still be typed */
    }
  };
  return { dir, setDir, choose };
}

function FolderField({ label, folder, disabled }: { label: string; folder: ReturnType<typeof useParentFolder>; disabled: boolean }) {
  return (
    <label className="field">
      <span>{label}</span>
      <div className="row">
        <input className="input mono" value={folder.dir} disabled={disabled} spellCheck={false}
          onChange={(e) => folder.setDir(e.target.value)} />
        <button className="btn" type="button" disabled={disabled} onClick={() => void folder.choose()}>Choose…</button>
      </div>
    </label>
  );
}

function CloneDialog({ onClose, onDone }: { onClose: () => void; onDone: (root: string) => Promise<void> }) {
  const [url, setUrl] = useState("");
  const folder = useParentFolder();
  const action = useAction();
  const name = cloneDirName(url);
  const dest = name && folder.dir.trim() ? joinPath(folder.dir.trim(), name) : null;
  const why = !url.trim() ? "Paste the repository's URL first." : !name ? "That URL doesn't name a repository." : !folder.dir.trim() ? "Choose where to clone it." : null;
  const busy = !!action.busy;
  const clone = () =>
    action.run("clone", async () => {
      if (!dest) return;
      const info = await api.repoClone(url.trim(), dest);
      await onDone(info.root);
    });
  return (
    <Modal title="Clone a repository" busy={busy} onClose={onClose}>
      <form className="add-dialog-body" onSubmit={(e) => { e.preventDefault(); if (!why && !busy) void clone(); }}>
        <label className="field">
          <span>Repository URL</span>
          <input className="input mono" autoFocus placeholder="https://github.com/owner/repo.git or git@github.com:owner/repo.git"
            value={url} disabled={busy} spellCheck={false} onChange={(e) => { setUrl(e.target.value); action.setError(null); }} />
        </label>
        <FolderField label="Clone into" folder={folder} disabled={busy} />
        <div className="faint small-text ellipsis" title={dest ?? undefined}>
          {dest ? <>Creates <span className="mono">{dest}</span>, then starts Pons there.</> : "Pons starts in the clone and adds it to your projects."}
        </div>
        <ErrorBox error={action.error} />
        <div className="row add-dialog-actions">
          {why && url.trim() ? <DisabledReason>{why}</DisabledReason> : <span className="grow" />}
          <button className="btn ghost" type="button" disabled={busy} onClick={onClose}>Cancel</button>
          <button className="btn primary" type="submit" disabled={!!why || busy} title={why ?? undefined}>
            {busy && <Spinner />} {busy ? "Cloning…" : "Clone"}
          </button>
        </div>
      </form>
    </Modal>
  );
}

function CreateDialog({ onClose, onDone }: { onClose: () => void; onDone: (root: string) => Promise<void> }) {
  const [name, setName] = useState("");
  const folder = useParentFolder();
  const action = useAction();
  const clean = name.trim();
  const path = clean && folder.dir.trim() ? joinPath(folder.dir.trim(), clean) : null;
  const why = !clean ? "Name the repository first." : /[/\\:]/.test(clean) || clean === "." || clean === ".." ? "A name can't contain / \\ or :" : !folder.dir.trim() ? "Choose where to put it." : null;
  const busy = !!action.busy;
  const create = () =>
    action.run("create", async () => {
      if (!path) return;
      const info = await api.repoCreate(path);
      await onDone(info.root);
    });
  return (
    <Modal title="Create a new repository" busy={busy} onClose={onClose}>
      <form className="add-dialog-body" onSubmit={(e) => { e.preventDefault(); if (!why && !busy) void create(); }}>
        <label className="field">
          <span>Name</span>
          <input className="input" autoFocus placeholder="my-project" value={name} disabled={busy} spellCheck={false}
            onChange={(e) => { setName(e.target.value); action.setError(null); }} />
        </label>
        <FolderField label="In folder" folder={folder} disabled={busy} />
        <div className="faint small-text ellipsis" title={path ?? undefined}>
          {path ? <>Creates <span className="mono">{path}</span> with <span className="mono">git init</span> and starts Pons there.</> : "Makes the folder, runs git init and starts Pons there."}
        </div>
        <ErrorBox error={action.error} />
        <div className="row add-dialog-actions">
          {why && clean ? <DisabledReason>{why}</DisabledReason> : <span className="grow" />}
          <button className="btn ghost" type="button" disabled={busy} onClick={onClose}>Cancel</button>
          <button className="btn primary" type="submit" disabled={!!why || busy} title={why ?? undefined}>
            {busy && <Spinner />} Create
          </button>
        </div>
      </form>
    </Modal>
  );
}
