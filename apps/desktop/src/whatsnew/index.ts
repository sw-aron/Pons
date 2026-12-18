// What's new, one entry per app version, newest first. Tour content ships
// with the app: when a change is worth a tour stop, add an item to the entry
// for the version it ships in (add a new entry when you bump the version in
// package.json and src-tauri/tauri.conf.json). `anchor` is a `data-tour`
// value in the UI and `place` is where the app goes to show it.

import type { TourPlace, TourStep } from "../tour/types";

export interface WhatsNewItem {
  title: string;
  text: string;
  anchor?: string;
  place?: TourPlace;
}

export interface WhatsNewEntry {
  version: string;
  /** YYYY-MM-DD */
  date: string;
  items: WhatsNewItem[];
}

export const WHATS_NEW: WhatsNewEntry[] = [
  {
    version: "0.2.24",
    date: "2026-12-17",
    items: [
      {
        title: "Keep Pons chats out of Recents",
        text: "GPT chats now use temporary Codex threads. Pons keeps the transcript and restores recent context for follow-ups. Built-in Codex lane agents, Ask and test runs also use temporary sessions.",
      },
    ],
  },
  {
    version: "0.2.23",
    date: "2026-12-17",
    items: [
      {
        title: "Direct GPT edits and questions",
        text: "GPT can create and edit text files in its own lanes or General workspace. Choose an answer on a question card or type your own to continue the turn.",
      },
      {
        title: "Background commands and GPT costs",
        text: "Follow output and stop GPT’s read-only background commands on Mac. Chat totals now include API price estimates for supported GPT models.",
      },
    ],
  },
  {
    version: "0.2.22",
    date: "2026-12-17",
    items: [
      {
        title: "GPT in General and project chats",
        text: "Open the model picker and choose GPT. Switch providers in one chat or choose a default in Settings › Agents. Switching starts a fresh session with a briefing. GPT starts in Ask mode and uses lane agents for edits.",
      },
      {
        title: "Steer GPT and share attachments",
        text: "Send a correction while GPT works. Pons delivers it to the active turn when possible. Paste an image or attach files in General or a project chat.",
      },
    ],
  },
  {
    version: "0.2.21",
    date: "2026-12-14",
    items: [
      {
        title: "Experimental: Codex as a project's main chat",
        text: "You can now pick Codex (GPT) for a project's main chat in its model picker; it's marked Experimental and Claude stays the default. Codex chats run in Ask mode, hand all edits to lane agents, can only reach Pons's own tools (your other Codex MCP servers, plugins, hooks and notify program are switched off for them), and show tokens with unknown cost. Switching settles the old session and starts a new one with a briefing. General stays on Claude; images, steering and native question cards aren't available in Codex chats yet.",
      },
      {
        title: "Progress while work runs",
        text: "While a chat waits on agents or a task, its status line shows what's happening, built from Pons's own state at no model cost. The chat is only woken if the work looks stalled.",
      },
      {
        title: "Finished agents report back within seconds",
        text: "\"Agent finished\" messages used to reach the main chat a few minutes late. They now arrive within seconds.",
      },
      {
        title: "Chats can end their own session",
        text: "Ask a chat (or ask General to ask it) to write a handoff and end its session, and it can now do it itself: the next message starts a fresh session from the briefing. Open decisions carry over to the new session, which withdraws the ones that no longer apply.",
      },
    ],
  },
  {
    version: "0.2.20",
    date: "2026-12-11",
    items: [
      {
        title: "Connectors: sign in to MCP servers without Terminal",
        text: "Shared assets › Connectors lists the MCP servers your Claude Code and Codex use, shows which need signing in, and signs you in, out or removes them with a click. You can also add one by URL. Pons runs the CLIs' own sign-in, so tokens stay where they keep them and Pons never sees one. When an agent needs a server signed in, you get a card, not a message.",
      },
      {
        title: "Secret requests show in General",
        text: "When a project's chat or agent asks for a key or token, the card now also waits above General's message box, and filling it there clears it everywhere. Private keys keep their line breaks, and long ones like RSA-4096 keys now fit in the keychain.",
      },
      {
        title: "Decisions stay in step everywhere",
        text: "Answer or dismiss a decision on its card, in General, on the Decisions page or on your phone, and every other place updates within moments. Answering a project's decision in General's chat now closes the right one.",
      },
      {
        title: "See and stop what a chat is running",
        text: "Long shell commands no longer block a chat: they move to the background, show as Running rows with their time, and each can be stopped on its own. If a command fails mid-turn, the chat watching it hears about it right away.",
      },
    ],
  },
  {
    version: "0.2.19",
    date: "2026-12-10",
    items: [
      {
        title: "MCP connections",
        text: "Connect remote MCP servers once, sign in with OAuth or a Pons secret, and choose which projects' chats and agents may use them. Pons holds the sign-in and makes the calls, so sessions never see a token. Find it in Shared assets, beside Secrets.",
      },
      {
        title: "See what your lanes take up",
        text: "A storage page shows each lane's size, how much is build output, and what cleaning would free. Clean or remove finished lanes from there.",
      },
      {
        title: "New lanes build faster",
        text: "Turn on the shared build cache for a project and new lanes start from the last finished lane's built dependencies instead of building everything again.",
      },
      {
        title: "No more lost files that differ only by case",
        text: "On a Mac, files whose names differ only by upper and lower case (like README and readme) could be deleted when a lane landed. Pons now leaves them as they are on trunk and warns you if you edited them.",
      },
    ],
  },
  {
    version: "0.2.18",
    date: "2026-12-09",
    items: [
      {
        title: "Finished lanes give their disk space back",
        text: "When a lane lands and nothing is running in it, Pons deletes the build output it knows, like target/debug or node_modules, and nothing else. Your files, and notes kept beside the build, stay. You can change the list or turn it off for each project.",
      },
      {
        title: "A private notes folder in every lane",
        text: "Each lane has a .pons-private folder for reports and notes that aren't part of the change. It never lands, cleanup never touches it, and when a lane is removed it's kept under ~/.pons/private.",
      },
      {
        title: "A warning before the disk fills up",
        text: "When free space runs low, Pons warns you and says how much finished lanes would free. If it gets very low, it cleans finished lanes oldest first, and only holds new agents back if that isn't enough; you can still start them.",
      },
    ],
  },
  {
    version: "0.2.17",
    date: "2026-12-09",
    items: [
      {
        title: "General works with every computer's projects",
        text: "General can message project chats on your other computers too. It still asks you before messaging a project it isn't watching, and approvals stay yours.",
      },
      {
        title: "Secrets, asked for by name",
        text: "An agent can ask for a secret by name and say why. You fill it in on a card; it goes to the keychain and stays out of the chat. A command the agent runs with it can still read it.",
      },
      {
        title: "An agent sandbox, off for now",
        text: "Settings has a switch to run agents in a sandbox that keeps them away from your settings, other projects and Pons itself. It's off by default while we try it out.",
      },
      {
        title: "Steadier chats on a busy computer",
        text: "An agent that's slow to read a long message is no longer restarted as stuck.",
      },
    ],
  },
  {
    version: "0.2.16",
    date: "2026-12-08",
    items: [
      {
        title: "One General on every computer",
        text: "General is the same chat on all your computers, and Decisions shows what's waiting on you from each of them.",
      },
      {
        title: "A sidebar you can resize and hide",
        text: "Drag the sidebar's edge to resize it, or hide it with the button at its top or ⌘\\. The Files tab's file list resizes too.",
      },
      {
        title: "Clearer limits for agents",
        text: "Actions only you should take, like changing access or approving secrets, are kept from agents more consistently.",
      },
    ],
  },
  {
    version: "0.2.15",
    date: "2026-12-08",
    items: [
      {
        title: "All your computers, connected",
        text: "Computers on your Tailscale account find each other by themselves. Their projects show in the sidebar, and you can use their chats from any of them. Ones labeled shared stay out.",
      },
    ],
  },
  {
    version: "0.2.14",
    date: "2026-12-08",
    items: [
      {
        title: "Everything waiting on you, in one place",
        text: "Approvals and questions from every project show in General and on the Decisions page, and you can answer them there.",
      },
      {
        title: "Easier setup",
        text: "On a new computer, General walks you through what it needs before you can chat.",
      },
    ],
  },
  {
    version: "0.2.13",
    date: "2026-12-07",
    items: [
      {
        title: "Room to read",
        text: "Chats and the message box fill the window.",
      },
    ],
  },
  {
    version: "0.2.12",
    date: "2026-12-07",
    items: [
      {
        title: "Decisions",
        text: "Questions a chat leaves for you no longer get lost. Open them from Decisions above the message box, or for every project from the sidebar, and answer with a click. Or just reply in the chat, as before. On the phone, this needs a new install.",
      },
      {
        title: "Messages line up",
        text: "The time you sent a message now sits in the margin, so your messages line up with the replies.",
      },
    ],
  },
  {
    version: "0.2.11",
    date: "2026-12-07",
    items: [
      {
        title: "When you sent it",
        text: "Messages you send show the time on their right, with the date if it wasn't today.",
      },
      {
        title: "Shorter command results",
        text: "A finished command with long output shows just its result. Show output opens the rest.",
      },
      {
        title: "Restart from a chat",
        text: "Running pons daemon restart from a chat now starts Pons's background service again.",
      },
    ],
  },
  {
    version: "0.2.10",
    date: "2026-12-07",
    items: [
      {
        title: "Tidier sidebar",
        text: "Finished lanes and tasks fold under Inactive. A project's blue dot stays on while any of its agents is working, and General shows what it's watching on its own line.",
      },
      {
        title: "Tables in chat",
        text: "Tables show as real tables, even right under a line of text. On the phone, this needs a new install.",
      },
      {
        title: "Typing keeps your place",
        text: "The chat no longer scrolls up as you type, and a tall message box no longer covers the last messages.",
      },
      {
        title: "Commands you ran",
        text: "Commands you run in a chat get their own card with a blue edge, so they're easy to tell from the chat's work.",
      },
      {
        title: "Clearer updates in General",
        text: "Updates it hasn't read yet say Waiting for General, and your watch instructions fold away.",
      },
    ],
  },
  {
    version: "0.2.9",
    date: "2026-12-07",
    items: [
      {
        title: "General chat",
        text: "A chat that isn't tied to a project, pinned above your projects on the Mac and the phone. It sees a project's events only when you ask it to watch one, and approvals stay with you.",
      },
      {
        title: "Missing projects on your phone",
        text: "If a project's folder was moved or deleted, your phone marks it unavailable and still shows the rest. This one needs a new install of the phone app.",
      },
      {
        title: "Shorter titles",
        text: "Long pull request titles are cut at a whole word, so GitHub no longer refuses them. The full text stays in the description.",
      },
    ],
  },
  {
    version: "0.2.8",
    date: "2026-12-05",
    items: [
      {
        title: "Signed, so permissions stick",
        text: "Pons and its background service are now properly code-signed. macOS asks for access to your Documents folder once more, then remembers your answer, including through later updates.",
      },
      {
        title: "Batch publishing",
        text: "Several landings waiting to publish now go to GitHub as one pull request with one CI run. Publishing also waits for every required check before it merges, and pull requests are opened as the project's git account.",
      },
      {
        title: "Know when main goes red",
        text: "After a merge, Pons watches main's CI. If it fails, every connected device gets a notification naming the failed checks and the likely change, with a Revert you can start from Activity › Landed.",
      },
      {
        title: "Fewer conflicts",
        text: "Files that only gain entries can merge both sides automatically, Pons warns when two lanes edit the same lines, and a conflict can be handed to an agent that knows what both changes were for.",
      },
      {
        title: "Photos on your phone",
        text: "Photos in the chat show on your phone too, and Edit brings them back for any message.",
      },
      {
        title: "Tidier menus and code blocks",
        text: "Submenus open to the side as you hover, like the rest of macOS. Code blocks in the chat have a header with Copy, Run here and Open in Terminal, so the buttons no longer cover the code.",
      },
      {
        title: "Under the hood",
        text: "Commits use the identity git would use in each project and pick up changes without a restart. A branch moved outside Pons is followed instead of getting a duplicate commit, and a push refused by a protected branch now says to publish through pull requests.",
      },
    ],
  },
  {
    version: "0.2.7",
    date: "2026-12-04",
    items: [
      {
        title: "Edit or unsend a message",
        text: "A message you send while the chat is working waits until the agent's next step. Until then, hover it to Edit or Unsend. On your phone, tap the actions under it or long-press it.",
        anchor: "chat",
      },
      {
        title: "Arrange your projects",
        text: "Drag a project in the sidebar to move it. The order is remembered.",
        anchor: "projects",
      },
      {
        title: "Issues stay in sync",
        text: "The Issues tab syncs with GitHub when you open it and every few minutes while it's open.",
      },
      {
        title: "A quieter chat",
        text: "Several calls to the same tool in a row show as one row, like Bash (3/5). Click it to see each call.",
      },
      {
        title: "Phone chat",
        text: "The chat opens at the newest message, and a button tells you when new ones arrive while you're scrolled up. Queue exit sits at the top right, Send is a round button, and deleting into an [Image #1] removes the whole reference.",
      },
      {
        title: "Published as you",
        text: "Pull requests from Pons are opened and merged as the project's git account, so commits on GitHub carry your name, not the Pons bot's.",
      },
    ],
  },
  {
    version: "0.2.6",
    date: "2026-12-03",
    items: [
      {
        title: "Choose how much the chat asks",
        text: "A chip next to the model picker sets the approval mode for the chat and its agents: Ask, Auto (safe actions run, risky ones ask you) or Full access. Auto is the new default. Landing protected files and secrets always asks.",
        anchor: "chat",
      },
      {
        title: "Questions you answer",
        text: "When the chat or an agent needs a decision, it shows a question card with options, an Other field, Submit and Dismiss, on the desktop and your phone.",
      },
      {
        title: "Run commands from the chat",
        text: "Start a message with ! to run it as a shell command in the chat's folder. Its output shows in the chat and goes with your next message. Code blocks get Copy, Run here and Open in Terminal.",
      },
      {
        title: "Attachments in your message",
        text: "Each attachment puts a reference like [Image #1] where you're typing, so you can say which picture you mean. The phone can attach photos too.",
      },
      {
        title: "Your devices",
        text: "Connect your other machines and choose where checks run. Settings › Paired devices lists the phones and computers that can reach Pons, and lets you rename or remove them.",
      },
      {
        title: "Queue an exit",
        text: "Tell Pons you're leaving: it finishes and lands the agents' work when they're done, or pauses and saves it if something needs you.",
      },
      {
        title: "Background tasks stay visible",
        text: "The chat's status shows tasks it started, like a dev server. After 15 minutes of quiet the chat stops and says which tasks it shut down.",
      },
      {
        title: "Your own GitHub App",
        text: "Settings › GitHub App creates a Pons app on your GitHub account in one click. Repos it's installed on use short-lived tokens instead of your personal one, and Pons check results show on commits as GitHub checks.",
      },
      {
        title: "pons in your terminal",
        text: "Installing the CLI tools now puts pons on your PATH, with no shell setup.",
      },
    ],
  },
  {
    version: "0.2.5",
    date: "2026-12-03",
    items: [
      {
        title: "Easier Settings",
        text: "Hover Settings in the sidebar to jump straight to a section. Inside Settings, a contents list stays beside you as you scroll, section titles are bigger and sit above their cards, and the cards stand out from the page.",
      },
    ],
  },
  {
    version: "0.2.4",
    date: "2026-12-03",
    items: [
      {
        title: "Set up your phone",
        text: "First-run setup has an optional step to reach Pons from your phone over Tailscale. Skip it and find it later in Settings › Remote access.",
      },
      {
        title: "Cloud server on Tailscale",
        text: "A Pons cloud server can join your Tailscale network, so it needs no domain or public address.",
      },
    ],
  },
  {
    version: "0.2.3",
    date: "2026-12-03",
    items: [
      {
        title: "Work sized to the job",
        text: "The main chat states a one-line plan first. Small jobs get one coder; medium ones add a reviewer; big ones split into problems with a tester, a reviewer and a second attempt if one fails. It picks the model and effort for each agent.",
        anchor: "chat",
      },
      {
        title: "Tasks in the sidebar",
        text: "Click a project to open its chat. Tasks fold, and each problem is one row with what it's doing underneath (coder, tester, reviewer, attempt B, done).",
        anchor: "projects",
      },
      {
        title: "Chat · Issues · Files · Activity",
        text: "Fewer tabs: Activity holds what landed (with undo) and estimated usage by model, task and lane. Fetch, push and the git account live in the remote chip's menu.",
      },
      {
        title: "A composer like T3",
        text: "Attach files with the paperclip, drag and drop or paste; type @ to mention a file; pick the model and reasoning effort; the send button turns into Stop while the chat works.",
        anchor: "chat",
      },
      {
        title: "Agent settings and git accounts",
        text: "Settings choose which subscriptions agents may use, with models, effort and a soft cap. Each repo can push as its own git account, so work and personal repos don't mix.",
      },
      {
        title: "Pons on your phone",
        text: "Turn on remote access over Tailscale in Settings, then pair the Pons phone app with a QR code: chats, approvals, lanes, issues and push notifications. A cloud host you can deploy is in the repo too.",
      },
    ],
  },
  {
    version: "0.2.2",
    date: "2026-12-02",
    items: [
      {
        title: "Pons chat",
        text: "Each project has a main chat that works through Pons: it makes lanes, starts agents, reviews and lands. Small fixes it does itself in its own lane, never in your checkout. Pons events (an agent finished, checks failed) wake it on their own.",
        anchor: "chat",
      },
      {
        title: "Approvals in the chat",
        text: "When the chat or an agent wants to do something outside its lane, like running a shell command, an Allow / Deny card appears and it waits for you. Messages sent mid-turn reach it at its next step, and Stop interrupts it.",
        anchor: "chat",
      },
      {
        title: "Sessions and handoffs",
        text: "End a session and the chat lands what's ready, leaves notes on unfinished lanes and writes a summary. The next session starts fresh from a briefing, so the chat doesn't bloat. A meter shows how full its memory is.",
      },
      {
        title: "Agents you can talk to",
        text: "Every lane agent is a chat now: steer it or answer its questions from the lane page, and it picks up where it left off in the same lane.",
      },
      {
        title: "Search, Add and right-click",
        text: "Search projects and lanes (Cmd+K). The + menu clones, creates or adds a repository. Right-click a project or lane for Show in Finder, New lane, collapse and remove. Each project says whether it's remote or local.",
        anchor: "projects",
      },
      {
        title: "The pons command comes with the app",
        text: "Pons installs its command-line tool and background service from inside the app, so the app, CLI and daemon are always the same version. Costs are labelled as estimates: on a Claude subscription you aren't billed per turn.",
      },
    ],
  },
  {
    version: "0.2.1",
    date: "2026-12-02",
    items: [
      {
        title: "Updates install themselves",
        text: "Pons checks for a new version every minute, downloads it in the background and offers a one-click restart that reopens where you were. This note arriving means it worked.",
      },
      {
        title: "Notifications",
        text: "Pons tells you when an agent finishes, checks fail, a lane is ready, an approval is needed, a landing goes through or a queue run fails. Switch each kind on or off in Settings.",
      },
      {
        title: "Lane previews",
        text: "Run a lane's dev server on its own port and try the change before landing it. Pons picks the command from pons.toml or package.json.",
        anchor: "preview",
      },
      {
        title: "Change sets",
        text: "Lanes in several repos can be reviewed and landed together: every repo's checks run first, and nothing lands unless they all pass (pons set).",
      },
      {
        title: "Polish",
        text: "Window controls inside the app, quieter borders, a reason on every disabled button, Add remote for repos without one, Push right after a local landing, and agent answers shown apart from tool warnings.",
        anchor: "remote",
      },
      {
        title: "A normal installer",
        text: "Releases now include a .dmg for first installs.",
      },
    ],
  },
  {
    version: "0.2.0",
    date: "2026-12-01",
    items: [
      {
        title: "Tours",
        text: "A first-run tour, a step that connects Pons to Claude Code, Codex and others, and these what's-new notes after each update. Replay any of them from Help.",
        anchor: "help",
      },
      {
        title: "Landing queue and pull requests",
        text: "Queue lanes to land one at a time (sync, test, land, next). In PR mode, landings go out as pull requests and are squash-merged once CI passes; Publish lives here too.",
        anchor: "tab-activity",
        place: { kind: "repo", tab: "activity", section: "landed" },
      },
      {
        title: "Scopes and protected paths",
        text: "Limit which paths a lane may change, make a scope a lock between lanes, and require a human approval for protected paths. The scope chip on a lane is editable.",
        anchor: "lane-meta",
        place: { kind: "lane" },
      },
      {
        title: "Checkpoints and undo",
        text: "Every snapshot of a lane's change is a checkpoint. Undo restores one, and undo is itself undoable.",
        anchor: "checkpoints",
        place: { kind: "lane" },
      },
      {
        title: "Issues",
        text: "Issues live in the repo, work offline and sync both ways with GitHub. Start work on one and its lane is linked to it.",
        anchor: "tab-issues",
        place: { kind: "repo", tab: "issues" },
      },
      {
        title: "Cost per lane",
        text: "Tokens, dollars and time for every agent run Pons starts, per lane, agent and model.",
        anchor: "tab-activity",
        place: { kind: "repo", tab: "activity", section: "usage" },
      },
      {
        title: "Shared assets and secrets",
        text: "A library of MCP servers, skills, agents and rules that repos inherit, and a secrets broker: values stay in the keychain and agents only get references.",
        anchor: "assets",
      },
      {
        title: "Handoff notes, auto-fix and secret scanning",
        text: "Agents leave a note of what's done and what's next, failed checks can start a fixer agent, and landing scans added lines for keys and tokens.",
      },
      {
        title: "Remote access",
        text: "ponsd can serve phones and other machines over authenticated HTTP: `pons daemon serve-remote` and `pons remote token create`.",
      },
    ],
  },
  {
    version: "0.1.0",
    date: "2026-12-01",
    items: [
      {
        title: "Projects and lanes",
        text: "Every repo Pons manages, with its lanes underneath. A lane is an isolated workspace for one change, by you or an agent.",
        anchor: "projects",
      },
      {
        title: "Agents in their own lanes",
        text: "Start Claude or Codex on a task in a new lane and follow its output.",
        anchor: "new-lane",
        place: { kind: "repo" },
      },
      {
        title: "Test & land",
        text: "Review a lane intent-first, run the checks in pons.toml and land it on trunk.",
        anchor: "land",
        place: { kind: "lane" },
      },
      {
        title: "Code and history",
        text: "Browse code with who wrote each line, which model and why, and every landing with its provenance.",
        anchor: "tab-activity",
        place: { kind: "repo", tab: "activity", section: "landed" },
      },
      {
        title: "Git bridge",
        text: "Fetch and Push, plain git commits adopted automatically, and a choice of who owns trunk: the git remote or Pons.",
        anchor: "remote",
        place: { kind: "repo" },
      },
      {
        title: "Fast lanes",
        text: "Lanes are copy-on-write clones of the checkout, build output included, so a new lane is ready in about a second even on very large repos.",
      },
    ],
  },
];

