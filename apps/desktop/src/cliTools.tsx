// "Command line tools": the `pons` CLI and `ponsd` daemon bundled inside
// Pons.app. A card in Settings, and a step after the first-run tour (or on
// launch, once per version, when `pons` is missing or older). Install links
// pons into the app from a writable directory on the login shell's PATH
// (/usr/local/bin, /opt/homebrew/bin), else ~/.local/bin plus one line in the
// shell profile, all in one click, so app updates update the CLI; the
// service runs the bundled ponsd. A person's own `pons`
// (say ~/.cargo/bin/pons) is shown, never replaced without asking.

import { useEffect, useState } from "react";
import { api, errorText, type CliLinkOutcome, type CliToolsStatus } from "./api";
import { Copyable } from "./tour/ConnectAgents";
import { confirmDialog, ErrorBox, Spinner, useAction, usePoll } from "./ui";
import { SettingsSection } from "./views/settingsSections";

/** Whether the launch offer / tour step has something to offer. */
export function cliNeedsAttention(s: CliToolsStatus | null): boolean {
  if (!s || !s.cli.bundled) return false;
  const a = s.cli.advice;
  if (a === "install" || a === "update" || a === "foreign_older" || s.cli.shadow) return true;
  return !s.daemon.installed || s.daemon.outdated;
}

function useCliTools() {
  const status = usePoll(() => api.cliToolsStatus(), [], 0);
  const action = useAction();
  const [log, setLog] = useState<string | null>(null);
  const s = status.data;

  const installCli = () =>
    void action.run("cli", async () => {
      let replace = false;
      if (s?.cli.link?.existing === "foreign") {
        const ok = await confirmDialog(
          `${s.cli.link.path} is a link to a pons that isn't from this app. Replace the link so it points at Pons.app? The file it points to is left alone.`,
          "Replace link",
        );
        if (!ok) return;
        replace = true;
      }
      const out: CliLinkOutcome = await api.cliToolsInstall(replace);
      setLog(out.message);
      await status.reload();
    });

  const installDaemon = () =>
    void action.run("daemon", async () => {
      if (s?.daemon.installed && s.daemon.binary_owner === "foreign") {
        const ok = await confirmDialog(
          `The ponsd service runs ${s.daemon.binary}. Switch it to the ponsd inside Pons.app, which updates with the app?`,
          "Use the app's ponsd",
        );
        if (!ok) return;
      }
      setLog((await api.daemonServiceInstall()).message);
      await status.reload();
    });

  const uninstallCli = () =>
    void action.run("uninstall", async () => {
      const where = s?.cli.profile_line ? ` and the PATH line in ${tildePath(s.cli.profile_line)}` : "";
      const ok = await confirmDialog(`Remove the pons command (the link into Pons.app)${where}?`, "Uninstall");
      if (!ok) return;
      setLog((await api.cliToolsUninstall()).message);
      await status.reload();
    });

  const restartDaemon = () =>
    void action.run("restart", async () => {
      setLog((await api.daemonServiceRestart()).message);
      await status.reload();
    });

  return { status, action, log, s, installCli, uninstallCli, installDaemon, restartDaemon };
}

