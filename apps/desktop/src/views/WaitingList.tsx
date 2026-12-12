// Everything that waits for the owner's answer, from every project and the
// General chat (L119): one list, by the General chat's composer and on the
// Decisions page. The cards are those of the chat or agent that asked, so a
// click there settles it here too. Nothing here is part of a conversation,
// and none of it is a decision (Decisions.tsx), which blocks nothing.
//
// Secret requests (L120) wait here too: the asking chat's own card, filled
// in against the project that asked. The value goes from the masked field
// to that project's computer in one request, exactly as from the chat.

import { useEffect, useLayoutEffect, useMemo, useState } from "react";
import type { Go, Route } from "../App";
import { api, type SecretRequest } from "../api";
import { useGeneral } from "../generalHome";
import { msLeft } from "../hostClock";
import { FoldIcon } from "../icons";
import { isGeneral, repoPath } from "../machineRoute";
import { justMoved, moved, reloadWaiting, SETTLE_MS, useWaiting, waitingAnswered, waitingCount } from "../waiting";
import { literal, timeLeft, type WaitingItem, type WaitingSecret } from "../waitingRules";
import { secretOutcome } from "../../../../packages/pons-client/src/secrets";
import { ApprovalCard, clockIn, QuestionCard, requestEntry, Said, useCountdown } from "./ApprovalCards";
import { SecretRequestCard, type SecretActions, type SecretRequestEntry } from "./SecretCards";

const KIND: Record<string, string> = { protected_paths: "Protected files", secrets: "Possible secrets", question: "Question" };

/** One row: an approval or question, or a secret request. */
type Row =
  | { kind: "approval"; key: string; repo: string; project: string; machine: string | null; lane: string | null; item: WaitingItem }
  | { kind: "secret"; key: string; repo: string; project: string; machine: string | null; lane: string | null; item: WaitingSecret };

const rowOf = {
  approval: (i: WaitingItem): Row => ({
    kind: "approval", key: i.key, repo: i.repo, project: i.project, machine: i.machine,
    lane: i.approval.requester === "agent" ? i.approval.lane ?? "?" : null, item: i,
  }),
  secret: (s: WaitingSecret): Row => ({
    kind: "secret", key: s.key, repo: s.repo, project: s.project, machine: s.machine, lane: s.request.lane ?? null, item: s,
  }),
};

/** What a folded row says it is. */
function What({ row }: { row: Row }) {
  if (row.kind === "secret") return <>Secret: <Said>{row.item.request.name}</Said></>;
  const a = row.item.approval;
  return <>{KIND[a.category] ?? "Approval"}: <Said>{a.summary}</Said></>;
}

/** The project and who in it asks: `demo · lane fix`, and the computer when it isn't this one. */
function Where({ row, machine }: { row: Row; machine: string | null }) {
  return (
    <span className="waiting-where" title={literal(machine ? `${repoPath(row.repo)} on ${machine}` : repoPath(row.repo))}>
      <bdi className="waiting-project">{literal(row.project)}</bdi>
      {machine && <span className="chip">{literal(machine)}</span>}
      {isGeneral(row.repo) ? null : row.lane !== null
        ? <span className="muted">lane <Said>{row.lane}</Said></span>
        : <span className="muted">main chat</span>}
    </span>
  );
}

/** A request's card entry, as the chat's transcript has it. */
const secretEntry = (r: SecretRequest): SecretRequestEntry => ({
  kind: "secret_request", seq: r.id, ts: r.created_at, id: r.id, name: r.name, reason: r.reason, scope: r.scope, asked_by: r.asked_by,
});

