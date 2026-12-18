// The composer's model and effort picker (#104), like T3 Code's: a rail of
// subscriptions (from Settings › Agents, #90) and favourites, a searchable
// model list with ⌘1–⌘4, and a Reasoning column with the efforts. The
// choice applies to the chat's next turns (sent with the next message).

import { useEffect, useMemo, useRef, useState } from "react";
import { api, type AgentOptions } from "../api";
import { CODEX_SWITCH, chatModels, chatEfforts, codexPickerHint } from "../chatProviders";
import { confirmDialog } from "../ui";
import { useRepoMachine } from "../machines";

export interface ModelChoice {
  subscription?: string;
  /** null: the chat's current model (or the settings' default). */
  model: string | null;
  /** null: unchanged; "": the default. */
  effort: string | null;
}

export const EFFORT_LABELS: Record<string, string> = {
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "Extra High",
  max: "Max",
};

const SUB_LABELS: Record<string, string> = { claude: "Claude", codex: "GPT · Codex" };

/** A readable model name: `claude-opus-5-5` → "Opus 5.5", `sonnet` → "Sonnet". */
export function modelLabel(model: string | null | undefined): string {
  if (!model) return "Default model";
  const m = model.replace(/\[1m\]$/i, "");
  const full = m.match(/^claude-(opus|sonnet|haiku|fable)-(\d+)(?:-(\d+))?/i);
  const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
  let label: string;
  if (full) label = `${cap(full[1])} ${full[2]}${full[3] ? `.${full[3]}` : ""}`;
  else if (/^(opus|sonnet|haiku|fable)$/i.test(m)) label = cap(m.toLowerCase());
  else if (/^gpt-/i.test(m)) {
    const [, ver, ...rest] = m.split("-");
    label = `GPT-${ver}${rest.length ? ` ${rest.map(cap).join(" ")}` : ""}`;
  } else label = m;
  return /\[1m\]$/i.test(model) ? `${label} 1M` : label;
}

/** Which subscription a model belongs to. */
export function subscriptionOf(model: string | null | undefined): string {
  return model && /^(gpt|o\d|codex)/i.test(model) ? "codex" : "claude";
}

/** A small provider mark (generic shapes, one colour). */
export function ProviderMark({ sub, size = 13 }: { sub: string; size?: number }) {
  if (sub === "codex") {
    return (
      <svg width={size} height={size} viewBox="0 0 16 16" aria-hidden="true" className="provider-mark">
        <path d="M8 1.5 13.6 4.75v6.5L8 14.5 2.4 11.25v-6.5Z" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinejoin="round" />
        <path d="M5.6 6.6 7.4 8l-1.8 1.4M8.6 9.6h2" fill="none" stroke="currentColor" strokeWidth="1.3" strokeLinecap="round" strokeLinejoin="round" />
      </svg>
    );
  }
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" aria-hidden="true" className="provider-mark">
      {[0, 45, 90, 135].map((a) => (
        <rect key={a} x="7.2" y="1.5" width="1.6" height="13" rx="0.8" fill="currentColor" transform={`rotate(${a} 8 8)`} />
      ))}
    </svg>
  );
}

function StarIcon({ filled }: { filled: boolean }) {
  return (
    <svg width="12" height="12" viewBox="0 0 16 16" aria-hidden="true">
      <path d="M8 1.8l1.9 3.9 4.3.6-3.1 3 .7 4.3L8 11.6l-3.8 2 .7-4.3-3.1-3 4.3-.6Z"
        fill={filled ? "currentColor" : "none"} stroke="currentColor" strokeWidth="1.3" strokeLinejoin="round" />
    </svg>
  );
}

// Favourites are a per-viewer convenience.
const FAV_KEY = "pons.chat.favoriteModels";
function readFavorites(): string[] {
  try {
    const v = JSON.parse(localStorage.getItem(FAV_KEY) ?? "[]");
    return Array.isArray(v) ? v.filter((x) => typeof x === "string") : [];
  } catch { return []; }
}
function writeFavorites(list: string[]) {
  try { localStorage.setItem(FAV_KEY, JSON.stringify(list)); } catch { /* not remembered */ }
}

// Agent options run CLI detection; share initial detection and refresh on picker open.
const optionsPromises = new Map<string, Promise<AgentOptions>>();
function loadAgentOptions(machine: string, repo: string, refresh: boolean): Promise<AgentOptions> {
  const key = `${machine}\0${repo}`;
  let promise = optionsPromises.get(key);
  if (!promise || refresh) {
    promise = api.agentOptions(repo).catch((e) => {
      if (optionsPromises.get(key) === promise) optionsPromises.delete(key);
      throw e;
    });
    optionsPromises.set(key, promise);
  }
  return promise;
}

