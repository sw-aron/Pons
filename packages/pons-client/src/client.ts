import type {
  ApprovalMode,
  ChatAgentOptions,
  ChatChoice,
  AgentChatLog,
  GithubAppStatus,
  AgentLog,
  AgentName,
  AgentRun,
  AgentSent,
  AttachmentInput,
  Approval,
  ChatApproval,
  ChatEnded,
  ChatLog,
  ChatThreads,
  ChatOpened,
  ChatSent,
  ChatUnsent,
  ChatAttachmentData,
  ChatSession,
  ChatSessionView,
  ChatStatus,
  CostReport,
  ExitState,
  ShellCommand,
  ShellOutput,
  ChatTaskStopped,
  HandoffNote,
  Issue,
  IssueEdit,
  IssueState,
  LandOutcome,
  Landing,
  LaneView,
  NotifyKind,
  NotifyKindSetting,
  DeviceList,
  PairedDevice,
  PairedDeviceList,
  PushDevice,
  RemovedDevice,
  QueueEntry,
  RemoteStatus,
  RepoEntry,
  Review,
  SyncOutcome,
  TestOutcome,
  TestedLanding,
  WhoAmI,
  Decision,
  DecisionSent,
  DecisionChoice,
  SecretAnswered,
  SecretRequest,
  SecretFillInput,
  GeneralWatch,
  StorageSummary,
} from "./types";

/**
 * What an app needs from a Pons backend. Method names and shapes follow
 * `api` in apps/desktop/src/api.ts. `repo` is the repo's path on the host
 * (the key the daemon uses).
 */
export interface PonsClient {
  /** Owner-only conversation catalog, unavailable in the demo. */
  threads?: ChatThreads;
  /** Projects this backend serves. */
  repos(): Promise<RepoEntry[]>;
  remote(repo: string): Promise<RemoteStatus>;
  /** What lanes take on the host's disk (`pons storage`); read-only here. */
  storage(repo: string): Promise<StorageSummary>;

  lanes(repo: string): Promise<LaneView[]>;
  review(repo: string, lane: string): Promise<Review>;
  laneNew(repo: string, name: string, intent: string): Promise<LaneView>;
  laneDescribe(repo: string, lane: string, intent: string): Promise<LaneView>;
  laneRemove(repo: string, lane: string): Promise<unknown>;
  /** Move a lane onto the latest trunk. `null` syncs every lane. */
  sync(repo: string, lane: string | null): Promise<SyncOutcome>;
  /** Run the configured checks. */
  test(repo: string, lane: string): Promise<TestOutcome>;
  land(repo: string, lane: string): Promise<LandOutcome>;
  /** Run checks, then land if they all pass. */
  landTested(repo: string, lane: string): Promise<TestedLanding>;
  log(repo: string, limit?: number): Promise<Landing[]>;
  /** Approve a lane's protected paths. A person's action: needs an admin token (owner). */
  /** `review`: what the person was shown; refused if the lane changed since. */
  approve(repo: string, lane: string, review?: Review): Promise<Approval>;
  note(repo: string, lane: string): Promise<HandoffNote | null>;
  queue(repo: string): Promise<QueueEntry[]>;
  queueAdd(repo: string, lanes: string[]): Promise<QueueEntry[]>;
  queueRemove(repo: string, lane: string): Promise<QueueEntry[]>;
  cost(repo: string, lane?: string | null, sinceDays?: number | null): Promise<CostReport>;

  /** Agent runs, for one repo or (null) all of them. */
  agents(repo: string | null): Promise<AgentRun[]>;
  agentLog(repo: string, lane: string): Promise<AgentLog>;
  agentStop(repo: string, lane: string): Promise<AgentRun>;
  agentStart(repo: string, lane: string, task: string, agent: AgentName | null, model?: string | null): Promise<AgentRun>;
  /** A lane agent's chat (#67). */
  agentChatLog(repo: string, lane: string, opts?: { since?: number; limit?: number }): Promise<AgentChatLog>;
  agentSend(repo: string, lane: string, text: string): Promise<AgentSent>;

