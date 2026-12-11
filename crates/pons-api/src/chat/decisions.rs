//! Decisions (L116): questions a chat leaves for the owner without stopping.
//!
//! A chat's agent (a repo's main chat or the general chat) records each
//! decision it asks the owner for: the question, 2-4 options and which one it
//! recommends. The turn goes on; the open ones stay in the chat's
//! `chat.json` (across sessions) and in [`ChatStatus::decisions`], so the app
//! can show them however far the message that asked has scrolled away.
//!
//! - **A person answers** ([`answer`]): the choice is sent to the chat as that
//!   person's ordinary message, in the same update that closes the decision,
//!   so two clicks (or a phone and the desktop at once) send one message.
//!   Taking that message back (unsend, a cleared queue) opens it again.
//! - **Or answers in the chat**, and the agent marks it ([`mark`]) with what
//!   the person said. That must point at a person's message sent after the
//!   decision was recorded, and sends nothing.
//! - A person can [`dismiss`] one; an agent can [`withdraw`] one that no
//!   longer applies. Only a person answers or dismisses.
//!
//! **Who and from where** (L138). Answering and dismissing need a person
//! named in `by` (nothing defaults to the owner) and a person's client in
//! `via`: the desktop app, a phone, `pons` in a terminal, or an MCP server
//! outside the chats and agents. An unnamed program on this computer is
//! refused. [`crate::Request`] also refuses a process whose environment
//! identifies a chat or agent before sending; this does not authenticate
//! a person against a same-user process that controls its environment.
//! Every close records its client
//! ([`Decision::closed_via`], see [`crate::via`]), and an answer's message
//! carries it in the transcript too.
//!
//! Unlike `AskUserQuestion` ([`super::approvals`]) nothing waits for a
//! decision, and an answer is only a message: it never answers a permission
//! request, approves protected paths or waives secrets.
//!
//! [`ChatStatus::decisions`]: super::ChatStatus::decisions

use std::collections::HashSet;
use std::path::Path;

use pons_core::{Actor, ActorKind};
use serde::{Deserialize, Serialize};

use crate::via::{ClientKind, Via};

use super::{
    Chat, ChatEntryKind, ChatSendOptions, ChatSent, ChatState, agents, chat_dir, now_ms,
    read_entries, read_state, send_in, status, update,
};

/// Open decisions a chat may have.
const MAX_OPEN: usize = 30;
/// Closed decisions kept (the latest).
const KEEP_CLOSED: usize = 50;
const QUESTION_MAX: usize = 400;
const LABEL_MAX: usize = 80;
const DETAIL_MAX: usize = 400;
const CONTEXT_MAX: usize = 2000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionState {
    Open,
    /// A person answered, with a click or in the chat.
    Answered,
    /// A person doesn't want to decide it.
    Dismissed,
    /// The chat took it back.
    Withdrawn,
}

impl DecisionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Answered => "answered",
            Self::Dismissed => "dismissed",
            Self::Withdrawn => "withdrawn",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DecisionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A decision to record.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NewDecision {
    /// One short question.
    pub question: String,
    /// What the owner needs to know to decide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Two to four.
    pub options: Vec<DecisionOption>,
    /// The label of the option the chat recommends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    /// Why, in a few words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A recorded decision. Everything but a person's `answer` is the agent's
/// text: clients show it as plain text.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Decision {
    /// Counts up per chat.
    pub id: u64,
    #[serde(flatten)]
    pub ask: NewDecision,
    pub state: DecisionState,
    /// What the person answered: an option's label, or their own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The person's message with the answer (its `user` entry's `seq`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<u64>,
    /// Why it was withdrawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Who recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked_by: Option<String>,
    /// Who answered, dismissed or withdrew it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_by: Option<String>,
    /// Which client closed it (L138): the desktop, a phone (with its
    /// device), the CLI, an MCP server or a remote token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_via: Option<Via>,
    /// The chat's last entry when it was recorded: messages after it can be
    /// its answer.
    #[serde(default)]
    pub after: u64,
    /// Unix milliseconds.
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<i64>,
}

/// A person's answer: one of the options, or their own words.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DecisionAnswer {
    pub id: u64,
    /// An option's label (or its number, from 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    /// Something else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Who answers, `human:<name>`: required, never assumed. Agents can't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// Which client sends it (see [`crate::via`]): required, and must be a
    /// person's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Via>,
}

/// The answered decision and the message that was sent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionSent {
    pub decision: Decision,
    #[serde(flatten)]
    pub sent: ChatSent,
}