/** The options of the computer `repo` is on. */
export function useAgentOptions(repo: string, refresh = false): AgentOptions | null {
  const [opts, setOpts] = useState<AgentOptions | null>(null);
  const on = useRepoMachine(repo);
  const machine = on?.id ?? "";
  const up = on?.up ?? true;
  useEffect(() => {
    let live = true;
    if (up) loadAgentOptions(machine, repo, refresh).then((o) => { if (live) setOpts(o); }, () => {});
    return () => { live = false; };
  }, [machine, up, repo, refresh]);
  return opts;
}

interface SubInfo {
  name: string;
  label: string;
  models: string[];
  /** Why it can't be picked here. */
  disabled: string | null;
}

function subscriptions(opts: AgentOptions | null, current: string | null, codex: boolean): SubInfo[] {
  const names = ["claude", "codex"];
  return names.map((name) => {
    const sub = opts?.settings.subscriptions[name];
    const st = opts?.status.find((s) => s.name === name);
    const models = chatModels(sub?.models, st?.detected_models, sub?.default_model);
    if (!sub?.models.length && name === "claude" && current && subscriptionOf(current) === "claude" && !models.includes(current)) models.unshift(current);
    if (name === "claude" && !models.length) models.push("opus", "sonnet", "haiku");
    let disabled: string | null = null;
    if (name === "codex" && !codex) disabled = codexPickerHint(false);
    else if (sub && !sub.enabled) disabled = `${SUB_LABELS[name]} is turned off in Settings › Agents.`;
    else if (codex && sub && !sub.roles.includes("orchestrator")) disabled = "Enable the orchestrator role in Settings › Agents.";
    else if (st && !st.installed) disabled = `${SUB_LABELS[name]} is not installed.`;
    else if (name === "codex" && st?.signed_in === false) disabled = "Sign in with ChatGPT using codex login, then reopen this picker.";
    return { name, label: SUB_LABELS[name] ?? name, models, disabled };
  });
}

export function ModelPicker(props: {
  /** The chat's project: its computer says which models there are. */
  repo: string;
  codex?: boolean;
  subscription?: string;
  /** The model and effort in effect (what the button shows). */
  model: string | null;
  effort: string | null;
  onChange: (choice: { subscription?: string; model?: string; effort?: string }) => void;
  disabled?: boolean;
}) {
  const { model, effort, onChange, disabled } = props;
  const [open, setOpen] = useState(false);
  const opts = useAgentOptions(props.repo, open);
  const wrap = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (wrap.current && !wrap.current.contains(e.target as Node)) setOpen(false);
    };
    window.addEventListener("mousedown", onDown, true);
    return () => window.removeEventListener("mousedown", onDown, true);
  }, [open]);

  const effortLabel = effort ? EFFORT_LABELS[effort] ?? effort : "Default";
  return (
    <div className="model-picker-wrap" ref={wrap}>
      <button type="button" className="composer-tool model-button" disabled={disabled}
        title="Model and reasoning effort for the next turns" aria-haspopup="dialog" aria-expanded={open}
        onClick={() => setOpen(!open)}>
        <ProviderMark sub={props.subscription ?? subscriptionOf(model)} />
        <span className="ellipsis">{modelLabel(model)} · {effortLabel}</span>
        <span className="caret" aria-hidden="true">▾</span>
      </button>
      {open && (
        <PickerPopover opts={opts} model={model} effort={effort} codex={!!props.codex} subscription={props.subscription}
          onPick={(c) => onChange(c)} onClose={() => setOpen(false)} />
      )}
    </div>
  );
}

