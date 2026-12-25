//! What waits for the owner across projects (L119): the pending approvals
//! and questions of every registered repo's main chat and lane agents, and
//! the general chat's own, for the cards in the app's General chat and on its
//! Decisions page. They aren't decisions (`super::decisions`): those block
//! nothing, and neither list holds or closes the other's. Open secret
//! requests (L120) wait there too, from the same chats: their names and
//! reasons, never a value.
//!
//! This only reads. An answer is the ordinary `Request::ChatAnswer` (a
//! secret: `Request::ChatSecretFill` or `ChatSecretDecline`), sent to the
//! repo that asked: there is no second way to approve or fill one in and no
//! copy of their state. Nothing here reaches the general chat's agent: it isn't
//! an MCP tool or a CLI command, and nothing is added to a transcript, a
//! queue or a briefing. Approval ids count up per chat, so clients tell
//! approvals apart by repo, lane, id and `created_at`.

use std::path::{Path, PathBuf};

use pons_core::notify::Notification;
use serde::{Deserialize, Serialize};

use super::approvals::{self, Approval};
use super::secrets::{self, SecretRequest};
use super::{ChatState, chat_dir, general, now_ms};

/// The owner is told once when an unanswered approval has this long left.
pub const WARN_BEFORE_MS: i64 = 5 * 60 * 1000;

/// A registered repo and what waits for the owner in it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectWaiting {
    /// Where to send the answers: the repo as it's registered.
    pub repo: String,
    pub name: String,
    /// Its chat's and lane agents' pending approvals, oldest first.
    pub approvals: Vec<Approval>,
    /// Its chat's and lane agents' open secret requests (L120), oldest
    /// first: filled in or declined against `repo`, as from their cards.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_requests: Vec<SecretRequest>,
    /// This machine's time (unix milliseconds), with `approvals` and
    /// `secret_requests`: they expire
    /// by it, and the app may be on another machine (L117).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_now: Option<i64>,
    /// Why they couldn't be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn canonical(p: &Path) -> PathBuf {
    pons_platform::paths::canonicalize(p).unwrap_or_else(|_| p.to_owned())
}

/// The pending approvals of the chat at `root`. Unlike the chat's own reads,
/// a state file that can't be read is an error rather than an unused chat.
fn pending(root: &Path) -> Result<Vec<Approval>, String> {
    if !root.is_dir() {
        return Err("its folder is missing".into());
    }
    let root = canonical(root);
    let text = match std::fs::read_to_string(chat_dir(&root).join("chat.json")) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("reading its chat: {e}")),
    };
    let state =
        serde_json::from_str::<ChatState>(&text).map_err(|e| format!("reading its chat: {e}"))?;
    // Filter stale requests from this snapshot without taking a project's
    // write lock: one stalled writer must not hide every other project.
    // The project's normal expiry path records the transcript outcome.
    Ok(approvals::pending(&state))
}

/// What waits in the chat at `root`, listed as `repo`; `secrets`: every
/// open secret request on this computer, of which its own are taken.
fn project(root: &Path, repo: String, name: String, secrets: &[SecretRequest]) -> ProjectWaiting {
    let (approvals, error) = match pending(root) {
        Ok(approvals) => (approvals, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    let secret_requests: Vec<SecretRequest> =
        secrets.iter().filter(|r| r.is_for(root)).cloned().collect();
    ProjectWaiting {
        repo,
        name,
        host_now: (!approvals.is_empty() || !secret_requests.is_empty()).then(now_ms),
        approvals,
        secret_requests,
        error,
    }
}

/// What waits in each of `repos` (registered path and name). One that can't
/// be read says why and leaves the others alone.
fn collect(repos: Vec<(String, String)>) -> Vec<ProjectWaiting> {
    let secrets = secrets::open_all();
    repos
        .into_iter()
        .map(|(repo, name)| project(&PathBuf::from(&repo), repo, name, &secrets))
        .collect()
}

fn registered() -> Result<Vec<(String, String)>, String> {
    Ok(pons_core::registry::list()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|r| (r.path, r.name))
        .collect())
}

/// `Request::GeneralWaiting`: every registered repo and what waits in it,
/// then the general chat (as [`general::GENERAL_ID`], if it's been used).
pub fn all() -> Result<Vec<ProjectWaiting>, String> {
    let mut projects = collect(registered()?);
    projects.extend(general_waiting());
    Ok(projects)
}

/// What the general chat itself waits for.
fn general_waiting() -> Option<ProjectWaiting> {
    let workspace = general::dir();
    if !workspace.is_dir() {
        return None;
    }
    Some(project(
        &workspace,
        general::GENERAL_ID.into(),
        "General".into(),
        &secrets::open_all(),
    ))
}

/// An approval that's about to expire.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Expiring {
    /// Which one: repo, id and when it was asked.
    pub key: (String, u64, i64),
    /// Unix milliseconds.
    pub expires_at: i64,
    pub notification: Notification,
}