/// One line of text: no line breaks or other control characters, so a
/// question or label can't pose as another line of the message it's quoted
/// in.
fn one_line(what: &str, text: &str, max: usize) -> Result<String, String> {
    let text = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() > max {
        return Err(format!("{what} is too long (at most {max} characters)"));
    }
    Ok(text)
}

fn optional_line(what: &str, text: Option<&str>, max: usize) -> Result<Option<String>, String> {
    Ok(text
        .map(|t| one_line(what, t, max))
        .transpose()?
        .filter(|t| !t.is_empty()))
}

impl NewDecision {
    /// Checked and tidied, or what's wrong with it.
    fn checked(&self) -> Result<Self, String> {
        let question = one_line("the question", &self.question, QUESTION_MAX)?;
        if question.is_empty() {
            return Err("a decision needs a question".into());
        }
        if !(2..=4).contains(&self.options.len()) {
            return Err(format!(
                "a decision needs 2 to 4 options, not {} ({question})",
                self.options.len()
            ));
        }
        let mut options: Vec<DecisionOption> = Vec::new();
        for o in &self.options {
            let label = one_line("an option's label", &o.label, LABEL_MAX)?;
            if label.is_empty() {
                return Err(format!("every option needs a label ({question})"));
            }
            if options.iter().any(|x| same(&x.label, &label)) {
                return Err(format!("two options are called {label:?} ({question})"));
            }
            options.push(DecisionOption {
                label,
                description: optional_line(
                    "an option's description",
                    o.description.as_deref(),
                    DETAIL_MAX,
                )?,
            });
        }
        let recommended =
            match optional_line("recommended", self.recommended.as_deref(), LABEL_MAX)? {
                None => None,
                Some(r) => Some(
                    options
                        .iter()
                        .find(|o| same(&o.label, &r))
                        .map(|o| o.label.clone())
                        .ok_or_else(|| {
                            format!("recommended must be one of the options' labels, not {r:?}")
                        })?,
                ),
            };
        let context = self.context.as_deref().map(str::trim).unwrap_or_default();
        if context.chars().count() > CONTEXT_MAX {
            return Err(format!(
                "the context is too long (at most {CONTEXT_MAX} characters)"
            ));
        }
        Ok(Self {
            question,
            context: (!context.is_empty()).then(|| context.to_owned()),
            options,
            recommended,
            reason: optional_line("the reason", self.reason.as_deref(), DETAIL_MAX)?,
        })
    }
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Who answers or dismisses (`what`), and from which client: a person,
/// named (nothing is assumed: a local process that leaves `by` out isn't the
/// owner), using a person's client.
fn person(by: Option<&str>, via: Option<&Via>, what: &str) -> Result<(String, Via), String> {
    let Some(by) = by.map(str::trim).filter(|b| !b.is_empty()) else {
        return Err(format!(
            "say who is to {what} the decision (by: human:<name>); Pons doesn't assume it's the owner"
        ));
    };
    let actor: Actor = by.parse().map_err(|e: pons_core::ParseError| e.0)?;
    if actor.kind != ActorKind::Human {
        return Err(format!("only a person can {what} a decision, not {by}"));
    }
    let Some(via) = via else {
        return Err(format!(
            "say which app is to {what} the decision (via); only a person's app can: the desktop, the phone or `pons` in their terminal"
        ));
    };
    if via.client == ClientKind::Local {
        return Err(format!(
            "only a person's app can {what} a decision (the desktop, the phone or `pons` in their terminal), not an unnamed program on this computer: {}",
            via.describe()
        ));
    }
    Ok((by.to_owned(), via.clone()))
}

/// The open decision `id`, to change.
fn open_mut(state: &mut ChatState, id: u64) -> Result<&mut Decision, String> {
    let d = state
        .decisions
        .iter_mut()
        .find(|d| d.id == id)
        .ok_or_else(|| format!("no decision {id} in this chat"))?;
    if d.state != DecisionState::Open {
        return Err(match &d.answer {
            Some(answer) => format!("decision {id} is already answered: {answer}"),
            None => format!("decision {id} is already {}", d.state.as_str()),
        });
    }
    Ok(d)
}

impl Decision {
    fn close(&mut self, state: DecisionState, by: Option<String>, via: Option<Via>) {
        self.state = state;
        self.closed_by = by;
        self.closed_via = via;
        self.closed_at = Some(now_ms());
    }
}

/// Drop all but the latest closed ones.
fn prune(state: &mut ChatState) {
    let mut closed: Vec<(i64, u64)> = state
        .decisions
        .iter()
        .filter_map(|d| d.closed_at.map(|at| (at, d.id)))
        .collect();
    closed.sort();
    let drop: HashSet<u64> = closed
        .iter()
        .take(closed.len().saturating_sub(KEEP_CLOSED))
        .map(|(_, id)| *id)
        .collect();
    state.decisions.retain(|d| !drop.contains(&d.id));
}

/// The open decisions in a state, oldest first.
pub(crate) fn open(state: &ChatState) -> Vec<Decision> {
    state
        .decisions
        .iter()
        .filter(|d| d.state == DecisionState::Open)
        .cloned()
        .collect()
}

/// The chat's open decisions, oldest first; with `all`, the latest closed
/// ones too.
pub fn list(root: &Path, all: bool) -> Vec<Decision> {
    let state = read_state(&chat_dir(root), root);
    if all { state.decisions } else { open(&state) }
}

/// Record decisions (all of them, or none if one is wrong).
pub fn add(root: &Path, new: &[NewDecision], by: Option<&str>) -> Result<Vec<Decision>, String> {
    if new.is_empty() {
        return Err("give at least one decision".into());
    }
    let new: Vec<NewDecision> = new
        .iter()
        .map(NewDecision::checked)
        .collect::<Result<_, _>>()?;
    let (added, _) = update(root, |chat| {
        let mut added = Vec::new();
        for ask in new {
            let waiting = open(&chat.state);
            if let Some(d) = waiting
                .iter()
                .find(|d| same(&d.ask.question, &ask.question))
            {
                return Err(format!(
                    "that question is already open as decision {}: {}",
                    d.id, d.ask.question
                ));
            }
            if waiting.len() >= MAX_OPEN {
                return Err(format!(
                    "{MAX_OPEN} decisions are already open; withdraw the ones that no longer matter first"
                ));
            }
            chat.state.last_decision += 1;
            let decision = Decision {
                id: chat.state.last_decision,
                ask,
                state: DecisionState::Open,
                answer: None,
                message: None,
                note: None,
                asked_by: by.map(str::to_owned),
                closed_by: None,
                closed_via: None,
                after: chat.state.last_seq,
                created_at: now_ms(),
                closed_at: None,
            };
            chat.state.decisions.push(decision.clone());
            added.push(decision);
        }
        Ok(added)
    })?;
    Ok(added)
}

/// Take back decisions that no longer apply.
pub fn withdraw(
    root: &Path,
    ids: &[u64],
    reason: Option<&str>,
    by: Option<&str>,
    via: Option<Via>,
) -> Result<Vec<Decision>, String> {
    if ids.is_empty() {
        return Err("say which decisions (ids)".into());
    }
    let reason = optional_line("the reason", reason, DETAIL_MAX)?;
    let (done, _) = update(root, |chat| {
        let mut done = Vec::new();
        for id in ids {
            let d = open_mut(&mut chat.state, *id)?;
            d.note = reason.clone();
            d.close(DecisionState::Withdrawn, by.map(str::to_owned), via.clone());
            done.push(d.clone());
        }
        prune(&mut chat.state);
        Ok(done)
    })?;
    Ok(done)
}

/// Answer a decision as a person: it closes, and the question and the choice
/// go to the chat as that person's message (queued like any other). A caller
/// must then start the chat's runner.
pub fn answer(root: &Path, answer: &DecisionAnswer) -> Result<DecisionSent, String> {
    let (by, via) = person(answer.by.as_deref(), answer.via.as_ref(), "answer")?;
    let text = answer.text.as_deref().map(str::trim).unwrap_or_default();
    let ((decision, id, queued), _) = update(root, |chat| {
        let d = open_mut(&mut chat.state, answer.id)?;
        let choice = match (answer.option.as_deref().map(str::trim), text) {
            (Some(o), "") => pick(d, o)?,
            (None, t) if !t.is_empty() => t.to_owned(),
            (None, _) => return Err("pick an option, or say something else".into()),
            (Some(_), _) => return Err("pick an option or say something else, not both".into()),
        };
        let message = format!("Decision {}: {}\nMy answer: {choice}", d.id, d.ask.question);
        let (id, queued) = send_in(
            chat,
            &ChatSendOptions {
                text: message,
                from: Some(by.clone()),
                via: Some(via.clone()),
                ..Default::default()
            },
            &by,
            Vec::new(),
        )?;
        let d = open_mut(&mut chat.state, answer.id)?;
        d.answer = Some(choice);
        d.message = Some(id);
        d.close(DecisionState::Answered, Some(by.clone()), Some(via.clone()));
        let d = d.clone();
        prune(&mut chat.state);
        Ok((d, id, queued))
    })?;
    Ok(DecisionSent {
        decision,
        sent: ChatSent {
            id,
            queued,
            status: status(root),
        },
    })
}

/// The option `given` names: its label, or its number from 1.
fn pick(d: &Decision, given: &str) -> Result<String, String> {
    let options = &d.ask.options;
    let numbered = given
        .parse::<usize>()
        .ok()
        .and_then(|n| options.get(n.checked_sub(1)?));
    options
        .iter()
        .find(|o| same(&o.label, given))
        .or(numbered)
        .map(|o| o.label.clone())
        .ok_or_else(|| {
            let labels: Vec<&str> = options.iter().map(|o| o.label.as_str()).collect();
            format!(
                "decision {} has no option {given:?}; its options are {}",
                d.id,
                labels.join(", ")
            )
        })
}

/// Close a decision without answering it, as a person.
pub fn dismiss(
    root: &Path,
    id: u64,
    by: Option<&str>,
    via: Option<&Via>,
) -> Result<Decision, String> {
    let (by, via) = person(by, via, "dismiss")?;
    let (decision, _) = update(root, |chat| {
        let d = open_mut(&mut chat.state, id)?;
        d.close(
            DecisionState::Dismissed,
            Some(by.clone()),
            Some(via.clone()),
        );
        let d = d.clone();
        prune(&mut chat.state);
        Ok(d)
    })?;
    Ok(decision)
}

/// Record that a person answered a decision in the chat. `message` is their
/// message (default: their latest one the chat has read); it must be a
/// person's, sent after the decision was recorded. Sends nothing.
pub fn mark(
    root: &Path,
    id: u64,
    answer: &str,
    message: Option<u64>,
    by: Option<&str>,
    via: Option<Via>,
) -> Result<Decision, String> {
    let answer = answer.trim();
    if answer.is_empty() {
        return Err("say what the person answered".into());
    }
    let (decision, _) = update(root, |chat| {
        let after = open_mut(&mut chat.state, id)?.after;
        let said = said_since(chat, after);
        let message = match message {
            Some(m) if said.contains(&m) => m,
            Some(m) => {
                return Err(format!(
                    "message {m} isn't a person's message sent after decision {id} was recorded"
                ));
            }
            None => *said.last().ok_or_else(|| {
                format!(
                    "no person has written since decision {id} was recorded, so it isn't answered"
                )
            })?,
        };
        let d = open_mut(&mut chat.state, id)?;
        // Their choice as the option says it, when it names one.
        d.answer = Some(pick(d, answer).unwrap_or_else(|_| answer.to_owned()));
        d.message = Some(message);
        d.close(DecisionState::Answered, by.map(str::to_owned), via.clone());
        let d = d.clone();
        prune(&mut chat.state);
        Ok(d)
    })?;
    Ok(decision)
}

/// People's messages after entry `after` that the chat has read, oldest first.
fn said_since(chat: &Chat, after: u64) -> Vec<u64> {
    let mut entries = read_entries(&chat.dir);
    if entries.first().is_none_or(|e| e.seq > after + 1) {
        // Recorded in an earlier session.
        let mut archived = super::archived_since(&chat.dir, after);
        archived.append(&mut entries);
        entries = archived;
    }
    let unsent: HashSet<u64> = entries
        .iter()
        .filter_map(|e| match e.entry {
            ChatEntryKind::MessageUnsent { id, .. } => Some(id),
            _ => None,
        })
        .collect();
    let mut seqs: Vec<u64> = entries
        .iter()
        .filter(|e| e.seq > after && !unsent.contains(&e.seq))
        .filter(|e| match &e.entry {
            ChatEntryKind::User { from, .. } => from
                .parse::<Actor>()
                .is_ok_and(|a| a.kind == ActorKind::Human),
            _ => false,
        })
        .map(|e| e.seq)
        .filter(|seq| !chat.state.queue.iter().any(|m| m.id == *seq))
        .collect();
    seqs.sort_unstable();
    seqs
}

/// `messages` were taken back before the chat read them: the decisions they
/// answered are open again.
pub(crate) fn reopen(state: &mut ChatState, messages: &[u64]) {
    for d in &mut state.decisions {
        if d.state == DecisionState::Answered && d.message.is_some_and(|m| messages.contains(&m)) {
            d.state = DecisionState::Open;
            d.answer = None;
            d.message = None;
            d.closed_by = None;
            d.closed_via = None;
            d.closed_at = None;
        }
    }
}

/// The open decisions, for a fresh session's briefing.
pub(crate) fn briefing(root: &Path) -> String {
    let open = list(root, false);
    if open.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n## Open decisions (asked in earlier sessions; the person hasn't answered)\n\n",
    );
    for d in &open {
        let labels: Vec<String> = d
            .ask
            .options
            .iter()
            .map(|o| {
                if d.ask.recommended.as_ref() == Some(&o.label) {
                    format!("{} (recommended)", o.label)
                } else {
                    o.label.clone()
                }
            })
            .collect();
        out.push_str(&format!(
            "- Decision {}, asked {}: {} Options: {}.\n",
            d.id,
            super::ago_secs(d.created_at / 1000),
            agents::clip(&d.ask.question, 300),
            labels.join("; ")
        ));
    }
    out
}

