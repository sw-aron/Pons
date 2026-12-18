// "Connect your agents": register `pons mcp` with Claude Code, Codex and
// other MCP clients, and how to run agents headless. A skippable step of the
// first-run tour (before "Use Pons from your phone"), and reachable from
// Help any time.
//
// "Add for me" runs the agent's own CLI on a click, shows the exact command
// first and its output after; nothing runs on its own.

import { useEffect, useState } from "react";
import { api, type McpRegisterOutcome, type McpStatus } from "../api";
import { Spinner, useAction, usePoll } from "../ui";

type Tab = "claude" | "codex" | "other" | "headless";

const TABS: { id: Tab; label: string }[] = [
  { id: "claude", label: "Claude Code" },
  { id: "codex", label: "Codex" },
  { id: "other", label: "Cursor & others" },
  { id: "headless", label: "Headless" },
];

const COMMAND = {
  claude: "claude mcp add --scope user pons -- pons mcp",
  codex: "codex mcp add pons -- pons mcp",
};

const CODEX_TOML = `[mcp_servers.pons]
command = "pons"
args = ["mcp"]`;

const JSON_SNIPPET = `{
  "mcpServers": {
    "pons": {
      "command": "pons",
      "args": ["mcp"]
    }
  }
}`;

export function Copyable({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      /* clipboard unavailable: the text is selectable */
    }
  };
  return (
    <div className="copyable">
      <pre className="selectable">{text}</pre>
      <button className="btn ghost small" onClick={() => void copy()}>{copied ? "Copied" : "Copy"}</button>
    </div>
  );
}

function AgentTab({ agent, status, onAdded }: { agent: "claude" | "codex"; status: McpStatus | null; onAdded: () => void }) {
  const action = useAction();
  const [result, setResult] = useState<McpRegisterOutcome | null>(null);
  const s = status?.[agent];
  const name = agent === "claude" ? "Claude Code" : "Codex";
  const add = () =>
    void action.run("add", async () => {
      setResult(await api.mcpRegister(agent));
      onAdded();
    });
  return (
    <div>
      <div className="row small-text" style={{ marginBottom: 10 }}>
        {s?.registered ? (
          <span className="chip acc">✓ Pons is registered with {name}</span>
        ) : s && !s.cli ? (
          <span className="chip">{agent} isn't on your PATH</span>
        ) : s ? (
          <span className="chip">not registered yet</span>
        ) : null}
      </div>
      <p className="muted" style={{ marginTop: 0 }}>
        {agent === "claude"
          ? "Registers Pons for every project (user scope), so Claude Code can open lanes, land and read history with Pons tools."
          : "Adds Pons to ~/.codex/config.toml, so Codex can open lanes, land and read history with Pons tools."}
      </p>
      <Copyable text={COMMAND[agent]} />
      <div className="row" style={{ marginTop: 10 }}>
        <button className="btn primary small" disabled={!!action.busy || (!!s && !s.cli)} onClick={add}
          title={s && !s.cli ? `Install ${name} first: \`${agent}\` isn't on your PATH` : `Runs: ${COMMAND[agent]}`}>
          {action.busy === "add" && <Spinner />} {s?.registered ? "Add again" : "Add for me"}
        </button>
        <span className="faint small-text">Runs the command above and shows its output.</span>
      </div>
      {agent === "codex" && (
        <>
          <div className="faint small-text" style={{ margin: "14px 0 6px" }}>Or add this to ~/.codex/config.toml yourself:</div>
          <Copyable text={CODEX_TOML} />
        </>
      )}
      {action.error && <pre className="log tour-output">{action.error}</pre>}
      {result && (
        <pre className="log tour-output">
          {`$ ${result.command}\n${result.output || "(no output)"}\n${result.ok ? "✓ done" : `✕ exited with ${result.code ?? "a signal"}`}`}
        </pre>
      )}
    </div>
  );
}

function OtherTab() {
  return (
    <div>
      <p className="muted" style={{ marginTop: 0 }}>
        Cursor, Windsurf, Claude Desktop and most other MCP clients take a JSON entry. For Cursor, put it in
        <code> ~/.cursor/mcp.json</code> (every project) or <code>.cursor/mcp.json</code> in a repo.
      </p>
      <Copyable text={JSON_SNIPPET} />
      <p className="faint small-text">
        Set <code>PONS_ACTOR</code> (for example <code>agent:cursor</code>) in the server's <code>env</code> so
        Pons records which agent made each change.
      </p>
    </div>
  );
}

