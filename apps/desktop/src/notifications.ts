// Clicking a desktop notification: the backend brings the window forward and
// sends `pons://open-lane`; this opens the lane (or the repo, when the
// notification isn't about one lane).

import { useEffect, useRef } from "react";
import { GENERAL_CHAT, onEvent, type NotifyTarget } from "./api";
import type { Route } from "./App";

export function useNotificationClicks(go: (r: Route) => void) {
  const goRef = useRef(go);
  goRef.current = go;
  useEffect(
    () =>
      onEvent<NotifyTarget>("pons://open-lane", (t) => {
        if (!t.repo) return;
        if (t.repo === GENERAL_CHAT) {
          goRef.current({ kind: "general" });
          return;
        }
        if (t.lane) goRef.current({ kind: "lane", repo: t.repo, lane: t.lane });
        else if (t.tab === "activity") goRef.current({ kind: "repo", repo: t.repo, tab: "activity", section: "landed" });
        else goRef.current({ kind: "repo", repo: t.repo, tab: "chat" });
      }),
    [],
  );
}
