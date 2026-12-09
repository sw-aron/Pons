// Clicking a desktop notification: the backend brings the window forward and
// sends `pons://open-lane`; this opens the lane (or the repo, when the
// notification isn't about one lane).

import { useEffect, useRef } from "react";
import { GENERAL_CHAT, machineStore, onEvent, type NotifyTarget } from "./api";
import { machineRepo } from "./machineRoute";
import type { Route } from "./App";

export function useNotificationClicks(go: (r: Route) => void) {
  const goRef = useRef(go);
  goRef.current = go;
  useEffect(
    () =>
      onEvent<NotifyTarget>("pons://open-lane", (t) => {
        if (!t.repo) return;
        // Another machine's project may have the same path as one here.
        const elsewhere = !!t.machine && !machineStore.get()?.some((m) => m.this && m.id === t.machine);
        if (t.repo === GENERAL_CHAT) {
          if (!elsewhere) goRef.current({ kind: "general" });
          return;
        }
        const repo = elsewhere ? machineRepo(t.machine!, t.repo) : t.repo;
        if (t.lane) goRef.current({ kind: "lane", repo, lane: t.lane });
        else if (t.tab === "activity") goRef.current({ kind: "repo", repo, tab: "activity", section: "landed" });
        else goRef.current({ kind: "repo", repo, tab: "chat" });
      }),
    [],
  );
}
