// The repo's main chat (M8, #66): a Claude Code conversation that works only
// through Pons. Opening it runs `chat_open`, which makes the session if
// there's none (the agent only starts with the first message, #128) and
// returns the last entries; then it follows with
// `chat_log {since, wait_ms}` long-polls; sending, Stop, Reset and taking
// back a queued message (Edit / Unsend, #183) are `chat_send`, `chat_stop`,
// `chat_reset` and `chat_unsend` (also MCP tools). The transcript
// and composer are the shared ChatPanel (lane agents use it too, #67).

import { useMemo, useState } from "react";
import { api, errorText, tokens, type ChatStatus } from "../api";
import type { Go } from "../App";
import { confirmDialog } from "../ui";
import { ChatPanel, COST_NOTE, type ChatSource } from "./ChatPanel";

export function ChatTab({ repo, go }: { repo: string; go: Go }) {
  const [generation, setGeneration] = useState(0);
  const source = useMemo<ChatSource>(() => ({
    log: (opts) => api.chatLog(repo, opts),
    open: (opts) => api.chatOpen(repo, opts),
    send: (text, extras) => api.chatSend(repo, text, extras),
    stop: (clearQueue) => api.chatStop(repo, clearQueue),
    canClearQueue: true,
    run: (command) => api.chatRun(repo, command),
    runStop: (id) => api.chatRunStop(repo, id),
    runOutput: (id) => api.chatRunOutput(repo, id),
    cwd: repo,
    setMode: (mode) => api.chatMode(repo, mode),
    unsend: (id) => api.chatUnsend(repo, id),
  }), [repo]);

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
        return <ChatHeader status={status} onReset={() => void reset()} onStopBackground={() => void stopBackground()} />;
      }}
      empty={
        <div className="chat-empty">
          <h3>Ask the main chat</h3>
          <p className="muted">
            It works on this repo only through Pons: it answers from the code, makes small changes in its own lane
            and lands them, and starts agents for bigger work. Its actions show up here with links to the lanes and
            landings they touch.
          </p>
          <p className="muted">The session is open; the agent starts when you send your first message.</p>
        </div>
      }
    />
  );
}

function ChatHeader({ status, onReset, onStopBackground }: {
  status: ChatStatus | null;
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
          Main chat{parts.length ? ` · ${parts.join(" · ")}` : ""}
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
