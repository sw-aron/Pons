// The repo's main chat (M8, #66): a Claude Code conversation that works only
// through Pons. Opening it runs `chat_open`, which makes the session if
// there's none (the agent only starts with the first message, #128) and
// returns the last entries; then it follows with
// `chat_log {since, wait_ms}` long-polls; sending, Stop, Reset and taking
// back a queued message (Edit / Unsend, #183) are `chat_send`, `chat_stop`,
// `chat_reset` and `chat_unsend` (also MCP tools). The transcript
// and composer are the shared ChatPanel (lane agents use it too, #67).
// The general chat (L112) is the same panel with `repo` = GENERAL_CHAT, or
// another computer's when it lives there (L117).

import { useMemo, useState, type ReactNode } from "react";
import { api, errorText, GENERAL_CHAT, machineUp, tokens, watchedName, type ChatStatus, type Machine } from "../api";
import type { Go } from "../App";
import { dontGoBack, goBack, stayOnThis, useGeneral } from "../generalHome";
import type { General } from "../generalHomeRules";
import { isGeneral, repoPath } from "../machineRoute";
import { MachineChip, useRepoEvents, useRepoMachine } from "../machines";
import { confirmDialog, usePoll } from "../ui";
import type { GeneralWatch } from "../api";
import { TopBar } from "./LaneView";
import { rememberGeneralChat, useGeneralSetup, useSetupHold } from "../generalSetup";
import { GeneralSetup, SetupNotice } from "./GeneralSetup";
import { ChatPanel, COST_NOTE, type ChatSource } from "./ChatPanel";
import { ProjectConnections } from "./McpConnections";

/** The general chat's page (L112): no tabs, no lanes or landing of its own.
 * It's the one General, on whichever of the owner's computers it lives (L117),
 * or `chat`: a certain computer's. */
export function GeneralChat({ go, chat }: { go: Go; chat?: string }) {
  const general = useGeneral();
  // Not guessed before the computers are listed: it could be the wrong chat.
  if (!general) return <TopBar title="General" />;
  const repo = chat ?? general.repo;
  return <GeneralPage key={repo} repo={repo} general={general} go={go} />;
}

