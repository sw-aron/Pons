import { useEffect, useState } from "react";
import { progressLines, type Progress } from "../progressRules";

export function ProgressRows({ items }: { items?: Progress[] }) {
  const [clock, setClock] = useState(() => ({ received: Date.now(), now: Date.now() }));
  useEffect(() => {
    const received = Date.now();
    setClock({ received, now: received });
    if (!items?.length) return;
    const timer = window.setInterval(() => setClock({ received, now: Date.now() }), 1000);
    return () => window.clearInterval(timer);
  }, [items]);
  const lines = progressLines(items, clock.now - clock.received);
  if (!lines.length) return null;
  return <div className="chat-progress" aria-label="Pending work">
    {lines.map((line) => <div key={line.id} className={`small-text ${line.stalled ? "warning-text" : "faint"}`}>{line.text}</div>)}
  </div>;
}