/** `page`: on the Decisions page, where it has the room (and the page names what couldn't be read). `chat`: by that chat's composer. */
export function WaitingList({ go, page = false, chat = null }: { go: Go; page?: boolean; chat?: string | null }) {
  const waiting = useWaiting();
  const { failed } = waiting;
  // Approvals first: they hold a turn and expire in minutes.
  const rows = useMemo(() => [...waiting.items.map(rowOf.approval), ...waiting.secrets.map(rowOf.secret)], [waiting]);
  const one = useGeneral();
  const general = one?.repo;
  // This computer's own General isn't the one every computer opens.
  const machineOf = (r: Row) => r.machine ?? (isGeneral(r.repo) && one?.home ? "This computer" : null);
  useCountdown();
  // Which one is unfolded: the first, until the person picks (null: none).
  const [picked, setPicked] = useState<string | null | undefined>(undefined);
  const first = rows[0]?.key;
  const open = picked === null || rows.some((r) => r.key === picked) ? picked : first;
  useEffect(() => setPicked((p) => (first === undefined || open === undefined ? undefined : p === null ? null : open)), [first, open]);

  // What became of one after its card is gone: an answer that came too
  // late, or a secret saved or declined.
  const [late, setLate] = useState<{ key: string; text: string } | null>(null);
  useEffect(() => {
    if (!late) return;
    const t = setTimeout(() => setLate(null), 10_000);
    return () => clearTimeout(t);
  }, [late]);

  const note = late && !rows.some((r) => r.key === late.key) ? late.text : null;
  const shape = [...rows.map((r) => r.key), open, note].join("\n");
  const [settling, setSettling] = useState(false);
  useLayoutEffect(() => {
    moved();
    setSettling(true);
    const t = setTimeout(() => setSettling(false), SETTLE_MS);
    return () => clearTimeout(t);
  }, [shape]);

  if (!rows.length && !note && (page || !failed.length)) return null;
  const several = rows.length > 1;
  return (
    <section className={`waiting ${page ? "on-page" : ""} ${settling ? "settling" : ""}`} aria-label="Waiting for your answer"
      onClickCapture={(e) => {
        if (!justMoved() || !(e.target as Element).closest(".chat-approval")) return;
        e.preventDefault();
        e.stopPropagation();
      }}>
      {(several || page) && rows.length > 0 && <div className="waiting-head small-text">Waiting for you · {waitingCount(waiting)}</div>}
      <div className="waiting-list">
        {rows.map((row) => {
          const unfolded = !several || row.key === open;
          // The lane to open (an agent's approval may not say which).
          const lane = row.lane !== null && row.lane !== "?" ? row.lane : null;
          const expiresAt = row.kind === "approval" ? row.item.approval.expires_at : row.item.request.expires_at ?? null;
          const ms = expiresAt == null ? Infinity : msLeft(row.repo, expiresAt);
          const left = timeLeft(ms);
          // A secret request waits a day: only its last minutes are worth a mention.
          const expires = ms < Infinity && (row.kind === "approval" || left) && (
            <span className={left ? "approval-left" : "faint small-text"} title={`Expires at ${clockIn(ms)}, as denied`}>
              {!unfolded && left ? left : `Expires ${clockIn(ms)}`}
            </span>
          );
          const head = (
            <>
              <Where row={row} machine={machineOf(row)} />
              {!unfolded && <span className="waiting-what small-text"><What row={row} /></span>}
            </>
          );
          return (
            <div key={row.key} className="waiting-item">
              <div className="waiting-row">
                {several ? (
                  <button type="button" className="waiting-fold" aria-expanded={unfolded} onClick={() => setPicked(unfolded ? null : row.key)}>
                    <FoldIcon folded={!unfolded} size={12} />
                    {head}
                  </button>
                ) : <div className="waiting-fold">{head}</div>}
                {expires}
                {row.repo !== chat && (
                  <button type="button" className="btn ghost small" onClick={() => go(isGeneral(row.repo) ? generalRoute(row.repo, general)
                    : lane ? { kind: "lane", repo: row.repo, lane } : { kind: "repo", repo: row.repo, tab: "chat" })}>
                    {lane ? "Open lane" : "Open chat"}
                  </button>
                )}
              </div>
              {/* Folded ones stay mounted: a half-answered question keeps its picks, a half-typed secret its field. */}
              <div hidden={!unfolded}>
                {row.kind === "approval" ? (
                  <ApprovalOrQuestion row={row.item} onLate={(text) => setLate({ key: row.key, text })} />
                ) : (
                  <SecretRequestCard entry={secretEntry(row.item.request)} request={row.item.request}
                    chat={{ lane: row.item.request.lane ?? null, general: isGeneral(row.repo) }}
                    actions={secretActions(row.repo)}
                    onAnswered={(r) => {
                      waitingAnswered(row.key);
                      void reloadWaiting(row.repo);
                      const outcome = secretOutcome(r, Date.now());
                      if (outcome) setLate({ key: row.key, text: `${literal(row.project)} · ${literal(r.name)}: ${outcome}` });
                    }} />
                )}
              </div>
            </div>
          );
        })}
      </div>
      {note && <div className="small-text muted" role="status">{note}</div>}
      {!page && failed.length > 0 && (
        <div className="faint small-text" title={failed.map((p) => `${p.name}: ${p.error}`).join("\n")}>
          Couldn't check {failed.map((p) => p.name).join(", ")}
        </div>
      )}
    </section>
  );
}

function ApprovalOrQuestion({ row: i, onLate }: { row: WaitingItem; onLate: (text: string) => void }) {
  const a = i.approval;
  const Card = a.category === "question" ? QuestionCard : ApprovalCard;
  return (
    <Card repo={i.repo} entry={requestEntry(a)} pending={a} onAnswered={(error) => {
      if (error) onLate(`${literal(i.project)}: ${error}`);
      else waitingAnswered(i.key);
    }} />
  );
}

/** The asking project's secret actions: the same requests its chat's card sends. */
const secretActions = (repo: string): SecretActions => ({
  fill: (input) => api.chatSecretFill(repo, input),
  decline: (id) => api.chatSecretDecline(repo, id),
  remove: (id) => api.chatSecretDelete(repo, id),
});

/** To a general chat: the one, unless it's another computer's own. */
export const generalRoute = (repo: string, general: string | undefined): Route =>
  (repo === general ? { kind: "general" } : { kind: "general", chat: repo });

/** On the sidebar's General row: how many wait. */
export function WaitingMark() {
  const n = waitingCount(useWaiting());
  if (!n) return null;
  return <span className="meta waiting-mark" title={n === 1 ? "Something waits for your answer" : `${n} things wait for your answer`}>{n} waiting</span>;
}
