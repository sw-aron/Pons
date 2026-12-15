import { CODEX_RELEASE_ONE, chatEfforts } from "../chatProviders";
// Settings › Agents (#90): which subscriptions agents may run on, for which
// roles, with which models, defaults and limits. The orchestrator (main
// chat) and coordinators pick a model and effort per job from this; presets
// are optional shortcuts. Saved to ~/.pons/agents.toml, the same file
// `pons agent config` and the pons_agent_config_* MCP tools change.

import { useEffect, useState } from "react";
import {
  api, splitList,
  type AgentOptions, type AgentPreset, type AgentRole, type ApprovalMode, type AgentSettings, type AgentSubscription, type SubscriptionStatus,
} from "../api";
import { ErrorBox, Spinner, confirmDialog, useAction, usePoll } from "../ui";
import { SettingsSection } from "./settingsSections";
import { confirmMode, MODE_DESCRIPTIONS, MODE_LABELS, ModeIcon } from "./ApprovalMode";

const SUB_LABEL: Record<string, string> = { claude: "Claude (claude.ai)", codex: "Codex (ChatGPT)" };
const ROLE_LABEL: Record<AgentRole, string> = { orchestrator: "Orchestrator", coordinator: "Coordinator", worker: "Worker" };

function statusText(st: SubscriptionStatus | undefined): string {
  if (!st) return "";
  if (!st.installed) return "CLI not installed";
  const parts = [
    st.signed_in === true ? `Signed in${st.auth ? ` with ${st.auth}` : ""}` : st.signed_in === false ? "Not signed in" : "Installed",
  ];
  if (st.plan) parts.push(`plan ${st.plan}`);
  parts.push(`${st.running} running`);
  if (st.limited) parts.push("recently hit a usage limit");
  return parts.join(" · ");
}

export function AgentSettingsCard() {
  const options = usePoll(() => api.agentOptions(), [], 0);
  const [draft, setDraft] = useState<AgentSettings | null>(null);
  const [saved, setSaved] = useState<string>("");
  const action = useAction();
  const o: AgentOptions | null = options.data ?? null;

  useEffect(() => {
    if (o && !draft) setDraft(structuredClone(o.settings));
  }, [o, draft]);

  const dirty = !!(o && draft && JSON.stringify(draft) !== JSON.stringify(o.settings) && saved !== JSON.stringify(draft));
  const edit = (fn: (d: AgentSettings) => void) =>
    setDraft((d) => {
      if (!d) return d;
      const next = structuredClone(d);
      fn(next);
      return next;
    });
  const save = () =>
    void action.run("save", async () => {
      if (!draft) return;
      const result = await api.agentConfigSave(draft);
      setDraft(structuredClone(result));
      setSaved(JSON.stringify(result));
      await options.reload();
    });

  return (
    <SettingsSection
      id="agents"
      actions={
        <>
          {dirty && (
            <button className="btn ghost small" disabled={!!action.busy} onClick={() => o && setDraft(structuredClone(o.settings))}>
              Discard
            </button>
          )}
          <button className="btn primary small" disabled={!dirty || !!action.busy} onClick={save}>
            {action.busy === "save" ? "Saving…" : "Save"}
          </button>
        </>
      }
    >
      {options.loading && !draft && <div className="card-body"><Spinner /></div>}
      <ErrorBox error={options.error ?? action.error} />
      {draft && o && (
        <>
          {Object.entries(draft.subscriptions).map(([name, sub]) => (
            <SubscriptionRows
              key={name}
              name={name}
              sub={sub}
              status={o.status.find((s) => s.name === name)}
              efforts={o.efforts}
              roles={o.roles}
              onChange={(fn) => edit((d) => fn(d.subscriptions[name]))}
            />
          ))}
          <OrchestratorRow draft={draft} efforts={o.efforts} edit={edit} />
          <ApprovalModeRow draft={draft} edit={edit} />
          <SandboxRow draft={draft} supported={o.sandbox_supported ?? false} edit={edit} />
          <SoftCapRow draft={draft} running={o.running} edit={edit} />
          <Presets draft={draft} efforts={o.efforts} edit={edit} />
          <div className="card-body small-text faint">
            The main chat and coordinators choose a subscription, model and effort for each agent they start (cheap and
            fast for simple work, the strongest for hard problems); these settings say what's available. Starts that
            don't name a subscription are spread across the allowed ones, avoiding one that just hit a usage limit. Saved
            to <code>{o.global_file}</code>; also <code>pons agent config</code>.
          </div>
        </>
      )}
    </SettingsSection>
  );
}

