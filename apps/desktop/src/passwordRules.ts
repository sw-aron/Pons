// Shell blocks that ask for a password (L135/#246): Run here has no terminal
// to read one from ("a terminal is required to read the password"), so those
// blocks offer only Open in Terminal. Pure, so `node --test
// src/passwordRules.test.mjs` covers it. The phone has a copy in
// apps/mobile/components/Markdown.tsx, and ponsd refuses the same commands
// (crates/pons-api/src/chat/shell.rs, `needs_password`).

/** Commands that read a password from the terminal. */
const PASSWORD_COMMANDS = new Set(["sudo", "su", "doas", "passwd"]);
/** Words that run the next word as the command. */
const PREFIXES = new Set(["exec", "time", "command", "nohup", "env", "then", "do", "else", "!"]);

/** Whether any command in `command` (one per line, or joined by `&&`, `||`, `;`, `|`, `(`) needs a password. */
export function needsPassword(command: string): boolean {
  for (const part of command.split(/\n|&&|\|\||[;|&(){}`]|\$\(/)) {
    const words = part.trim().split(/\s+/).filter(Boolean);
    let i = 0;
    while (i < words.length && (/^\w+=/.test(words[i]) || PREFIXES.has(words[i]))) i++;
    const word = words[i];
    if (word && PASSWORD_COMMANDS.has(word.replace(/^.*\//, ""))) return true;
  }
  return false;
}
