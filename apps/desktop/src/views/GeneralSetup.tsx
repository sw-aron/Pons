// The general chat's setup page (L118): what this computer needs before the
// chat can run. It shows in the chat's place, one thing to do per step; steps
// tick themselves off and the page turns into the chat after the last one.
// A chat that has history keeps showing, with SetupNotice above it.
//
// Nothing runs without a click. It opens no dialog, takes no focus and no
// keys, so a first-run tour over it is never disturbed.

import { useState, type ReactNode } from "react";
import { api, GENERAL_CHAT, terminalApp, TERMINAL_APPS } from "../api";
import { checkSetup, skipTailscale, useGeneralSetup, type SetupState } from "../generalSetup";
import { cliState, type AgentCli, type AgentSetup } from "../generalSetupRules";
import { Copyable } from "../tour/ConnectAgents";
import { tailscaleDownload } from "../tour/network";
import { ErrorBox, Spinner, useAction } from "../ui";
import { TopBar } from "./LaneView";
import "../generalSetup.css";

// The vendors' own installers (code.claude.com/docs/en/setup, github.com/openai/codex).
const AGENTS = {
  claude: { name: "Claude Code", install: "curl -fsSL https://claude.ai/install.sh | bash", signIn: "auth login" },
  codex: { name: "Codex", install: "curl -fsSL https://chatgpt.com/codex/install.sh | sh", signIn: "login" },
};

/** `bar` and `line`: what the General page has in its top bar, and under it. */
export function GeneralSetup({ bar, line }: { bar?: ReactNode; line?: ReactNode }) {
  const setup = useGeneralSetup();
  const a = setup.agents;
  if (!a) return null;
  const claude = cliState(a.claude);
  return (
    <>
      <TopBar title="General">{bar}</TopBar>
      {line}
      <div className="content">
        <div className="general-setup">
          <h2>{a.agents_run ? "Set up General" : "General doesn't run on Windows yet"}</h2>
          <p>
            {a.agents_run
              ? "General is a chat for all your projects. It starts when these steps are done."
              : "Pons can't run agents on Windows yet. You can still connect this computer to your other machines."}
          </p>
          <ol className="setup-steps">
            {a.agents_run && (
              <Step title="Claude Code" mark={1} done={claude === "ready"}>
                {claude === "install" && (
                  <p>
                    {cliState(a.codex) === "ready" ? "You have Codex, but chats need Claude Code. Install it to continue." : "Runs your chats. Install it to continue."}
                  </p>
                )}
                {claude === "sign-in" && <p>Installed. Sign in to continue.</p>}
                <CliAction agent="claude" cli={a.claude} setup={a} primary />
              </Step>
            )}
            {(!setup.done || !a.agents_run) && <TailscaleStep setup={setup} os={a.os} mark={a.agents_run ? 2 : 1} />}
            {a.agents_run && (
              <Step title="Codex" tag="Optional" mark="" done={cliState(a.codex) === "ready"}>
                {cliState(a.codex) === "install" && <p>A second agent, for work in lanes.</p>}
                {cliState(a.codex) === "sign-in" && <p>Installed, but signed out.</p>}
                <CliAction agent="codex" cli={a.codex} setup={a} />
              </Step>
            )}
          </ol>
          <CheckAgain error={setup.error} />
        </div>
      </div>
    </>
  );
}

/** Above a chat with history whose agent went missing. */
export function SetupNotice() {
  const { agents: a } = useGeneralSetup();
  if (!a) return null;
  return (
    <div className="banner setup-notice" role="status">
      <div className="setup-main">
        <div>
          {cliState(a.claude) === "install"
            ? "Claude Code isn't installed on this computer. Install it to keep chatting."
            : "Claude Code is signed out. Sign in to keep chatting."}
        </div>
        <CliAction agent="claude" cli={a.claude} setup={a} primary />
      </div>
    </div>
  );
}

function Step({ title, tag, mark, done, children }: {
  title: string;
  tag?: string;
  mark: ReactNode;
  done: boolean;
  /** What's left to do; hidden once it's done. */
  children?: ReactNode;
}) {
  return (
    <li className="setup-step">
      <span className={`setup-mark ${done ? "done" : ""}`} aria-hidden>{done ? "✓" : mark}</span>
      <div className="setup-main">
        <div className="setup-title">
          {title}
          {done ? <span className="faint small-text">Ready</span> : tag && <span className="faint small-text">{tag}</span>}
        </div>
        {!done && children}
      </div>
    </li>
  );
}