function SubscriptionRows({ name, sub, status, efforts, roles, onChange }: {
  name: string;
  sub: AgentSubscription;
  status: SubscriptionStatus | undefined;
  efforts: string[];
  roles: AgentRole[];
  onChange: (fn: (s: AgentSubscription) => void) => void;
}) {
  const [models, setModels] = useState(sub.models.join(", "));
  useEffect(() => setModels(sub.models.join(", ")), [sub.models]);
  const label = SUB_LABEL[name] ?? name;
  return (
    <>
      <div className="setting-row">
        <div className="grow">
          <div>{label}</div>
          <div className="small-text faint">{statusText(status)}</div>
        </div>
        <button
          className={`switch ${sub.enabled ? "on" : ""}`}
          role="switch"
          aria-checked={sub.enabled}
          aria-label={`${label} enabled`}
          onClick={() => onChange((s) => { s.enabled = !s.enabled; })}
        />
      </div>
      {sub.enabled && (
        <div className="card-body agent-sub" style={{ display: "grid", gap: 10, paddingTop: 4 }}>
          <div className="field">
            <span>Roles it may serve</span>
            <div className="row" style={{ flexWrap: "wrap" }}>
              {roles.map((role) => {
                const on = sub.roles.includes(role);
                return (
                  <button
                    key={role}
                    className={`chip ${on ? "acc" : ""}`}
                    aria-pressed={on}
                    onClick={() => onChange((s) => { s.roles = on ? s.roles.filter((r) => r !== role) : [...s.roles, role]; })}
                  >
                    {ROLE_LABEL[role]}
                  </button>
                );
              })}
            </div>
          </div>
          <label className="field">
            <span>Models (comma-separated; empty allows any)</span>
            <input
              className="input"
              value={models}
              onChange={(e) => setModels(e.target.value)}
              onBlur={() => onChange((s) => {
                s.models = splitList(models);
                if (s.default_model && s.models.length && !s.models.includes(s.default_model)) s.default_model = null;
              })}
            />
            {status && status.detected_models.length > 0 && (
              <span className="small-text faint">The CLI lists: {status.detected_models.join(", ")}</span>
            )}
          </label>
          <div className="row" style={{ gap: 12, flexWrap: "wrap" }}>
            <label className="field">
              <span>Default model</span>
              <select className="select" value={sub.default_model ?? ""} onChange={(e) => onChange((s) => { s.default_model = e.target.value || null; })}>
                <option value="">CLI default</option>
                {sub.models.map((m) => <option key={m} value={m}>{m}</option>)}
              </select>
            </label>
            <label className="field">
              <span>Default effort</span>
              <EffortSelect value={sub.default_effort} efforts={efforts} onChange={(v) => onChange((s) => { s.default_effort = v; })} />
            </label>
            <label className="field">
              <span>Max at once (0 = no limit)</span>
              <input
                className="input"
                type="number"
                min={0}
                style={{ width: 90 }}
                value={sub.max_concurrent}
                onChange={(e) => onChange((s) => { s.max_concurrent = Math.max(0, Math.floor(Number(e.target.value) || 0)); })}
              />
            </label>
          </div>
        </div>
      )}
    </>
  );
}

function EffortSelect({ value, efforts, onChange }: { value?: string | null; efforts: string[]; onChange: (v: string | null) => void }) {
  return (
    <select className="select" value={value ?? ""} onChange={(e) => onChange(e.target.value || null)}>
      <option value="">CLI default</option>
      {efforts.map((e) => <option key={e} value={e}>{e}</option>)}
    </select>
  );
}

