// The repo's main chat (M8, #66): a Claude Code conversation that works only
// through Pons. Opening it runs `chat_open`, which makes the session if
// there's none (the agent only starts with the first message, #128) and
// returns the last entries; then it follows with
// `chat_log {since, wait_ms}` long-polls; sending, Stop, Reset and taking
// back a queued message (Edit / Unsend, #183) are `chat_send`, `chat_stop`,
// `chat_reset` and `chat_unsend` (also MCP tools). The transcript
// and composer are the shared ChatPanel (lane agents use it too, #67).
// The general chat (L112) is the same panel with `repo` = GENERAL_CHAT.

import { useMemo, useState } from "react";
import { api, errorText, GENERAL_CHAT, tokens, type ChatStatus } from "../api";
import type { Go } from "../App";
import { repoPath } from "../machineRoute";
import { confirmDialog, usePoll } from "../ui";
import type { GeneralWatch } from "../api";
import { TopBar } from "./LaneView";
import { rememberGeneralChat, useGeneralSetup, useSetupHold } from "../generalSetup";
import { GeneralSetup, SetupNotice } from "./GeneralSetup";
import { ChatPanel, COST_NOTE, type ChatSource } from "./ChatPanel";

/** The general chat's page (L112): no tabs, no lanes or landing of its own.
 * The setup page (L118) is in its place until this computer can run it. */
export function GeneralChat({ go }: { go: Go }) {
  // Its workspace (for Open in Terminal) comes from the daemon.
  const status = usePoll(() => api.chatStatus(GENERAL_CHAT).then(rememberGeneralChat), [], 5000);
  const [error, setError] = useState<string | null>(null);
  const { view } = useGeneralSetup();
  const hold = useSetupHold();
  const stop = async (w: GeneralWatch) => {
    if (!(await confirmDialog(
      `Stop watching ${w.repos.map((r) => r.name).join(", ")}? The general chat stops getting their events.`,
      "Stop watching",
    ))) return;
    try {
      await api.generalUnwatch({ id: w.id });
      setError(null);
      await status.reload();
    } catch (err) { setError(errorText(err)); }
  };
  if (view === "setup") return <GeneralSetup />;
  return (
    <>
      <TopBar title="General" tip={status.data?.repo ?? "A chat not tied to a project"}>
        {(status.data?.watches ?? []).map((w) => (
          <span key={w.id} className="chip" title={error ?? `Watch ${w.id}, by ${w.by}: ${w.instructions}`}>
            Watching: {w.repos.map((r) => r.name).join(", ")}
            {" "}
            <button className="btn ghost small" onClick={() => void stop(w)}>Stop</button>
          </span>
        ))}
      </TopBar>
      <div className="content general-content">
        {view === "notice" && <SetupNotice />}
        <div className="general-chat">
          {!hold && <ChatTab repo={GENERAL_CHAT} go={go} cwd={status.data?.repo ?? null} />}
        </div>
      </div>
    </>
  );
}

export function ChatTab({ repo, go, cwd = repoPath(repo) }: { repo: string; go: Go; cwd?: string | null }) {
  const general = repo === GENERAL_CHAT;
  const [generation, setGeneration] = useState(0);
  const remember = <T extends { status: ChatStatus }>(reply: T): T => {
    if (general) rememberGeneralChat(reply.status);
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
          onReset={() => void reset()} onStopBackground={() => void stopBackground()} />;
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

function ChatHeader({ status, label, onReset, onStopBackground }: {
  status: ChatStatus | null;
  label: string;
  onReset: () => void;
  onStopBackground: () => void;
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
