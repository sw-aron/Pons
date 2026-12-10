// Settings: a sticky table of contents beside the sections (settingsSections.tsx), then
// agents (AgentSettings.tsx), git accounts (GitAccounts.tsx), the GitHub App (GithubApp.tsx), the cloud host (CloudHost.tsx),
// which notifications to show, remote access (RemoteAccess.tsx), pairing a phone and the paired devices
// (PairedDevices.tsx), auto-update status, and the bundled
// command line tools (cliTools.tsx).
// Notification switches are Pons's global settings (~/.pons/notify.toml), the
// same ones `pons notify` and the MCP tools change.

import { useEffect, useRef, useState } from "react";
import { api, inTauri, setTerminalApp, terminalApp, TERMINAL_APPS, type NotifyKind, type NotifyKindSetting, type TerminalApp } from "../api";
import { ErrorBox, Spinner, useAction, usePoll } from "../ui";
import { TopBar } from "./LaneView";
import { CliToolsCard } from "../cliTools";
import { AgentSettingsCard } from "./AgentSettings";
import { GitAccountsCard } from "./GitAccounts";
import { GithubAppCard } from "./GithubApp";
import { CloudHostCard } from "./CloudHost";
import { RemoteAccessCard } from "./RemoteAccess";
import { PairPhoneCard } from "../pairPhone";
import { PairedDevicesCard } from "./PairedDevices";
import { SETTINGS_SECTIONS, SettingsSection, sectionElementId, type SettingsSectionId } from "./settingsSections";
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
  trunk_red: "Trunk is red after a merge",
  lanes_overlap: "Lanes change the same lines",
  disk_space: "Disk space is low",
};

/**
 * `section` scrolls to that section; `at` changes each time the sidebar menu
 * picks one, so picking the same section again scrolls back to it.
 */
export function SettingsView({ section, at, openMachines }: { section?: SettingsSectionId; at?: number; openMachines?: () => void }) {
  const scroller = useRef<HTMLDivElement>(null);
  const [current, setCurrent] = useState<SettingsSectionId>(section ?? SETTINGS_SECTIONS[0].id);

  // A jump owns the highlight until its scroll settles, so a section near the
  // end (whose title can't reach the top) still shows as the one picked.
  const jumpedAt = useRef(0);
  const jump = (id: SettingsSectionId, smooth: boolean) => {
    setCurrent(id);
    jumpedAt.current = Date.now();
    document.getElementById(sectionElementId(id))?.scrollIntoView({ behavior: smooth ? "smooth" : "auto", block: "start" });
  };

  // Opened on a section: the cards above it load after the first render and
  // push it down, so keep it in place while they do, until the user scrolls.
  useEffect(() => {
    if (!section) return;
    jump(section, false);
    const box = scroller.current?.firstElementChild;
    if (!box || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => jump(section, false));
    observer.observe(box);
    const stop = () => observer.disconnect();
    const timer = window.setTimeout(stop, 3000);
    const el = scroller.current!;
    el.addEventListener("wheel", stop, { once: true, passive: true });
    el.addEventListener("touchstart", stop, { once: true, passive: true });
    el.addEventListener("keydown", stop, { once: true });
    el.addEventListener("mousedown", stop, { once: true });
    return () => {
      stop();
      window.clearTimeout(timer);
      el.removeEventListener("wheel", stop);
      el.removeEventListener("touchstart", stop);
      el.removeEventListener("keydown", stop);
      el.removeEventListener("mousedown", stop);
    };
  }, [section, at]); // eslint-disable-line react-hooks/exhaustive-deps

  // The current section is the last one whose title has scrolled to the top
  // of the page (or the last section once the page is scrolled to the end).
  useEffect(() => {
    const el = scroller.current;
    if (!el) return;
    const onScroll = () => {
      if (Date.now() - jumpedAt.current < 900) return;
      const top = el.getBoundingClientRect().top + 48;
      let found: SettingsSectionId = SETTINGS_SECTIONS[0].id;
      if (el.scrollTop + el.clientHeight >= el.scrollHeight - 4) {
        found = SETTINGS_SECTIONS[SETTINGS_SECTIONS.length - 1].id;
      } else {
        for (const s of SETTINGS_SECTIONS) {
          const node = document.getElementById(sectionElementId(s.id));
          if (node && node.getBoundingClientRect().top <= top) found = s.id;
        }
      }
      setCurrent(found);
    };
    el.addEventListener("scroll", onScroll, { passive: true });
    return () => el.removeEventListener("scroll", onScroll);
  }, []);

  return (
    <>
      <TopBar title="Settings" />
      <div className="content" ref={scroller}>
        <div className="settings-layout">
          <nav className="settings-toc" aria-label="Settings sections">
            {SETTINGS_SECTIONS.map((s) => (
              <button
                key={s.id}
                className={`settings-toc-item ${current === s.id ? "active" : ""}`}
                aria-current={current === s.id ? "location" : undefined}
                onClick={() => jump(s.id, true)}
              >
                {s.title}
              </button>
            ))}
          </nav>
          <div className="settings-sections">
            <GeneralSettings />
            <AgentSettingsCard />
            <GitAccountsCard />
            <GithubAppCard />
            <CloudHostCard />
            <MachinesLink open={openMachines} />
            <NotificationSettings />
            <RemoteAccessCard />
            <PairPhoneCard />
            <PairedDevicesCard openMachines={openMachines} />
            <UpdateSettings />
            <CliToolsCard />
          </div>
        </div>
      </div>
    </>
  );
}