function PickerPopover(props: {
  opts: AgentOptions | null;
  codex: boolean;
  subscription?: string;
  model: string | null;
  effort: string | null;
  onPick: (choice: { subscription?: string; model?: string; effort?: string }) => void;
  onClose: () => void;
}) {
  const { opts, model, effort, onPick, onClose } = props;
  const subs = useMemo(() => subscriptions(opts, model, props.codex), [opts, model, props.codex]);
  const [rail, setRail] = useState<string>(() => props.subscription ?? subscriptionOf(model));
  const [query, setQuery] = useState("");
  const [favorites, setFavorites] = useState<string[]>(readFavorites);
  const search = useRef<HTMLInputElement>(null);
  useEffect(() => { search.current?.focus(); }, []);

  const toggleFavorite = (m: string) => {
    const next = favorites.includes(m) ? favorites.filter((x) => x !== m) : [...favorites, m];
    setFavorites(next);
    writeFavorites(next);
  };

  const rows = useMemo(() => {
    const q = query.trim().toLowerCase();
    const all = subs.flatMap((s) => s.models.map((m) => ({ model: m, sub: s })));
    const base = rail === "favorites"
      ? all.filter((r) => favorites.includes(r.model))
      : q ? all : all.filter((r) => r.sub.name === rail);
    return q ? base.filter((r) => r.model.toLowerCase().includes(q) || modelLabel(r.model).toLowerCase().includes(q)) : base;
  }, [subs, rail, query, favorites]);

  const pick = async (m: string, sub: SubInfo) => {
    if (sub.disabled) return;
    const switching = sub.name !== (props.subscription ?? subscriptionOf(model));
    if (switching && sub.name === "codex" && !(await confirmDialog(CODEX_SWITCH, "Use GPT · Codex"))) return;
    onPick({ model: m, ...(props.codex ? { subscription: sub.name } : {}), ...(switching ? { effort: "" } : {}) });
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      onClose();
      return;
    }
    if ((e.metaKey || e.ctrlKey) && /^[1-4]$/.test(e.key)) {
      const r = rows[Number(e.key) - 1];
      if (r) {
        e.preventDefault();
        pick(r.model, r.sub);
      }
    }
  };

  const efforts = chatEfforts(props.subscription ?? subscriptionOf(model), opts?.efforts);
  const codexSub = subs.find((s) => s.name === "codex");
  const currentSub = subs.find((s) => s.name === (props.subscription ?? subscriptionOf(model)));
  return (
    <div className="model-popover" role="dialog" aria-label="Model and reasoning" onKeyDown={onKeyDown}>
      <div className="model-rail">
        <button type="button" className={`rail-btn ${rail === "favorites" ? "active" : ""}`} title="Favourites"
          onClick={() => setRail("favorites")}><StarIcon filled={rail === "favorites"} />Favourites</button>
        {subs.map((s) => (
          <button key={s.name} type="button" className={`rail-btn ${rail === s.name ? "active" : ""} ${s.disabled ? "off" : ""}`}
            title={s.disabled ? `${s.label}: ${s.disabled}` : s.label} onClick={() => setRail(s.name)}>
            <ProviderMark sub={s.name} size={15} />{s.name === "codex" ? "GPT" : s.label}
          </button>
        ))}
      </div>
      <div className="model-main">
        <input ref={search} className="model-search" placeholder="Search models" value={query}
          onChange={(e) => setQuery(e.target.value)} />
        <div className="model-list">
          {rail === "codex" && <div className="faint small-text model-empty">{codexPickerHint(props.codex, codexSub?.disabled, !!opts && !codexSub?.models.length)}</div>}
          {rows.length === 0 && !(rail === "codex" && opts && !query) && (
            <div className="faint small-text model-empty">
              {rail === "favorites" && !query ? "Star a model to keep it here." : opts ? "No models match." : "Loading models…"}
            </div>
          )}
          {rows.map((r, i) => (
            <div key={`${r.sub.name}:${r.model}`}
              className={`model-row ${r.model === model ? "selected" : ""} ${r.sub.disabled ? "off" : ""}`}
              title={r.sub.disabled ?? r.model} role="option" aria-selected={r.model === model} aria-disabled={!!r.sub.disabled}
              onClick={() => pick(r.model, r.sub)}>
              <ProviderMark sub={r.sub.name} />
              <span className="grow ellipsis">{modelLabel(r.model)}</span>
              <button type="button" className={`star ${favorites.includes(r.model) ? "on" : ""}`}
                title={favorites.includes(r.model) ? "Remove from favourites" : "Add to favourites"}
                onClick={(e) => { e.stopPropagation(); toggleFavorite(r.model); }}>
                <StarIcon filled={favorites.includes(r.model)} />
              </button>
              {i < 4 && <kbd className="faint">⌘{i + 1}</kbd>}
            </div>
          ))}
        </div>
      </div>
      <div className="model-efforts">
        <div className="faint small-text model-col-head">Reasoning</div>
        {["", ...efforts].map((e) => (
          <button key={e || "default"} type="button" disabled={!!currentSub?.disabled}
            className={`effort-row ${(effort ?? "") === e ? "selected" : ""}`}
            title={e ? `--effort ${e}` : "The default from Settings › Agents"}
            onClick={() => onPick({ effort: e })}>
            {e ? EFFORT_LABELS[e] ?? e : "Default"}
          </button>
        ))}
      </div>
    </div>
  );
}
