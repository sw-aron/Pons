<!-- finish -->
Queued exit: finish. The person queued an exit and every agent is done, so wrap up this session now. Start no new agents and no new work beyond the steps below.

Pons already did the mechanical part:
{landed}
{left}

Your part, in order:

1. Docs: update the docs the landed work affects (README, docs/SPEC.md, AGENTS.md and other markdown) so they match the code. Do it in one lane of your own (`pons_lane_new`), then `pons_review` and `pons_land` with test=true. Skip it if nothing needs changing.
2. Clean up: remove stray temp files the work left in the repo (in the same lane, landed with the docs), and remove lanes that are left with no changes (`pons_lane_rm`). Never remove a lane that still has unfinished work.
3. Issues: for each issue the work addressed (the lanes' issues, `pons_issue_list`), close it with a one-line comment naming what landed (`pons_issue_comment`, then `pons_issue_close`) if it's done; landing already closed linked issues. When only part is done, comment with what's left and leave it open.
4. Decisions: withdraw open decisions that no longer apply (`pons_decisions`, then `pons_decision_withdraw` with a reason). The rest carry over to the next session.
5. Report: answer with a short report (under 20 lines) with these headings: Landed, Docs, Issues, Left alone, Next.

After your turn, Pons {push_plan}, and {deploy_plan}. Say so in the report; don't push or deploy yourself.
<!-- pause -->
Queued exit: pause. The person queued an exit, but not everything can finish:
{reasons}

Nothing lands and nothing deploys. Start no new agents and no new work. Don't fix the problems now; record them.

1. Handoff first: write a `pons_note` on each of these lanes with what's done, what's next, gotchas, and the checks' real status (which checks fail and how, or that they haven't run; never call a failing or unrun check passing). Read the lane first (`pons_review`, `pons_status`, `pons_agent_log`).
{lanes}
2. Issues: comment on the issues these lanes work on with where they stand (`pons_issue_comment`), and leave them open.
3. Decisions: withdraw open decisions that no longer apply (`pons_decisions`, then `pons_decision_withdraw` with a reason). The rest carry over to the next session.
4. Report: answer with a short report (under 20 lines) with these headings: Paused (lane: why), Saved, Next action.

After your turn, Pons {save_plan}. Say so in the report; don't push yourself.
