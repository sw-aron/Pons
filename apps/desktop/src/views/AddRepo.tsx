// Add a project: register an existing Pons repo, or start Pons in any git
// repo or folder.

import { useState } from "react";
import { api, errorText } from "../api";
import { ErrorBox, Spinner, useAction } from "../ui";
import { TopBar } from "./LaneView";

export function AddRepo({ onAdded }: { onAdded: (root: string) => void | Promise<void> }) {
  const [path, setPath] = useState("");
  const [needsInit, setNeedsInit] = useState(false);
  const action = useAction();

  const add = () =>
    action.run("add", async () => {
      setNeedsInit(false);
      try {
        const entry = await api.repoAdd(path.trim());
        await onAdded(entry.path);
      } catch (err) {
        if (errorText(err).includes("not inside a Pons repo")) {
          setNeedsInit(true);
          return;
        }
        throw err;
      }
    });
  const init = () =>
    action.run("init", async () => {
      const info = (await api.repoInit(path.trim())) as { root: string };
      setNeedsInit(false);
      await onAdded(info.root);
    });

  return (
    <>
      <TopBar title="Add a project" />
      <div className="content">
        <div className="page" style={{ maxWidth: 600, paddingTop: 48 }}>
          <h1 className="intent">Add a project</h1>
          <p className="muted">
            Point Pons at a folder. If it's already a Pons repo it's added to the list; if not, you can start Pons there.
            It keeps working with git, GitHub and your other tools.
          </p>
          <div className="row" style={{ marginTop: 16 }}>
            <input
              className="input mono"
              autoFocus
              placeholder="~/code/my-project"
              value={path}
              onChange={(e) => { setPath(e.target.value); setNeedsInit(false); }}
              onKeyDown={(e) => { if (e.key === "Enter") void add(); }}
            />
            <button className="btn primary" disabled={!path.trim() || !!action.busy} onClick={() => void add()}
              title={path.trim() ? undefined : "Type the repo's folder first"}>
              {action.busy === "add" && <Spinner />} Add
            </button>
          </div>
          {needsInit && (
            <div className="banner acc" style={{ marginTop: 14, alignItems: "center" }}>
              <div className="grow">
                <b>That folder isn't a Pons repo yet.</b>
                <div className="muted small-text">Starting Pons runs <span className="mono">git init</span> if needed and leaves your files as they are.</div>
              </div>
              <button className="btn primary" disabled={!!action.busy} onClick={() => void init()}>
                {action.busy === "init" && <Spinner />} Start Pons here
              </button>
            </div>
          )}
          <div style={{ marginTop: 12 }}><ErrorBox error={action.error} /></div>
          <p className="faint small-text" style={{ marginTop: 24 }}>
            Tip: <span className="mono">pons init</span> in a terminal adds the repo here automatically.
          </p>
        </div>
      </div>
    </>
  );
}