/** Install an agent's CLI or sign in to it: the command, and a button that runs it in the person's terminal. */
function CliAction({ agent, cli, setup, primary }: { agent: keyof typeof AGENTS; cli: AgentCli; setup: AgentSetup; primary?: boolean }) {
  const todo = cliState(cli);
  if (todo === "ready") return null;
  const info = AGENTS[agent];
  const command = todo === "install" ? info.install : `${cli.command} ${info.signIn}`;
  return (
    <TerminalCommand key={command} command={command} setup={setup} primary={primary}
      label={todo === "install" ? `Install ${info.name}` : `Sign in to ${info.name}`} />
  );
}

function TerminalCommand({ command, label, setup, primary }: { command: string; label: string; setup: AgentSetup; primary?: boolean }) {
  const action = useAction();
  const [opened, setOpened] = useState(false);
  const app = TERMINAL_APPS.find((t) => t.id === terminalApp())?.label ?? "Terminal";
  const run = () =>
    void action.run("run", async () => {
      await api.openInTerminal(GENERAL_CHAT, setup.home, command, terminalApp());
      setOpened(true);
    });
  return (
    <>
      <Copyable text={command} />
      <div className="setup-actions">
        {setup.os === "macos" ? (
          <>
            <button className={`btn small ${primary ? "primary" : ""}`} disabled={!!action.busy} onClick={run}>
              {action.busy && <Spinner />} {label}
            </button>
            <span className="faint small-text">{opened ? `Finish in ${app}, then come back.` : `Runs the command in ${app}.`}</span>
          </>
        ) : (
          <span className="faint small-text">Run the command in a terminal.</span>
        )}
      </div>
      <ErrorBox error={action.error} />
    </>
  );
}

function TailscaleStep({ setup, os, mark }: { setup: SetupState; os: string; mark: number }) {
  const { tailscale, skipped } = setup;
  return (
    <Step title="Tailscale" tag={skipped ? "Skipped" : undefined} mark={skipped ? "–" : mark} done={!skipped && tailscale === "ready"}>
      {skipped ? (
        <div className="setup-actions">
          <button className="btn ghost small" onClick={() => skipTailscale(false)}>Set it up</button>
        </div>
      ) : tailscale === null ? (
        <p>Lets this computer see your other machines.</p>
      ) : (
        <TailscaleAction kind={tailscale} os={os} setup={setup.agents!} />
      )}
    </Step>
  );
}

function TailscaleAction({ kind, os, setup }: { kind: SetupState["tailscale"]; os: string; setup: AgentSetup }) {
  const action = useAction();
  const url = tailscaleDownload(os);
  // The next thing to do, once Claude Code is.
  const button = `btn small ${cliState(setup.claude) === "ready" ? "primary" : ""}`;
  const text =
    kind === "missing" ? "Lets this computer see your other machines. Free for personal use."
    : kind === "signed_out" ? "Installed. Sign in with the account your other machines use."
    : "Installed, but not running.";
  return (
    <>
      <p>
        {text}
        {os === "windows" && kind !== "missing" && " Open it from the Start menu."}
      </p>
      {/* The app opens links and Tailscale itself only on a Mac. */}
      {os === "windows" && kind === "missing" && <Copyable text={url} />}
      {os === "linux" && kind !== "missing" && <TerminalCommand command="sudo tailscale up" label="" setup={setup} />}
      <div className="setup-actions">
        {os !== "windows" && kind === "missing" && (
          <button className={button} disabled={!!action.busy} onClick={() => void action.run("get", () => api.openUrl(url))}>Get Tailscale</button>
        )}
        {os === "macos" && kind !== "missing" && (
          <button className={button} disabled={!!action.busy} onClick={() => void action.run("open", () => api.tailscaleOpen())}>
            {action.busy && <Spinner />} Open Tailscale
          </button>
        )}
        <button className="btn ghost small" onClick={() => skipTailscale(true)}>Skip for now</button>
      </div>
      <ErrorBox error={action.error} />
    </>
  );
}

function CheckAgain({ error }: { error: string | null }) {
  const action = useAction();
  const [checked, setChecked] = useState(false);
  const check = () =>
    void action.run("check", async () => {
      await checkSetup(true);
      setChecked(true);
    });
  return (
    <div className="setup-foot">
      <button className="btn small" disabled={!!action.busy} onClick={check}>
        {action.busy && <Spinner />} Check again
      </button>
      <span className="faint small-text">
        {error ? `Couldn't check: ${error}` : checked && !action.busy ? "Checked just now." : "Steps tick off by themselves."}
      </span>
    </div>
  );
}