function OrchestratorRow({ draft, efforts, edit }: { draft: AgentSettings; efforts: string[]; edit: (fn: (d: AgentSettings) => void) => void }) {
  const orch = draft.orchestrator;
  const models = draft.subscriptions[orch.subscription]?.models ?? [];
  return (
    <div className="setting-row" style={{ flexWrap: "wrap" }}>
      <div className="grow">
        <div>Orchestrator (main chat)</div>
        <div className="small-text faint">Repo chats can use Claude or Codex; General stays on Claude. A choice in the chat wins.</div>
      </div>
      <div className="small-text faint">{CODEX_RELEASE_ONE}</div>
      <select className="select" aria-label="Orchestrator provider" value={orch.subscription} onChange={(e) => edit((d) => { d.orchestrator.subscription = e.target.value; d.orchestrator.model = null; d.orchestrator.effort = null; })}>
        {["claude", "codex"].map((s) => <option key={s} value={s} disabled={!draft.subscriptions[s]?.enabled || !draft.subscriptions[s]?.roles.includes("orchestrator")}>{s === "codex" ? "codex (Experimental)" : s}</option>)}
      </select>
      <select className="select" aria-label="Orchestrator model" value={orch.model ?? ""} onChange={(e) => edit((d) => { d.orchestrator.model = e.target.value || null; })}>
        <option value="">CLI default</option>
        {models.map((m) => <option key={m} value={m}>{m}</option>)}
      </select>
      <EffortSelect value={orch.effort} efforts={chatEfforts(orch.subscription, efforts)} onChange={(v) => edit((d) => { d.orchestrator.effort = v; })} />
    </div>
  );
}

// The default approval mode (#144) for chats that haven't chosen their own
// in the composer; it also applies to their lane agents.
function ApprovalModeRow({ draft, edit }: { draft: AgentSettings; edit: (fn: (d: AgentSettings) => void) => void }) {
  const mode: ApprovalMode = draft.approval_mode ?? "auto";
  const pick = async (next: ApprovalMode) => {
    if (next === mode || !(await confirmMode(next, next))) return;
    edit((d) => { d.approval_mode = next; });
  };
  return (
    <div className="setting-row" style={{ flexWrap: "wrap" }}>
      <div className="grow">
        <div>Approval mode</div>
        <div className="small-text faint">
          The default for the main chat and its lane agents; a chat can pick its own next to the model. {MODE_DESCRIPTIONS[mode]}{" "}
          Landing protected paths and secrets always asks.
        </div>
      </div>
      <div className="segmented" role="radiogroup" aria-label="Default approval mode">
        {(["ask", "auto", "full"] as ApprovalMode[]).map((m) => (
          <button key={m} type="button" role="radio" aria-checked={mode === m}
            className={`btn small ${mode === m ? "" : "ghost"}`} title={MODE_DESCRIPTIONS[m]} onClick={() => void pick(m)}>
            <ModeIcon mode={m} /> {MODE_LABELS[m]}
          </button>
        ))}
      </div>
    </div>
  );
}

// Agents run in a sandbox: the owner's switch, off by default. Agents can't
// change it: it's in Pons's own settings, and their Pons tools refuse it.
const SANDBOX_ON =
  "Agents' runs that start from now on run in a sandbox. Running agents carry on as they are, and chats switch over when they're idle.\n\n" +
  "For the best protection, quit and reopen Pons afterwards, so that it runs as installed.";

function SandboxRow({ draft, supported, edit }: { draft: AgentSettings; supported: boolean; edit: (fn: (d: AgentSettings) => void) => void }) {
  const on = !!draft.sandbox;
  const toggle = async () => {
    if (!on && !(await confirmDialog(SANDBOX_ON, "Turn on"))) return;
    edit((d) => { d.sandbox = !on; });
  };
  return (
    <>
      <div className="setting-row">
        <div className="grow">
          <div>Run agents in a sandbox</div>
          <div className="small-text faint">
            {supported
              ? "Chats (General too), lane agents, checks and previews that Pons starts on this Mac run in a macOS sandbox. If it can't start, the run doesn't either, and says why. Off unless you turn it on; only you can change it."
              : "Only on macOS: on this computer, agents don't run in a sandbox."}
          </div>
        </div>
        <button
          className={`switch ${on ? "on" : ""}`}
          role="switch"
          aria-checked={on}
          aria-label="Run agents in a sandbox"
          disabled={!supported && !on}
          onClick={() => void toggle()}
        />
      </div>
      {supported && (
        <div className="card-body small-text faint" style={{ display: "grid", gap: 6, paddingTop: 0 }}>
          <div>
            <b>What it protects.</b> An agent can change its own lane (a chat: the lanes it directs) and temporary files. It can't
            change Pons's own files and settings, your main checkouts, other lanes, <code>.git</code> or <code>.jj</code>, the
            Pons app, what starts when you log in, your shell, SSH, git, Claude Code and Codex settings, or installed programs.
            It reaches Pons only through its own Pons tools, which never include yours.
          </div>
          <div>
            <b>What it doesn't.</b> It doesn't hide your secrets or your GitHub sign-in, so agents can still push as you. It
            doesn't cover agents you start yourself, other machines, commands you run for an agent (Run here, <code>!</code>),
            or programs already running outside the sandbox. It protects the places listed, not other files they point to.
            Codex in Ask or Auto keeps its own sandbox instead.
          </div>
          <div>
            Inside, agents can't make git commits (Pons records their edits anyway), use the <code>pons</code> command (they
            use the Pons tools), open apps, or install tools for the whole Mac.
          </div>
        </div>
      )}
    </>
  );
}