function HeadlessTab() {
  return (
    <div className="headless">
      <p className="muted" style={{ marginTop: 0 }}>
        Agents don't need this app open. Keep <code>ponsd</code> running and drive Pons from scripts, CI or another machine.
      </p>
      <div className="section-title">Run ponsd in the background</div>
      <Copyable text="pons daemon install" />
      <div className="section-title">Start an agent in its own lane</div>
      <Copyable text={`pons agent start fix-login -t "Fix the login redirect loop"\npons agent start docs --agent codex --issue 42\npons agent list\npons agent log fix-login`} />
      <div className="section-title">Headless Claude Code or Codex with the Pons tools</div>
      <Copyable text={`claude -p "Open a Pons lane, fix the flaky test, and land it" --allowedTools "mcp__pons"\ncodex exec --ephemeral "Open a Pons lane, fix the flaky test, and land it"`} />
      <div className="section-title">Test and land without the app</div>
      <Copyable text={`pons test fix-login\npons land fix-login --test\npons queue run`} />
      <div className="section-title">Reach ponsd from your phone or another machine</div>
      <Copyable text={`pons daemon serve-remote --listen 127.0.0.1:7878\npons remote token create --name phone --scope write\npons remote status`} />
      <p className="faint small-text">
        Keep the listener on localhost and put Cloudflare Tunnel (or Tailscale) in front. A write token can run agents, so treat it like shell access.
      </p>
    </div>
  );
}

/**
 * `pons` isn't on the login shell's PATH: one click installs it, the same
 * as Settings › Command line tools › Install (links it from the app and, if
 * needed, adds one line to the shell profile).
 */
function InstallPons({ onDone }: { onDone: (message: string) => void }) {
  const action = useAction();
  const install = () =>
    void action.run("install", async () => {
      const out = await api.cliToolsInstall(false);
      onDone(out.new_terminal ? "Installed pons. Open a new terminal window to use it." : "Installed pons.");
    });
  return (
    <div className="banner small-text" style={{ marginBottom: 12, flexDirection: "column", alignItems: "stretch", gap: 6 }}>
      <div className="row">
        <span className="grow">
          The <code>pons</code> command isn't on your PATH yet. Agents need it to run <code>pons mcp</code>.
        </span>
        <button className="btn primary small" disabled={!!action.busy} onClick={install}>
          {action.busy === "install" && <Spinner />} Install pons
        </button>
      </div>
      {action.error && <div className="selectable">{action.error} (Settings → Command line tools has the details.)</div>}
    </div>
  );
}

export function ConnectAgents(props: { inTour: boolean; onClose: () => void; onBack?: () => void; onNext?: () => void }) {
  const [tab, setTab] = useState<Tab>("claude");
  const status = usePoll(() => api.mcpStatus(), []);
  const [installedNote, setInstalledNote] = useState<string | null>(null);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !document.querySelector(".modal-backdrop")) props.onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });
  return (
    <div className="tour-layer dim" onClick={(e) => e.stopPropagation()}>
      <div className="tour-panel" role="dialog" aria-modal="true" aria-labelledby="connect-title">
        <div className="row" style={{ marginBottom: 4 }}>
          <h3 id="connect-title" className="tour-title grow">Connect your agents</h3>
          {props.inTour && <span className="faint small-text">Optional</span>}
        </div>
        <p className="muted" style={{ margin: "0 0 12px" }}>
          Agents use Pons through its MCP server, <code>pons mcp</code>. Register it once and every session can open lanes,
          land changes and read history.
        </p>
        {status.data && !status.data.pons && (
          <InstallPons onDone={(message) => { setInstalledNote(message); void status.reload(); }} />
        )}
        {installedNote && (
          <div className="banner small-text" style={{ marginBottom: 12 }}>{installedNote}</div>
        )}
        <div className="tabs" role="tablist" style={{ marginBottom: 12 }}>
          {TABS.map((t) => (
            <button key={t.id} role="tab" aria-selected={tab === t.id} className={`tab ${tab === t.id ? "active" : ""}`} onClick={() => setTab(t.id)}>
              {t.label}
              {(t.id === "claude" || t.id === "codex") && status.data?.[t.id].registered ? " ✓" : ""}
            </button>
          ))}
        </div>
        <div className="tour-panel-body">
          {(tab === "claude" || tab === "codex") && (
            <AgentTab key={tab} agent={tab} status={status.data} onAdded={() => void status.reload()} />
          )}
          {tab === "other" && <OtherTab />}
          {tab === "headless" && <HeadlessTab />}
        </div>
        <div className="row" style={{ marginTop: 16 }}>
          {props.inTour && <button className="btn ghost small" onClick={props.onClose}>Skip</button>}
          <span className="grow" />
          {props.onBack && <button className="btn small" onClick={props.onBack}>Back</button>}
          {props.onNext
            ? <button className="btn primary small" autoFocus onClick={props.onNext}>Next: your phone</button>
            : <button className="btn primary small" autoFocus onClick={props.onClose}>Done</button>}
        </div>
      </div>
    </div>
  );
}
