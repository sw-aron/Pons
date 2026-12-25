import { boundRequest } from "../threadAnswers";
// The cards for what a chat or one of its agents asks the person: to allow
// something (#68), or a question (#157). In the chat that asked, and in the
// General chat for every project (L119). Wherever it's clicked, the answer is
// the same request to the project that asked.

import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { api, errorText, type ApprovalStatus, type ChatApproval, type ChatEntry } from "../api";
import { askQuestions, emptyPick, questionAnswers, togglePick, typeOther, type QuestionPick } from "../questions";
import { msLeft } from "../hostClock";
import { confirmDialog, ErrorBox, Spinner } from "../ui";
import { justMoved, moved, reloadWaiting } from "../waiting";
import { approvalDetail, literal, matchesApproval, timeLeft } from "../waitingRules";
import "../approvals.css";

export type RequestEntry = Extract<ChatEntry, { kind: "approval_request" }>;
export type AnswerEntry = Extract<ChatEntry, { kind: "approval_answer" }>;

export interface CardProps {
  threadId?: string;
  /** The project whose chat or agent asked: where the answer goes. */
  repo: string;
  entry: RequestEntry;
  answer?: AnswerEntry;
  /** The approval while it waits (when it was asked, when it expires). */
  pending?: ChatApproval;
  /** Told when an answer went through, or why it didn't. */
  onAnswered?: (error: string | null) => void;
}

/** A pending approval as the transcript entry its card is drawn from. */
export function requestEntry(a: ChatApproval): RequestEntry {
  return {
    kind: "approval_request", seq: a.id, ts: a.created_at, turn: a.turn ?? undefined, id: a.id, category: a.category,
    tool: a.tool, input: a.input, summary: a.summary, requester: a.requester, lane: a.lane,
  };
}

/** Draws it again now and then, while something counts down. */
export function useCountdown() {
  const [, tick] = useState(0);
  useEffect(() => {
    const id = setInterval(() => tick((n) => n + 1), 5000);
    return () => clearInterval(id);
  }, []);
}

function TimeLeft({ repo, at }: { repo: string; at: number }) {
  useCountdown();
  const left = msLeft(repo, at);
  const text = timeLeft(left);
  return text && <span className="approval-left" title={`Expires at ${clockIn(left)}, as denied`}>{text}</span>;
}

/** "2:05 PM", when that long has passed. By this computer's clock, wherever it expires. */
export function clockIn(ms: number) {
  return new Date(Date.now() + ms).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" });
}

/** Text an agent wrote, shown as it is and set apart from the card's own words. */
export function Said({ children }: { children: string }) {
  return <bdi className="said">{literal(children)}</bdi>;
}

function Detail({ entry: e }: { entry: RequestEntry }) {
  const blocks = useMemo(() => approvalDetail(e), [e.input]); // eslint-disable-line react-hooks/exhaustive-deps
  return blocks.map((b, i) => (
    <div key={i}>
      <div className="faint small-text">{b.label}</div>
      <pre className="approval-detail selectable" tabIndex={0} aria-label={b.label}>
        {b.lines.map((l, j) => (
          <bdi key={j} className={l.sign === "+" ? "add" : l.sign === "-" ? "del" : undefined}>{l.sign && `${l.sign} `}{literal(l.text)}{"\n"}</bdi>
        ))}
      </pre>
    </div>
  ));
}

const OUTCOME: Record<ApprovalStatus, string> = {
  pending: "Waiting",
  allowed: "Allowed",
  denied: "Denied",
  expired: "Expired (denied)",
  cancelled: "Cancelled",
};