/** Machines live in Shared assets (#134); Settings links there. */
function MachinesLink({ open }: { open?: () => void }) {
  const devices = usePoll(() => api.devices(), [], 0);
  const list = devices.data?.devices ?? [];
  const online = list.filter((d) => d.online).length;
  return (
    <SettingsSection id="machines" actions={open && <button className="btn ghost small" onClick={open}>Open Machines</button>}>
      <div className="card-body small-text">
        {devices.data
          ? list.length
            ? `${list.length} machine${list.length === 1 ? "" : "s"}, ${online} online. `
            : "No machines yet. "
          : ""}
        <span className="faint">
          Your other computers (over SSH or paired on your tailnet) run checks for the repos you route to them. Add,
          rename and remove them, and choose where checks run, in Shared assets › Machines.
        </span>
      </div>
    </SettingsSection>
  );
}

/** This Mac's preferences (kept on this device): the terminal app for a chat's Open in Terminal (#147). */
function GeneralSettings() {
  const [app, setApp] = useState<TerminalApp>(terminalApp);
  return (
    <SettingsSection id="general">
      <div className="setting-row">
        <div className="grow">
          <div>Terminal app</div>
          <div className="small-text faint">
            Open in Terminal on a chat's command opens this app in the chat's folder (the repo, or the lane) and runs the command there.
          </div>
        </div>
        <select className="select" style={{ width: 140 }} value={app}
          onChange={(e) => { const next = e.target.value as TerminalApp; setApp(next); setTerminalApp(next); }}>
          {TERMINAL_APPS.map((a) => <option key={a.id} value={a.id}>{a.label}</option>)}
        </select>
      </div>
    </SettingsSection>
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
    <SettingsSection
      id="notifications"
      actions={
        <button className="btn ghost small" disabled={!!action.busy} onClick={() => void action.run("test", () => api.notifyTest())}>
          Send a test
        </button>
      }
    >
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
    </SettingsSection>
  );
}

function UpdateSettings() {
  const status = usePoll(() => api.updateStatus(), [], 0);
  const action = useAction();
  const s = status.data;
  return (
    <SettingsSection
      id="updates"
      actions={s?.ready ? (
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
    >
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
    </SettingsSection>
  );
}