function GeneralPage({ repo, general, go }: { repo: string; general: General<Machine>; go: Go }) {
  const here = repo === GENERAL_CHAT;
  // The one that General opens, not another computer's own.
  const one = repo === general.repo;
  const machine = useRepoMachine(repo);
  // Its workspace (for Open in Terminal) comes from the daemon.
  const status = usePoll(() => api.chatStatus(repo).then((s) => (here ? rememberGeneralChat(s) : s)), [repo], 5000);
  useRepoEvents(repo, () => void status.reload(), status.data?.repo);
  // This computer's own, from before General lived elsewhere or while that was away.
  const own = usePoll(() => (here ? Promise.resolve(null) : api.chatStatus(GENERAL_CHAT)), [], 0).data;
  const [error, setError] = useState<string | null>(null);
  const { view } = useGeneralSetup();
  const hold = useSetupHold();
  const stop = async (w: GeneralWatch) => {
    if (!(await confirmDialog(
      `Stop watching ${w.repos.map((r) => r.name).join(", ")}? The general chat stops getting their events.`,
      "Stop watching",
    ))) return;
    try {
      await api.generalUnwatch(repo, { id: w.id });
      setError(null);
      await status.reload();
    } catch (err) { setError(errorText(err)); }
  };
  const bar = (
    <>
      <MachineChip machine={machine} what="General" />
      {one ? (
        machine && own && (own.turns > 0 || own.queued > 0) && (
          <button type="button" className="link-btn faint small-text" title={`The chat this computer had of its own. General is on ${machine.name}.`}
            onClick={() => go({ kind: "general", chat: GENERAL_CHAT })}>This computer's General</button>
        )
      ) : (
        <>
          {here && <span className="chip">This computer's</span>}
          <button type="button" className="link-btn small-text" onClick={() => go({ kind: "general" })}>Back to General</button>
        </>
      )}
    </>
  );
  const line = one ? <ForNowLine general={general} /> : null;
  // This computer needs nothing to show a chat that runs on another.
  if (here && view === "setup") return <GeneralSetup bar={bar} line={line} />;
  return (
    <>
      <TopBar title="General" tip={status.data?.repo ?? "A chat not tied to a project"}>
        {(status.data?.watches ?? []).map((w) => (
          <span key={w.id} className="chip" title={error ?? `Watch ${w.id}, by ${w.by}: ${w.instructions}`}>
            Watching: {w.repos.map(watchedName).join(", ")}
            {" "}
            <button className="btn ghost small" onClick={() => void stop(w)}>Stop</button>
          </span>
        ))}
        {bar}
      </TopBar>
      {line}
      <div className="content general-content">
        {here && view === "notice" && <SetupNotice />}
        <div className="general-chat">
          {!(here && hold) && (
            <ChatTab repo={repo} go={go} cwd={status.data?.repo ?? null}
              whileAway={one && machine && (
                <button type="button" className="btn small general-for-now" onClick={() => stayOnThis(machine.id)}>
                  Use this computer's General for now
                </button>
              )} />
          )}
        </div>
      </div>
    </>
  );
}

/** While it's this computer's General for now, and how to go back. */
function ForNowLine({ general: { home, forNow } }: { general: General<Machine> }) {
  if (!home || !forNow) return null;
  const up = machineUp(home);
  return (
    <div className="machine-away bar faint small-text" role="status">
      <span className="grow">
        {up ? `${home.name} is back. This is this computer's General.`
          : `This is this computer's General while ${home.name} is offline.${forNow.back ? " It goes back by itself." : ""}`}
      </span>
      {up ? <button type="button" className="btn small" onClick={() => goBack("now")}>Go back</button>
        : forNow.back ? <button type="button" className="btn ghost small" onClick={dontGoBack}>Stay here</button>
          : <button type="button" className="btn ghost small" onClick={() => goBack("once it's up")}>Go back when it's online</button>}
    </div>
  );
}

export function ChatTab({ repo, go, cwd = repoPath(repo), whileAway }: { repo: string; go: Go; cwd?: string | null; whileAway?: ReactNode }) {
  const general = isGeneral(repo);
  const [generation, setGeneration] = useState(0);
  const remember = <T extends { status: ChatStatus }>(reply: T): T => {
    if (repo === GENERAL_CHAT) rememberGeneralChat(reply.status);
    return reply;
  };
  const source = useMemo<ChatSource>(() => ({
    log: (opts) => api.chatLog(repo, opts).then(remember),
    open: (opts) => api.chatOpen(repo, opts).then(remember),
    send: (text, extras) => api.chatSend(repo, text, extras).then(remember),
    stop: (clearQueue) => api.chatStop(repo, clearQueue),
    canClearQueue: true,
    run: (command) => api.chatRun(repo, command),
    runStop: (id) => api.chatRunStop(repo, id),
    runOutput: (id) => api.chatRunOutput(repo, id),
    cwd,
    setMode: (mode) => api.chatMode(repo, mode),
    unsend: (id) => api.chatUnsend(repo, id),
    attachment: (message, index) => api.chatAttachment(repo, message, index),
    secrets: {
      fill: (input) => api.chatSecretFill(repo, input),
      decline: (id) => api.chatSecretDecline(repo, id),
      remove: (id) => api.chatSecretDelete(repo, id),
    },
  }), [repo, cwd]);

  return (
    <ChatPanel
      repo={repo}
      go={go}
      source={source}
      reloadKey={`${repo}\n${generation}`}
      draftKey={repo}
      noun="the chat"
      kind="main"
      historyHint="`pons chat log` has the rest."
      whileAway={whileAway}
      header={({ status, setError, clear }) => {
        const reset = async () => {
          if (!(await confirmDialog(
            "Start a new chat session? The chat forgets this conversation (the transcript is archived, not deleted). Queued messages go to the new session.",
            "Start new session",
          ))) return;
          setError(null);
          try {
            await api.chatReset(repo);
            clear();
            setGeneration((g) => g + 1);
          } catch (err) { setError(errorText(err)); }
        };
        const stopBackground = async () => {
          if (!(await confirmDialog(
            "Stop the chat's background tasks? This closes its Claude Code process (a running turn stops too); the next message picks up the same conversation.",
            "Stop background tasks",
          ))) return;
          setError(null);
          try {
            await api.chatStop(repo, false, true);
          } catch (err) { setError(errorText(err)); }
        };
        return <ChatHeader status={status} label={general ? "General chat" : "Main chat"}
          onReset={() => void reset()} onStopBackground={() => void stopBackground()}
          connections={<ProjectConnections repo={repo} general={general}
            open={() => go({ kind: "assets", section: "mcp-connections", at: Date.now() })} />} />;
      }}
      empty={general ? (
        <div className="chat-empty">
          <h3>Ask the general chat</h3>
          <p className="muted">
            For things that aren't tied to one project: general questions, looking across your projects, or starting
            lanes and agents in a named repo. It works in its own folder, ~/.pons/general, and never edits a
            project's main checkout.
          </p>
          <p className="muted">The session is open; the agent starts when you send your first message.</p>
        </div>
      ) : (
        <div className="chat-empty">
          <h3>Ask the main chat</h3>
          <p className="muted">
            It works on this repo only through Pons: it answers from the code, makes small changes in its own lane
            and lands them, and starts agents for bigger work. Its actions show up here with links to the lanes and
            landings they touch.
          </p>
          <p className="muted">The session is open; the agent starts when you send your first message.</p>
        </div>
      )}
    />
  );
}

function ChatHeader({ status, label, onReset, onStopBackground, connections }: {
  status: ChatStatus | null;
  label: string;
  onReset: () => void;
  onStopBackground: () => void;
  /** The MCP connections its chats and agents get (read-only, L127). */
  connections?: ReactNode;
}) {
  const background = status?.background_tasks ?? [];
  const parts: string[] = [];
  if (status?.model) parts.push(status.model);
  if (status?.turns) parts.push(`${status.turns} turn${status.turns === 1 ? "" : "s"}`);
  if (status?.context_tokens && status.context_limit)
    parts.push(`${tokens(status.context_tokens)} / ${tokens(status.context_limit)} context`);
  else if (status?.total_tokens) parts.push(`${tokens(status.total_tokens)} tokens`);
  return (
    <div className="chat-header">
      <div className="chat-column row">
        <span className="grow faint small-text ellipsis" title={status?.session_id ? `Session ${status.session_id}` : undefined}>
          {label}{parts.length ? ` · ${parts.join(" · ")}` : ""}
          {status && status.cost_usd > 0 && <span title={COST_NOTE}> · ${status.cost_usd.toFixed(2)} est.</span>}
        </span>
        {connections}
        <button className="btn ghost small" disabled={!status || status.running}
          title={status?.running ? "Wait for the turn to finish, or stop it, first" : "Start a new session; this one is archived"}
          onClick={onReset}>
          New session
        </button>
      </div>
      {background.length > 0 && (
        <div className="chat-column row">
          <span className="grow faint small-text ellipsis"
            title="Background tasks the chat started. They stop when the chat has been idle for 15 minutes or its process closes.">
            {background.length === 1 ? "Background task" : `${background.length} background tasks`}:{" "}
            {background.map((t) => t.description.trim() || t.id).join(" · ")}
          </span>
          <button className="btn ghost small" onClick={onStopBackground}>Stop</button>
        </div>
      )}
    </div>
  );
}
