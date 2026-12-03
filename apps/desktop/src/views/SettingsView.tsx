// Settings: agents (AgentSettings.tsx), git accounts (GitAccounts.tsx), the cloud host (CloudHost.tsx),
// which notifications to show, remote access (RemoteAccess.tsx), auto-update status, and the bundled
// command line tools (cliTools.tsx).
// Notification switches are Pons's global settings (~/.pons/notify.toml), the
// same ones `pons notify` and the MCP tools change.

import { useState } from "react";
import { api, inTauri, type NotifyKind, type NotifyKindSetting } from "../api";
import { ErrorBox, Spinner, useAction, usePoll } from "../ui";
import { TopBar } from "./LaneView";
import { CliToolsCard } from "../cliTools";
import { AgentSettingsCard } from "./AgentSettings";
import { GitAccountsCard } from "./GitAccounts";
import { CloudHostCard } from "./CloudHost";
import { RemoteAccessCard } from "./RemoteAccess";
import { PairPhoneCard } from "../pairPhone";
import "../notify.css";

const LABEL: Record<NotifyKind, string> = {
  agent_finished: "Agent finished",
  checks_failed: "Checks failed",
  lane_ready: "Lane ready to land",
  approval_needed: "Approval needed",
  landed: "Landed",
  queue_failed: "Queue failed",
  task_status: "Task status changed",
  chat_reply: "Chat replied",
  chat_approval: "Chat asks to allow something",
};

export function SettingsView() {
  return (
    <>
      <TopBar title="Settings" />
      <div className="content">
        <div className="page">
          <AgentSettingsCard />
          <GitAccountsCard />
          <CloudHostCard />
          <NotificationSettings />
          <RemoteAccessCard />
          <PairPhoneCard />
          <UpdateSettings />
          <CliToolsCard />
        </div>
      </div>
    </>
  );
}

function NotificationSettings() {
  const list = usePoll(() => api.notifyList(), [], 0);
  const [rows, setRows] = useState<NotifyKindSetting[] | null>(null);
  const action = useAction();
  const shown = rows ?? list.data;

  const toggle = (row: NotifyKindSetting) =>
    void action.run(row.kind, async () => setRows(await api.notifySet(row.kind, !row.enabled)));

  return (
    <div className="card">
      <div className="card-head">
        <span>Notifications</span>
        <span className="spacer" />
        <button className="btn ghost small" disabled={!!action.busy} onClick={() => void action.run("test", () => api.notifyTest())}>
          Send a test
        </button>
      </div>
      {list.loading && !shown && <div className="card-body"><Spinner /></div>}
      <ErrorBox error={list.error ?? action.error} />
      {(shown ?? []).map((row) => (
        <div className="setting-row" key={row.kind}>
          <div className="grow">
            <div>{LABEL[row.kind] ?? row.kind}</div>
            <div className="small-text faint">{row.description}</div>
          </div>
          <button
            className={`switch ${row.enabled ? "on" : ""}`}
            role="switch"
            aria-checked={row.enabled}
            aria-label={LABEL[row.kind] ?? row.kind}
            disabled={action.busy === row.kind}
            onClick={() => toggle(row)}
          />
        </div>
      ))}
      <div className="card-body small-text faint">
        While the app is open, Pons looks at your projects every few seconds and tells you when something needs you.
        Clicking a notification opens its lane. Nothing is announced for what you just did here. The same switches
        apply to <code>pons notify</code> and to ponsd's <code>/v1/events</code> for remote clients.
        {!inTauri && " (Browser preview: no system notifications are shown.)"}
      </div>
    </div>
  );
}

function UpdateSettings() {
  const status = usePoll(() => api.updateStatus(), [], 0);
  const action = useAction();
  const s = status.data;
  return (
    <div className="card">
      <div className="card-head">
        <span>Updates</span>
        <span className="spacer" />
        {s?.ready ? (
          <button className="btn primary small" disabled={!!action.busy} onClick={() => void action.run("restart", () => api.updateRestart())}>
            Restart to update to {s.ready.version}
          </button>
        ) : (
          <button
            className="btn ghost small"
            disabled={!!action.busy || (s ? !s.enabled && inTauri : true)}
            onClick={() => void action.run("check", async () => { await api.updateCheck(); await status.reload(); })}
          >
            {action.busy === "check" ? "Checking…" : "Check now"}
          </button>
        )}
      </div>
      <div className="card-body small-text">
        {s && (
          <>
            <div>Pons {s.current_version}</div>
            <div className="faint">
              {s.enabled
                ? "Checks for updates every minute and downloads them in the background; you choose when to restart."
                : `Automatic updates are off: ${s.reason ?? "unknown reason"}.`}
            </div>
            {s.last_error && <div className="faint">Last check failed: {s.last_error}</div>}
          </>
        )}
        <ErrorBox error={status.error ?? action.error} />
      </div>
    </div>
  );
}
