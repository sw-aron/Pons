// Settings › Paired devices (#146): every device token on this Mac (the
// phone, machines from Devices #134, a laptop's `pons`, scripts), with its
// access, when it was paired, when it was last seen (and from where), and
// whether it gets push notifications. Rename, change access and remove
// (revokes the token and forgets its pushes, after a confirmDialog). The same
// list is `pons remote token list` and the phone's Settings › Devices.

import { useState } from "react";
import { api, type PairedDevice, type TokenScope } from "../api";
import { confirmDialog, ErrorBox, Spinner, useAction, usePoll } from "../ui";
import { SettingsSection } from "./settingsSections";

const KIND_LABEL: Record<PairedDevice["kind"], string> = { phone: "Phone", machine: "Machine", other: "Other" };
const SCOPES: { scope: TokenScope; label: string; hint: string }[] = [
  { scope: "read", label: "Read", hint: "sees projects, chats, lanes and notifications" },
  { scope: "write", label: "Write", hint: "also chats, starts agents and lands" },
  { scope: "admin", label: "Admin", hint: "also answers approvals and changes settings" },
];

export function when(unixSecs: number, now = Date.now() / 1000): string {
  const secs = Math.max(0, now - unixSecs);
  if (secs < 90) return "just now";
  if (secs < 3600) return `${Math.round(secs / 60)} min ago`;
  if (secs < 86400) return `${Math.round(secs / 3600)} h ago`;
  if (secs < 86400 * 14) return `${Math.round(secs / 86400)} days ago`;
  return new Date(unixSecs * 1000).toLocaleDateString();
}

export function PairedDevicesCard({ openMachines }: { openMachines?: () => void }) {
  const list = usePoll(() => api.pairedDevices(), [], 15000);
  const action = useAction();
  const devices = list.data ?? [];
  const reload = () => void list.reload();

  return (
    <SettingsSection
      id="paired-devices"
      actions={<button className="btn ghost small" disabled={list.loading} onClick={reload}>Refresh</button>}
    >
      {list.loading && !list.data && <div className="card-body"><Spinner /></div>}
      <ErrorBox error={list.error ?? action.error} />
      {list.data && devices.length === 0 && (
        <div className="card-body small-text faint">
          Nothing is paired yet. Pair a phone above, or make a token with <code>pons remote token create</code>.
        </div>
      )}
      {devices.map((d) => (
        <DeviceRow key={d.id} device={d} onChanged={reload} run={action.run} busy={action.busy} openMachines={openMachines} />
      ))}
      <div className="card-body small-text faint">
        Everything that can talk to this Mac over remote access. Last seen updates at most once a minute. Removing a
        device revokes its token at once and stops its push notifications. <code>pons remote token list</code>,{" "}
        <code>rename</code>, <code>scope</code> and <code>revoke</code> do the same.
      </div>
    </SettingsSection>
  );
}

function DeviceRow({ device: d, onChanged, run, busy, openMachines }: {
  device: PairedDevice;
  onChanged: () => void;
  run: ReturnType<typeof useAction>["run"];
  busy: string | null;
  openMachines?: () => void;
}) {
  const [editing, setEditing] = useState<null | "name" | "access">(null);
  const [name, setName] = useState(d.name);

  const remove = async () => {
    const pushes = d.pushes > 0 ? " and stops its push notifications" : "";
    const ok = await confirmDialog(
      `Remove "${d.name}"? This revokes its token${pushes}; it's signed out on its next request. ${
        d.kind === "machine" ? "This computer stops using it too. To bring it back, go to Shared assets › Machines." : "Pair it again to bring it back."}`,
      "Remove",
    );
    if (ok) void run(`rm:${d.id}`, async () => { await api.pairedDeviceRemove(d.id); onChanged(); });
  };
  const rename = () =>
    void run(`rename:${d.id}`, async () => {
      await api.pairedDeviceRename(d.id, name.trim());
      setEditing(null);
      onChanged();
    });
  const setScope = (scope: TokenScope) => {
    if (scope === d.scope) return setEditing(null);
    void run(`scope:${d.id}`, async () => {
      await api.pairedDeviceScope(d.id, scope);
      setEditing(null);
      onChanged();
    });
  };

  const seen = d.last_seen_at
    ? `Seen ${when(d.last_seen_at)}${d.last_seen_addr ? ` from ${d.last_seen_addr}` : ""}`
    : "Never seen";

  return (
    <div className="setting-row paired-device">
      <div className="grow">
        {editing === "name" ? (
          <form className="row-gap" onSubmit={(e) => { e.preventDefault(); rename(); }}>
            <input className="input" autoFocus value={name} spellCheck={false} onChange={(e) => setName(e.target.value)}
              onKeyDown={(e) => { if (e.key === "Escape") { setName(d.name); setEditing(null); } }} />
            <button className="btn small" type="submit" disabled={!!busy || !name.trim()}>Save</button>
            <button className="btn ghost small" type="button" onClick={() => { setName(d.name); setEditing(null); }}>Cancel</button>
          </form>
        ) : (
          <div>
            <span style={{ fontWeight: 600 }}>{d.name}</span>
            <span className="faint"> · {KIND_LABEL[d.kind]} · {d.scope}</span>
            {d.pushes > 0 && (
              <span className="chip" style={{ marginLeft: 8 }} title={d.push_platforms.join(", ") || undefined}>pushes</span>
            )}
          </div>
        )}
        {editing === "access" && (
          <div className="segmented" style={{ marginTop: 6 }}>
            {SCOPES.map((s) => (
              <button key={s.scope} className={`btn small ${d.scope === s.scope ? "primary" : "ghost"}`} title={s.hint}
                aria-pressed={d.scope === s.scope} disabled={!!busy} onClick={() => setScope(s.scope)}>
                {s.label}
              </button>
            ))}
            <button className="btn ghost small" onClick={() => setEditing(null)}>Cancel</button>
          </div>
        )}
        <div className="small-text faint">
          {seen} · paired {when(d.created_at)} · id {d.id}
          {d.kind === "machine" && " · runs checks for a host (details in Shared assets › Machines)"}
        </div>
      </div>
      {d.kind === "machine" && openMachines && (
        <button className="btn ghost small" onClick={openMachines}>Machines</button>
      )}
      {editing === null && (
        <>
          <button className="btn ghost small" disabled={!!busy} onClick={() => setEditing("name")}>Rename</button>
          {d.kind !== "machine" && (
            <button className="btn ghost small" disabled={!!busy} onClick={() => setEditing("access")}>Change access</button>
          )}
          <button className="btn ghost small" disabled={!!busy} onClick={() => void remove()}>Remove</button>
        </>
      )}
    </div>
  );
}
