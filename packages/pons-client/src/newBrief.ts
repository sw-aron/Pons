/** Only a direct composer instruction transfers text. No history, files,
 * repository or permissions are inherited from the sending conversation. */
export function newBrief(text: string): string | undefined {
  const body = text.trim();
  const direct = /^(?:please[ \t]+)?(?:start|open|create)[ \t]+(?:a(?:[ \t]+new)?|another|new)[ \t]+(?:thread|chat|conversation)(?:[ \t]+(?:to|for|about)[ \t]+|[ \t]*:[ \t\r\n]*)/i;
  const prefix = direct.exec(body) ?? /^new[ \t]+chat[ \t]*:[ \t\r\n]*/i.exec(body);
  return prefix ? body.slice(prefix[0].length).trim() || undefined : undefined;
}
