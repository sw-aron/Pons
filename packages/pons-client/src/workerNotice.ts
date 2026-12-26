// Presentation only. Worker output stays plain text and cannot add actions.
export function workerNotice(text: string) {
  const [heading, ...lines] = text.split("\n");
  if (!/^(?:\d+ workers finished successfully|\d+ worker results · \d+ needs? attention|Worker .+ (?:finished|exited with code -?\d+|stopped without a confirmed exit code))\.$/.test(heading)) return;
  return { heading, body: lines.join("\n").replace(/^\n/, "") };
}