function CliRows({ t }: { t: ReturnType<typeof useCliTools> }) {
  const { s, action } = t;
  if (!s) return null;
  const { bundled, installed, link, advice } = s.cli;
  const d = s.daemon;
  const busy = !!action.busy;
  const ours = installed?.owner === "this_app";

  const cliLabel = advice === "install" ? "Install" : advice === "update" || advice === "relink" ? "Update link" : "Reinstall";
  const daemonLabel = !d.installed ? "Install service" : d.binary_owner === "this_app" ? "Reinstall" : "Use the app's ponsd";

  return (
    <>
      <div className="setting-row">
        <div className="grow">
          <div>Bundled with the app</div>
          <div className="small-text faint selectable">
            {bundled
              ? <>pons and ponsd {bundled.version ?? "?"} · <code>{bundled.dir}</code>{!bundled.in_app_bundle && " (development build)"}</>
              : "This build doesn't include them (a development build without sidecars: `npm run app:dev`)."}
          </div>
          {bundled?.outside_applications && (
            <div className="small-text acc-text" style={{ marginTop: 4 }}>
              Pons is running from outside Applications. Move Pons.app to your Applications folder first: the installed
              pons command points into the app and would break when it moves.
            </div>
          )}
        </div>
      </div>

      <div className="setting-row">
        <div className="grow">
          <div>
            <code>pons</code> on your PATH{" "}
            {ours ? <span className="chip acc">✓ from this app</span>
              : installed?.owner === "foreign" ? <span className="chip">your own</span>
              : installed ? <span className="chip">another copy of Pons</span>
              : <span className="chip">not installed</span>}
          </div>
          <div className="small-text faint selectable">
            {installed ? (
              <>
                <code>{installed.path}</code>
                {installed.target !== installed.path && <> → <code>{installed.target}</code></>}
                {" · "}{installed.version ?? "version unknown"}
                {advice === "foreign_older" && ` (older than the app's ${bundled?.version ?? ""})`}
              </>
            ) : link ? (
              <>Install links <code>{link.path}</code> into the app, so updates to the app update the CLI.</>
            ) : bundled ? (
              "None of /usr/local/bin, /opt/homebrew/bin or ~/.local/bin is writable."
            ) : null}
            {installed?.owner === "foreign" && link && (
              <div>
                Install adds <code>{link.path}</code> and leaves your <code>{installed.path}</code> alone; whichever comes
                first on your PATH is the one <code>pons</code> runs.
              </div>
            )}
            {link?.path_hint && <div>{link.path_hint}</div>}
          </div>
          {s.cli.shadow && <ShadowWarning shadow={s.cli.shadow} />}
        </div>
        {ours && (
          <button className="btn ghost small" disabled={busy} onClick={t.uninstallCli}>
            {action.busy === "uninstall" && <Spinner />} Uninstall
          </button>
        )}
        {bundled && link && (
          <button className={`btn small ${advice === "install" || advice === "update" ? "primary" : ""}`} disabled={busy} onClick={t.installCli}>
            {action.busy === "cli" && <Spinner />} {cliLabel}
          </button>
        )}
      </div>

      <div className="setting-row">
        <div className="grow">
          <div>
            <code>ponsd</code> background service{" "}
            {!d.installed ? <span className="chip">not installed</span>
              : !d.running ? <span className="chip">not running</span>
              : d.outdated ? <span className="chip">running an older version</span>
              : <span className="chip acc">✓ running</span>}
          </div>
          <div className="small-text faint selectable">
            {d.installed ? (
              <>
                {d.binary ? <code>{d.binary}</code> : "binary unknown"}
                {d.running && ` · ${d.version ?? "?"}`}
                {d.binary_owner === "foreign" && " (not the app's ponsd)"}
              </>
            ) : (
              "Keeps repos open and watched so pons, agents and the app answer fast. Runs as a launchd agent (dev.pons.ponsd)."
            )}
          </div>
        </div>
        {d.installed && (
          <button className="btn ghost small" disabled={busy} onClick={t.restartDaemon}>
            {action.busy === "restart" && <Spinner />} Restart service
          </button>
        )}
        {bundled && (
          <button className={`btn small ${!d.installed || d.outdated ? "primary" : ""}`} disabled={busy} onClick={t.installDaemon}>
            {action.busy === "daemon" && <Spinner />} {daemonLabel}
          </button>
        )}
      </div>
      {t.log && <pre className="log tour-output selectable">{t.log}</pre>}
    </>
  );
}

type Shadow = NonNullable<CliToolsStatus["cli"]["shadow"]>;

/** Another `pons` comes first on PATH, so typing `pons` doesn't run this app's. */
function ShadowWarning({ shadow }: { shadow: Shadow }) {
  return (
    <div className="banner small-text" style={{ marginTop: 6, flexDirection: "column", gap: 6 }}>
      <div>
        <code>{shadow.path}</code>{shadow.version ? ` (${shadow.version})` : ""} comes first on your PATH, so{" "}
        <code>pons</code> runs it instead of <code>{shadow.ours}</code> from this app. Remove it with:
      </div>
      {shadow.fix.map((cmd) => <Copyable key={cmd} text={cmd} />)}
      {shadow.fix.length > 1 && <div className="faint">Either one works; then open a new terminal.</div>}
    </div>
  );
}

