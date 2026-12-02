// Auto-update toast. The backend checks every minute and downloads a newer
// version in the background; when it's ready this shows "Pons X is ready" with
// a one-click restart. "Later" hides it behind a small pill and the same
// version isn't toasted again until the next launch. Never modal.
//
// The current project, lane and tab are saved on every navigation
// (`pons.route` in App.tsx), so the relaunched app opens where the person was.

import { useEffect, useState } from "react";
import { api, errorText, onEvent, type UpdateInfo } from "./api";
import "./notify.css";

// Module state so a remount (or StrictMode's double effects) doesn't re-toast
// a dismissed version. Reset only by relaunching.
let dismissedVersion: string | null = null;

export function UpdateToast() {
  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const show = (info: UpdateInfo) => {
      setUpdate(info);
      setOpen(info.version !== dismissedVersion);
    };
    void api.updateStatus().then((s) => s.ready && show(s.ready)).catch(() => {});
    return onEvent<UpdateInfo>("pons://update-ready", show);
  }, []);

  if (!update) return null;

  const restart = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.updateRestart();
    } catch (err) {
      setError(errorText(err));
      setBusy(false);
    }
  };

  if (!open) {
    return (
      <button className="update-pill" title={`Pons ${update.version} is ready. Click to restart.`} onClick={() => setOpen(true)}>
        <span className="dot acc" />
        Update ready
      </button>
    );
  }

  return (
    <div className="toast" role="status">
      <span className="dot acc" />
      <div className="grow">
        <div>Pons {update.version} is ready</div>
        {error ? <div className="small-text faint">{error}</div> : <div className="small-text faint">Restarts in a second and reopens this view.</div>}
      </div>
      <button className="btn primary small" disabled={busy} onClick={() => void restart()}>
        {busy ? "Restarting…" : "Restart"}
      </button>
      <button
        className="btn ghost small"
        disabled={busy}
        onClick={() => {
          dismissedVersion = update.version;
          setOpen(false);
        }}
      >
        Later
      </button>
    </div>
  );
}