/** Compare dotted versions numerically ("0.10.0" > "0.9.1"). */
export function compareVersions(a: string, b: string): number {
  const pa = a.split(/[.+-]/).map((n) => parseInt(n, 10) || 0);
  const pb = b.split(/[.+-]/).map((n) => parseInt(n, 10) || 0);
  for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
    const d = (pa[i] ?? 0) - (pb[i] ?? 0);
    if (d) return d;
  }
  return 0;
}

/** Entries newer than `lastSeen` and no newer than `current`, newest first. */
export function missedEntries(lastSeen: string, current: string): WhatsNewEntry[] {
  return WHATS_NEW.filter((e) => compareVersions(e.version, lastSeen) > 0 && compareVersions(e.version, current) <= 0)
    .sort((a, b) => compareVersions(b.version, a.version));
}

export function formatDate(date: string): string {
  const d = new Date(`${date}T12:00:00`);
  return Number.isNaN(d.getTime()) ? date : d.toLocaleDateString(undefined, { year: "numeric", month: "short", day: "numeric" });
}

/** One stacked tour: every entry's items in order, grouped by version. */
export function whatsNewSteps(entries: WhatsNewEntry[]): TourStep[] {
  return entries.flatMap((e) =>
    e.items.map((item) => ({ ...item, group: `What's new in ${e.version}`, groupNote: formatDate(e.date) })),
  );
}