/** `/Users/me/.cargo/bin/ponsd` → `~/.cargo/bin/ponsd`. */
export function tildePath(path: string): string {
  return path.replace(/^\/(Users|home)\/[^/]+\//, "~/");
}

const BANNER_KEY = "pons.daemonBannerDismissed";

function loadDismissed(): string | null {
  try {
    return localStorage.getItem(BANNER_KEY);
  } catch {
    return null;
  }
}

/**
 * Shown when ponsd isn't the app's own, current one: another binary (say
 * ~/.cargo/bin/ponsd) or another version. One click points the service at
 * the bundled ponsd (`pons daemon install --ponsd <bundled>`); a stale copy
 * of our own ponsd is restarted by the backend without asking, and only shows
 * here if that restart failed. Dismissing hides it until the daemon changes.
 */
export function DaemonBanner() {
  const status = usePoll(() => api.cliToolsStatus(), [], 3 * 60_000);
  const [dismissed, setDismissed] = useState<string | null>(loadDismissed);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const s = status.data;
  if (!s?.cli.bundled || !s.daemon.running) return null;
  const d = s.daemon;
  const failedRestart = d.match === "stale" && !!d.auto_restart_error;
  if (d.match !== "different" && !failedRestart) return null;
  const key = `${d.version ?? "?"}|${d.effective_binary ?? "?"}`;
  if (dismissed === key) return null;

  const from = d.effective_binary ? tildePath(d.effective_binary) : "an unknown binary";
  const fix = async () => {
    setBusy(true);
    setError(null);
    try {
      if (failedRestart) await api.daemonServiceRestart();
      else await api.daemonServiceInstall();
      await status.reload();
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
    }
  };
  const dismiss = () => {
    setDismissed(key);
    try {
      localStorage.setItem(BANNER_KEY, key);
    } catch {
      /* storage unavailable: dismissed for this session only */
    }
  };

  return (
    <div className="toast daemon-toast" role="status">
      <span className="dot acc" />
      <div className="grow">
        <div className="selectable">
          Pons's background service is v{d.version ?? "?"} (from <code>{from}</code>); this app is v{s.app_version}
        </div>
        <div className="small-text faint">
          {error ??
            (failedRestart
              ? `Restarting it after the update failed: ${d.auto_restart_error}`
              : "Older or different daemons can't answer everything the app asks, like the chat.")}
        </div>
      </div>
      <button className="btn primary small" disabled={busy} onClick={() => void fix()}>
        {busy && <Spinner />} {failedRestart ? "Restart service" : "Use the bundled service"}
      </button>
      <button className="btn ghost small" disabled={busy} onClick={dismiss}>Dismiss</button>
    </div>
  );
}

/** The Settings card. */
export function CliToolsCard() {
  const t = useCliTools();
  return (
    <SettingsSection id="cli-tools">
      {t.status.loading && !t.s && <div className="card-body"><Spinner /></div>}
      <CliRows t={t} />
      <ErrorBox error={t.status.error ?? t.action.error} />
      <div className="card-body small-text faint">
        Agents use Pons through <code>pons</code> (and <code>pons mcp</code>). The app ships both binaries and links them in
        place, with no password prompt; nothing is copied, so they update with the app.
      </div>
    </SettingsSection>
  );
}

/** The step after the first-run tour, or the launch offer. */
export function CliToolsStep(props: { inTour: boolean; onNext: () => void; onBack?: () => void }) {
  const t = useCliTools();
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !document.querySelector(".modal-backdrop")) props.onNext();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });
  return (
    <div className="tour-layer dim" onClick={(e) => e.stopPropagation()}>
      <div className="tour-panel" role="dialog" aria-modal="true" aria-labelledby="cli-title">
        <div className="row" style={{ marginBottom: 4 }}>
          <h3 id="cli-title" className="tour-title grow">Install the command line tools</h3>
          {props.inTour && <span className="faint small-text">Optional</span>}
        </div>
        <p className="muted" style={{ margin: "0 0 12px" }}>
          The app includes <code>pons</code>, which you and your agents run in a terminal, and <code>ponsd</code>, which
          keeps your repos ready in the background. Install links them into the app, so they update when the app does.
          You can do this later in Settings.
        </p>
        <div className="tour-panel-body">
          {t.status.loading && !t.s && <Spinner />}
          <CliRows t={t} />
          <ErrorBox error={t.status.error ?? t.action.error} />
        </div>
        <div className="row" style={{ marginTop: 16 }}>
          <button className="btn ghost small" onClick={props.onNext}>{props.inTour ? "Skip" : "Not now"}</button>
          <span className="grow" />
          {props.onBack && <button className="btn small" onClick={props.onBack}>Back</button>}
          <button className="btn primary small" autoFocus onClick={props.onNext}>{props.inTour ? "Next: connect agents" : "Done"}</button>
        </div>
      </div>
    </div>
  );
}