fn expiring_in(projects: &[ProjectWaiting], now: i64) -> Vec<Expiring> {
    projects
        .iter()
        .flat_map(|p| p.approvals.iter().map(move |a| (p, a)))
        .filter(|(_, a)| {
            let left = a.expires_at - now;
            // One that never had longer was announced when it was asked.
            left > 0 && left <= WARN_BEFORE_MS && a.expires_at - a.created_at > WARN_BEFORE_MS
        })
        .map(|(p, a)| {
            let mut notification = pons_core::push::chat_approval_notification(
                &p.repo,
                &p.name,
                &a.category,
                &a.tool,
                &a.requester,
                a.lane.as_deref(),
            );
            let minutes = (a.expires_at - now + 59_999) / 60_000;
            notification.body = format!(
                "Expires in {minutes} minute{}. {}",
                if minutes == 1 { "" } else { "s" },
                notification.body
            );
            Expiring {
                key: (p.repo.clone(), a.id, a.created_at),
                expires_at: a.expires_at,
                notification,
            }
        })
        .collect()
}

/// The approvals with [`WARN_BEFORE_MS`] or less left at `now`, in every
/// registered repo and the general chat.
pub(crate) fn expiring(now: i64) -> Vec<Expiring> {
    let mut projects = collect(registered().unwrap_or_default());
    projects.extend(general_waiting());
    expiring_in(&projects, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::approvals::{ApprovalAnswer, ApprovalRequest, ApprovalStatus};
    use crate::chat::{read_state, tests::temp_home};
    use serde_json::json;

    fn repo(name: &str) -> PathBuf {
        let root = temp_home().join(name);
        std::fs::create_dir_all(&root).unwrap();
        canonical(&root)
    }

    fn entry(root: &Path) -> (String, String) {
        (
            root.to_string_lossy().into_owned(),
            root.file_name().unwrap().to_string_lossy().into_owned(),
        )
    }

    fn ask(root: &Path, category: &str, lane: Option<&str>) -> Approval {
        let question = category == "question";
        approvals::request(
            root,
            &ApprovalRequest {
                category: category.into(),
                tool: if question { "AskUserQuestion" } else { "Bash" }.into(),
                input: if question {
                    json!({ "questions": [{ "question": "Ship it?", "options": [{ "label": "Yes" }] }] })
                } else {
                    json!({ "command": "npm install" })
                },
                summary: "run `npm install`".into(),
                requester: if lane.is_some() { "agent" } else { "chat" }.into(),
                lane: lane.map(str::to_owned),
                waiter_pid: std::process::id(),
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn yes(id: u64) -> ApprovalAnswer {
        ApprovalAnswer {
            id,
            allow: true,
            by: Some("human:me".into()),
            ..Default::default()
        }
    }

    /// Two projects with the same approval id: answering one settles that
    /// one, in both places, and leaves the other alone.
    #[test]
    fn lists_every_project_and_an_answer_settles_only_its_own() {
        let (a, b) = (repo("waiting-a"), repo("waiting-b"));
        let in_a = ask(&a, "tool", None);
        ask(&a, "question", Some("fix"));
        let in_b = ask(&b, "secrets", Some("keys"));
        assert_eq!(in_a.id, in_b.id, "ids repeat between projects");
        let look = || collect(vec![entry(&a), entry(&b)]);

        let found = look();
        assert_eq!(found[0].approvals.len(), 2);
        assert_eq!(found[0].approvals[1].lane.as_deref(), Some("fix"));
        assert_eq!(
            found[0].approvals[0].input,
            json!({ "command": "npm install" })
        );
        assert_eq!(found[1].approvals[0].category, "secrets");

        approvals::answer(Path::new(&found[1].repo), &yes(in_b.id)).unwrap();
        let found = look();
        assert!(found[1].approvals.is_empty());
        assert_eq!(found[0].approvals.len(), 2, "same id, other project");
        assert_eq!(
            approvals::get(&b, in_b.id).unwrap().status,
            ApprovalStatus::Allowed,
            "the project's own state: there's no copy"
        );
        // A late or second click.
        let late = approvals::answer(&b, &yes(in_b.id)).unwrap_err();
        assert!(late.contains("already answered"), "{late}");
    }

    #[test]
    fn both_choices_from_general_keep_the_project_cards_rule_scope() {
        temp_home();
        let _general = crate::chat::tests::general_lock();
        let ws = general::ensure().unwrap();
        let general_before = read_state(&chat_dir(&ws), &ws);
        for lane in [None, Some("worker")] {
            for always in [false, true] {
                let tag = format!("waiting-choice-{}-{always}", lane.unwrap_or("chat"));
                let a = repo(&format!("{tag}-a"));
                let b = repo(&format!("{tag}-b"));
                let wanted = ask(&a, "tool", lane);
                let other = ask(&b, "tool", lane);
                assert_eq!(wanted.id, other.id);
                let found = collect(vec![entry(&a), entry(&b)]);
                let shown = &found[0].approvals[0];
                approvals::answer(
                    Path::new(&found[0].repo),
                    &ApprovalAnswer {
                        always,
                        asked_at: Some(shown.created_at),
                        ..yes(shown.id)
                    },
                )
                .unwrap();
                assert!(approvals::list(&a, false).is_empty());
                assert!(collect(vec![entry(&a)])[0].approvals.is_empty());
                assert_eq!(
                    approvals::get(&b, other.id).unwrap().status,
                    ApprovalStatus::Pending
                );
                assert!(approvals::always_allowed(&b, lane).is_empty());
                let saved = approvals::always_allowed(&a, lane);
                assert_eq!(
                    saved,
                    if always {
                        vec!["Bash".to_owned()]
                    } else {
                        vec![]
                    }
                );
                let other_scope = if lane.is_some() { None } else { Some("worker") };
                assert!(approvals::always_allowed(&a, other_scope).is_empty());
                assert!(approvals::always_allowed(&a, Some("another-worker")).is_empty());

                // Preserve the project card's existing tool-wide semantics:
                // Always is not a command or prefix rule; Once saves nothing.
                let requester = match lane {
                    Some(lane) => approvals::Requester::Agent {
                        lane: lane.into(),
                        lane_path: a.join(lane),
                        scope: vec![],
                    },
                    None => approvals::Requester::Chat {
                        lanes_dir: a.join("lanes"),
                    },
                };
                let next = approvals::decide(
                    &a,
                    &requester,
                    "Bash",
                    &json!({ "command": "npm run build" }),
                    &saved,
                );
                assert_eq!(matches!(next, approvals::Decision::Allow), always);
            }
        }
        let general_after = read_state(&chat_dir(&ws), &ws);
        assert_eq!(general_before.always_allow, general_after.always_allow);
        assert_eq!(general_before.lane_always, general_after.lane_always);
        assert_eq!(general_before.approvals, general_after.approvals);
    }

    #[test]
    fn a_broken_or_missing_project_leaves_the_others() {
        let (ok, broken) = (repo("waiting-ok"), repo("waiting-broken"));
        ask(&ok, "tool", None);
        ask(&broken, "tool", None);
        std::fs::write(chat_dir(&broken).join("chat.json"), "{ not json").unwrap();
        let gone = temp_home().join("waiting-gone");
        let found = collect(vec![entry(&gone), entry(&broken), entry(&ok)]);
        assert!(found[0].error.as_ref().unwrap().contains("missing"));
        assert!(
            found[1]
                .error
                .as_ref()
                .unwrap()
                .contains("reading its chat")
        );
        assert!(found[2].error.is_none());
        assert_eq!(found[2].approvals.len(), 1);
        let left = std::fs::read_to_string(chat_dir(&broken).join("chat.json")).unwrap();
        assert_eq!(left, "{ not json", "looking changes nothing");
    }

    /// What expires comes with the time it expires by.
    #[test]
    fn says_what_time_it_is_here() {
        let root = repo("waiting-time");
        let quiet = serde_json::to_value(&collect(vec![entry(&root)])[0]).unwrap();
        assert_eq!(quiet.get("host_now"), None, "{quiet}");
        assert_eq!(crate::chat::status(&root).host_now, None);
        let a = ask(&root, "tool", None);
        let before = now_ms();
        let said = [
            collect(vec![entry(&root)])[0].host_now.unwrap(),
            crate::chat::status(&root).host_now.unwrap(),
        ];
        let after = now_ms();
        for now in said {
            assert!((before..=after).contains(&now), "{before} {now} {after}");
            assert!(a.created_at <= now && now < a.expires_at);
        }
    }

    #[test]
    fn expired_ones_clear_and_say_so() {
        let root = repo("waiting-expired");
        let a = ask(&root, "tool", None);
        crate::chat::update(&root, |chat| {
            chat.state.approvals[0].expires_at = now_ms() - 1;
            Ok(())
        })
        .unwrap();
        assert!(collect(vec![entry(&root)])[0].approvals.is_empty());
        assert_eq!(
            approvals::get(&root, a.id).unwrap().status,
            ApprovalStatus::Expired
        );
        let late = approvals::answer(&root, &yes(a.id)).unwrap_err();
        assert!(late.contains("expired"), "{late}");
    }

    #[test]
    fn a_locked_project_does_not_block_the_list_or_rewrite_state() {
        let root = repo("waiting-locked");
        ask(&root, "tool", None);
        crate::chat::update(&root, |chat| {
            chat.state.approvals[0].expires_at = now_ms() - 1;
            Ok(())
        })
        .unwrap();
        let path = chat_dir(&root).join("chat.json");
        let before = std::fs::read(&path).unwrap();
        let lock = std::fs::File::options()
            .write(true)
            .open(chat_dir(&root).join("lock"))
            .unwrap();
        lock.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || tx.send(collect(vec![entry(&root)])));
        let result = rx.recv_timeout(std::time::Duration::from_secs(2));
        drop(lock);
        worker.join().unwrap().ok();
        assert!(result.unwrap()[0].approvals.is_empty());
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    /// The id the owner saw can't be taken by another request (a chat's
    /// state started over): the answer says when it was asked.
    #[test]
    fn an_answer_never_applies_to_another_approval() {
        let root = repo("waiting-again");
        let seen = ask(&root, "tool", None);
        std::fs::remove_file(chat_dir(&root).join("chat.json")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let other = ask(&root, "secrets", Some("x"));
        assert_eq!(seen.id, other.id);
        let mut answer = yes(seen.id);
        answer.asked_at = Some(seen.created_at);
        let e = approvals::answer(&root, &answer).unwrap_err();
        assert!(e.contains("already answered or expired"), "{e}");
        assert_eq!(
            approvals::get(&root, other.id).unwrap().status,
            ApprovalStatus::Pending
        );
        answer.asked_at = Some(other.created_at);
        approvals::answer(&root, &answer).unwrap();
    }

    /// Looking tells the general agent nothing, and its identity answers
    /// nothing.
    #[test]
    fn the_general_agent_hears_nothing_and_answers_nothing() {
        let _general = crate::chat::tests::general_lock();
        let root = repo("waiting-general");
        let (a, q) = (ask(&root, "tool", None), ask(&root, "question", None));
        let ws = general::ensure().unwrap();
        let before = read_state(&chat_dir(&ws), &ws);
        collect(vec![entry(&root)]);
        let after = read_state(&chat_dir(&ws), &ws);
        assert_eq!(before.approvals, after.approvals);
        assert!(!after.queue.iter().any(|m| m.text.contains("npm install")));
        assert!(!general::briefing(&ws).text.contains("npm install"));

        for by in ["agent:general-chat", "agent:general-chat@opus"] {
            for allow in [true, false] {
                for id in [a.id, q.id] {
                    let e = approvals::answer(
                        &root,
                        &ApprovalAnswer {
                            id,
                            allow,
                            by: Some(by.into()),
                            answers: (id == q.id && allow)
                                .then(|| [("1".to_owned(), "Yes".to_owned())].into()),
                            ..Default::default()
                        },
                    )
                    .unwrap_err();
                    assert!(e.contains("only a person"), "{e}");
                }
            }
        }
        // Its tools: refused by the policy in its own chat, even when
        // "always allowed".
        let me = approvals::Requester::Chat {
            lanes_dir: ws.clone(),
        };
        for tool in ["pons_chat_answer", "pons_chat_reply", "pons_approve"] {
            let tool = format!("mcp__pons__{tool}");
            let input = json!({ "repo": root, "id": a.id, "answer": "allow" });
            assert!(matches!(
                approvals::decide(&ws, &me, &tool, &input, std::slice::from_ref(&tool)),
                approvals::Decision::Deny(_)
            ));
        }
        // A message to the project's chat isn't an approval (here as the
        // machine General lives on relays it, checked there).
        crate::chat::send(
            &root,
            &crate::chat::ChatSendOptions {
                text: "[From the general chat] Yes, allow it.".into(),
                from: Some("agent:general-chat".into()),
                general_relay: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(collect(vec![entry(&root)])[0].approvals.len(), 2);
    }

    /// The Decisions page shows both, but they stay different things: what
    /// handles decisions can't see, answer or close an approval with the
    /// same id, nor the other way round.
    #[test]
    fn approvals_are_never_decisions() {
        use crate::chat::decisions::{self, DecisionAnswer, DecisionOption, NewDecision};
        let root = repo("waiting-decisions");
        let (a, q) = (
            ask(&root, "tool", None),
            ask(&root, "question", Some("fix")),
        );
        let untouched = approvals::list(&root, true);
        let me = Some("human:me");
        let app = Some(crate::via::Via::said(crate::via::ClientKind::Desktop));
        let choose = |id: u64| DecisionAnswer {
            id,
            option: Some("Yes".into()),
            text: None,
            by: Some("human:me".into()),
            via: Some(crate::via::Via::said(crate::via::ClientKind::Desktop)),
            ..Default::default()
        };
        // A message from the person to point a mark at.
        let sent = crate::chat::send(
            &root,
            &crate::chat::ChatSendOptions {
                text: "Yes".into(),
                from: Some("human:me".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(decisions::list(&root, true).is_empty());
        assert!(crate::chat::status(&root).decisions.is_empty());
        assert!(decisions::briefing(&root).is_empty());
        for id in [a.id, q.id] {
            assert!(decisions::answer(&root, &choose(id)).is_err());
            assert!(decisions::dismiss(&root, id, me, app.as_ref()).is_err());
            assert!(decisions::mark(&root, id, "Yes", Some(sent.id), None, None).is_err());
            assert!(decisions::withdraw(&root, &[id], None, None, None).is_err());
        }
        assert_eq!(approvals::list(&root, true), untouched);

        // Decisions with the approvals' ids: closing them closes only them.
        let option = |label: &str| DecisionOption {
            label: label.into(),
            description: None,
        };
        let new = |question: &str| NewDecision {
            question: question.into(),
            options: vec![option("Yes"), option("No")],
            ..Default::default()
        };
        let added =
            decisions::add(&root, &[new("Pay?"), new("Rename?"), new("Later?")], None).unwrap();
        assert_eq!((added[0].id, added[1].id), (a.id, q.id));
        decisions::answer(&root, &choose(a.id)).unwrap();
        decisions::dismiss(&root, q.id, me, app.as_ref()).unwrap();
        decisions::withdraw(&root, &[added[2].id], None, None, None).unwrap();
        assert_eq!(approvals::list(&root, true), untouched);
        assert_eq!(collect(vec![entry(&root)])[0].approvals.len(), 2);

        // And answering the approval leaves the decisions as they are.
        let before = decisions::list(&root, true);
        approvals::answer(&root, &yes(a.id)).unwrap();
        assert_eq!(decisions::list(&root, true), before);
    }

    /// A secret request (L120) waits for the owner like an approval does:
    /// the main chat's and its lane agents' are listed with the project, so
    /// General can show the card and fill it in against that project.
    #[test]
    fn open_secret_requests_wait_in_general_too() {
        use crate::chat::secrets;
        let (a, b) = (repo("waiting-secret-a"), repo("waiting-secret-b"));
        // A real lane chat: otherwise the first fill tidies away the lane
        // request and the test never exercises answering it.
        let lane_dir = crate::agent_chat::agent_chat_dir(&a, "deploy");
        std::fs::create_dir_all(&lane_dir).unwrap();
        std::fs::write(
            lane_dir.join("chat.json"),
            serde_json::to_vec(&crate::agent_chat::AgentChatState {
                repo: a.to_string_lossy().into_owned(),
                lane: "deploy".into(),
                agent: "codex".into(),
                created_at: now_ms(),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
        let ask_secret = |root: &Path, lane: Option<&str>, name: &str| {
            secrets::ask(
                &crate::chat::shell::Target::new(root, lane),
                name,
                "for a test",
                None,
                Some("agent:test"),
            )
            .unwrap()
            .request
        };
        let main = ask_secret(&a, None, "STRIPE_KEY");
        let lane = ask_secret(&a, Some("deploy"), "DEPLOY_KEY");
        let listed = |found: &[ProjectWaiting], i: usize| -> Vec<u64> {
            let v = serde_json::to_value(&found[i]).unwrap();
            v["secret_requests"]
                .as_array()
                .map(|l| l.iter().map(|r| r["id"].as_u64().unwrap()).collect())
                .unwrap_or_default()
        };
        let found = collect(vec![entry(&a), entry(&b)]);
        assert_eq!(listed(&found, 0), vec![main.id, lane.id], "both chats'");
        assert!(listed(&found, 1).is_empty(), "only its own project's");
        let v = serde_json::to_value(&found[0]).unwrap();
        assert_eq!(v["secret_requests"][1]["lane"], "deploy");
        assert_eq!(v["secret_requests"][1]["name"], "DEPLOY_KEY");
        assert!(v.get("host_now").is_some(), "they expire by its clock");
        assert!(!v.to_string().contains("pasted:"), "no keychain accounts");

        // Filled in from General: against the project it lists, as its own
        // card does. It's gone from General and saved in the main chat's
        // status, and the value is in the keychain only.
        let value = "-----BEGIN OPENSSH PRIVATE KEY-----\nSYNTHETIC0123456789abcdef\nSYNTHETICfedcba9876543210\n-----END OPENSSH PRIVATE KEY-----\n";
        let saved = secrets::fill(
            Path::new(&found[0].repo),
            main.id,
            &pons_core::broker::SecretValue::new(value),
            None,
            None,
            Some("human:me"),
        )
        .unwrap();
        assert_eq!(saved.request.status, secrets::RequestStatus::Saved);
        let found = collect(vec![entry(&a), entry(&b)]);
        assert!(!listed(&found, 0).contains(&main.id), "cleared in General");
        assert_eq!(listed(&found, 0), vec![lane.id], "lane still waits");
        let in_chat = crate::chat::status(&a).secret_requests;
        let card = in_chat.iter().find(|r| r.id == main.id).unwrap();
        assert_eq!(
            card.status,
            secrets::RequestStatus::Saved,
            "and on its card"
        );
        let caller = secrets::Caller::Chat(a.clone());
        let taken = secrets::take(&caller, &["STRIPE_KEY".to_owned()]).unwrap();
        let mut command = std::process::Command::new("true");
        taken.injection.apply(&mut command);
        let given = command
            .get_envs()
            .find(|(k, _)| *k == "STRIPE_KEY")
            .and_then(|(_, v)| v)
            .unwrap();
        assert_eq!(given, value, "line breaks and all");
        let text = serde_json::to_string(&(&found, &in_chat, &saved)).unwrap();
        assert!(!text.contains("SYNTHETIC"), "{text}");
        assert!(
            !std::fs::read_to_string(chat_dir(&a).join("chat.json"))
                .unwrap_or_default()
                .contains("SYNTHETIC")
        );

        // Another project's id isn't General's to fill in there.
        let e = secrets::decline(&b, lane.id, Some("human:me")).unwrap_err();
        assert!(e.contains("no secret request"), "{e}");

        // Filling the lane's card uses that lane's scope and clears both
        // views too, without turning the value into a chat message.
        let saved_lane = secrets::fill(
            Path::new(&found[0].repo),
            lane.id,
            &pons_core::broker::SecretValue::new(value),
            None,
            None,
            Some("human:me"),
        )
        .unwrap();
        assert_eq!(saved_lane.request.scope, secrets::SecretScope::Lane);
        assert!(collect(vec![entry(&a)])[0].secret_requests.is_empty());
        assert_eq!(
            secrets::for_chat(&a, Some("deploy"))[0].status,
            secrets::RequestStatus::Saved
        );
        let taken = secrets::take(
            &secrets::Caller::Lane(a.clone(), "deploy".into()),
            &["DEPLOY_KEY".into()],
        )
        .unwrap();
        let mut command = std::process::Command::new("true");
        taken.injection.apply(&mut command);
        assert_eq!(
            command
                .get_envs()
                .find(|(k, _)| *k == "DEPLOY_KEY")
                .unwrap()
                .1,
            Some(std::ffi::OsStr::new(value))
        );

        // Decline from General and from the original chat both remove the
        // waiting row. A duplicate answer can't overwrite the first one.
        for chat_lane in [None, Some("deploy")] {
            let request = ask_secret(&a, chat_lane, "DECLINED_KEY");
            let found = collect(vec![entry(&a)]);
            assert_eq!(listed(&found, 0), vec![request.id]);
            let declined =
                secrets::decline(Path::new(&found[0].repo), request.id, Some("human:me")).unwrap();
            assert_eq!(declined.request.status, secrets::RequestStatus::Declined);
            assert!(collect(vec![entry(&a)])[0].secret_requests.is_empty());
            assert!(
                secrets::for_chat(&a, chat_lane)
                    .iter()
                    .any(|r| r.id == request.id && r.status == secrets::RequestStatus::Declined)
            );
            assert!(
                secrets::fill(
                    &a,
                    request.id,
                    &pons_core::broker::SecretValue::new(value),
                    None,
                    None,
                    Some("human:me")
                )
                .unwrap_err()
                .contains("declined")
            );
        }
        for dir in [chat_dir(&a), lane_dir] {
            for file in std::fs::read_dir(dir).unwrap().flatten() {
                if file.file_type().unwrap().is_file() {
                    let contents = std::fs::read(file.path()).unwrap();
                    assert!(!String::from_utf8_lossy(&contents).contains("SYNTHETIC"));
                }
            }
        }
        let store = std::fs::read_to_string(temp_home().join("secret-requests.json")).unwrap();
        assert!(
            !store.contains("SYNTHETIC"),
            "only keychain state has the value"
        );
    }

    #[test]
    fn warns_only_in_the_last_minutes() {
        let root = repo("waiting-warn");
        let a = ask(&root, "tool", Some("fix"));
        let projects = collect(vec![entry(&root)]);
        let at = |left: i64| expiring_in(&projects, a.expires_at - left);
        assert!(at(WARN_BEFORE_MS + 1).is_empty());
        let due = at(WARN_BEFORE_MS);
        assert_eq!(due.len(), 1);
        let n = &due[0].notification;
        assert_eq!(n.title, "The agent in fix wants to use Bash");
        assert_eq!(n.body, "Expires in 5 minutes. Allow or deny it in Pons.");
        assert_eq!(n.kind, pons_core::notify::NotifyKind::ChatApproval);
        assert!(at(0).is_empty(), "too late to tell");
        // It must not wake a chat: not a repo's, not a watching general's.
        assert!(!pons_core::notify::NotifyKind::DERIVED.contains(&n.kind));
        assert!(general::notification_event(n).is_none());
        // One that never had longer isn't warned about.
        let mut short = projects.clone();
        short[0].approvals[0].created_at = a.expires_at - WARN_BEFORE_MS;
        assert!(expiring_in(&short, a.expires_at - 1000).is_empty());
    }
}