  /** The repo's main chat (M8). */
  chatLog(repo: string, opts?: { since?: number; limit?: number }): Promise<ChatLog>;
  /**
   * Open the main chat: the host creates its session if there's none and returns the last
   * entries. Never starts the agent; the first `chatSend` does (#128).
   */
  chatOpen(repo: string, opts?: { limit?: number }): Promise<ChatOpened>;
  chatStatus(repo: string): Promise<ChatStatus>;
  /**
   * Send a message. Attachments' `[Image #n]` / `[File #n: name]` tokens in
   * the text refer to them by position (#156, see `attachmentRefs`).
   */
  chatAgentOptions(repo: string): Promise<ChatAgentOptions>;
  chatSend(repo: string, text: string, attachments?: AttachmentInput[], choice?: ChatChoice): Promise<ChatSent>;
  /**
   * Take back a queued message (#183) that no turn has yet, including one
   * sent mid-turn that waits for the turn's next step (L103). The host
   * refuses one the running turn already has. Returns the message (text and
   * attachments) so it can go back in the composer (Edit).
   */
  chatUnsend(repo: string, id: number): Promise<ChatUnsent>;
  /**
   * Read back a file stored with message `message` (#199), by its place in
   * the message (from 0), never by path: an image as a small thumbnail (at
   * most `max` px on the long edge, default 320), or with `full` the stored
   * file (any type, e.g. to put it back in the composer on Edit).
   */
  chatAttachment(
    repo: string,
    message: number,
    index: number,
    opts?: { full?: boolean; max?: number },
  ): Promise<ChatAttachmentData>;
  /** `background` also stops the chat's background tasks (#163). */
  chatStop(repo: string, clearQueue?: boolean, background?: boolean): Promise<ChatStatus>;
  /** Start over without a handoff (forgets the session). */
  chatReset(repo: string): Promise<ChatStatus>;
  /** End the session with a handoff: the chat writes a summary and notes, then a new session starts (#69). */
  chatEnd(repo: string): Promise<ChatEnded>;
  chatSessions(repo: string): Promise<ChatSession[]>;
  chatShow(repo: string, id: number): Promise<ChatSessionView>;
  /** Pending approvals (or all kept), from the chat and lane agents. */
  chatApprovals(repo: string, all?: boolean): Promise<ChatApproval[]>;
  /** A person's answer. Recorded as `human:<device>` by the host, whatever the client says. */
  chatAnswer(repo: string, request: Pick<ChatApproval, "id" | "created_at">, allow: boolean, always?: boolean): Promise<ChatApproval>;
  /**
   * Run a shell command on the host as the person (`!`, a code block's Run here; #147), in the repo root, or the
   * lane for `lane`'s agent chat. Its output streams into that chat's transcript. Needs an admin token (owner).
   */
  chatRun(repo: string, command: string, lane?: string | null): Promise<ShellCommand>;
  chatRunStop(repo: string, id: number, lane?: string | null): Promise<ShellCommand>;
  /** A command's output (the last 1 MB) and state. */
  chatRunOutput(repo: string, id: number, lane?: string | null): Promise<ShellOutput>;
  /**
   * Stop one of the chat's background commands (L136 part 2b) by its task id (or its call's `tool_use_id`): Claude
   * Code is asked to stop it, and the task shows `stopping` until it ends. The turn keeps going. Needs an admin token
   * (owner), like `!`.
   */
  chatTaskStop(repo: string, id: string): Promise<ChatTaskStopped>;
  /** The owner's choice of approval mode (#144); "default" follows the agent settings. Needs owner. */
  chatMode(repo: string, mode: ApprovalMode | "default"): Promise<ChatStatus>;
  /** Ask about the open card, or explicitly answer with an option or custom text. */
  decisionAnswer(repo: string, id: number, choice: DecisionChoice): Promise<DecisionSent>;
  /** Close a decision unanswered; nothing is sent. */
  decisionDismiss(repo: string, id: number): Promise<Decision>;
  /** Request metadata across the project's chats, including lane agents. Never values. */
  chatSecrets(repo: string): Promise<SecretRequest[]>;
  /**
   * Save the secret a request (L120) asks for, into the host's keychain. The value goes in this one request and is
   * never returned or kept. Needs the owner (`secrets`).
   */
  chatSecretFill(repo: string, fill: SecretFillInput): Promise<SecretAnswered>;
  /** Turn a secret request down; the agent is told. */
  chatSecretDecline(repo: string, id: number): Promise<SecretAnswered>;
  /** Delete the secret saved from a request: no command gets it any more. */
  chatSecretDelete(repo: string, id: number): Promise<SecretAnswered>;
  /** Stop the general chat's watches (L112): one (`id`), some repos, or all. Returns those left. */
  generalUnwatch(opts: { id?: number; repos?: string[]; all?: boolean }): Promise<GeneralWatch[]>;

  /** The project's queued exit (#129), or null. Also in `chatStatus().exit`. */
  exitStatus(repo: string): Promise<ExitState | null>;
  /** Queue an exit: a person's action (maintainer). Recorded as `human:<device>` by the host. */
  exitQueue(repo: string): Promise<ExitState>;
  /** Cancel an exit that's still waiting, or dismiss one that ended (null). */
  exitCancel(repo: string): Promise<ExitState | null>;
  /** Answer a question (AskUserQuestion, #157): question text -> answer; null dismisses it unanswered. */
  chatReply(repo: string, request: Pick<ChatApproval, "id" | "created_at">, answers: Record<string, string> | null): Promise<ChatApproval>;

  issues(repo: string, state: IssueState | null): Promise<Issue[]>;
  issue(repo: string, key: string): Promise<Issue>;
  issueNew(repo: string, title: string, body: string, labels?: string[]): Promise<Issue>;
  issueEdit(repo: string, key: string, edit: IssueEdit): Promise<Issue>;
  issueComment(repo: string, key: string, body: string): Promise<Issue>;

  notifyList(): Promise<NotifyKindSetting[]>;
  /** The host's machines and their check runs (#134). Read only: adding, removing and routing are host-only. */
  devices(): Promise<DeviceList>;
  notifySet(kind: NotifyKind, enabled: boolean): Promise<NotifyKindSetting[]>;

  /** The host's Pons GitHub App, read-only (#135). */
  githubAppStatus(): Promise<GithubAppStatus>;

  /** Who this device is (token name, scope, role). */
  whoami(): Promise<WhoAmI>;
  /** Turn on pushes to this phone (an Expo push token). */
  pushRegister(expoToken: string, platform: string | null): Promise<PushDevice>;
  pushUnregister(expoToken: string): Promise<{ removed: number }>;
  pushDevices(): Promise<PushDevice[]>;
  pushTest(): Promise<{ sent: number }>;

  /** Paired devices (#146): all of them for the owner, else just this one. */
  pairedDevices(): Promise<PairedDeviceList>;
  /** Rename a device (itself, or any with an admin token). */
  pairedDeviceRename(id: string, name: string): Promise<PairedDevice>;
  /** Change a device's access (admin token). */
  pairedDeviceScope(id: string, scope: PairedDevice["scope"]): Promise<PairedDevice>;
  /** Revoke a device's token and forget its pushes (itself, or any with an admin token). */
  pairedDeviceRemove(id: string): Promise<RemovedDevice>;
}