function SoftCapRow({ draft, running, edit }: { draft: AgentSettings; running: number; edit: (fn: (d: AgentSettings) => void) => void }) {
  return (
    <div className="setting-row" style={{ flexWrap: "wrap" }}>
      <div className="grow">
        <div>Soft cap on running agents</div>
        <div className="small-text faint">
          Never refuses a start: above the cap, starts warn or wait a little. 0 is off. {running} running now.
        </div>
      </div>
      <input
        className="input"
        type="number"
        min={0}
        aria-label="Soft cap"
        style={{ width: 80 }}
        value={draft.soft_cap}
        onChange={(e) => edit((d) => { d.soft_cap = Math.max(0, Math.floor(Number(e.target.value) || 0)); })}
      />
      <select
        className="select"
        aria-label="Soft cap behaviour"
        disabled={draft.soft_cap === 0}
        value={draft.soft_cap_mode}
        onChange={(e) => edit((d) => { d.soft_cap_mode = e.target.value as "warn" | "slow"; })}
      >
        <option value="warn">Warn</option>
        <option value="slow">Slow down</option>
      </select>
    </div>
  );
}

function Presets({ draft, efforts, edit }: { draft: AgentSettings; efforts: string[]; edit: (fn: (d: AgentSettings) => void) => void }) {
  const [name, setName] = useState("");
  const names = Object.keys(draft.presets);
  const add = () => {
    const n = name.trim();
    if (!n || draft.presets[n]) return;
    edit((d) => { d.presets[n] = { subscription: "claude", model: null, effort: null }; });
    setName("");
  };
  const remove = async (n: string) => {
    if (await confirmDialog(`Remove the preset "${n}"? Save to apply.`, "Remove")) edit((d) => { delete d.presets[n]; });
  };
  const set = (n: string, fn: (p: AgentPreset) => void) => edit((d) => fn(d.presets[n]));
  return (
    <>
      <div className="setting-row">
        <div className="grow">
          <div>Presets</div>
          <div className="small-text faint">Optional names for a subscription, model and effort, e.g. "quick" or "deep".</div>
        </div>
        <input
          className="input"
          placeholder="New preset name"
          style={{ width: 160 }}
          value={name}
          onChange={(e) => setName(e.target.value)}
          onKeyDown={(e) => { if (e.key === "Enter") add(); }}
        />
        <button className="btn ghost small" disabled={!name.trim() || !!draft.presets[name.trim()]} onClick={add}>Add</button>
      </div>
      {names.map((n) => {
        const p = draft.presets[n];
        const models = p.subscription ? draft.subscriptions[p.subscription]?.models ?? [] : [];
        return (
          <div className="setting-row" key={n} style={{ flexWrap: "wrap" }}>
            <div className="grow"><code>{n}</code></div>
            <select className="select" aria-label={`${n} subscription`} value={p.subscription ?? ""}
              onChange={(e) => set(n, (x) => { x.subscription = e.target.value || null; x.model = null; })}>
              <option value="">Any subscription</option>
              {Object.keys(draft.subscriptions).map((s) => <option key={s} value={s}>{s}</option>)}
            </select>
            <select className="select" aria-label={`${n} model`} value={p.model ?? ""} disabled={!p.subscription}
              onChange={(e) => set(n, (x) => { x.model = e.target.value || null; })}>
              <option value="">Default model</option>
              {models.map((m) => <option key={m} value={m}>{m}</option>)}
            </select>
            <EffortSelect value={p.effort} efforts={efforts} onChange={(v) => set(n, (x) => { x.effort = v; })} />
            <button className="btn ghost small" onClick={() => void remove(n)}>Remove</button>
          </div>
        );
      })}
    </>
  );
}