// A permission request from the chat or one of its agents. The buttons are
// the person's answer; the chat itself can't answer its own requests.
export function ApprovalCard({ repo, entry: e, answer, pending, onAnswered, threadId }: CardProps) {
  const sending = useRef(false);
  useCountdown();
  const scoped = threadId !== undefined;
  const binding = scoped ? boundRequest(threadId, pending) : undefined;
  const active = (!scoped || !!binding) && matchesApproval(e, pending) && msLeft(repo, pending!.expires_at) > 0;
  const canAllow = active && (!scoped || binding?.can_allow === true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [mine, setMine] = useState<AnswerEntry | null>(null);
  const done = answer ?? mine;
  useLayoutEffect(moved, [done, active]);
  const reply = async (allow: boolean, always = false) => {
    if (!active || done || sending.current || justMoved() || (allow && !canAllow)) return;
    sending.current = true;
    setBusy(true);
    setError(null);
    try {
      const a = scoped ? await api.threadAnswer(threadId, pending!, allow)
        : await api.chatAnswer(repo, e.id, allow, always, pending?.created_at);
      setMine({ kind: "approval_answer", id: e.id, status: a.status, always: a.always, by: a.answered_by, message: a.message, seq: e.seq, ts: Date.now() } as AnswerEntry);
      onAnswered?.(null);
    } catch (err) {
      setError(errorText(err));
      onAnswered?.(errorText(err));
    } finally {
      sending.current = false;
      setBusy(false);
      if (!scoped) void reloadWaiting(repo);
    }
  };
  return (
    <div className={`chat-approval ${done ? "answered" : ""}`}>
      <div className="chat-event-head small-text">
        <span>{done ? OUTCOME[done.status] ?? done.status : active ? "Approval needed" : "No longer waiting"}</span>
        <span className="faint">#{e.id} · {e.category === "tool" ? <bdi>{literal(e.tool)}</bdi> : e.category.replace(/_/g, " ")}</span>
        {!done && pending && <TimeLeft repo={repo} at={pending.expires_at} />}
      </div>
      <div className="selectable">
        {e.requester !== "agent" ? "The chat" : e.lane ? <>Agent in <Said>{e.lane}</Said></> : "Agent"} wants to <Said>{e.summary}</Said>
      </div>
      {!done && <Detail entry={e} />}
      {done ? (
        <div className="faint small-text">
          {done.always ? "Always allowed for this " + (e.requester === "agent" ? "lane" : "chat") : null}
          {done.always && done.by ? " · " : null}
          {done.by ? `by ${done.by.replace(/^human:/, "")}` : null}
          {done.message ? ` · ${done.message}` : null}
        </div>
      ) : (
        <div className="chat-approval-actions">
          <button className="btn small" disabled={busy || !canAllow} onClick={() => void reply(true)}>{busy ? <Spinner /> : null} {scoped ? "Allow once" : "Allow"}</button>
          {!scoped && e.category === "tool" && (
            <button className="btn ghost small" disabled={busy || !active} title={`Don't ask again about ${literal(e.tool)} this session`}
              onClick={() => void reply(true, true)}>Always allow</button>
          )}
          <button className="btn ghost small" disabled={busy || !active} onClick={() => void reply(false)}>Deny</button>
        </div>
      )}
      {scoped && !done && active && !canAllow && <div className="muted small-text">Only dismissal is available for this request.</div>}
      {error && <ErrorBox error={error} />}
    </div>
  );
}

const QUESTION_OUTCOME: Record<ApprovalStatus, string> = {
  pending: "Waiting",
  allowed: "Answered",
  denied: "Dismissed",
  expired: "Expired, not answered",
  cancelled: "Cancelled",
};

// A question the chat or one of its agents asked (AskUserQuestion, #157):
// options (one, or any for multi-select), an Other field, then Submit. Only
// the person answers; Dismiss tells the run they didn't.
export function QuestionCard({ repo, entry: e, answer, pending, onAnswered, threadId }: CardProps) {
  const sending = useRef(false);
  useCountdown();
  const scoped = threadId !== undefined;
  const binding = scoped ? boundRequest(threadId, pending) : undefined;
  const active = (!scoped || !!binding) && matchesApproval(e, pending) && msLeft(repo, pending!.expires_at) > 0;
  const canAllow = active && (!scoped || binding?.can_allow === true);
  // Ids repeat between projects, and several cards can be on one page.
  const group = useId();
  const questions = useMemo(() => askQuestions(e.input), [e.input]);
  const [picks, setPicks] = useState<QuestionPick[]>(() => questions.map(emptyPick));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [mine, setMine] = useState<AnswerEntry | null>(null);
  const done = answer ?? mine;
  useLayoutEffect(moved, [done, active]);
  const who = e.requester === "agent" ? `The agent${e.lane ? ` in ${literal(e.lane)}` : ""}` : "The chat";
  const answers = questionAnswers(questions, picks);
  const setPick = (i: number, p: QuestionPick) => setPicks((all) => all.map((x, j) => (j === i ? p : x)));
  const send = async (value: Record<string, string> | null) => {
    if (!active || done || sending.current || justMoved() || (value && !canAllow)) return;
    sending.current = true;
    setBusy(true);
    setError(null);
    try {
      if (!value && !(await confirmDialog(`Dismiss the question? ${who} hears you didn't answer.`, "Dismiss"))) return;
      const a = scoped ? await api.threadAnswer(threadId, pending!, !!value, value ?? undefined)
        : await api.chatReply(repo, e.id, value, pending?.created_at);
      setMine({ kind: "approval_answer", id: e.id, status: a.status, by: a.answered_by, message: a.message, answers: a.answers, seq: e.seq, ts: Date.now() } as AnswerEntry);
      onAnswered?.(null);
    } catch (err) {
      setError(errorText(err));
      onAnswered?.(errorText(err));
    } finally {
      sending.current = false;
      setBusy(false);
      if (!scoped) void reloadWaiting(repo);
    }
  };
  return (
    <div className={`chat-approval chat-question ${done ? "answered" : ""}`}>
      <div className="chat-event-head small-text">
        <span>{done ? QUESTION_OUTCOME[done.status] ?? done.status : !active ? "No longer waiting" : <>{e.requester === "agent" && e.lane ? <>The agent in <Said>{e.lane}</Said></> : who} has a question</>}</span>
        <span className="faint">#{e.id}</span>
        {!done && pending && <TimeLeft repo={repo} at={pending.expires_at} />}
      </div>
      {questions.map((q, i) => {
        const pick = picks[i] ?? emptyPick();
        const given = done?.answers?.[q.id ?? q.question];
        return (
          <div key={i} className="chat-question-item">
            {q.header && <div className="chat-question-header faint small-text">{literal(q.header)}{q.multiSelect ? " · pick any" : ""}</div>}
            <div className="selectable question-text"><bdi>{literal(q.question)}</bdi></div>
            {done ? (
              <div className="small-text selectable">{given ? `→ ${q.isSecret ? "••••••" : given}` : <span className="faint">{literal(q.options.map((o) => o.label).join(" · "))}</span>}</div>
            ) : (
              <div className="chat-question-options" role={q.multiSelect ? "group" : "radiogroup"}>
                {q.options.map((o) => {
                  const on = pick.labels.includes(o.label);
                  return (
                    <label key={o.label} className={`chat-question-option ${on ? "on" : ""}`}>
                      <input type={q.multiSelect ? "checkbox" : "radio"} name={`${group}-${i}`} checked={on} disabled={busy || !canAllow}
                        onChange={() => setPick(i, togglePick(q, pick, o.label))}
                        onClick={() => { if (!q.multiSelect && on) setPick(i, togglePick(q, pick, o.label)); }} />
                      <span>
                        <bdi>{literal(o.label)}</bdi>
                        {o.description && <span className="faint small-text"> · <bdi>{literal(o.description)}</bdi></span>}
                      </span>
                    </label>
                  );
                })}
                <input type={q.isSecret ? "password" : "text"} className="chat-question-other" placeholder="Other…" value={pick.other} disabled={busy || !canAllow}
                  onChange={(ev) => setPick(i, typeOther(q, pick, ev.target.value))}
                  onKeyDown={(ev) => { if (ev.key === "Enter" && answers) void send(answers); }} />
              </div>
            )}
          </div>
        );
      })}
      {done ? (
        (done.by || done.message) && (
          <div className="faint small-text">
            {done.by ? `by ${done.by.replace(/^human:/, "")}` : null}
            {done.by && done.message ? " · " : null}
            {done.message}
          </div>
        )
      ) : (
        <div className="chat-approval-actions">
          <button className="btn small" disabled={busy || !canAllow || !answers} title={answers ? undefined : "Answer every question first"}
            onClick={() => answers && void send(answers)}>{busy ? <Spinner /> : null} Submit</button>
          <button className="btn ghost small" disabled={busy || !active} onClick={() => void send(null)}>Dismiss</button>
        </div>
      )}
      {scoped && !done && active && !canAllow && <div className="muted small-text">Only dismissal is available for this request.</div>}
      {error && <ErrorBox error={error} />}
    </div>
  );
}
