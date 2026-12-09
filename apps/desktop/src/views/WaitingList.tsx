// Everything that waits for the owner's answer, from every project and the
// General chat (L119): one list, by the General chat's composer and on the
// Decisions page. The cards are those of the chat or agent that asked, so a
// click there settles it here too. Nothing here is part of a conversation,
// and none of it is a decision (Decisions.tsx), which blocks nothing.

import { useEffect, useLayoutEffect, useState } from "react";
import type { Go, Route } from "../App";
import { useGeneral } from "../generalHome";
import { msLeft } from "../hostClock";
import { FoldIcon } from "../icons";
import { isGeneral, repoPath } from "../machineRoute";
import { justMoved, moved, SETTLE_MS, useWaiting, waitingAnswered } from "../waiting";
import { literal, timeLeft, type WaitingItem } from "../waitingRules";
import { ApprovalCard, clockIn, QuestionCard, requestEntry, Said, useCountdown } from "./ApprovalCards";

const KIND: Record<string, string> = { protected_paths: "Protected files", secrets: "Possible secrets", question: "Question" };
const kind = (i: WaitingItem) => KIND[i.approval.category] ?? "Approval";

/** The project and who in it asks: `demo · lane fix`, and the computer when it isn't this one. */
function Where({ item: i, machine }: { item: WaitingItem; machine: string | null }) {
  const a = i.approval;
  return (
    <span className="waiting-where" title={literal(machine ? `${repoPath(i.repo)} on ${machine}` : repoPath(i.repo))}>
      <bdi className="waiting-project">{literal(i.project)}</bdi>
      {machine && <span className="chip">{literal(machine)}</span>}
      {isGeneral(i.repo) ? null : a.requester === "agent"
        ? <span className="muted">lane <Said>{a.lane ?? "?"}</Said></span>
        : <span className="muted">main chat</span>}
    </span>
  );
}

/** `page`: on the Decisions page, where it has the room (and the page names what couldn't be read). `chat`: by that chat's composer. */
export function WaitingList({ go, page = false, chat = null }: { go: Go; page?: boolean; chat?: string | null }) {
  const { items, failed } = useWaiting();
  const one = useGeneral();
  const general = one?.repo;
  // This computer's own General isn't the one every computer opens.
  const machineOf = (i: WaitingItem) => i.machine ?? (isGeneral(i.repo) && one?.home ? "This computer" : null);
  useCountdown();
  // Which one is unfolded: the first, until the person picks (null: none).
  const [picked, setPicked] = useState<string | null | undefined>(undefined);
  const first = items[0]?.key;
  const open = picked === null || items.some((i) => i.key === picked) ? picked : first;
  useEffect(() => setPicked((p) => (first === undefined || open === undefined ? undefined : p === null ? null : open)), [first, open]);

  // An answer that came too late, after its card is gone.
  const [late, setLate] = useState<{ key: string; text: string } | null>(null);
  useEffect(() => {
    if (!late) return;
    const t = setTimeout(() => setLate(null), 10_000);
    return () => clearTimeout(t);
  }, [late]);

  const note = late && !items.some((i) => i.key === late.key) ? late.text : null;
  const shape = [...items.map((i) => i.key), open, note].join("\n");
  const [settling, setSettling] = useState(false);
  useLayoutEffect(() => {
    moved();
    setSettling(true);
    const t = setTimeout(() => setSettling(false), SETTLE_MS);
    return () => clearTimeout(t);
  }, [shape]);

  if (!items.length && !note && (page || !failed.length)) return null;
  const several = items.length > 1;
  return (
    <section className={`waiting ${page ? "on-page" : ""} ${settling ? "settling" : ""}`} aria-label="Waiting for your answer"
      onClickCapture={(e) => {
        if (!justMoved() || !(e.target as Element).closest(".chat-approval")) return;
        e.preventDefault();
        e.stopPropagation();
      }}>
      {(several || page) && items.length > 0 && <div className="waiting-head small-text">Waiting for you · {items.length}</div>}
      <div className="waiting-list">
        {items.map((i) => {
          const a = i.approval;
          const unfolded = !several || i.key === open;
          const Card = a.category === "question" ? QuestionCard : ApprovalCard;
          const ms = msLeft(i.repo, a.expires_at);
          const left = timeLeft(ms);
          const expires = ms < Infinity && (
            <span className={left ? "approval-left" : "faint small-text"} title={`Expires at ${clockIn(ms)}, as denied`}>
              {!unfolded && left ? left : `Expires ${clockIn(ms)}`}
            </span>
          );
          const head = (
            <>
              <Where item={i} machine={machineOf(i)} />
              {!unfolded && <span className="waiting-what small-text">{kind(i)}: <Said>{a.summary}</Said></span>}
            </>
          );
          return (
            <div key={i.key} className="waiting-item">
              <div className="waiting-row">
                {several ? (
                  <button type="button" className="waiting-fold" aria-expanded={unfolded} onClick={() => setPicked(unfolded ? null : i.key)}>
                    <FoldIcon folded={!unfolded} size={12} />
                    {head}
                  </button>
                ) : <div className="waiting-fold">{head}</div>}
                {expires}
                {i.repo !== chat && (
                  <button type="button" className="btn ghost small" onClick={() => go(isGeneral(i.repo) ? generalRoute(i.repo, general)
                    : a.requester === "agent" && a.lane ? { kind: "lane", repo: i.repo, lane: a.lane } : { kind: "repo", repo: i.repo, tab: "chat" })}>
                    {a.requester === "agent" && a.lane ? "Open lane" : "Open chat"}
                  </button>
                )}
              </div>
              {/* Folded ones stay mounted: a half-answered question keeps its picks. */}
              <div hidden={!unfolded}>
                <Card repo={i.repo} entry={requestEntry(a)} pending={a} onAnswered={(error) => {
                  if (error) setLate({ key: i.key, text: `${literal(i.project)}: ${error}` });
                  else waitingAnswered(i.key);
                }} />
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

/** To a general chat: the one, unless it's another computer's own. */
export const generalRoute = (repo: string, general: string | undefined): Route =>
  (repo === general ? { kind: "general" } : { kind: "general", chat: repo });

/** On the sidebar's General row: how many wait. */
export function WaitingMark() {
  const n = useWaiting().items.length;
  if (!n) return null;
  return <span className="meta waiting-mark" title={n === 1 ? "Something waits for your answer" : `${n} things wait for your answer`}>{n} waiting</span>;
}