/// For `pons chat decisions`.
pub fn render(d: &Decision) -> String {
    let mut out = format!("{} {}", d.id, d.ask.question);
    match (d.state, &d.answer) {
        (DecisionState::Open, _) => {}
        (_, Some(answer)) => out.push_str(&format!("\n    {}: {answer}", d.state.as_str())),
        (_, None) => out.push_str(&format!("\n    {}", d.state.as_str())),
    }
    match (&d.closed_by, &d.closed_via) {
        (Some(by), Some(via)) => out.push_str(&format!("\n    by {by} via {}", via.describe())),
        (Some(by), None) => out.push_str(&format!("\n    by {by}")),
        (None, Some(via)) => out.push_str(&format!("\n    via {}", via.describe())),
        (None, None) => {}
    }
    if d.state == DecisionState::Open {
        for line in d.ask.context.iter().flat_map(|c| c.lines()) {
            out.push_str(&format!("\n    {line}"));
        }
        for (i, o) in d.ask.options.iter().enumerate() {
            out.push_str(&format!("\n    {}. {}", i + 1, o.label));
            if let Some(description) = &o.description {
                out.push_str(&format!(": {description}"));
            }
            if d.ask.recommended.as_ref() == Some(&o.label) {
                out.push_str(&match &d.ask.reason {
                    Some(why) => format!(" (recommended: {why})"),
                    None => " (recommended)".to_owned(),
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::tests::temp_home;

    fn root(name: &str) -> std::path::PathBuf {
        let root = temp_home().join(name);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn ask(question: &str) -> NewDecision {
        let option = |label: &str| DecisionOption {
            label: label.into(),
            description: None,
        };
        NewDecision {
            question: question.into(),
            options: vec![option("Yes"), option("No")],
            recommended: Some("yes".into()),
            ..Default::default()
        }
    }

    /// The desktop app's.
    fn app() -> Option<Via> {
        Some(Via::said(ClientKind::Desktop))
    }

    fn pick_by(id: u64, option: &str, by: &str) -> DecisionAnswer {
        DecisionAnswer {
            id,
            option: Some(option.into()),
            by: Some(by.into()),
            via: app(),
            ..Default::default()
        }
    }

    /// People's messages in the transcript.
    fn said(root: &Path) -> Vec<(String, String)> {
        read_entries(&chat_dir(root))
            .into_iter()
            .filter_map(|e| match e.entry {
                ChatEntryKind::User { text, from, .. } => Some((from, text)),
                _ => None,
            })
            .collect()
    }

    /// A message the chat has read.
    fn say(root: &Path, text: &str, from: &str) -> u64 {
        let id = crate::chat::send(
            root,
            &ChatSendOptions {
                text: text.into(),
                from: Some(from.into()),
                // The general chat's, as relayed after its checks.
                general_relay: crate::chat::general::is_general_agent(from),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        update(root, |c| {
            c.state.queue.clear();
            Ok(())
        })
        .unwrap();
        id
    }

    #[test]
    fn decisions_are_checked_before_they_are_recorded() {
        let root = root("decisions-checked");
        let bad = |f: &dyn Fn(&mut NewDecision), why: &str| {
            let mut d = ask("Pay for X?");
            f(&mut d);
            let err = add(&root, &[ask("Fine?"), d], None).unwrap_err();
            assert!(err.contains(why), "{err}");
        };
        bad(&|d| d.question = " \n".into(), "needs a question");
        bad(&|d| d.options.truncate(1), "2 to 4 options");
        bad(&|d| d.options[1].label = "YES".into(), "two options");
        bad(&|d| d.options[0].label = " ".into(), "needs a label");
        bad(&|d| d.recommended = Some("Maybe".into()), "recommended");
        bad(&|d| d.question = "x".repeat(QUESTION_MAX + 1), "too long");
        assert!(list(&root, true).is_empty(), "all or none");

        let added = add(&root, &[ask("Pay\nfor  X?"), ask("Rename Y?")], None).unwrap();
        // On one line, so it can't pose as more of the message it's quoted in.
        assert_eq!(added[0].ask.question, "Pay for X?");
        assert_eq!(added[0].ask.recommended.as_deref(), Some("Yes"));
        assert_eq!((added[0].id, added[1].id), (1, 2));
        assert_eq!(status(&root).decisions, added);
        let err = add(&root, &[ask("pay for x?")], None).unwrap_err();
        assert!(err.contains("already open as decision 1"), "{err}");
    }

    #[test]
    fn only_a_person_answers_or_dismisses() {
        let root = root("decisions-person");
        add(&root, &[ask("Pay for X?")], Some("agent:main-chat")).unwrap();
        for by in [
            "agent:main-chat",
            "agent:claude@opus",
            "agent:general-chat",
            "pons",
        ] {
            assert!(answer(&root, &pick_by(1, "Yes", by)).is_err(), "{by}");
            assert!(dismiss(&root, 1, Some(by), app().as_ref()).is_err(), "{by}");
        }
        assert_eq!(list(&root, false).len(), 1);
        assert!(said(&root).is_empty(), "nothing was sent");
        assert!(status(&root).queue.is_empty());

        let sent = answer(&root, &pick_by(1, "2", "human:me")).unwrap();
        assert_eq!(sent.decision.state, DecisionState::Answered);
        assert_eq!(sent.decision.answer.as_deref(), Some("No"));
        assert_eq!(sent.decision.message, Some(sent.sent.id));
        assert!(sent.sent.status.decisions.is_empty());
        assert_eq!(
            said(&root),
            [(
                "human:me".to_owned(),
                "Decision 1: Pay for X?\nMy answer: No".to_owned()
            )]
        );
        assert_eq!(status(&root).queue.len(), 1);
    }

    /// L138: nothing answers as the owner by default, an unnamed program
    /// can't answer, and every close says which client closed it.
    #[test]
    fn answers_need_a_named_person_and_their_app_and_record_it() {
        let root = root("decisions-via");
        add(&root, &[ask("Pay?"), ask("Rename?"), ask("Drop?")], None).unwrap();
        let unnamed = Via::local(None, Some(std::process::id()));
        for (by, via, why) in [
            (None, app(), "say who"),
            (Some(" "), app(), "say who"),
            (Some("human:me"), None, "say which app"),
            (Some("human:me"), Some(unnamed.clone()), "unnamed program"),
            (Some("agent:x"), app(), "only a person"),
        ] {
            let choice = DecisionAnswer {
                id: 1,
                option: Some("Yes".into()),
                by: by.map(str::to_owned),
                via: via.clone(),
                ..Default::default()
            };
            let err = answer(&root, &choice).unwrap_err();
            assert!(err.contains(why), "{by:?} {via:?}: {err}");
            let err = dismiss(&root, 2, by, via.as_ref()).unwrap_err();
            assert!(err.contains(why), "{by:?} {via:?}: {err}");
        }
        assert_eq!(list(&root, false).len(), 3, "nothing closed");
        assert!(said(&root).is_empty(), "nothing sent");

        // A phone, as ponsd's remote handler records it.
        let phone = Via {
            client: ClientKind::Phone,
            checked: true,
            said: None,
            device: Some("iPhone".into()),
            token: Some("ab12".into()),
            pid: None,
            program: None,
        };
        let choice = DecisionAnswer {
            via: Some(phone.clone()),
            ..pick_by(1, "Yes", "human:me")
        };
        let sent = answer(&root, &choice).unwrap();
        assert_eq!(sent.decision.closed_via.as_ref(), Some(&phone));
        let entries = read_entries(&chat_dir(&root));
        let message = entries.iter().find(|e| e.seq == sent.sent.id).unwrap();
        assert!(
            matches!(&message.entry, ChatEntryKind::User { via: Some(v), .. } if *v == phone),
            "{message:?}"
        );
        let shown = render(&sent.decision);
        assert!(
            shown.contains("by human:me via phone \"iPhone\" (token ab12)"),
            "{shown}"
        );
        assert!(
            crate::chat::render_entry(message).contains("via phone \"iPhone\""),
            "{message:?}"
        );

        let cli = Via::local(Some(&Via::said(ClientKind::Cli)), None);
        let d = dismiss(&root, 2, Some("human:me"), Some(&cli)).unwrap();
        assert_eq!(d.closed_via, Some(cli));
        let mcp = Via::said(ClientKind::Mcp);
        let d = withdraw(
            &root,
            &[3],
            None,
            Some("agent:main-chat"),
            Some(mcp.clone()),
        )
        .unwrap();
        assert_eq!(d[0].closed_via, Some(mcp));
        // It's kept, and read back.
        let all = list(&root, true);
        assert_eq!(
            all[0].closed_via.as_ref().unwrap().client,
            ClientKind::Phone
        );
        assert_eq!(all[1].closed_via.as_ref().unwrap().client, ClientKind::Cli);

        // Taking the answer back forgets where it came from.
        crate::chat::unsend(&root, sent.sent.id, Some("human:me")).unwrap();
        let reopened = &list(&root, false)[0];
        assert_eq!((reopened.id, &reopened.closed_via), (1, &None));
    }

    #[test]
    fn answering_twice_sends_one_message() {
        let root = root("decisions-twice");
        add(&root, &[ask("Pay for X?")], None).unwrap();
        let won: usize = std::thread::scope(|s| {
            let clicks: Vec<_> = (0..8)
                .map(|i| {
                    let root = &root;
                    s.spawn(move || {
                        let option = if i % 2 == 0 { "Yes" } else { "No" };
                        answer(root, &pick_by(1, option, "human:me")).is_ok()
                    })
                })
                .collect();
            clicks
                .into_iter()
                .map(|c| usize::from(c.join().unwrap()))
                .sum()
        });
        assert_eq!(won, 1);
        assert_eq!(said(&root).len(), 1);
        assert_eq!(status(&root).queue.len(), 1);
        let err = answer(&root, &pick_by(1, "Yes", "human:me")).unwrap_err();
        assert!(err.contains("already answered"), "{err}");
        assert!(dismiss(&root, 1, Some("human:me"), app().as_ref()).is_err());
        assert!(withdraw(&root, &[1], None, None, None).is_err());
    }

    #[test]
    fn taking_the_answer_back_opens_it_again() {
        let root = root("decisions-unsend");
        add(&root, &[ask("Pay for X?"), ask("Rename Y?")], None).unwrap();
        let sent = answer(&root, &pick_by(1, "Yes", "human:me")).unwrap();
        answer(&root, &pick_by(2, "Yes", "human:me")).unwrap();
        crate::chat::unsend(&root, sent.sent.id, Some("human:me")).unwrap();
        let ids = |root: &Path| -> Vec<u64> { list(root, false).iter().map(|d| d.id).collect() };
        assert_eq!(ids(&root), [1]);
        crate::chat::stop(&root, true, false).unwrap();
        assert_eq!(ids(&root), [1, 2], "the dropped queue's too");
        assert_eq!(list(&root, false)[0].answer, None);
        assert!(mark(&root, 2, "Yes", None, Some("agent:main-chat"), None).is_err());
        crate::chat::reset(&root).unwrap();
        assert!(mark(&root, 2, "Yes", None, Some("agent:main-chat"), None).is_err());
        answer(&root, &pick_by(1, "No", "human:me")).unwrap();
    }

    #[test]
    fn answers_queue_during_a_turn_and_withdrawn_ones_send_nothing() {
        let root = root("decisions-running");
        add(&root, &[ask("Pay?"), ask("Rename?")], None).unwrap();
        update(&root, |chat| {
            chat.state.running = Some(super::super::RunningTurn {
                turn: 1,
                pid: 0,
                started_at: now_ms(),
                messages: Vec::new(),
                session_id: "s".into(),
                resumed: false,
                model: None,
                effort: None,
                stop_requested: false,
                spawn_error: None,
                task: "working".into(),
                live: Some(1),
                first_line: 0,
                stop_at: None,
                sandboxed: false,
            });
            Ok(())
        })
        .unwrap();
        let sent = answer(&root, &pick_by(1, "Yes", "human:me")).unwrap();
        assert!(sent.sent.queued);
        let state = read_state(&chat_dir(&root), &root);
        assert_eq!(state.running.unwrap().turn, 1);
        assert_eq!(state.queue.len(), 1);
        assert!(state.queue[0].next_step);
        withdraw(&root, &[2], None, Some("agent:main-chat"), None).unwrap();
        assert!(
            answer(&root, &pick_by(2, "Yes", "human:me"))
                .unwrap_err()
                .contains("withdrawn")
        );
        assert!(mark(&root, 2, "Yes", None, None, None).is_err());
        assert_eq!(said(&root).len(), 1);
    }

    #[test]
    fn existing_state_and_status_without_decisions_still_load() {
        let root = root("decisions-legacy");
        say(&root, "hello", "human:me");
        let state = read_state(&chat_dir(&root), &root);
        let mut json = serde_json::to_value(&state).unwrap();
        json.as_object_mut().unwrap().remove("decisions");
        json.as_object_mut().unwrap().remove("last_decision");
        std::fs::write(
            chat_dir(&root).join("chat.json"),
            serde_json::to_vec(&json).unwrap(),
        )
        .unwrap();
        assert!(status(&root).decisions.is_empty());
        let old_status = serde_json::to_value(status(&root)).unwrap();
        assert!(old_status.get("decisions").is_none());
        let loaded: super::super::ChatStatus = serde_json::from_value(old_status).unwrap();
        assert!(loaded.decisions.is_empty());
        assert_eq!(add(&root, &[ask("Pay?")], None).unwrap()[0].id, 1);
        assert_eq!(said(&root).len(), 1);
    }

    #[test]
    fn open_ones_survive_a_new_session() {
        let root = root("decisions-sessions");
        add(&root, &[ask("Pay for X?"), ask("Rename Y?")], None).unwrap();
        dismiss(&root, 2, Some("human:me"), app().as_ref()).unwrap();
        crate::chat::reset(&root).unwrap();
        let open = status(&root).decisions;
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].ask.question, "Pay for X?");
        let text = briefing(&root);
        assert!(
            text.contains("Decision 1") && text.contains("Yes (recommended); No"),
            "{text}"
        );
        assert!(!text.contains("Rename Y?"), "{text}");
        // One asked in an earlier session can be answered in this one.
        let m = say(&root, "yes to X", "human:me");
        let d = mark(&root, 1, "yes", None, Some("agent:main-chat"), None).unwrap();
        assert_eq!((d.answer.as_deref(), d.message), (Some("Yes"), Some(m)));
        assert_eq!(briefing(&root), "");
        assert_eq!(add(&root, &[ask("Again?")], None).unwrap()[0].id, 3);
    }

    #[test]
    fn marking_needs_what_a_person_said_since() {
        let root = root("decisions-mark");
        let early = say(&root, "hello", "human:me");
        add(&root, &[ask("Pay for X?"), ask("Rename Y?")], None).unwrap();
        let agent = Some("agent:main-chat");
        assert!(
            mark(&root, 1, "Yes", None, agent, None).is_err(),
            "nobody wrote"
        );
        assert!(mark(&root, 1, "Yes", Some(early), agent, None).is_err());
        let other = say(&root, "[From the general chat] yes", "agent:general-chat");
        assert!(
            mark(&root, 1, "Yes", None, agent, None).is_err(),
            "an agent"
        );
        assert!(mark(&root, 1, "Yes", Some(other), agent, None).is_err());
        // Sent, but the chat hasn't read it yet.
        let options = ChatSendOptions {
            text: "A for the first".into(),
            from: Some("human:me".into()),
            ..Default::default()
        };
        let queued = crate::chat::send(&root, &options).unwrap().id;
        assert!(mark(&root, 1, "Yes", Some(queued), agent, None).is_err());
        update(&root, |c| {
            c.state.queue.clear();
            Ok(())
        })
        .unwrap();
        let before = said(&root).len();
        let d = mark(&root, 1, "Yes", Some(queued), agent, None).unwrap();
        assert_eq!(d.state, DecisionState::Answered);
        assert_eq!(d.message, Some(queued));
        assert_eq!(said(&root).len(), before, "marking sends nothing");
        assert!(status(&root).queue.is_empty());
        let d = withdraw(&root, &[2], Some("we dropped Y"), agent, None).unwrap();
        assert_eq!(d[0].state, DecisionState::Withdrawn);
        assert!(list(&root, false).is_empty());
        assert_eq!(list(&root, true).len(), 2);
    }

    #[test]
    fn the_policy_keeps_answering_for_people() {
        use crate::chat::approvals::{Decision as Verdict, Requester, decide};
        let root = root("decisions-policy");
        let chat = Requester::Chat {
            lanes_dir: root.clone(),
        };
        let agent = Requester::Agent {
            lane: "x".into(),
            lane_path: root.clone(),
            scope: Vec::new(),
        };
        let says = |who: &Requester, tool: &str| {
            let tool = format!("mcp__pons__{tool}");
            // Not even when someone always allowed it.
            let always = std::slice::from_ref(&tool);
            decide(&root, who, &tool, &serde_json::json!({}), always)
        };
        for tool in ["pons_decision_answer", "pons_decision_dismiss"] {
            for who in [&chat, &agent] {
                assert!(matches!(says(who, tool), Verdict::Deny(_)), "{tool}");
            }
        }
        for tool in crate::chat::approvals::DECISION_TOOLS {
            assert_eq!(says(&chat, tool), Verdict::Allow, "{tool}");
            assert!(matches!(says(&agent, tool), Verdict::Deny(_)), "{tool}");
        }
        assert_eq!(says(&chat, "pons_decisions"), Verdict::Allow);
    }
}
