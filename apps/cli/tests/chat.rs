//! The main chat end to end without ponsd: `pons chat send` starts a
//! background `pons chat worker`, which runs a fake `claude` on PATH (no real
//! model calls) that records its arguments and prompt.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Stand-in for Claude Code (see the script): records each process's
/// arguments (`args-<n>.txt`) and each message's prompt (`prompt-<m>.txt`,
/// JSON-escaped in live mode), and speaks stream-json both ways.
pub const FAKE_CLAUDE: &str = include_str!("fixtures/fake_claude.sh");

struct Env {
    /// Stops whatever still runs from the temp dir (#249); before `_tmp`, so
    /// it runs first.
    _reaper: pons_testkit::Reaper,
    _tmp: tempfile::TempDir,
    root: PathBuf,
    socket: PathBuf,
    home: PathBuf,
    out: PathBuf,
    path: String,
}

impl Drop for Env {
    /// Close a live chat process the test left running.
    fn drop(&mut self) {
        let Ok(dirs) = std::fs::read_dir(self.home.join("chat")) else {
            return;
        };
        for dir in dirs.flatten() {
            let Ok(text) = std::fs::read_to_string(dir.path().join("chat.json")) else {
                continue;
            };
            let state: Value = serde_json::from_str(&text).unwrap_or_default();
            if let Some(pid) = state["live"]["pid"].as_u64() {
                let _ = Command::new("kill")
                    .args(["-TERM", &format!("-{pid}")])
                    .status();
            }
        }
    }
}

impl Env {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let bin = tmp.path().join("bin");
        let out = tmp.path().join("fake-out");
        for dir in [&root, &bin, &out] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(bin.join("claude"), FAKE_CLAUDE).unwrap();
        Command::new("chmod")
            .arg("+x")
            .arg(bin.join("claude"))
            .status()
            .unwrap();
        git(&root, &["init", "--quiet", "-b", "main"]);
        std::fs::write(root.join("README.md"), "# demo\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "--quiet", "-m", "initial"]);
        let env = Env {
            _reaper: pons_testkit::Reaper::new(tmp.path()),
            socket: tmp.path().join("no-daemon.sock"),
            home: tmp.path().join("home"),
            path: format!("{}:{}", bin.display(), pons_testkit::base_path()),
            root,
            out,
            _tmp: tmp,
        };
        env.ok(&["init", "--lanes-dir", "../lanes"]);
        env
    }

    fn command(&self) -> Command {
        let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
        cmd.current_dir(&self.root)
            .env("PONS_DAEMON", "off")
            .env("PONS_SOCKET", &self.socket)
            .env("PONS_HOME", &self.home)
            .env("PATH", &self.path)
            .env("FAKE_OUT", &self.out)
            // A short idle timeout, so live chat processes go away soon.
            .env("PONS_CHAT_IDLE_SECS", "4")
            .env_remove("PONS_CHAT_LIVE")
            .env_remove("PONS_APPROVAL_TIMEOUT_SECS")
            .env_remove("PONS_LANE")
            .env_remove("PONS_CHAT")
            .env_remove("PONS_CLAUDE")
            .env_remove("PONS_ACTOR")
            .env_remove("PONS_THREAD");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "pons {args:?}: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut full = vec!["--json"];
        full.extend_from_slice(args);
        serde_json::from_str(&self.ok(&full)).unwrap()
    }

    /// How many `claude` processes ran.
    fn processes(&self) -> usize {
        std::fs::read_dir(&self.out)
            .unwrap()
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.starts_with("args-") && name.ends_with(".txt")
            })
            .count()
    }

    fn args(&self, n: usize) -> Vec<String> {
        std::fs::read_to_string(self.out.join(format!("args-{n}.txt")))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn prompt(&self, n: usize) -> String {
        std::fs::read_to_string(self.out.join(format!("prompt-{n}.txt"))).unwrap()
    }

    /// The value after `flag` in turn `n`'s arguments.
    fn arg_after(&self, n: usize, flag: &str) -> Option<String> {
        let args = self.args(n);
        let i = args.iter().position(|a| a == flag)?;
        args.get(i + 1).cloned()
    }

    fn wait_until(&self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..200 {
            let status = self.json(&["chat", "status"]);
            if done(&status) {
                return status;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("timed out waiting for {what}");
    }

    fn entries(&self) -> Vec<Value> {
        self.json(&["chat", "log", "--limit", "1000"])["entries"]
            .as_array()
            .unwrap()
            .clone()
    }
}

fn kinds(entries: &[Value]) -> Vec<&str> {
    entries
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect()
}

/// Opening the chat makes a session ready to type into without running the
/// agent (#128); the first message starts it.
#[test]
fn opening_makes_a_session_but_only_a_message_starts_the_agent() {
    let env = Env::new();
    let opened = env.json(&["chat", "open"]);
    assert_eq!(opened["created"], true);
    assert_eq!(opened["status"]["session"], 1);
    assert_eq!(opened["status"]["agent_started"], false);
    assert_eq!(opened["status"]["running"], false);
    assert_eq!(opened["status"]["queued"], 0);
    assert!(opened["entries"].as_array().unwrap().is_empty());
    // Opening again is a no-op, and still nothing ran.
    let again = env.json(&["chat", "open"]);
    assert_eq!(again["created"], false);
    assert_eq!(again["status"]["session"], 1);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(env.processes(), 0, "opening must not start claude");
    let sessions = env.json(&["chat", "sessions"]);
    assert_eq!(sessions.as_array().unwrap().len(), 1);

    let sent = env.json(&["chat", "send", "hello", "--wait"]);
    assert!(!sent["entries"].as_array().unwrap().is_empty());
    assert_eq!(env.processes(), 1);
    let status = env.json(&["chat", "status"]);
    assert_eq!(status["agent_started"], true);
    assert_eq!(status["session"], 1);
}

/// Unsend removes a queued message from the real runner's next prompt,
/// keeps its original transcript entry and attachments, and refuses a
/// message the running turn already took (#183).
#[test]
fn unsend_keeps_a_queued_message_out_of_the_next_turn() {
    let env = Env::new();
    let out = env
        .command()
        .env("PONS_CHAT_LIVE", "0")
        .args(["--json", "chat", "send", "SLOW: first turn"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let first: Value = serde_json::from_slice(&out.stdout).unwrap();
    env.wait_until("the first turn to take its message", |s| {
        s["running"] == true && env.out.join("prompt-0.txt").exists()
    });

    std::fs::write(env.root.join("note.txt"), "attachment to edit").unwrap();
    let queued = env.json(&["chat", "send", "take this back", "--attach", "note.txt"]);
    assert_eq!(queued["queued"], true);
    let before = env.entries();
    let original = before.iter().find(|e| e["seq"] == queued["id"]).unwrap();
    let unsent = env.json(&["chat", "unsend", &queued["id"].to_string()]);
    assert_eq!(unsent["id"], queued["id"]);
    assert_eq!(unsent["message"]["text"], "take this back");
    assert_eq!(unsent["message"]["attachments"], original["attachments"]);
    let path = unsent["message"]["attachments"][0]["path"]
        .as_str()
        .unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), "attachment to edit");
    assert_eq!(unsent["status"]["queued"], 0);
    // Edit on another device reads it back by message id and index (#199).
    let id = queued["id"].to_string();
    let back = env.json(&[
        "chat",
        "attachment",
        &id,
        "0",
        "--full",
        "--out",
        "back.txt",
    ]);
    assert_eq!(back["name"], "note.txt");
    assert_eq!(back["full"], true);
    assert_eq!(
        std::fs::read_to_string(env.root.join("back.txt")).unwrap(),
        "attachment to edit"
    );
    let thumb = env.run(&["chat", "attachment", &id]);
    assert!(!thumb.status.success());
    assert!(String::from_utf8_lossy(&thumb.stderr).contains("isn't an image"));
    let after = env.entries();
    assert_eq!(
        after.iter().find(|e| e["seq"] == queued["id"]),
        Some(original)
    );
    assert!(
        after
            .iter()
            .any(|e| e["kind"] == "message_unsent" && e["id"] == queued["id"])
    );

    let refused = env.run(&["chat", "unsend", &first["id"].to_string()]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("already taken by the running turn"));

    env.ok(&["chat", "send", "keep this message"]);
    env.ok(&["chat", "stop"]);
    env.wait_until("the remaining queued message to finish", |s| {
        s["running"] == false && s["queued"] == 0 && s["turns"] == 2
    });
    assert_eq!(env.prompt(1), "keep this message");
}

#[test]
fn first_turn_starts_a_session_and_the_next_resumes_it() {
    let env = Env::new();
    let first = env.json(&["chat", "send", "hello there", "--wait", "--model", "haiku"]);
    let entries = first["entries"].as_array().unwrap();
    assert_eq!(
        kinds(entries),
        [
            "user",
            "notice",
            "turn_start",
            "assistant",
            "tool_call",
            "tool_result",
            "assistant",
            "turn_end"
        ]
    );
    assert!(entries[1]["text"].as_str().unwrap().contains("briefing"));
    assert_eq!(entries[2]["resumed"], false);
    assert_eq!(entries[4]["name"], "mcp__pons__pons_lanes");
    assert_eq!(entries[5]["name"], "mcp__pons__pons_lanes");
    let end = &entries[7];
    assert_eq!(end["exit_code"], 0);
    assert_eq!(end["usage"]["cost_usd"], 0.01);
    assert_eq!(end["result"], "done");

    // What claude was given.
    // A fresh session's first turn starts with the briefing.
    let prompt = env.prompt(0);
    assert!(prompt.starts_with("# Briefing"), "{prompt}");
    assert!(prompt.contains("## Open lanes"), "{prompt}");
    assert!(prompt.ends_with("hello there"), "{prompt}");
    let session = env.arg_after(0, "--session-id").expect("new session id");
    assert_eq!(session.len(), 36);
    assert!(env.arg_after(0, "--resume").is_none());
    assert_eq!(env.arg_after(0, "--model").as_deref(), Some("haiku"));
    // Auto is the default approval mode (#144).
    assert_eq!(
        env.arg_after(0, "--permission-mode").as_deref(),
        Some("auto")
    );
    assert_eq!(
        env.arg_after(0, "--permission-prompt-tool").as_deref(),
        Some("mcp__pons__pons_permission_prompt")
    );
    assert_eq!(
        env.arg_after(0, "--output-format").as_deref(),
        Some("stream-json")
    );
    // A live process: messages go in on stdin and come back when taken in.
    assert_eq!(
        env.arg_after(0, "--input-format").as_deref(),
        Some("stream-json")
    );
    assert!(env.args(0).contains(&"--replay-user-messages".to_owned()));
    let args = env.args(0);
    assert!(args.contains(&"-p".to_owned()));
    assert!(args.contains(&"--strict-mcp-config".to_owned()));
    assert!(
        args.iter()
            .any(|a| a.contains("Never edit files in the main checkout"))
    );
    let mcp: Value = serde_json::from_str(&env.arg_after(0, "--mcp-config").unwrap()).unwrap();
    let server = &mcp["mcpServers"]["pons"];
    assert_eq!(server["args"], json!(["mcp"]));
    assert_eq!(server["timeout"], 1_920_000);
    assert!(server["command"].as_str().unwrap().ends_with("pons"));
    assert_eq!(server["env"]["PONS_ACTOR"], "agent:main-chat@haiku");
    assert_eq!(server["env"]["PONS_THREAD"], "pons:chat/repo");
    let settings: Value = serde_json::from_str(&env.arg_after(0, "--settings").unwrap()).unwrap();
    let deny = settings["permissions"]["deny"].as_array().unwrap();
    assert!(!deny.contains(&json!("Bash")), "Bash asks a person");
    assert!(deny.contains(&json!("mcp__pons__pons_chat_send")));
    assert!(deny.contains(&json!("mcp__pons__pons_chat_answer")));
    // Long Bash commands go to the background (#247): the hook command, run
    // as Claude Code runs it, moves a polling loop and leaves `ls` alone.
    let hook = &settings["hooks"]["PreToolUse"][0];
    assert_eq!(hook["matcher"], "Bash");
    let hook_command = hook["hooks"][0]["command"].as_str().unwrap();
    let run_hook = |command: &str| {
        let mut child = Command::new("sh")
            .args(["-c", hook_command])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("run the hook");
        let input = json!({"hook_event_name": "PreToolUse", "tool_name": "Bash",
            "tool_input": {"command": command}});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{hook_command}");
        String::from_utf8(out.stdout).unwrap()
    };
    let moved: Value =
        serde_json::from_str(&run_hook("until curl -sf localhost; do sleep 5; done")).unwrap();
    assert_eq!(
        moved["hookSpecificOutput"]["updatedInput"]["run_in_background"],
        true
    );
    assert_eq!(run_hook("ls"), "");

    let status = env.json(&["chat", "status"]);
    assert_eq!(status["session_id"], session.as_str());
    assert_eq!(status["running"], false);
    assert_eq!(status["turns"], 1);

    // The second turn continues the session (in the same live process, or
    // a resumed one if it went idle), with the same model. Its cost is its
    // own, not the process's running total.
    let text = env.ok(&["chat", "send", "and again", "--wait"]);
    assert!(text.contains("— turn 2 started"), "{text}");
    assert!(text.contains("→ pons_lanes"), "{text}");
    assert!(text.contains("— turn 2 finished: est. $0.01"), "{text}");
    assert_eq!(env.prompt(1), "and again");
    if env.processes() > 1 {
        assert_eq!(env.arg_after(1, "--resume"), Some(session.clone()));
        assert!(env.arg_after(1, "--session-id").is_none());
        assert_eq!(env.arg_after(1, "--model").as_deref(), Some("haiku"));
    }

    // `log --since` is a cursor; the text log renders the conversation.
    let since = env.json(&["chat", "log", "--since", "8"]);
    assert_eq!(since["entries"][0]["seq"], 9);
    assert_eq!(since["entries"][0]["text"], "and again");
    let log = env.ok(&["chat", "log"]);
    assert!(
        log.contains("hello there") && log.contains("on it"),
        "{log}"
    );

    // Each turn is a run of agent main-chat in `pons cost`.
    let cost = env.json(&["cost"]);
    let runs = cost["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2, "{cost}");
    assert!(runs.iter().all(|r| r["agent"] == "main-chat"));
    assert_eq!(cost["by_agent"][0]["key"], "main-chat@claude-fake");
    assert!((cost["total"]["cost_usd"].as_f64().unwrap() - 0.02).abs() < 1e-9);

    // Reset: a new session next time (a new process), old transcript archived.
    env.ok(&["chat", "reset"]);
    assert_eq!(kinds(&env.entries()), ["notice"]);
    assert_eq!(env.json(&["chat", "status"])["live"], false);
    env.ok(&["chat", "send", "fresh start", "--wait"]);
    let last = env.processes() - 1;
    let new_session = env.arg_after(last, "--session-id").expect("new session");
    assert_ne!(new_session, session);
    assert!(env.prompt(2).starts_with("# Briefing"));
}

#[test]
fn an_idle_live_process_exits_and_the_next_message_resumes() {
    let env = Env::new();
    let send = |text: &str| {
        let out = env
            .command()
            .args(["chat", "send", text, "--wait"])
            .env("PONS_CHAT_IDLE_SECS", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    send("first");
    let session = env.arg_after(0, "--session-id").unwrap();
    env.wait_until("the idle process to exit", |s| s["live"] == false);
    send("second");
    assert_eq!(env.processes(), 2);
    assert_eq!(env.arg_after(1, "--resume"), Some(session));
    assert_eq!(env.prompt(1), "second");
    let entries = env.entries();
    let start = entries
        .iter()
        .find(|e| e["kind"] == "turn_start" && e["turn"] == 2)
        .unwrap();
    assert_eq!(start["resumed"], true);
}

/// A live process whose chat is deleted with its home (a test's temp dir)
/// doesn't live on forever holding its FIFO (#249): its wrapper notices the
/// FIFO is gone and stops its process group.
#[test]
fn a_live_process_goes_when_its_home_is_deleted() {
    let env = Env::new();
    let out = env
        .command()
        .args(["chat", "send", "hello", "--wait"])
        .env("PONS_CHAT_IDLE_SECS", "600")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(env.json(&["chat", "status"])["live"], true);
    let tmp = env._tmp.path().to_path_buf();
    assert!(
        !pons_testkit::leftovers(&tmp).is_empty(),
        "the live process runs from the temp dir"
    );
    // Gone without anyone stopping the process (Env's own cleanup then finds
    // nothing to stop).
    std::fs::remove_dir_all(&tmp).unwrap();
    let mut left = Vec::new();
    for _ in 0..80 {
        left = pons_testkit::leftovers(&tmp);
        if left.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(left.is_empty(), "still running: {left:#?}");
}

#[test]
fn per_turn_processes_without_live_mode() {
    let env = Env::new();
    let send = |text: &str| {
        let out = env
            .command()
            .args(["chat", "send", text, "--wait"])
            .env("PONS_CHAT_LIVE", "0")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    send("one");
    let text = send("two");
    assert!(text.contains("— turn 2 finished: est. $0.01"), "{text}");
    assert_eq!(env.processes(), 2, "a process per turn");
    assert!(env.arg_after(0, "--input-format").is_none());
    assert_eq!(env.prompt(1), "two");
    assert_eq!(
        env.arg_after(1, "--resume"),
        env.arg_after(0, "--session-id")
    );
    assert_eq!(
        env.arg_after(1, "--permission-prompt-tool").as_deref(),
        Some("mcp__pons__pons_permission_prompt")
    );
}

#[test]
fn end_settles_archives_and_briefs_the_next_session() {
    let env = Env::new();
    // Billing safety: an API key in the environment never reaches a turn.
    let send = |text: &str| {
        let out = env
            .command()
            .args(["chat", "send", text, "--wait"])
            .env("ANTHROPIC_API_KEY", "sk-test")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    send("make a lane");
    assert_eq!(
        std::fs::read_to_string(env.out.join("key-0.txt"))
            .unwrap()
            .trim(),
        "unset"
    );
    let session = env.arg_after(0, "--session-id").unwrap();
    let status = env.json(&["chat", "status"]);
    assert_eq!(status["session"], 1);
    assert_eq!(
        status["context_tokens"], 0,
        "the fake reports no message usage"
    );
    assert_eq!(status["context_limit"], 200_000);

    let text = env.ok(&["chat", "end", "--wait"]);
    assert!(text.contains("— turn 2 finished"), "{text}");
    // The settle turn continued the session and was told what to do.
    if env.processes() > 1 {
        assert_eq!(env.arg_after(1, "--resume"), Some(session.clone()));
    }
    let settle = env.prompt(1);
    assert!(
        settle.contains("Settle the lanes this session owns"),
        "{settle}"
    );
    assert!(settle.contains("session summary"), "{settle}");
    let status = env.json(&["chat", "status"]);
    assert_eq!(status["session"], 2);
    assert_eq!(status["ending"], false);
    assert_eq!(status["session_id"], Value::Null);
    assert_eq!(status["live"], false, "the session's process is closed");

    let sessions = env.json(&["chat", "sessions"]);
    let list = sessions.as_array().unwrap();
    assert_eq!(list.len(), 2, "{sessions}");
    assert_eq!(list[0]["id"], 1);
    assert_eq!(list[0]["ended_by"], "end");
    assert_eq!(list[0]["summary"], "done");
    assert_eq!(list[0]["turns"], 2);
    assert_eq!(list[1]["current"], true);
    let shown = env.json(&["chat", "show", "1"]);
    assert!(
        shown["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["text"] == "make a lane"),
        "{shown}"
    );
    assert!(env.ok(&["chat", "sessions"]).contains("end"));

    // The briefing carries the summary; the next session starts with it.
    let briefing = env.ok(&["chat", "briefing"]);
    assert!(
        briefing.contains("Last session's summary (session 1"),
        "{briefing}"
    );
    send("what's next?");
    let prompt = env.prompt(2);
    assert!(prompt.contains("Last session's summary"), "{prompt}");
    assert!(prompt.ends_with("what's next?"), "{prompt}");
    let last = env.processes() - 1;
    assert!(last >= 1, "a new session is a new process");
    let fresh = env.arg_after(last, "--session-id");
    assert!(fresh.is_some());
    assert_ne!(fresh, Some(session));

    assert!(
        !env.run(&["chat", "delete", "2"]).status.success(),
        "current"
    );
    env.ok(&["chat", "delete", "1"]);
    assert!(!env.run(&["chat", "show", "1"]).status.success());
}

#[test]
fn messages_reach_a_live_turn_and_stop_interrupts_it() {
    let env = Env::new();
    let slow = env.json(&["chat", "send", "SLOW: take your time"]);
    assert_eq!(slow["queued"], false);
    env.wait_until("the slow turn to start", |s| s["running"] == true);
    // Wait for the slow turn to be mid-way (its slow tool running).
    wait_for_text(&env, "thinking slowly");
    let two = env.json(&["chat", "send", "second"]);
    let three = env.json(&["chat", "send", "third"]);
    assert_eq!(two["queued"], true);
    assert_eq!(three["status"]["queued"], 2);
    // Reset is refused mid-turn.
    assert!(!env.run(&["chat", "reset"]).status.success());

    // Both wait in Pons for the running step to end (L103), which it
    // doesn't before the stop.
    let status = env.json(&["chat", "status"]);
    for m in status["queue"].as_array().unwrap() {
        assert_eq!(m["next_step"], true, "{status}");
        assert!(m["sent"].is_null(), "{status}");
    }
    let stopped = env.json(&["chat", "stop"]);
    assert_eq!(stopped["queued"], 2, "queued messages are kept");

    // The interrupt ends the turn; the waiting messages then run as the
    // next turn, in the same process.
    env.wait_until("the queued turn to finish", |s| {
        s["running"] == false && s["queued"] == 0 && s["turns"] == 2
    });
    let entries = env.entries();
    let ends: Vec<&Value> = entries.iter().filter(|e| e["kind"] == "turn_end").collect();
    assert_eq!(ends.len(), 2);
    assert_eq!(ends[0]["stopped"], true);
    assert_eq!(ends[0]["turn"], 1);
    assert_eq!(ends[1]["stopped"], false);
    assert_eq!(ends[1]["exit_code"], 0);
    // Turn 2 answers both: it started with one and took in the other.
    let answered: Vec<Value> = entries
        .iter()
        .filter(|e| (e["kind"] == "turn_start" || e["kind"] == "turn_input") && e["turn"] == 2)
        .flat_map(|e| e["messages"].as_array().unwrap().clone())
        .collect();
    assert_eq!(answered, vec![two["id"].clone(), three["id"].clone()]);
    // One message each, or both merged if they were written together.
    let prompts = (1..)
        .map_while(|m| std::fs::read_to_string(env.out.join(format!("prompt-{m}.txt"))).ok())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        prompts.contains("second") && prompts.contains("third"),
        "{prompts}"
    );
    assert_eq!(env.processes(), 1, "stopping doesn't end the process");
}

fn wait_for_text(env: &Env, text: &str) {
    for _ in 0..300 {
        if env.entries().iter().any(|e| e["text"] == text) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("no entry with text {text:?}");
}

/// A message sent mid-turn waits in Pons until the running step ends
/// (L103): it can be unsent until then, and is handed over after it, in
/// time to join the turn at its next step.
#[test]
fn a_message_sent_mid_turn_joins_it() {
    let env = Env::new();
    let out = env
        .command()
        .args(["--json", "chat", "send", "SLOW: take your time"])
        .env("FAKE_SLOW_SECS", "4")
        .output()
        .unwrap();
    assert!(out.status.success());
    wait_for_text(&env, "thinking slowly");
    // The slow tool is running: both messages are held.
    let oops = env.json(&["chat", "send", "oops, wrong message"]);
    let later = env.json(&["chat", "send", "one more thing"]);
    let status = env.json(&["chat", "status"]);
    let queue = status["queue"].as_array().unwrap();
    assert_eq!(queue.len(), 2, "{status}");
    for m in queue {
        assert_eq!(m["next_step"], true, "{status}");
        assert!(m["sent"].is_null(), "{status}");
    }
    // Held, so it can be taken back.
    let unsent = env.json(&["chat", "unsend", &oops["id"].to_string()]);
    assert_eq!(unsent["message"]["text"], "oops, wrong message");
    assert_eq!(unsent["status"]["queued"], 1);

    // The slow tool returns; the other message goes then and joins the turn.
    let status = env.wait_until("the turn to finish", |s| {
        s["running"] == false && s["queued"] == 0
    });
    assert_eq!(status["turns"], 1, "no second turn");
    let entries = env.entries();
    let input = entries
        .iter()
        .find(|e| e["kind"] == "turn_input")
        .expect("the message joined the running turn");
    assert_eq!(input["turn"], 1);
    assert_eq!(input["messages"], json!([later["id"]]));
    let boundary = entries
        .iter()
        .find(|e| e["kind"] == "tool_result" && e["id"] == "toolu_slow")
        .expect("the slow tool's result");
    assert!(
        input["seq"].as_u64() > boundary["seq"].as_u64(),
        "taken in after the step ended"
    );
    // Written to the process only after the step ended.
    let stdin = std::fs::read_to_string(env.out.join("stdin-0.jsonl")).unwrap();
    assert_eq!(stdin.lines().count(), 2, "{stdin}");
    assert!(!stdin.contains("oops"), "{stdin}");
    assert_eq!(env.prompt(1), "one more thing");
    let text = env.ok(&["chat", "log"]);
    assert!(text.contains("took in message"), "{text}");
}

#[test]
fn chat_tools_over_mcp_and_no_self_messaging() {
    let env = Env::new();
    let start = |chat: bool| {
        let mut cmd = env.command();
        cmd.arg("mcp").stdin(Stdio::piped()).stdout(Stdio::piped());
        if chat {
            cmd.env("PONS_CHAT", &env.root);
        }
        let mut child = cmd.spawn().unwrap();
        let mut mcp = Mcp {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            next_id: 1,
        };
        mcp.request(
            "initialize",
            json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }),
        );
        mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        (child, mcp)
    };

    let (mut child, mut mcp) = start(false);
    let (is_error, text) = mcp.call_tool(
        "pons_chat_send",
        json!({ "message": "hi over MCP", "actor": "agent:claude@x" }),
    );
    assert!(!is_error, "{text}");
    let sent: Value = serde_json::from_str(&text).unwrap();
    let id = sent["id"].as_u64().unwrap();
    // Follow the answer with a long poll.
    let mut done = false;
    let mut since = id - 1;
    for _ in 0..20 {
        let (is_error, text) =
            mcp.call_tool("pons_chat_log", json!({ "since": since, "wait_ms": 5000 }));
        assert!(!is_error, "{text}");
        let log: Value = serde_json::from_str(&text).unwrap();
        for e in log["entries"].as_array().unwrap() {
            since = e["seq"].as_u64().unwrap();
            if e["kind"] == "user" {
                assert_eq!(e["from"], "agent:claude@x");
            }
            done |= e["kind"] == "turn_end";
        }
        if done {
            break;
        }
    }
    assert!(done, "the turn never finished");
    let (_, text) = mcp.call_tool("pons_chat_status", json!({}));
    let status: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(status["turns"], 1);
    let (is_error, _) = mcp.call_tool("pons_chat_stop", json!({}));
    assert!(!is_error);
    let (is_error, _) = mcp.call_tool("pons_chat_reset", json!({}));
    assert!(!is_error);
    child.kill().unwrap();

    // The chat's own MCP server can read but not message, stop or reset itself.
    let (mut child, mut mcp) = start(true);
    for tool in [
        "pons_chat_send",
        "pons_chat_unsend",
        "pons_chat_stop",
        "pons_chat_reset",
        "pons_chat_end",
        "pons_chat_delete",
    ] {
        let (is_error, text) = mcp.call_tool(tool, json!({ "message": "loop", "id": 1 }));
        assert!(is_error, "{tool}: {text}");
        assert!(text.contains("main chat"), "{text}");
    }
    let (is_error, _) = mcp.call_tool("pons_chat_status", json!({}));
    assert!(!is_error);
    let (is_error, text) = mcp.call_tool("pons_chat_sessions", json!({}));
    assert!(!is_error, "{text}");
    let (is_error, text) = mcp.call_tool("pons_chat_briefing", json!({}));
    assert!(!is_error && text.contains("Briefing"), "{text}");
    child.kill().unwrap();
}

struct Mcp {
    stdin: std::process::ChildStdin,
    stdout: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "pons mcp exited"
            );
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id {
                assert!(message.get("error").is_none(), "{method} failed: {message}");
                return message["result"].clone();
            }
        }
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> (bool, String) {
        let result = self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        );
        let is_error = result["isError"].as_bool().unwrap_or(false);
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        (is_error, text)
    }
}

/// `pons mcp` with extra environment (e.g. `PONS_CHAT` to be the chat's).
fn start_mcp(env: &Env, vars: &[(&str, &str)]) -> (std::process::Child, Mcp) {
    start_bound_mcp(env, vars, None)
}

fn start_bound_mcp(
    env: &Env,
    vars: &[(&str, &str)],
    binding: Option<&str>,
) -> (std::process::Child, Mcp) {
    let mut cmd = env.command();
    cmd.arg("mcp");
    if let Some(session) = binding {
        cmd.args(["--enforce", session]);
    }
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    let mut mcp = Mcp {
        stdin: child.stdin.take().unwrap(),
        stdout: BufReader::new(child.stdout.take().unwrap()),
        next_id: 1,
    };
    mcp.request(
        "initialize",
        json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "0" } }),
    );
    mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    (child, mcp)
}

/// Call the permission prompt tool and parse Claude Code's expected reply.
fn prompt(mcp: &mut Mcp, tool: &str, input: Value) -> Value {
    let (is_error, text) = mcp.call_tool(
        "pons_permission_prompt",
        json!({ "tool_name": tool, "input": input, "tool_use_id": "toolu_x" }),
    );
    assert!(!is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[test]
fn independent_chat_can_only_read_its_own_active_snapshot() {
    let env = Env::new();
    let thread = env.json(&[
        "chat",
        "threads",
        "create",
        "--request-id",
        "fixture",
        "--message",
        "private-marker",
    ]);
    let dir = env
        .home
        .join("threads")
        .join(thread["thread_id"].as_str().unwrap());
    let path = std::fs::read_dir(env.home.join("chat"))
        .unwrap()
        .flatten()
        .map(|d| d.path().join("chat.json"))
        .find(|p| p.is_file())
        .unwrap();
    let mut state: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    state["session_id"] = json!("current-session");
    state["running"] = json!({"turn":1,"pid":0,"started_at":1,"messages":[1],"session_id":"current-session","resumed":false});
    let save = |v: &Value| std::fs::write(&path, serde_json::to_vec(v).unwrap()).unwrap();
    save(&state);
    let vars = [
        ("PONS_CHAT", dir.to_str().unwrap()),
        ("PONS_ACTOR", "agent:main-chat"),
    ];
    for binding in [None, Some("stale"), Some("current-session")] {
        let (mut child, mut mcp) = start_bound_mcp(&env, &vars, binding);
        let tools = mcp.request("tools/list", json!({}));
        assert_eq!(
            tools["tools"].as_array().unwrap().len(),
            usize::from(binding.is_some())
        );
        let name = "pons_chat_threads";
        for input in [
            json!({"op":"list"}),
            json!({"op":"snapshot","thread_id":"other"}),
            json!({"op":"send"}),
            json!({"op":"release_hold"}),
            json!({"op":"stop_worker","thread_id":"other","worker_id":"other"}),
        ] {
            assert!(mcp.call_tool(name, input).0);
        }
        assert!(mcp.call_tool("pons_lanes", json!({})).0);
        let (err, reply) = mcp.call_tool(name, json!({"op":"snapshot"}));
        assert_eq!(err, binding != Some("current-session"), "{reply}");
        if !err {
            let view: Value = serde_json::from_str(&reply).unwrap();
            assert_eq!(view["phase"], "running");
            for private in [
                "private-marker",
                "session_id",
                "thread_id",
                "approval_ids",
                "decision_ids",
            ] {
                assert!(!reply.contains(private));
            }
            state["running"]["stop_requested"] = json!(true);
            save(&state);
            assert!(mcp.call_tool(name, json!({"op":"snapshot"})).0);
            state["running"] = Value::Null;
            save(&state);
            assert!(mcp.call_tool(name, json!({"op":"snapshot"})).0);
        }
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[test]
fn held_chat_refuses_protected_mcp_operations_but_can_still_read() {
    let env = Env::new();
    env.ok(&["chat", "open"]);
    let catalog = env.json(&["chat", "threads", "list"]);
    let id = catalog[0]["thread_id"].as_str().unwrap();
    env.ok(&["chat", "threads", "hold", "--thread-id", id]);
    let root = env
        .root
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);
    for tool in ["pons_land", "pons_publish", "pons_push", "pons_queue_run"] {
        let (failed, text) = mcp.call_tool(tool, json!({}));
        assert!(failed && text.contains("on hold"), "{tool} {text}");
    }
    let (failed, text) = mcp.call_tool("pons_exit_queue", json!({}));
    assert!(failed && text.contains("a person does that"), "{text}");
    let (failed, text) = mcp.call_tool("pons_lanes", json!({}));
    assert!(!failed, "{text}");
    child.kill().unwrap();
}

#[test]
fn approvals_round_trip_through_the_permission_prompt_tool() {
    let env = Env::new();
    let root = env.root.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);

    // The policy answers at once: reads and lane work allowed, the main
    // checkout and approving denied.
    let reply = prompt(&mut mcp, "Read", json!({ "file_path": "/etc/hosts" }));
    assert_eq!(reply["behavior"], "allow");
    assert_eq!(reply["updatedInput"]["file_path"], "/etc/hosts");
    let reply = prompt(&mut mcp, "mcp__pons__pons_lane_new", json!({ "name": "x" }));
    assert_eq!(reply["behavior"], "allow");
    let main = env.root.join("README.md").to_string_lossy().into_owned();
    let reply = prompt(
        &mut mcp,
        "Write",
        json!({ "file_path": main, "content": "x" }),
    );
    assert_eq!(reply["behavior"], "deny");
    assert!(reply["message"].as_str().unwrap().contains("main checkout"));
    let reply = prompt(&mut mcp, "mcp__pons__pons_chat_answer", json!({ "id": 1 }));
    assert_eq!(reply["behavior"], "deny");
    assert!(
        env.json(&["chat", "approvals"])
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Anything else waits for a person. Answer it from another thread
    // while the tool call blocks.
    let answer = |args: &'static [&'static str]| {
        let mut cmd = env.command();
        cmd.args(args);
        std::thread::spawn(move || {
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(100));
                let out = cmd.output().unwrap();
                if out.status.success() {
                    return String::from_utf8_lossy(&out.stdout).into_owned();
                }
            }
            panic!("never answered");
        })
    };
    let answering = answer(&["chat", "answer", "1", "allow", "--always"]);
    let reply = prompt(&mut mcp, "Bash", json!({ "command": "cargo test" }));
    assert_eq!(reply["behavior"], "allow", "{reply}");
    assert_eq!(reply["updatedInput"]["command"], "cargo test");
    assert!(answering.join().unwrap().contains("Allowed approval 1"));
    // "Always" allows Bash for the chat from now on, without asking.
    let reply = prompt(&mut mcp, "Bash", json!({ "command": "ls" }));
    assert_eq!(reply["behavior"], "allow");

    // A denial comes back with the person's note.
    let denying = answer(&["chat", "answer", "2", "deny", "-m", "not today"]);
    let reply = prompt(
        &mut mcp,
        "WebFetch",
        json!({ "url": "https://example.com" }),
    );
    assert_eq!(reply["behavior"], "deny");
    assert!(reply["message"].as_str().unwrap().contains("not today"));
    denying.join().unwrap();

    // Both are in the transcript and the history.
    let entries = env.entries();
    let requests: Vec<&Value> = entries
        .iter()
        .filter(|e| e["kind"] == "approval_request")
        .collect();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0]["tool"], "Bash");
    assert_eq!(requests[0]["requester"], "chat");
    assert_eq!(requests[0]["summary"], "run `cargo test`");
    let answers: Vec<&Value> = entries
        .iter()
        .filter(|e| e["kind"] == "approval_answer")
        .collect();
    assert_eq!(answers[0]["status"], "allowed");
    assert_eq!(answers[0]["always"], true);
    assert!(answers[0]["by"].as_str().unwrap().starts_with("human:"));
    assert_eq!(answers[1]["status"], "denied");
    let all = env.json(&["chat", "approvals", "--all"]);
    assert_eq!(all.as_array().unwrap().len(), 2);
    assert!(
        env.ok(&["chat", "log"])
            .contains("approval 1 allowed (always)")
    );

    // Answered approvals can't be answered again; agents can't answer.
    assert!(!env.run(&["chat", "answer", "1", "deny"]).status.success());
    let out = env
        .command()
        .args(["chat", "answer", "1", "allow"])
        .env("PONS_ACTOR", "agent:claude@x")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("only a person"));
    // The chat's own MCP server can't answer either.
    let (is_error, text) = mcp.call_tool("pons_chat_answer", json!({ "id": 1, "answer": "allow" }));
    assert!(is_error && text.contains("a person answers"), "{text}");
    child.kill().unwrap();

    // Nobody answers in time: denied, and the approval reads as expired.
    let (mut child, mut mcp) = start_mcp(
        &env,
        &[("PONS_CHAT", &root), ("PONS_APPROVAL_TIMEOUT_SECS", "0.5")],
    );
    let reply = prompt(&mut mcp, "WebSearch", json!({ "query": "pons" }));
    assert_eq!(reply["behavior"], "deny");
    assert!(
        reply["message"]
            .as_str()
            .unwrap()
            .contains("Nobody approved")
    );
    let last = env.json(&["chat", "approvals", "--all"]);
    assert_eq!(
        last.as_array().unwrap().last().unwrap()["status"],
        "expired"
    );
    child.kill().unwrap();

    // Outside a chat turn or agent run, the prompt tool refuses.
    let (mut child, mut mcp) = start_mcp(&env, &[]);
    let (is_error, text) = mcp.call_tool(
        "pons_permission_prompt",
        json!({ "tool_name": "Bash", "input": {} }),
    );
    assert!(is_error && text.contains("only for Pons chat"), "{text}");
    // A person's app can answer over MCP (none pending now).
    let (is_error, text) = mcp.call_tool("pons_chat_answer", json!({ "id": 1, "answer": "allow" }));
    assert!(is_error && text.contains("already"), "{text}");
    let (is_error, text) = mcp.call_tool("pons_chat_approvals", json!({ "all": true }));
    assert!(!is_error, "{text}");
    child.kill().unwrap();
}

/// The approval mode (#144): Auto by default, chosen per chat by a person,
/// passed to Claude Code as its permission mode, and never changeable by
/// the chat or its agents.
#[test]
fn approval_mode_is_the_owners() {
    let env = Env::new();
    let status = env.json(&["chat", "mode"]);
    assert_eq!(status["approval_mode"], "auto", "{status}");
    assert_eq!(status["approval_mode_chosen"], Value::Null);

    // A person picks Ask: the next turn runs in Claude Code's default mode.
    let status = env.json(&["chat", "mode", "ask"]);
    assert_eq!(status["approval_mode"], "ask");
    assert_eq!(status["approval_mode_chosen"], "ask");
    assert!(env.ok(&["chat", "status"]).contains("mode:    Ask"));
    env.ok(&["chat", "send", "hello", "--wait"]);
    assert_eq!(
        env.arg_after(0, "--permission-mode").as_deref(),
        Some("default")
    );
    let settings: Value = serde_json::from_str(&env.arg_after(0, "--settings").unwrap()).unwrap();
    assert_eq!(settings["permissions"]["defaultMode"], "default");
    assert!(env.entries().iter().any(|e| {
        e["kind"] == "notice"
            && e["text"]
                .as_str()
                .unwrap()
                .starts_with("approval mode: Ask")
    }));

    // Full access restarts the live process with bypassPermissions; the
    // deny rules still hold.
    env.ok(&["chat", "mode", "full"]);
    env.ok(&["chat", "send", "again", "--wait"]);
    let last = env.processes() - 1;
    assert_eq!(
        env.arg_after(last, "--permission-mode").as_deref(),
        Some("bypassPermissions")
    );
    let settings: Value =
        serde_json::from_str(&env.arg_after(last, "--settings").unwrap()).unwrap();
    let deny = settings["permissions"]["deny"].as_array().unwrap();
    assert!(deny.contains(&json!("mcp__pons__pons_chat_mode")));
    assert!(deny.contains(&json!("mcp__pons__pons_chat_answer")));

    // Back to the default, which the global agent settings choose.
    env.ok(&["agent", "config", "set", "approval_mode", "ask"]);
    let status = env.json(&["chat", "mode", "default"]);
    assert_eq!(status["approval_mode"], "ask");
    assert_eq!(status["approval_mode_chosen"], Value::Null);
    // A repo's own agents.toml can't set it.
    let out = env.run(&["agent", "config", "set", "approval_mode", "full", "--here"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("global"));

    // The chat, its agents and anything they run can't change it.
    for (k, v) in [
        ("PONS_ACTOR", "agent:main-chat"),
        ("PONS_CHAT", env.root.to_str().unwrap()),
        ("PONS_LANE", "api"),
    ] {
        for args in [
            &["chat", "mode", "full"][..],
            &["agent", "config", "set", "approval_mode", "full"][..],
            &["agent", "config", "unset", "approval_mode"][..],
        ] {
            let out = env.command().args(args).env(k, v).output().unwrap();
            assert!(!out.status.success(), "{args:?} with {k}");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("owner"),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    assert_eq!(env.json(&["chat", "mode"])["approval_mode"], "ask");
    let root = env.root.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);
    let (is_error, text) = mcp.call_tool("pons_chat_mode", json!({ "mode": "full" }));
    assert!(is_error && text.contains("owner"), "{text}");
    let (is_error, text) = mcp.call_tool(
        "pons_agent_config_set",
        json!({ "key": "approval_mode", "value": "full" }),
    );
    assert!(is_error && text.contains("owner"), "{text}");
    // Reading is fine.
    let (is_error, text) = mcp.call_tool("pons_chat_mode", json!({}));
    assert!(!is_error && text.contains("\"approval_mode\""), "{text}");
    child.kill().unwrap();
    // A person's app (outside any run) can change it over MCP.
    let (mut child, mut mcp) = start_mcp(&env, &[]);
    let (is_error, text) = mcp.call_tool("pons_chat_mode", json!({ "mode": "auto" }));
    assert!(!is_error, "{text}");
    child.kill().unwrap();
    assert_eq!(env.json(&["chat", "mode"])["approval_mode"], "auto");
}

#[test]
fn lane_agents_ask_through_pons() {
    let env = Env::new();
    env.ok(&["lane", "new", "api", "--intent", "API work"]);
    let lanes = env.root.parent().unwrap().join("lanes");
    let lane_path = std::fs::canonicalize(lanes.join("api")).unwrap();
    let root = env.root.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_LANE", "api"), ("PONS_AGENT_REPO", &root)]);
    // Its own lane: allowed. The main checkout: denied. Bash: asks, and the
    // request names the lane.
    let inside = lane_path.join("src/a.rs").to_string_lossy().into_owned();
    let reply = prompt(&mut mcp, "Edit", json!({ "file_path": inside }));
    assert_eq!(reply["behavior"], "allow", "{reply}");
    let main = env.root.join("src/a.rs").to_string_lossy().into_owned();
    let reply = prompt(&mut mcp, "Edit", json!({ "file_path": main }));
    assert_eq!(reply["behavior"], "deny");
    let mut cmd = env.command();
    cmd.args(["chat", "answer", "1", "allow"]);
    let answering = std::thread::spawn(move || {
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(100));
            if cmd.output().unwrap().status.success() {
                return;
            }
        }
        panic!("never answered");
    });
    let reply = prompt(&mut mcp, "Bash", json!({ "command": "npm install" }));
    assert_eq!(reply["behavior"], "allow");
    answering.join().unwrap();
    let approval = &env.json(&["chat", "approvals", "--all"])[0];
    assert_eq!(approval["requester"], "agent");
    assert_eq!(approval["lane"], "api");
    let text = env.ok(&["chat", "log"]);
    assert!(
        text.contains("agent in api wants to run `npm install`"),
        "{text}"
    );
    child.kill().unwrap();
}

fn ask_input() -> Value {
    json!({
        "questions": [
            {
                "question": "Which database?",
                "header": "DB",
                "multiSelect": false,
                "options": [
                    { "label": "Postgres", "description": "relational" },
                    { "label": "SQLite", "description": "embedded" }
                ]
            },
            {
                "question": "Which features?",
                "header": "Features",
                "multiSelect": true,
                "options": [
                    { "label": "Auth", "description": "" },
                    { "label": "Logs", "description": "" }
                ]
            }
        ]
    })
}

/// Wait until approval `id` is pending.
fn wait_pending(env: &Env, id: u64) {
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(50));
        let pending = env.json(&["chat", "approvals"]);
        if pending
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"].as_u64() == Some(id))
        {
            return;
        }
    }
    panic!("approval {id} never came");
}

/// Ask `input` through the prompt tool while `answer` answers approval `id`
/// once it's pending. Returns the prompt's reply and the answer's result.
fn ask_and_answer<T: Send>(
    env: &Env,
    mcp: &mut Mcp,
    id: u64,
    input: Value,
    answer: impl FnOnce(&Env) -> T + Send,
) -> (Value, T) {
    std::thread::scope(|s| {
        let answering = s.spawn(|| {
            wait_pending(env, id);
            answer(env)
        });
        let reply = prompt(mcp, "AskUserQuestion", input);
        (reply, answering.join().unwrap())
    })
}

#[test]
fn ask_user_question_waits_for_the_owners_answers() {
    let env = Env::new();
    let root = env.root.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);

    // The question waits for the owner; bad answers are refused, agents
    // can't answer, and "always" never sticks to a question.
    let (reply, answered) = ask_and_answer(&env, &mut mcp, 1, ask_input(), |env| {
        let out = env.run(&["chat", "reply", "1", "--pick", "1=Postgres"]);
        assert!(!out.status.success(), "every question needs an answer");
        assert!(String::from_utf8_lossy(&out.stderr).contains("Which features?"));
        let out = env.run(&["chat", "reply", "1", "--pick", "7=x", "--pick", "2=Auth"]);
        assert!(!out.status.success());
        let out = env.run(&["chat", "answer", "1", "allow", "--always"]);
        assert!(!out.status.success(), "allow without answers is refused");
        let out = env
            .command()
            .args([
                "chat",
                "reply",
                "1",
                "--pick",
                "1=Postgres",
                "--pick",
                "2=Auth",
            ])
            .env("PONS_ACTOR", "agent:claude@x")
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stderr).contains("only a person"));
        env.ok(&[
            "chat",
            "reply",
            "1",
            "--pick",
            "DB=Postgres",
            "--pick",
            "Which features?=Auth, Logs",
        ])
    });
    assert_eq!(reply["behavior"], "allow", "{reply}");
    assert_eq!(reply["updatedInput"]["questions"], ask_input()["questions"]);
    assert_eq!(
        reply["updatedInput"]["answers"],
        json!({ "Which database?": "Postgres", "Which features?": "Auth, Logs" })
    );
    assert!(answered.contains("Answered question 1"));
    let all = env.json(&["chat", "approvals", "--all"]);
    let q = &all[0];
    assert_eq!(q["category"], "question");
    assert_eq!(q["tool"], "AskUserQuestion");
    assert_eq!(q["always"], false);
    assert_eq!(q["answers"]["Which database?"], "Postgres");
    assert!(q["answered_by"].as_str().unwrap().starts_with("human:"));
    let entries = env.entries();
    let answer = entries
        .iter()
        .find(|e| e["kind"] == "approval_answer")
        .unwrap();
    assert_eq!(answer["answers"]["Which features?"], "Auth, Logs");
    let log = env.ok(&["chat", "log"]);
    assert!(log.contains("question 1: the chat asks"), "{log}");
    assert!(
        log.contains("1. Which database? [Postgres | SQLite]"),
        "{log}"
    );
    assert!(log.contains("Which features? -> Auth, Logs"), "{log}");

    // Asked again: it asks again (never auto-answered). Dismissed, the run
    // hears the owner didn't answer.
    let (reply, dismissed) = ask_and_answer(&env, &mut mcp, 2, ask_input(), |env| {
        env.ok(&["chat", "reply", "2", "--dismiss", "-m", "later"])
    });
    assert_eq!(reply["behavior"], "deny", "{reply}");
    let message = reply["message"].as_str().unwrap();
    assert!(message.contains("The owner didn't answer"), "{message}");
    assert!(message.contains("later"), "{message}");
    assert!(dismissed.contains("Dismissed question 2"));

    // The chat can't answer its own question, through MCP or the prompt.
    let (is_error, text) = mcp.call_tool("pons_chat_reply", json!({ "id": 2, "dismiss": true }));
    assert!(is_error && text.contains("a person answers"), "{text}");
    let reply = prompt(&mut mcp, "mcp__pons__pons_chat_reply", json!({ "id": 2 }));
    assert_eq!(reply["behavior"], "deny");
    child.kill().unwrap();

    // Nobody answers in time: denied as unanswered, not "no options".
    let (mut child, mut mcp) = start_mcp(
        &env,
        &[("PONS_CHAT", &root), ("PONS_APPROVAL_TIMEOUT_SECS", "0.5")],
    );
    let reply = prompt(&mut mcp, "AskUserQuestion", ask_input());
    assert_eq!(reply["behavior"], "deny");
    assert!(
        reply["message"]
            .as_str()
            .unwrap()
            .contains("The owner didn't answer")
    );
    child.kill().unwrap();
}

#[test]
fn lane_agents_ask_questions_and_owner_clients_answer_over_mcp() {
    let env = Env::new();
    env.ok(&["lane", "new", "api", "--intent", "API work"]);
    let root = env.root.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_LANE", "api"), ("PONS_AGENT_REPO", &root)]);
    let (reply, ()) = ask_and_answer(&env, &mut mcp, 1, ask_input(), |env| {
        // An owner client (the app's MCP server, outside any run).
        let (mut child, mut owner) = start_mcp(env, &[]);
        let (is_error, text) = owner.call_tool(
            "pons_chat_reply",
            json!({ "id": 1, "answers": { "1": "SQLite", "2": "Logs" } }),
        );
        child.kill().unwrap();
        assert!(!is_error, "{text}");
    });
    assert_eq!(reply["behavior"], "allow", "{reply}");
    assert_eq!(
        reply["updatedInput"]["answers"]["Which database?"],
        "SQLite"
    );
    let q = &env.json(&["chat", "approvals", "--all"])[0];
    assert_eq!(q["requester"], "agent");
    assert_eq!(q["lane"], "api");
    assert!(
        env.ok(&["chat", "log"])
            .contains("question 1: agent in api asks")
    );
    child.kill().unwrap();
}

#[test]
fn attachments_and_effort_reach_claude() {
    let env = Env::new();
    let png = env.root.join("shot.png");
    std::fs::write(&png, b"PNG").unwrap();
    let notes = env.root.join("notes.txt");
    std::fs::write(&notes, "some notes").unwrap();

    // Live: the image goes in as an image block; the note names both by
    // their reference tokens and paths (#156).
    let sent = env.json(&[
        "chat",
        "send",
        "look at these",
        "--attach",
        "shot.png",
        "--attach",
        "notes.txt",
        "--effort",
        "high",
        "--wait",
    ]);
    let user = &sent["entries"][0];
    assert_eq!(user["kind"], "user");
    let files = user["attachments"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["name"], "shot.png");
    assert_eq!(files[0]["mime"], "image/png");
    assert_eq!(files[1]["mime"], "text/plain");
    let id = user["seq"].as_u64().unwrap();
    let stored = files[0]["path"].as_str().unwrap();
    assert!(
        stored.ends_with(&format!("attachments/{id}/shot.png")),
        "{stored}"
    );
    assert!(stored.starts_with(env.home.join("chat").to_str().unwrap()));
    assert_eq!(std::fs::read(stored).unwrap(), b"PNG");
    assert_eq!(env.arg_after(0, "--effort").as_deref(), Some("high"));
    assert_eq!(env.json(&["chat", "status"])["effort"], "high");

    let stdin = std::fs::read_to_string(env.out.join("stdin-0.jsonl")).unwrap();
    let line: Value = serde_json::from_str(stdin.lines().next().unwrap()).unwrap();
    let content = line["message"]["content"].as_array().unwrap();
    assert_eq!(content[0]["type"], "image");
    assert_eq!(content[0]["source"]["type"], "base64");
    assert_eq!(content[0]["source"]["media_type"], "image/png");
    assert_eq!(content[0]["source"]["data"], "UE5H");
    let text = content[1]["text"].as_str().unwrap();
    assert!(
        text.ends_with(&format!(
            "look at these\n\nAttached files ([Image #n] and [File #n] in the message refer to these; read them from these paths):\n- [Image #1] {} (image/png, 3 bytes); also attached above as image 1\n- [File #2: notes.txt] {} (text/plain, 10 bytes)",
            files[0]["path"].as_str().unwrap(),
            files[1]["path"].as_str().unwrap()
        )),
        "{text}"
    );

    // A message with only an attachment is fine; a too-big one is refused.
    let big = env.root.join("big.bin");
    std::fs::File::create(&big)
        .unwrap()
        .set_len(10 * 1024 * 1024 + 1)
        .unwrap();
    let out = env.run(&["chat", "send", "--attach", "big.bin"]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("at most 10.0 MB"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = env.run(&["chat", "send", "x", "--effort", "huge"]);
    assert!(!out.status.success());
}

/// A live process that stops reading its input must not wedge the chat
/// (#159): a big message (an image as base64, more than the pipe holds) is
/// written outside the chat's lock with a deadline, other chat requests keep
/// answering meanwhile, and the stuck process is killed and the messages
/// resent to a fresh `--resume` process.
#[test]
fn a_process_that_stops_reading_is_restarted_and_gets_the_message() {
    let env = Env::new();
    let run = |args: &[&str]| -> Value {
        let out = env
            .command()
            .arg("--json")
            .args(args)
            .env("PONS_CHAT_WRITE_SECS", "2")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "pons {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    };
    // It starts a background task (#163), which the restart stops.
    run(&["chat", "send", "first BGTASK", "--wait"]);
    let session = env.arg_after(0, "--session-id").unwrap();

    // The process takes in the next line, then stops reading.
    std::fs::write(env.out.join("stall"), "").unwrap();
    let hold = run(&["chat", "send", "hold on"]);
    env.wait_until("the stalling process to read the message", |_| {
        !env.out.join("stall").exists()
    });
    // ~400 KB of base64: far more than a pipe buffer.
    let png = env.root.join("big.png");
    let mut data = b"\x89PNG".to_vec();
    data.resize(300 * 1024, 7);
    std::fs::write(&png, &data).unwrap();
    let started = std::time::Instant::now();
    let big = run(&["chat", "send", "look", "--attach", "big.png"]);
    assert!(started.elapsed() < Duration::from_secs(5), "send hung");
    // The chat keeps answering while the write waits on the stuck process.
    for _ in 0..5 {
        let started = std::time::Instant::now();
        run(&["chat", "status"]);
        assert!(started.elapsed() < Duration::from_secs(3), "status hung");
        std::thread::sleep(Duration::from_millis(200));
    }

    // It's restarted (resuming the session) and both messages are answered.
    let status = env.wait_until("the messages to be answered", |s| {
        s["queued"] == 0 && s["running"] == false && s["turns"].as_u64() >= Some(2)
    });
    assert_eq!(env.processes(), 2, "{status} {:?}", notices(&env));
    assert_eq!(env.arg_after(1, "--resume"), Some(session));
    let entries = env.entries();
    let answered: Vec<Value> = entries
        .iter()
        .filter(|e| {
            (e["kind"] == "turn_start" || e["kind"] == "turn_input")
                && e["turn"].as_u64() >= Some(2)
        })
        .flat_map(|e| e["messages"].as_array().unwrap().clone())
        .collect();
    assert!(answered.contains(&hold["id"]), "{answered:?}");
    assert!(answered.contains(&big["id"]), "{answered:?}");
    assert!(
        entries.iter().any(|e| e["text"]
            .as_str()
            .is_some_and(|t| t.contains("stopped reading"))),
        "a notice says why it restarted"
    );
    assert!(
        entries.iter().any(|e| e["text"]
            == "Closing the chat stopped its background task (it stopped reading its input): Start Metro from the main checkout"),
        "a notice says the restart stopped the background task"
    );
    // The fresh process got the whole image.
    let stdin = std::fs::read_to_string(env.out.join("stdin-1.jsonl")).unwrap();
    let line = stdin.lines().find(|l| l.contains("\"image\"")).unwrap();
    let line: Value = serde_json::from_str(line).unwrap();
    let image = line["message"]["content"][0]["source"]["data"]
        .as_str()
        .unwrap();
    assert_eq!(image.len(), (data.len() as f64 / 3.0).ceil() as usize * 4);
}

#[test]
fn per_turn_runs_reference_attachments_by_path() {
    let env = Env::new();
    std::fs::write(env.root.join("shot.png"), b"PNG").unwrap();
    let out = env
        .command()
        .args([
            "--json", "chat", "send", "see", "--attach", "shot.png", "--effort", "max", "--wait",
        ])
        .env("PONS_CHAT_LIVE", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let sent: Value = serde_json::from_slice(&out.stdout).unwrap();
    let stored = sent["entries"][0]["attachments"][0]["path"]
        .as_str()
        .unwrap()
        .to_owned();
    let prompt = env.prompt(0);
    assert!(
        prompt.ends_with(&format!(
            "see\n\nAttached files ([Image #n] and [File #n] in the message refer to these; read them from these paths):\n- [Image #1] {stored} (image/png, 3 bytes)"
        )),
        "{prompt}"
    );
    assert!(env.arg_after(0, "--input-format").is_none());
    assert_eq!(env.arg_after(0, "--effort").as_deref(), Some("max"));
    // The transcript keeps the attachment for history.
    let user = env
        .entries()
        .into_iter()
        .find(|e| e["kind"] == "user")
        .unwrap();
    assert_eq!(user["attachments"][0]["name"], "shot.png");
}

/// Whether the fake's background task (#163) is still running.
fn bgtask_running(env: &Env) -> bool {
    let pid = std::fs::read_to_string(env.out.join("bgtask.pid")).unwrap();
    Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn notices(env: &Env) -> Vec<String> {
    env.entries()
        .iter()
        .filter(|e| e["kind"] == "notice")
        .map(|e| e["text"].as_str().unwrap_or("").to_owned())
        .collect()
}

#[test]
fn background_tasks_show_in_status_and_an_idle_exit_says_it_stopped_them() {
    let env = Env::new();
    env.ok(&["chat", "send", "start Metro BGTASK", "--wait"]);
    let status = env.json(&["chat", "status"]);
    let tasks = status["background_tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1, "{status}");
    assert_eq!(tasks[0]["id"], "bgtask1");
    assert_eq!(
        tasks[0]["description"],
        "Start Metro from the main checkout"
    );
    assert_eq!(tasks[0]["task_type"], "local_bash");
    let text = env.ok(&["chat", "status"]);
    assert!(
        text.contains("background (1") && text.contains("Start Metro from the main checkout"),
        "{text}"
    );
    assert!(bgtask_running(&env));

    // Idle exit still happens with the task running, and says so.
    let status = env.wait_until("the idle process to exit", |s| s["live"] == false);
    assert_eq!(status["background_tasks"], serde_json::json!([]));
    let notices = notices(&env);
    assert!(
        notices.iter().any(|n| n
            == "4 seconds of silence: shutting down the chat's background service (Start Metro from the main checkout). Your next message picks up the same conversation."),
        "{notices:?}"
    );
    for _ in 0..50 {
        if !bgtask_running(&env) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!bgtask_running(&env), "closing stops the task");
}

#[test]
fn a_finished_background_task_leaves_the_status_and_a_quiet_idle_exit() {
    let env = Env::new();
    env.ok(&["chat", "send", "start BGTASK", "--wait"]);
    assert_eq!(
        env.json(&["chat", "status"])["background_tasks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    env.ok(&["chat", "send", "finish BGDONE", "--wait"]);
    let status = env.json(&["chat", "status"]);
    assert_eq!(
        status["background_tasks"],
        serde_json::json!([]),
        "{status}"
    );
    assert!(!env.ok(&["chat", "status"]).contains("background ("));
    env.wait_until("the idle process to exit", |s| s["live"] == false);
    let notices = notices(&env);
    assert!(
        !notices.iter().any(|n| n.contains("background")),
        "{notices:?}"
    );
}

/// L136 part 2b: the owner stops one background task without stopping the
/// turn or the process. Claude Code (the fake) stops it and reports it
/// killed; the transcript says who stopped it, and the chat hears it with
/// the next message. Agents can't, through the CLI or MCP.
#[test]
fn the_owner_stops_one_background_task_and_the_chat_carries_on() {
    let env = Env::new();
    env.ok(&["chat", "send", "start BGTASK", "--wait"]);
    assert!(bgtask_running(&env));
    let text = env.ok(&["chat", "status"]);
    assert!(text.contains("bgtask1 Start Metro"), "{text}");
    assert!(text.contains("pons chat task stop <id>"), "{text}");

    // Not an agent, nor the chat's or an agent's MCP server.
    let out = env
        .command()
        .args(["chat", "task", "stop", "bgtask1"])
        .env("PONS_ACTOR", "agent:claude@x")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let root_text = env.root.to_string_lossy().into_owned();
    let out = env
        .command()
        .args(["chat", "task", "stop", "bgtask1"])
        .env("PONS_CHAT", &root_text)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("owner's"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for vars in [
        vec![("PONS_CHAT", root_text.as_str())],
        vec![
            ("PONS_LANE", "some-lane"),
            ("PONS_AGENT_REPO", root_text.as_str()),
        ],
    ] {
        let (mut child, mut mcp) = start_mcp(&env, &vars);
        let (is_error, text) = mcp.call_tool("pons_chat_task_stop", json!({ "id": "bgtask1" }));
        assert!(is_error, "{text}");
        child.kill().unwrap();
    }
    assert!(bgtask_running(&env), "nothing stopped it yet");
    let err = env.run(&["chat", "task", "stop", "nope"]);
    assert!(
        String::from_utf8_lossy(&err.stderr).contains("running: bgtask1"),
        "{}",
        String::from_utf8_lossy(&err.stderr)
    );

    let stopped = env.json(&["chat", "task", "stop", "bgtask1"]);
    assert_eq!(stopped["task"]["id"], "bgtask1", "{stopped}");
    assert_eq!(stopped["already"], false);
    let status = env.wait_until("the task to end", |s| s["background_tasks"] == json!([]));
    assert_eq!(status["live"], true, "the process stays up");
    for _ in 0..50 {
        if !bgtask_running(&env) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!bgtask_running(&env));
    let stdin = std::fs::read_to_string(env.out.join("stdin-0.jsonl")).unwrap();
    assert!(
        stdin.contains(r#""request":{"subtype":"stop_task","task_id":"bgtask1"}"#),
        "{stdin}"
    );
    let entries = env.entries();
    let notices = notices(&env);
    assert!(
        notices
            .iter()
            .any(|n| n
                .ends_with(" stopped the background command: Start Metro from the main checkout")),
        "{notices:?}"
    );
    let end = entries
        .iter()
        .find(|e| e["kind"] == "task_end")
        .expect("the task's end");
    assert_eq!(end["status"], "stopped");
    assert!(
        end["text"].as_str().unwrap().contains("(stopped by human:"),
        "{end}"
    );
    assert!(
        !entries
            .iter()
            .any(|e| e["kind"] == "turn_end" && e["stopped"] == true),
        "no turn was stopped"
    );
    // The chat hears it with the next message, once.
    env.ok(&["chat", "send", "what now?", "--wait"]);
    let prompt = env.prompt(1);
    assert!(
        prompt.contains("stopped your background command") && prompt.contains("bgtask1"),
        "{prompt}"
    );
    env.ok(&["chat", "send", "and now?", "--wait"]);
    assert!(!env.prompt(2).contains("stopped your background command"));
}

/// When Claude Code refuses `stop_task`, the stop is given up with a
/// notice saying why, and the task runs on, shown as running again (Stop,
/// not Stopping…). Pons signals nothing itself (decision 22).
#[test]
fn a_refused_task_stop_is_given_up_and_says_so() {
    let env = Env::new();
    env.ok(&["chat", "send", "start BGTASK", "--wait"]);
    std::fs::write(env.out.join("refuse-stop"), "").unwrap();
    env.ok(&["chat", "task", "stop", "bgtask1"]);
    for _ in 0..100 {
        if notices(&env).iter().any(|n| n.starts_with("Couldn't stop")) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let notices = notices(&env);
    let refused = notices
        .iter()
        .find(|n| n.starts_with("Couldn't stop"))
        .unwrap_or_else(|| panic!("{notices:?}"));
    assert!(
        refused.contains("stop_task is not supported in this context"),
        "{refused}"
    );
    let status = env.json(&["chat", "status"]);
    let tasks = status["background_tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1, "{status}");
    assert_eq!(tasks[0]["id"], "bgtask1");
    assert!(tasks[0].get("stopping").is_none(), "{status}");
    assert!(bgtask_running(&env), "nothing else stopped it");
    let stdin = std::fs::read_to_string(env.out.join("stdin-0.jsonl")).unwrap();
    assert_eq!(
        stdin.matches(r#""subtype":"stop_task""#).count(),
        1,
        "{stdin}"
    );
}

#[test]
fn stop_background_stops_the_tasks_with_its_own_notice() {
    let env = Env::new();
    env.ok(&["chat", "send", "start BGTASK", "--wait"]);
    assert!(bgtask_running(&env));
    let stopped = env.json(&["chat", "stop", "--background"]);
    assert_eq!(
        stopped["background_tasks"],
        serde_json::json!([]),
        "{stopped}"
    );
    env.wait_until("the process to close", |s| s["live"] == false);
    for _ in 0..50 {
        if !bgtask_running(&env) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!bgtask_running(&env));
    let notices = notices(&env);
    assert!(
        notices
            .iter()
            .any(|n| n == "stopped the chat's background tasks: Start Metro from the main checkout"),
        "{notices:?}"
    );
    assert!(
        !notices
            .iter()
            .any(|n| n.contains("silence") || n.contains("Closing the chat")),
        "{notices:?}"
    );
    // The next message resumes the same session.
    env.ok(&["chat", "send", "again", "--wait"]);
    assert_eq!(
        env.arg_after(1, "--resume"),
        env.arg_after(0, "--session-id")
    );
}

/// `!` commands (#147): run as the person in the repo, output cleaned into
/// the transcript, its context in the next turn, Stop, and never for agents.
#[test]
fn bang_commands_run_for_people_only() {
    let env = Env::new();
    let run = |args: &[&str], vars: &[(&str, &str)]| {
        let mut cmd = env.command();
        cmd.env("SHELL", "/bin/sh").args(args);
        for (k, v) in vars {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    };

    let out = run(
        &[
            "chat",
            "run",
            r#"printf '\033[31mred\033[0m\n'; pwd; echo "$PONS_ACTOR"; exit 3"#,
        ],
        &[],
    );
    assert!(!out.status.success(), "a failing command fails the CLI");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains("red\n"), "{stdout}");
    assert!(!stdout.contains('\x1b'), "ANSI is stripped: {stdout:?}");
    assert!(stdout.contains("human:"), "it runs as the person: {stdout}");
    assert!(stderr.contains("exit 3"), "{stderr}");

    let entries = env.entries();
    let start = entries.iter().find(|e| e["kind"] == "shell").unwrap();
    let id = start["id"].as_u64().unwrap();
    assert_eq!(start["seq"].as_u64(), Some(id));
    let root = std::fs::canonicalize(&env.root).unwrap();
    assert_eq!(
        std::fs::canonicalize(start["cwd"].as_str().unwrap()).unwrap(),
        root
    );
    let output: String = entries
        .iter()
        .filter(|e| e["kind"] == "shell_output" && e["id"] == id)
        .map(|e| e["text"].as_str().unwrap())
        .collect();
    assert!(output.starts_with("red\n"), "{output:?}");
    let end = entries.iter().find(|e| e["kind"] == "shell_end").unwrap();
    assert_eq!(end["exit_code"], 3);
    assert_eq!(end["stopped"], false);

    // The chat hears about it with the next message, once.
    env.ok(&["chat", "send", "what happened?", "--wait"]);
    let prompt = env.prompt(0);
    assert!(prompt.contains("shell commands themselves"), "{prompt}");
    assert!(prompt.contains("exit 3"), "{prompt}");
    assert!(prompt.contains("what happened?"), "{prompt}");
    env.ok(&["chat", "send", "and now?", "--wait"]);
    assert!(!env.prompt(1).contains("shell commands themselves"));

    // A long-running command survives the request; Stop ends it.
    let started: Value = serde_json::from_slice(
        &run(&["--json", "chat", "run", "--detach", "sleep 30"], &[]).stdout,
    )
    .unwrap();
    let id = started["id"].as_u64().unwrap();
    assert_eq!(started["running"], true);
    let status = env.json(&["chat", "status"]);
    assert!(
        status["shells"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == id),
        "{status}"
    );
    let stopped = env.json(&["chat", "run-stop", &id.to_string()]);
    assert_eq!(stopped["stopped"], true);
    assert_eq!(stopped["running"], false);
    let entries = env.entries();
    assert!(
        entries
            .iter()
            .any(|e| e["kind"] == "shell_end" && e["id"] == id && e["stopped"] == true),
        "{entries:?}"
    );

    // Agents can't: not through the CLI as an agent, nor the chat's or an
    // agent's MCP server.
    let out = run(
        &["chat", "run", "echo nope"],
        &[("PONS_ACTOR", "agent:claude@x")],
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("person"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let root_text = env.root.to_string_lossy().into_owned();
    for vars in [
        vec![("PONS_CHAT", root_text.as_str())],
        vec![
            ("PONS_LANE", "some-lane"),
            ("PONS_AGENT_REPO", root_text.as_str()),
        ],
    ] {
        let (mut child, mut mcp) = start_mcp(&env, &vars);
        for tool in ["pons_chat_run", "pons_chat_run_stop"] {
            let (is_error, text) = mcp.call_tool(tool, json!({ "command": "echo nope", "id": 1 }));
            assert!(is_error, "{tool}: {text}");
        }
        let (is_error, text) = mcp.call_tool("pons_chat_run_output", json!({ "id": id }));
        assert!(!is_error, "{text}");
        child.kill().unwrap();
    }
    let shells = env
        .entries()
        .iter()
        .filter(|e| e["kind"] == "shell")
        .count();
    assert_eq!(shells, 2, "nothing else ran");
}

/// The general chat (L112): a main chat not tied to a repo, in its own
/// workspace, reached with `--general` (CLI) or `repo: "@general"` (MCP).
#[test]
fn the_general_chat_runs_outside_every_repo() {
    let env = Env::new();
    let history = env.json(&["chat", "--general", "status"]);
    assert_eq!(history["history_only"], true);
    env.json(&["chat", "--general", "log"]);
    env.json(&["general", "watches"]);
    env.json(&["general", "status"]);
    assert!(!env.home.join("general").exists());
    let opened = env.json(&["chat", "--general", "open"]);
    assert_eq!(opened["created"], false);
    assert_eq!(opened["status"]["general"], true);
    let initial_root = opened["status"]["repo"].clone();
    assert!(!env.home.join("general").exists());

    let sent = env.json(&["chat", "send", "--general", "what's up", "--wait"]);
    let workspace = std::fs::canonicalize(env.home.join("general")).unwrap();
    let reopened = env.json(&["chat", "--general", "open"]);
    assert_eq!(reopened["created"], false);
    assert_eq!(initial_root, reopened["status"]["repo"]);
    assert_eq!(
        reopened["status"]["repo"],
        workspace.to_string_lossy().as_ref()
    );
    assert_eq!(reopened["entries"], sent["entries"]);
    assert!(!sent["entries"].as_array().unwrap().is_empty());
    assert_eq!(env.processes(), 1);
    // A fresh session's briefing lists the registered repos.
    let first = env.prompt(0);
    assert!(first.starts_with("# Briefing"), "{first}");
    assert!(first.contains("## Registered repos"), "{first}");
    let root = std::fs::canonicalize(&env.root).unwrap();
    assert!(first.contains(&root.display().to_string()), "{first}");
    assert!(first.ends_with("what's up"), "{first}");
    let system = env.arg_after(0, "--append-system-prompt").unwrap();
    assert!(system.contains("the general chat"), "{system}");
    // It may edit its workspace and lanes, never a repo's main checkout.
    let settings: Value = serde_json::from_str(&env.arg_after(0, "--settings").unwrap()).unwrap();
    let rules = |k: &str| -> Vec<String> {
        settings["permissions"][k]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    };
    assert!(
        rules("allow").contains(&format!("Edit(/{}/**)", workspace.display())),
        "{settings}"
    );
    assert!(
        rules("deny").contains(&format!("Edit(/{}/**)", root.display())),
        "{settings}"
    );
    // Its messages to repo chats always reach the prompt tool (watched
    // repos allowed, others ask the owner); watching is its own.
    assert!(rules("ask").contains(&"mcp__pons__pons_general_send".to_owned()));
    assert!(rules("allow").contains(&"mcp__pons__pons_general_watch".to_owned()));

    // The repo's own chat is untouched.
    let repo_status = env.json(&["chat", "status"]);
    assert_eq!(repo_status["general"], false);
    assert_eq!(repo_status["turns"], 0);
    let general = env.json(&["chat", "--general", "status"]);
    assert_eq!(general["turns"], 1);

    // No lanes and no queued exit of its own.
    let out = env.run(&["chat", "--general", "run", "--lane", "x", "--detach", "ls"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no lanes"));
    let out = env.run(&["chat", "--general", "briefing"]);
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("Registered repos"));

    // MCP: `repo: "@general"` reaches the same chat; its own server allows
    // edits in the workspace and denies the repo's main checkout.
    let (mut child, mut mcp) = start_mcp(&env, &[]);
    let (is_error, text) = mcp.call_tool("pons_chat_status", json!({ "repo": "@general" }));
    assert!(!is_error, "{text}");
    let st: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(st["general"], true);
    assert_eq!(st["turns"], 1);
    let (is_error, text) = mcp.call_tool("pons_lanes", json!({ "repo": "@general" }));
    assert!(is_error && text.contains("isn't a repo"), "{text}");
    child.kill().unwrap();

    let ws = workspace.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &ws)]);
    let note = workspace.join("notes.md").to_string_lossy().into_owned();
    let reply = prompt(
        &mut mcp,
        "Write",
        json!({ "file_path": note, "content": "x" }),
    );
    assert_eq!(reply["behavior"], "allow", "{reply}");
    let main = env.root.join("README.md").to_string_lossy().into_owned();
    let reply = prompt(
        &mut mcp,
        "Write",
        json!({ "file_path": main, "content": "x" }),
    );
    assert_eq!(reply["behavior"], "deny", "{reply}");
    assert!(reply["message"].as_str().unwrap().contains("main checkout"));
    child.kill().unwrap();
}

/// Watches (L112): the general chat hears nothing from projects until the
/// owner asks it to watch them; `pons general` and the `pons_general_*`
/// tools manage watches and message repo chats; repo chats can't.
#[test]
fn general_watches_and_messages_to_repo_chats() {
    let env = Env::new();
    let root = std::fs::canonicalize(&env.root).unwrap();
    let name = root.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(env.json(&["general", "watches"]), json!([]));
    let status = env.json(&["general", "status"]);
    let me = status["repos"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["path"] == root.to_string_lossy().as_ref())
        .expect("the repo is listed")
        .clone();
    assert_eq!(me["watched"], false);

    let w = env.json(&["general", "watch", &name, "-m", "land what's green"]);
    assert_eq!(w["id"], 1);
    assert_eq!(w["repos"][0]["name"], name.as_str());
    let general = env.json(&["chat", "--general", "status"]);
    assert_eq!(general["watches"][0]["instructions"], "land what's green");

    // A message to the repo's chat, as the general chat would send it.
    let sent = env.json(&[
        "general",
        "send",
        &name,
        "what's left?",
        "--actor",
        "agent:general-chat@x",
    ]);
    assert_eq!(sent["watched"], true);
    let id = sent["id"].as_u64().unwrap();
    env.wait_until("the repo chat to answer", |s| {
        s["turns"] == 1 && s["running"] == false && s["queued"] == 0
    });
    let entries = env.entries();
    let user = entries.iter().find(|e| e["seq"] == id).unwrap();
    assert_eq!(user["from"], "agent:general-chat@x");
    assert!(
        user["text"]
            .as_str()
            .unwrap()
            .starts_with("[From the general chat]")
    );

    // Repo chats and agents can't direct other chats.
    let settings: Value = serde_json::from_str(&env.arg_after(0, "--settings").unwrap()).unwrap();
    assert!(
        settings["permissions"]["deny"]
            .as_array()
            .unwrap()
            .contains(&json!("mcp__pons__pons_general_send")),
        "{settings}"
    );
    let r = root.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &r)]);
    let (is_error, text) =
        mcp.call_tool("pons_general_send", json!({ "repo": r, "message": "loop" }));
    assert!(is_error && text.contains("general chat's"), "{text}");
    let (is_error, text) = mcp.call_tool("pons_general_status", json!({}));
    assert!(!is_error, "{text}");
    child.kill().unwrap();

    // The general chat's own server: watches through MCP.
    let ws = general["repo"].as_str().unwrap().to_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &ws)]);
    let (is_error, text) = mcp.call_tool("pons_general_unwatch", json!({ "all": true }));
    assert!(!is_error, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!([]));
    let (is_error, text) = mcp.call_tool(
        "pons_general_watch",
        json!({ "repos": [name], "instructions": "tell me when it lands" }),
    );
    assert!(!is_error, "{text}");
    child.kill().unwrap();
    assert_eq!(
        env.json(&["general", "watches"]).as_array().unwrap().len(),
        1
    );

    // Watches end with the general chat's session.
    env.ok(&["chat", "--general", "reset"]);
    assert_eq!(env.json(&["general", "watches"]), json!([]));
}

/// Projects on the owner's other machines (L117): only the general chat's
/// own server passes a reference on, and only to ponsd; lane agents, repo
/// chats and agents outside Pons are refused, by MCP and by the CLI.
#[test]
fn only_the_general_chat_names_another_machines_project() {
    let env = Env::new();
    let root = std::fs::canonicalize(&env.root).unwrap();
    let root = root.to_string_lossy().into_owned();
    let workspace = env.json(&["chat", "--general", "status"])["repo"]
        .as_str()
        .unwrap()
        .to_owned();
    let elsewhere = "@machine:nOther:/somewhere/project";
    let calls = [
        ("pons_chat_log", json!({ "repo": elsewhere })),
        ("pons_chat_status", json!({ "repo": elsewhere })),
        (
            "pons_general_send",
            json!({ "repo": elsewhere, "message": "hi" }),
        ),
        (
            "pons_general_watch",
            json!({ "repos": [elsewhere], "instructions": "x" }),
        ),
    ];
    for vars in [
        vec![("PONS_LANE", "fix"), ("PONS_AGENT_REPO", root.as_str())],
        // A lane agent started with the general chat's variables too.
        vec![("PONS_LANE", "fix"), ("PONS_CHAT", workspace.as_str())],
        vec![("PONS_CHAT", root.as_str())],
        // An agent outside Pons, with its own `pons mcp`.
        vec![],
        vec![("PONS_ACTOR", "agent:general-chat")],
    ] {
        let (mut child, mut mcp) = start_mcp(&env, &vars);
        for (tool, args) in &calls {
            let (is_error, text) = mcp.call_tool(tool, args.clone());
            assert!(is_error, "{vars:?} {tool}: {text}");
            assert!(
                text.contains("only by the General chat") || text.contains("general chat's"),
                "{vars:?} {tool}: {text}"
            );
        }
        child.kill().unwrap();
    }
    for vars in [
        vec![("PONS_LANE", "fix")],
        vec![("PONS_CHAT", root.as_str())],
        vec![("PONS_ACTOR", "agent:x")],
    ] {
        for args in [
            &["general", "send", elsewhere, "hi"][..],
            &["general", "watch", elsewhere, "-m", "x"],
        ] {
            let out = env
                .command()
                .args(args)
                .envs(vars.iter().copied())
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{vars:?} {args:?}");
            assert!(
                stderr.contains("only by the General chat"),
                "{vars:?} {args:?}: {stderr}"
            );
        }
    }

    // The general chat's own server passes it on; without ponsd on General's
    // computer nothing goes out.
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &workspace)]);
    for (tool, args) in &calls[..3] {
        let (is_error, text) = mcp.call_tool(tool, args.clone());
        assert!(is_error, "{tool}: {text}");
        assert!(text.contains("background service"), "{tool}: {text}");
    }
    // Alone, its status has nothing about other computers.
    let (is_error, text) = mcp.call_tool("pons_general_status", json!({}));
    assert!(!is_error, "{text}");
    let status: Value = serde_json::from_str(&text).unwrap();
    assert!(
        status.get("machines").is_none() && status.get("machines_error").is_none(),
        "{status}"
    );
    child.kill().unwrap();
}

/// The general chat messages an unwatched project's chat only with the
/// owner's yes to that message (L112): its run's `pons general send` and its
/// MCP tool called without the permission prompt's yes are refused before
/// anything is sent, in every approval mode; a watched project's go.
#[test]
fn the_general_chat_messages_an_unwatched_project_only_with_the_owners_yes() {
    let env = Env::new();
    let root = std::fs::canonicalize(&env.root).unwrap();
    let root = root.to_string_lossy().into_owned();
    let workspace = env.json(&["chat", "--general", "status"])["repo"]
        .as_str()
        .unwrap()
        .to_owned();
    let from_general = |text: &str| {
        env.command()
            .env("PONS_CHAT", &workspace)
            .args(["general", "send", &root, text])
            .output()
            .unwrap()
    };
    let got = |text: &str| {
        env.entries()
            .iter()
            .chain(env.json(&["chat", "status"])["queue"].as_array().unwrap())
            .any(|e| e["text"].as_str().is_some_and(|t| t.contains(text)))
    };
    for mode in ["ask", "auto", "full"] {
        env.ok(&["chat", "--general", "mode", mode]);
        let text = format!("unwatched in {mode}");
        let out = from_general(&text);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{mode}");
        assert!(stderr.contains("isn't watched"), "{mode}: {stderr}");
        let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &workspace)]);
        let (is_error, said) = mcp.call_tool(
            "pons_general_send",
            json!({ "repo": root, "message": text }),
        );
        assert!(is_error && said.contains("isn't watched"), "{mode}: {said}");
        assert!(!got(&text), "{mode}: nothing was sent");

        let w = env.json(&["general", "watch", &root, "-m", "x"]);
        let text = format!("watched in {mode}");
        let out = from_general(&text);
        assert!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let (is_error, said) = mcp.call_tool(
            "pons_general_send",
            json!({ "repo": root, "message": format!("{text} (mcp)") }),
        );
        assert!(!is_error, "{mode}: {said}");
        child.kill().unwrap();
        assert!(got(&text) && got(&format!("{text} (mcp)")), "{mode}");
        let id = w["id"].to_string();
        env.ok(&["general", "unwatch", "--id", &id]);
    }
    // A person's own message always goes.
    env.ok(&["general", "send", &root, "from the owner"]);
    assert!(got("from the owner"));
}

/// The general chat's ordinary `chat send` to a project gets the same check
/// as `general send` (L112): the check is where every message is queued, so
/// its run's CLI (as itself, or calling itself something else) and an MCP
/// server that says it's the general chat are refused before anything is
/// queued; the general chat's own MCP server doesn't offer the tool. A
/// watched project's go, and so do the owner's own.
#[test]
fn the_general_chats_ordinary_chat_send_is_checked_too() {
    let env = Env::new();
    let root = std::fs::canonicalize(&env.root).unwrap();
    let root = root.to_string_lossy().into_owned();
    let workspace = env.json(&["chat", "--general", "status"])["repo"]
        .as_str()
        .unwrap()
        .to_owned();
    let got = |text: &str| {
        env.entries()
            .iter()
            .chain(env.json(&["chat", "status"])["queue"].as_array().unwrap())
            .any(|e| e["text"].as_str().is_some_and(|t| t.contains(text)))
    };
    let runs = [
        vec![("PONS_CHAT", workspace.as_str())],
        vec![
            ("PONS_CHAT", workspace.as_str()),
            ("PONS_ACTOR", "agent:general-chat@opus"),
        ],
        vec![
            ("PONS_CHAT", workspace.as_str()),
            ("PONS_ACTOR", "agent:someone-else"),
        ],
        vec![("PONS_ACTOR", "agent:general-chat")],
    ];
    for (i, vars) in runs.iter().enumerate() {
        for spoof in [false, true] {
            let text = format!("unwatched cli {i} {spoof}");
            let mut cmd = env.command();
            cmd.envs(vars.iter().copied()).args(["chat", "send", &text]);
            if spoof {
                cmd.args(["--actor", "human:owner"]);
            }
            let out = cmd.output().unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{vars:?} {spoof}");
            assert!(stderr.contains("isn't watched"), "{vars:?}: {stderr}");
            assert!(!got(&text), "{vars:?} {spoof}: nothing was queued");
        }
    }
    // MCP: the general chat's own server has no pons_chat_send; one that
    // says it's the general chat is checked.
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &workspace)]);
    let (is_error, said) = mcp.call_tool(
        "pons_chat_send",
        json!({ "repo": root, "message": "unwatched mcp own" }),
    );
    assert!(is_error && said.contains("isn't available"), "{said}");
    child.kill().unwrap();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_ACTOR", "agent:general-chat@x")]);
    for actor in [None, Some("human:owner")] {
        let mut args = json!({ "repo": root, "message": "unwatched mcp" });
        if let Some(actor) = actor {
            args["actor"] = actor.into();
        }
        let (is_error, said) = mcp.call_tool("pons_chat_send", args);
        assert!(is_error && said.contains("isn't watched"), "{said}");
    }
    assert!(!got("unwatched mcp"), "nothing was queued");

    // Watched: they go.
    let w = env.json(&["general", "watch", &root, "-m", "x"]);
    let out = env
        .command()
        .env("PONS_CHAT", &workspace)
        .args(["chat", "send", "watched cli"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (is_error, said) = mcp.call_tool(
        "pons_chat_send",
        json!({ "repo": root, "message": "watched mcp" }),
    );
    assert!(!is_error, "{said}");
    child.kill().unwrap();
    assert!(got("watched cli") && got("watched mcp"));
    env.ok(&["general", "unwatch", "--id", &w["id"].to_string()]);
    // The owner's own always go.
    env.ok(&["chat", "send", "from the owner"]);
    assert!(got("from the owner"));
}

/// Approvals across projects (L119): the general chat's agent can look, but
/// its identity and environment answer nothing in any project, whatever it
/// claims to be; a person still can.
#[test]
fn the_general_chat_cannot_answer_a_projects_approvals() {
    let env = Env::new();
    let root = std::fs::canonicalize(&env.root).unwrap();
    let root = root.to_string_lossy().into_owned();
    let workspace = env.json(&["chat", "--general", "status"])["repo"]
        .as_str()
        .unwrap()
        .to_owned();

    // The repo's chat and one of its agents wait for a person.
    let mut runs = Vec::new();
    for (vars, tool, input) in [
        (
            vec![("PONS_CHAT", root.as_str())],
            "Bash",
            json!({ "command": "npm publish" }),
        ),
        (
            vec![("PONS_LANE", "fix"), ("PONS_AGENT_REPO", root.as_str())],
            "AskUserQuestion",
            json!({ "questions": [{ "question": "Ship it?", "header": "Ship", "options": [{ "label": "Yes" }, { "label": "No" }] }] }),
        ),
    ] {
        let (child, mut mcp) = start_mcp(&env, &vars);
        mcp.send(
            json!({ "jsonrpc": "2.0", "id": 99, "method": "tools/call", "params": {
            "name": "pons_permission_prompt",
            "arguments": { "tool_name": tool, "input": input, "tool_use_id": "toolu_x" },
        } }),
        );
        runs.push((child, mcp));
        let want = runs.len();
        for _ in 0..100 {
            if env.json(&["chat", "approvals"]).as_array().unwrap().len() == want {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let waiting = || env.json(&["chat", "approvals"]);
    let before = waiting();
    assert_eq!(before.as_array().unwrap().len(), 2, "{before}");
    assert_eq!(before[1]["requester"], "agent");
    assert_eq!(before[1]["lane"], "fix");

    // The CLI, in the general chat's environment: as itself, with its
    // identity dropped, and claiming to be a person.
    let general = ("PONS_CHAT", workspace.as_str());
    let itself = ("PONS_ACTOR", "agent:general-chat@opus");
    let person = ("PONS_ACTOR", "human:owner");
    for vars in [
        vec![general, itself],
        vec![general],
        vec![general, person],
        vec![itself],
    ] {
        for args in [
            &["chat", "answer", "1", "allow"][..],
            &["chat", "answer", "1", "allow", "--always"],
            &["chat", "answer", "1", "deny"],
            &["chat", "reply", "2", "--pick", "1=Yes"],
            &["chat", "reply", "2", "--dismiss"],
        ] {
            let out = env
                .command()
                .args(args)
                .envs(vars.iter().copied())
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{vars:?} {args:?}");
            assert!(
                stderr.contains("only a person"),
                "{vars:?} {args:?}: {stderr}"
            );
        }
    }

    // Its MCP server: refused, and the policy never asks or allows.
    for vars in [vec![general, itself], vec![general, person], vec![itself]] {
        let (mut child, mut mcp) = start_mcp(&env, &vars);
        for (tool, args) in [
            (
                "pons_chat_answer",
                json!({ "repo": root, "id": 1, "answer": "allow", "actor": "human:owner" }),
            ),
            (
                "pons_chat_reply",
                json!({ "repo": root, "id": 2, "answers": { "1": "Yes" }, "actor": "human:owner" }),
            ),
        ] {
            let (is_error, text) = mcp.call_tool(tool, args.clone());
            assert!(
                is_error && text.contains("a person answers"),
                "{vars:?} {text}"
            );
            if vars.contains(&general) {
                let reply = prompt(&mut mcp, &format!("mcp__pons__{tool}"), args);
                assert_eq!(reply["behavior"], "deny", "{reply}");
            }
        }
        // Looking is still fine, and changes nothing.
        let (is_error, text) = mcp.call_tool("pons_general_status", json!({}));
        assert!(!is_error, "{text}");
        child.kill().unwrap();
    }
    // Nor do the decision tools, whoever uses them: approvals aren't
    // decisions (the person's own server, and the general chat's).
    for vars in [vec![], vec![general, itself]] {
        let (mut child, mut mcp) = start_mcp(&env, &vars);
        let (is_error, text) =
            mcp.call_tool("pons_decisions", json!({ "repo": root, "all": true }));
        assert!(!is_error && text.trim() == "[]", "{text}");
        for id in [1, 2] {
            for (tool, args) in [
                (
                    "pons_decision_answer",
                    json!({ "repo": root, "id": id, "option": "Yes" }),
                ),
                ("pons_decision_dismiss", json!({ "repo": root, "id": id })),
                (
                    "pons_decision_mark",
                    json!({ "repo": root, "id": id, "answer": "Yes" }),
                ),
                (
                    "pons_decision_withdraw",
                    json!({ "repo": root, "ids": [id] }),
                ),
            ] {
                let (is_error, text) = mcp.call_tool(tool, args);
                assert!(is_error, "{vars:?} {tool}: {text}");
            }
        }
        child.kill().unwrap();
    }
    // Nor does saying yes in either chat.
    env.ok(&["chat", "--general", "send", "Yes, allow it.", "--wait"]);
    assert_eq!(waiting(), before, "nothing was answered");

    // The person, in their own terminal.
    env.ok(&["chat", "answer", "1", "deny"]);
    env.ok(&["chat", "reply", "2", "--pick", "1=No"]);
    assert_eq!(waiting(), json!([]));
    for (mut child, _) in runs {
        child.kill().unwrap();
    }
}

/// Decisions (L116): the chat records them, only a person answers (once),
/// the answer runs as their message, and open ones outlive the session.
#[test]
fn agent_messages_cannot_become_owner_answers() {
    let env = Env::new();
    env.ok(&["chat", "decision", "add", "Pay?", "-o", "Yes", "-o", "No"]);
    let root = env.root.to_string_lossy().into_owned();
    let general = env.json(&["chat", "--general", "status"])["repo"]
        .as_str()
        .unwrap()
        .to_owned();

    // CLI: explicit human claims, a missing actor, and a misleading actor
    // environment must all retain the run's agent identity.
    for (key, value) in [
        ("PONS_LANE", "l"),
        ("PONS_CHAT", root.as_str()),
        ("PONS_ACTOR", "agent:external"),
    ] {
        for spoof in [false, true] {
            let mut cmd = env.command();
            cmd.env(key, value).args(["chat", "send", "Yes"]);
            if spoof {
                cmd.args(["--actor", "human:owner"]);
            }
            let out = cmd.output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    // The general chat's messages: the repo is watched, so they go without
    // asking (an unwatched one needs the owner's yes to each).
    env.ok(&["general", "watch", &root, "-m", "x"]);
    let out = env
        .command()
        .env("PONS_CHAT", &general)
        .env("PONS_ACTOR", "human:owner")
        .args(["general", "send", &root, "Yes", "--actor", "human:owner"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // MCP: lane and external harnesses may send messages, but cannot make
    // them human by overriding the actor argument.
    for vars in [
        vec![("PONS_LANE", "l")],
        vec![("PONS_ACTOR", "agent:external")],
    ] {
        let (mut child, mut mcp) = start_mcp(&env, &vars);
        let (err, text) = mcp.call_tool(
            "pons_chat_send",
            json!({ "message": "Yes", "actor": "human:owner" }),
        );
        assert!(!err, "{text}");
        for tool in ["pons_decision_answer", "pons_decision_dismiss"] {
            let (err, text) = mcp.call_tool(
                tool,
                json!({ "id": 1, "option": "Yes", "actor": "human:owner" }),
            );
            assert!(err, "{tool}: {text}");
        }
        child.kill().unwrap();
    }
    let (mut child, mut mcp) = start_mcp(
        &env,
        &[("PONS_CHAT", &general), ("PONS_ACTOR", "human:owner")],
    );
    let (err, text) = mcp.call_tool(
        "pons_general_send",
        json!({ "repo": root, "message": "Yes" }),
    );
    assert!(!err, "{text}");
    child.kill().unwrap();

    env.wait_until("agent messages read", |s| {
        s["running"] == false && s["queued"] == 0
    });
    let entries = env.entries();
    let messages: Vec<_> = entries.iter().filter(|e| e["kind"] == "user").collect();
    assert_eq!(messages.len(), 10);
    for message in messages {
        assert!(
            message["from"].as_str().unwrap().starts_with("agent:"),
            "{message}"
        );
    }
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);
    let (err, text) = mcp.call_tool("pons_decision_mark", json!({ "id": 1, "answer": "Yes" }));
    assert!(err && text.contains("no person has written"), "{text}");
    child.kill().unwrap();
    assert_eq!(env.json(&["chat", "decisions"])[0]["state"], "open");
}

#[test]
fn decisions_wait_for_a_person() {
    let env = Env::new();
    let root = env.root.to_string_lossy().into_owned();
    let ask = |q: &str| {
        json!({
            "question": q,
            "options": [{ "label": "Yes" }, { "label": "No", "description": "keep the free plan" }],
            "recommended": "Yes",
            "reason": "it's cheap",
        })
    };

    // The chat's own server: it records in its own chat whatever `repo` says,
    // and can't answer or dismiss.
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);
    let (is_error, text) = mcp.call_tool(
        "pons_decision_add",
        json!({ "repo": "@general", "decisions": [ask("Pay for X?"), ask("Rename Y?"), ask("Drop Z?")] }),
    );
    assert!(!is_error, "{text}");
    for tool in ["pons_decision_answer", "pons_decision_dismiss"] {
        let (is_error, text) = mcp.call_tool(tool, json!({ "id": 1, "option": "Yes" }));
        assert!(is_error && text.contains("a person"), "{tool}: {text}");
    }
    let (is_error, text) = mcp.call_tool("pons_decision_mark", json!({ "id": 1, "answer": "Yes" }));
    assert!(is_error && text.contains("no person has written"), "{text}");
    let (is_error, text) = mcp.call_tool("pons_decision_withdraw", json!({ "ids": [3] }));
    assert!(!is_error, "{text}");
    child.kill().unwrap();
    assert_eq!(env.json(&["chat", "--general", "decisions"]), json!([]));
    let open = env.json(&["chat", "decisions"]);
    assert_eq!(open.as_array().unwrap().len(), 2, "{open}");
    assert_eq!(env.json(&["chat", "status"])["decisions"], open);

    // Lane agents have no decisions, and can't answer the chat's.
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_LANE", "l"), ("PONS_AGENT_REPO", &root)]);
    for (tool, args) in [
        ("pons_decision_add", json!({ "decisions": [ask("Hm?")] })),
        ("pons_decision_withdraw", json!({ "ids": [1] })),
        ("pons_decision_mark", json!({ "id": 1, "answer": "Yes" })),
        ("pons_decision_answer", json!({ "id": 1, "option": "Yes" })),
        ("pons_decision_dismiss", json!({ "id": 1 })),
    ] {
        let (is_error, text) = mcp.call_tool(tool, args);
        assert!(is_error, "{tool}: {text}");
    }
    child.kill().unwrap();

    // Nor can a shell inside a chat, a lane agent or another agent.
    for (k, v) in [
        ("PONS_CHAT", root.as_str()),
        ("PONS_LANE", "l"),
        ("PONS_ACTOR", "agent:claude@x"),
    ] {
        for args in [
            vec!["chat", "decision", "answer", "1", "Yes"],
            vec!["chat", "decision", "dismiss", "1"],
        ] {
            let out = env.command().env(k, v).args(&args).output().unwrap();
            assert!(!out.status.success(), "{k}: {args:?}");
            assert!(String::from_utf8_lossy(&out.stderr).contains("only a person"));
        }
    }
    assert_eq!(env.json(&["chat", "decisions"]), open, "nothing changed");
    assert_eq!(env.json(&["chat", "status"])["turns"], 0);

    // Open ones are in a fresh session's briefing.
    env.ok(&["chat", "reset"]);
    let briefing = env.ok(&["chat", "briefing"]);
    assert!(
        briefing.contains("Open decisions") && briefing.contains("Rename Y?"),
        "{briefing}"
    );

    // Both owner interfaces ask in the original chat without sending a
    // choice. Losing the first response must not duplicate the notices.
    let rev = open[0]["rev"].as_u64().unwrap().to_string();
    let args = [
        "chat",
        "decision",
        "answer",
        "1",
        "--clarify",
        "ELI5",
        "--request-id",
        "ask-cli",
        "--expected-rev",
        &rev,
    ];
    let question = env.json(&args);
    assert_eq!(question["decision"], open[0]);
    assert_eq!(env.json(&args)["id"], question["id"]);
    let (mut child, mut mcp) = start_mcp(&env, &[]);
    let (err, text) = mcp.call_tool(
        "pons_decision_answer",
        json!({
            "id":1,"clarify":"What if I pick option two?","request_id":"ask-mcp",
            "actor":"human:owner","expected_rev":open[0]["rev"]
        }),
    );
    assert!(!err, "{text}");
    child.kill().unwrap();
    assert_eq!(env.json(&["chat", "decisions"]), open);
    assert_eq!(env.json(&["chat", "status"])["turns"], 0);
    assert_eq!(
        env.entries()
            .iter()
            .filter(|e| e["kind"] == "notice"
                && e["text"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("Decision 1 · ")))
            .count(),
        4
    );

    // A person's answer runs as their message, once.
    let sent = env.json(&["chat", "decision", "answer", "1", "2"]);
    assert_eq!(sent["decision"]["answer"], "No");
    assert_eq!(sent["decision"]["closed_via"]["client"], "cli");
    assert!(sent["decision"]["closed_via"]["pid"].is_u64());
    let again = env.run(&["chat", "decision", "answer", "1", "Yes"]);
    assert!(String::from_utf8_lossy(&again.stderr).contains("already answered: No"));
    env.wait_until("the answer's turn", |s| {
        s["turns"] == 1 && s["running"] == false && s["queued"] == 0
    });
    let entries = env.entries();
    let said: Vec<&Value> = entries.iter().filter(|e| e["kind"] == "user").collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0]["seq"], sent["id"]);
    assert_eq!(said[0]["text"], "Decision 1: Pay for X?\nMy answer: No");
    assert_eq!(said[0]["via"], sent["decision"]["closed_via"]);
    assert!(said[0]["from"].as_str().unwrap().starts_with("human:"));
    assert!(env.prompt(0).contains("My answer: No"), "{}", env.prompt(0));

    // Answered in the chat: the agent marks it, with nothing sent.
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);
    let (is_error, text) = mcp.call_tool("pons_decision_mark", json!({ "id": 2, "answer": "no" }));
    assert!(!is_error, "{text}");
    child.kill().unwrap();
    assert_eq!(env.json(&["chat", "decisions"]), json!([]));
    assert_eq!(env.json(&["chat", "status"])["turns"], 1);
    let all = env.json(&["chat", "decisions", "--all"]);
    let states: Vec<&str> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["answered", "answered", "withdrawn"]);

    // The chat's settings say the same as its server.
    let settings: Value = serde_json::from_str(&env.arg_after(0, "--settings").unwrap()).unwrap();
    let has = |list: &str, tool: &str| {
        settings["permissions"][list]
            .as_array()
            .unwrap()
            .contains(&json!(format!("mcp__pons__{tool}")))
    };
    assert!(has("deny", "pons_decision_answer") && has("deny", "pons_decision_dismiss"));
    assert!(has("allow", "pons_decision_add") && has("allow", "pons_decision_mark"));
}

/// decision-sync: the owner answers a project's decision in the general chat.
/// General marks it in the project, not one of its own with the same id, and
/// the project's chat is told.
#[test]
fn general_marks_a_projects_decision_the_owner_answered_there() {
    let env = Env::new();
    let root = env.root.to_string_lossy().into_owned();
    env.ok(&[
        "chat",
        "decision",
        "add",
        "Pay for X?",
        "-o",
        "Yes",
        "-o",
        "No",
    ]);
    let general = env.json(&["chat", "--general", "status"])["repo"]
        .as_str()
        .unwrap()
        .to_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &general)]);
    // General's own decision 1.
    let (is_error, text) = mcp.call_tool(
        "pons_decision_add",
        json!({ "decisions": [{ "question": "Rename Y?", "options": [{ "label": "Yes" }, { "label": "No" }] }] }),
    );
    assert!(!is_error, "{text}");
    env.ok(&["chat", "send", "--general", "Yes, pay for X", "--wait"]);
    let (is_error, text) = mcp.call_tool(
        "pons_decision_mark",
        json!({ "repo": root, "id": 1, "answer": "Yes" }),
    );
    assert!(!is_error, "{text}");
    child.kill().unwrap();

    let own = env.json(&["chat", "--general", "decisions"]);
    assert_eq!(
        own[0]["question"], "Rename Y?",
        "General's own stays open: {own}"
    );
    assert_eq!(env.json(&["chat", "decisions"]), json!([]));
    let all = env.json(&["chat", "decisions", "--all"]);
    assert_eq!(all[0]["answer"], "Yes", "{all}");
    assert_eq!(all[0]["answered_in"]["chat"], "@general", "{all}");
    assert_eq!(all[0]["closed_via"]["client"], "mcp", "{all}");
    let told = env.entries().into_iter().any(|e| {
        e["kind"] == "event"
            && e["text"]
                .as_str()
                .unwrap()
                .contains("Answered in the general chat")
    });
    assert!(told, "the project's chat is told");
}

/// Call `tool` while the owner answers approval `id` with `answer`, after
/// `before` has run.
fn call_and_answer(
    env: &Env,
    mcp: &mut Mcp,
    (tool, input): (&str, Value),
    id: u64,
    answer: &str,
    before: impl FnOnce(&Value) + Send,
) -> (bool, String) {
    std::thread::scope(|s| {
        s.spawn(|| {
            wait_pending(env, id);
            let pending = env.json(&["chat", "approvals"]);
            before(&pending[0]);
            env.ok(&["chat", "answer", &id.to_string(), answer]);
        });
        mcp.call_tool(tool, input)
    })
}

/// The owner's tools are refused to every run, and a lane agent that also
/// has its chat's variables is a lane agent.
#[test]
fn owner_tools_are_refused_in_runs() {
    let env = Env::new();
    env.ok(&["lane", "new", "api", "--intent", "API work"]);
    let root = env.root.to_string_lossy().into_owned();
    for vars in [
        vec![("PONS_CHAT", root.as_str())],
        vec![("PONS_LANE", "api"), ("PONS_AGENT_REPO", root.as_str())],
        vec![("PONS_ACTOR", "agent:ask")],
    ] {
        let (mut child, mut mcp) = start_mcp(&env, &vars);
        for (tool, input) in [
            (
                "pons_remote_token_create",
                json!({ "name": "x", "scope": "admin" }),
            ),
            (
                "pons_remote_user_set",
                json!({ "principal": "x", "role": "owner" }),
            ),
            (
                "pons_approve",
                json!({ "lane": "api", "confirm_human": true, "actor": "human:x" }),
            ),
            ("pons_daemon_serve_remote", json!({})),
        ] {
            let (is_error, text) = mcp.call_tool(tool, input);
            assert!(
                is_error && text.contains("isn't available to the main chat or agents"),
                "{tool}: {text}"
            );
        }
        for tool in pons_api::chat::approvals::OWNER_ONLY {
            let (is_error, text) = mcp.call_tool(
                tool,
                json!({ "mode": "full", "checks": ["local"], "confirm_human": true }),
            );
            assert!(
                is_error && text.contains("isn't available to the main chat or agents"),
                "{tool}: {text}"
            );
        }
        child.kill().unwrap();
    }
    assert!(!env.home.join("tokens.json").exists());

    let (mut child, mut mcp) = start_mcp(
        &env,
        &[
            ("PONS_LANE", "api"),
            ("PONS_AGENT_REPO", &root),
            ("PONS_CHAT", &root),
        ],
    );
    let (is_error, text) = mcp.call_tool("pons_note", json!({ "lane": "api", "text": "done" }));
    assert!(!is_error, "{text}");
    let main = env.root.join("README.md").to_string_lossy().into_owned();
    let lane = std::fs::canonicalize(env.root.parent().unwrap().join("lanes/api")).unwrap();
    let own = lane.join("a.rs").to_string_lossy().into_owned();
    assert_eq!(
        prompt(&mut mcp, "Edit", json!({ "file_path": own }))["behavior"],
        "allow"
    );
    assert_eq!(
        prompt(&mut mcp, "Edit", json!({ "file_path": main }))["behavior"],
        "deny"
    );
    // A decision is the chat's, so a lane agent has none.
    let reply = prompt(&mut mcp, "mcp__pons__pons_decision_add", json!({}));
    assert_eq!(reply["behavior"], "deny");
    child.kill().unwrap();
}

#[test]
fn actor_only_runs_do_not_skip_owner_questions() {
    let env = Env::new();
    env.ok(&["lane", "new", "work", "--intent", "work"]);
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_ACTOR", "agent:ask")]);
    for (tool, input) in [
        (
            "pons_add_remote",
            json!({ "url": "https://example.com/x.git" }),
        ),
        (
            "pons_preview_start",
            json!({ "lane": "work", "command": "echo preview" }),
        ),
        (
            "pons_land",
            json!({ "lane": "work", "allow_secrets": ["config"] }),
        ),
    ] {
        let (is_error, text) = mcp.call_tool(tool, input);
        assert!(
            is_error && text.contains("can't tell which repo this run is for"),
            "{tool}: {text}"
        );
    }
    // Ordinary reads still work without an approval destination.
    let (is_error, text) = mcp.call_tool("pons_authority", json!({}));
    assert!(!is_error, "{text}");
    assert_eq!(git(&env.root, &["remote"]), "");
    let lane = env.root.parent().unwrap().join("lanes/work");
    std::fs::write(lane.join("plain.txt"), "ordinary work\n").unwrap();
    // An ordinary landing still needs a bound project to enforce the
    // owner's hold. Actor identity alone cannot supply that binding.
    let before = git(&env.root, &["rev-parse", "main"]);
    let (is_error, text) = mcp.call_tool("pons_land", json!({ "lane": "work" }));
    assert!(
        is_error && text.contains("can't tell which repo this run is for"),
        "{text}"
    );
    assert_eq!(git(&env.root, &["rev-parse", "main"]), before);
    assert_eq!(
        std::fs::read_to_string(lane.join("plain.txt")).unwrap(),
        "ordinary work\n"
    );
    env.ok(&["land", "work"]);
    assert_eq!(git(&env.root, &["show", "main:plain.txt"]), "ordinary work");
    child.kill().unwrap();
}

/// Some tools ask the owner once, in `pons mcp`, whatever the mode.
#[test]
fn some_tools_ask_the_owner_first_in_runs() {
    let env = Env::new();
    env.ok(&["lane", "new", "web", "--intent", "web"]);
    let root = env.root.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);
    let remote = || json!({ "url": "https://example.com/x.git" });
    // The permission prompt doesn't ask a second time.
    let reply = prompt(&mut mcp, "mcp__pons__pons_add_remote", remote());
    assert_eq!(reply["behavior"], "allow");
    let (is_error, text) = call_and_answer(
        &env,
        &mut mcp,
        ("pons_add_remote", remote()),
        1,
        "deny",
        |_| {},
    );
    assert!(is_error && text.contains("A person denied this"), "{text}");
    assert_eq!(git(&env.root, &["remote"]), "");
    let (is_error, text) = call_and_answer(
        &env,
        &mut mcp,
        ("pons_add_remote", remote()),
        2,
        "allow",
        |_| {},
    );
    assert!(!is_error, "{text}");
    assert_eq!(git(&env.root, &["remote"]), "origin");
    // Looking doesn't ask.
    let (is_error, text) = mcp.call_tool("pons_authority", json!({}));
    assert!(!is_error, "{text}");

    let ran = env.out.join("ran");
    let preview = json!({
        "lane": "web",
        "command": format!("touch {}", ran.display()),
        "timeout_secs": 1,
    });
    let (is_error, text) = call_and_answer(
        &env,
        &mut mcp,
        ("pons_preview_start", preview),
        3,
        "deny",
        |a| assert!(a["summary"].as_str().unwrap().contains("touch"), "{a}"),
    );
    assert!(is_error && text.contains("A person denied this"), "{text}");
    assert!(!ran.exists());
    child.kill().unwrap();
}

#[test]
fn nested_landing_approval_cannot_outlive_a_hold_and_release() {
    let env = Env::new();
    std::fs::write(
        env.root.join("pons.toml"),
        "[protect]\npaths = [\"safe/**\"]\n",
    )
    .unwrap();
    git(&env.root, &["add", "pons.toml"]);
    git(&env.root, &["commit", "--quiet", "-m", "protect"]);
    env.ok(&["lane", "new", "guard", "--intent", "protected"]);
    let lane = env.root.parent().unwrap().join("lanes/guard");
    std::fs::create_dir_all(lane.join("safe")).unwrap();
    std::fs::write(lane.join("safe/file"), "reviewed\n").unwrap();
    env.ok(&["chat", "open"]);
    let catalog = env.json(&["chat", "threads", "list"]);
    let id = catalog[0]["thread_id"].as_str().unwrap();
    let root = env.root.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);
    let before = git(&env.root, &["rev-parse", "main"]);
    let land = || ("pons_land", json!({"lane":"guard"}));
    let (failed, text) = call_and_answer(&env, &mut mcp, land(), 1, "allow", |card| {
        assert_eq!(card["category"], "protected_paths");
        assert_eq!(card["input"]["trunk_commit_id"], before);
        env.ok(&["chat", "threads", "hold", "--thread-id", id]);
        env.ok(&["chat", "threads", "release_hold", "--thread-id", id]);
    });
    assert!(failed && text.contains("changed the hold"), "{text}");
    assert_eq!(git(&env.root, &["rev-parse", "main"]), before);
    assert!(env.json(&["review", "guard"])["approval"].is_null());
    let (failed, text) = call_and_answer(&env, &mut mcp, land(), 2, "allow", |_| {});
    assert!(!failed, "{text}");
    assert_eq!(git(&env.root, &["show", "main:safe/file"]), "reviewed");
    let evidence = env.json(&["chat", "threads", "checkpoint", "--thread-id", id]);
    let receipts = evidence["current"]["landing_receipts"].as_array().unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0]["approval_ids"], json!([2]));
    assert_eq!(receipts[0]["outcome"]["status"], "recorded_locally");
    assert_eq!(
        receipts[0]["outcome"]["commit_id"],
        git(&env.root, &["rev-parse", "main"])
    );
    assert!(!evidence.to_string().contains("safe/file"));
    assert_eq!(evidence["can_resume"], false);
    let snapshot = env.json(&["chat", "threads", "snapshot", "--thread-id", id]);
    let last = &snapshot["last_verified_result"];
    assert_eq!(last["kind"], "local_landing");
    assert_eq!(last["commit_id"], receipts[0]["outcome"]["commit_id"]);
    assert_eq!(last["verified_ms"], receipts[0]["outcome"]["verified_ms"]);
    assert_eq!(snapshot["checks"], "unknown");
    assert_eq!(snapshot["landing_summary"]["unverified"], 0);
    assert!(!snapshot.to_string().contains("safe/file"));
    let unchanged = env.json(&[
        "chat",
        "threads",
        "snapshot",
        "--thread-id",
        id,
        "--cursor",
        snapshot["cursor"].as_str().unwrap(),
    ]);
    assert_eq!(unchanged["unchanged"], true);
    assert!(unchanged.get("last_verified_result").is_none());
    let checked = pons_core::trunk::now();
    let cache = |at: i64| {
        let state = json!({(catalog[0]["repo"].as_str().unwrap()): {
            "head":last["commit_id"], "health":"red", "checked_at":at,
            "failed_checks":["private check name"]
        }});
        std::fs::write(env.home.join("trunk.json"), state.to_string()).unwrap();
    };
    let poll = |prev: &Value| {
        env.json(&[
            "chat",
            "threads",
            "snapshot",
            "--thread-id",
            id,
            "--cursor",
            prev["cursor"].as_str().unwrap(),
        ])
    };
    cache(checked);
    let fresh = poll(&snapshot);
    assert_eq!(fresh["checks"], "red");
    assert_eq!(fresh["check_evidence"]["commit_id"], last["commit_id"]);
    assert_eq!(fresh["check_evidence"]["checked_at_secs"], checked);
    assert!(!fresh.to_string().contains("private check name"));
    assert_eq!(poll(&fresh)["unchanged"], true);
    cache(checked - 121);
    let stale = poll(&fresh);
    assert_eq!(stale["checks"], "unknown");
    assert!(stale.get("check_evidence").is_none());
    assert_eq!(stale["last_verified_result"], *last);
    child.kill().unwrap();
}

/// A yes to protected paths is for the version on the card.
#[test]
fn approving_protected_paths_covers_the_version_shown() {
    let env = Env::new();
    std::fs::write(
        env.root.join("pons.toml"),
        "[protect]\npaths = [\"safe/**\"]\n",
    )
    .unwrap();
    git(&env.root, &["add", "pons.toml"]);
    git(&env.root, &["commit", "--quiet", "-m", "protect"]);
    env.ok(&["lane", "new", "p", "--intent", "protected"]);
    let lane = env.root.parent().unwrap().join("lanes/p");
    std::fs::create_dir_all(lane.join("safe")).unwrap();
    std::fs::write(lane.join("safe/a.txt"), "shown\n").unwrap();
    let root = env.root.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);
    let land = || ("pons_land", json!({ "lane": "p" }));

    let before = git(&env.root, &["rev-parse", "main"]);
    let (is_error, text) = call_and_answer(&env, &mut mcp, land(), 1, "allow", |a| {
        assert_eq!(a["category"], "protected_paths");
        std::fs::write(lane.join("safe/a.txt"), "changed while it waited\n").unwrap();
    });
    assert!(
        is_error && text.contains("changed after it was shown"),
        "{text}"
    );
    assert_eq!(git(&env.root, &["rev-parse", "main"]), before);
    assert!(env.json(&["review", "p"])["approval"].is_null());

    let (is_error, text) = call_and_answer(&env, &mut mcp, land(), 2, "allow", |_| {});
    assert!(!is_error, "{text}");
    assert_eq!(
        git(&env.root, &["show", "main:safe/a.txt"]),
        "changed while it waited"
    );
    child.kill().unwrap();
}

/// A run can't waive a secret finding itself, and the owner's waiver is for
/// the version on the card.
#[test]
fn waiving_secrets_is_the_owners_and_covers_the_version_shown() {
    let env = Env::new();
    env.ok(&["lane", "new", "s", "--intent", "config"]);
    let lane = env.root.parent().unwrap().join("lanes/s");
    let key = |tail: &str| format!("key = AKIA{tail}\n");
    std::fs::write(lane.join("a.env"), key("Q3EGRTYUIOP2SDFG")).unwrap();
    let root = env.root.to_string_lossy().into_owned();
    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);
    let land = || {
        (
            "pons_land",
            json!({ "lane": "s", "allow_secrets": ["a.env"] }),
        )
    };
    let before = git(&env.root, &["rev-parse", "main"]);
    let (is_error, text) = call_and_answer(&env, &mut mcp, land(), 1, "deny", |a| {
        assert_eq!(a["category"], "secrets");
        assert_eq!(a["input"]["allow_secrets"], json!(["a.env:1"]));
    });
    assert!(is_error && text.contains("they denied it"), "{text}");
    let (is_error, text) = call_and_answer(&env, &mut mcp, land(), 2, "allow", |_| {
        std::fs::write(lane.join("a.env"), key("Q3EGRTYUIOP2SDFH")).unwrap();
    });
    assert!(
        is_error && text.contains("changed after it was shown"),
        "{text}"
    );
    assert_eq!(git(&env.root, &["rev-parse", "main"]), before);

    // The CLI in a run asks too.
    let out = env
        .command()
        .args(["land", "s", "--allow-secret", "a.env"])
        .env("PONS_CHAT", &root)
        .env("PONS_APPROVAL_TIMEOUT_SECS", "0.5")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(git(&env.root, &["rev-parse", "main"]), before);

    let (is_error, text) = call_and_answer(&env, &mut mcp, land(), 4, "allow", |_| {});
    assert!(!is_error, "{text}");
    assert_ne!(git(&env.root, &["rev-parse", "main"]), before);
    child.kill().unwrap();
}

/// A run has its own variables, not those of the run it was started from
/// or of its wrapper.
#[test]
fn runs_start_with_their_own_variables() {
    let env = Env::new();
    let vars = |n: usize| -> std::collections::BTreeMap<String, String> {
        std::fs::read_to_string(env.out.join(format!("env-{n}.txt")))
            .unwrap()
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    };
    env.json(&["chat", "send", "hello", "--wait"]);
    let chat = vars(0);
    assert!(chat.contains_key("PONS_CHAT") && chat.contains_key("PONS_HOME"));
    for gone in ["PONS_CHAT_FIFO", "PONS_AGENT_EXIT", "PONS_CHAT_PROMPT"] {
        assert!(!chat.contains_key(gone), "{gone}: {chat:?}");
    }

    let out = env
        .command()
        .args(["agent", "start", "helper", "-t", "help"])
        .env("PONS_CHAT", &env.root)
        .env("PONS_CHAT_FIFO", "/nowhere/fifo")
        .env("PONS_ACTOR", "agent:main-chat")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let file = env.out.join("args-1.txt");
    for _ in 0..200 {
        if file.exists() && env.out.join("env-1.txt").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let agent = vars(1);
    assert_eq!(agent["PONS_LANE"], "helper");
    assert!(agent["PONS_ACTOR"].starts_with("agent:claude"), "{agent:?}");
    assert!(agent.contains_key("PONS_AGENT_REPO") && agent.contains_key("PONS_HOME"));
    for gone in ["PONS_CHAT", "PONS_CHAT_FIFO", "PONS_AGENT_EXIT"] {
        assert!(!agent.contains_key(gone), "{gone}: {agent:?}");
    }
}

#[test]
fn general_lands_a_projects_review_after_the_owner_answers() {
    let env = Env::new();
    std::fs::write(
        env.root.join("pons.toml"),
        "[protect]\npaths = [\"safe/**\"]\n\n[[check]]\nname = \"review-test\"\nrun = \"echo checked\"\n",
    )
    .unwrap();
    git(&env.root, &["add", "pons.toml"]);
    git(&env.root, &["commit", "--quiet", "-m", "protect"]);
    env.ok(&["lane", "new", "work", "--intent", "work"]);
    let lane = env.root.parent().unwrap().join("lanes/work");
    std::fs::create_dir_all(lane.join("safe")).unwrap();
    std::fs::write(lane.join("safe/file"), "review me\n").unwrap();
    let general = env.json(&["chat", "--general", "open"]);
    let root = general["status"]["repo"].as_str().unwrap();
    let (mut child, mut mcp) = start_mcp(
        &env,
        &[("PONS_CHAT", root), ("PONS_APPROVAL_TIMEOUT_SECS", "15")],
    );
    std::thread::scope(|s| {
        s.spawn(|| {
            for _ in 0..200 {
                let pending = env.json(&["chat", "--general", "approvals"]);
                if let Some(a) = pending.as_array().and_then(|a| a.first()) {
                    assert_eq!(a["category"], "protected_paths");
                    assert_eq!(a["lane"], "work");
                    env.ok(&["chat", "--general", "answer", &a["id"].to_string(), "allow"]);
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            panic!("no approval in General");
        });
        let (is_error, text) = mcp.call_tool(
            "pons_land",
            json!({ "repo": env.root, "lane": "work", "test": true }),
        );
        assert!(!is_error, "{text}");
    });
    assert_eq!(git(&env.root, &["show", "main:safe/file"]), "review me");
    child.kill().unwrap();
}

/// L163: the MCP caller cannot choose the chat, authorizing message or summary.
/// Its running turn ends once, and the next real runner input gets a briefing.
#[test]
fn handoff_end_is_self_only_and_next_turn_is_briefed() {
    let env = Env::new();
    std::fs::write(env.out.join("hold-turn"), "").unwrap();
    let sent = env
        .command()
        .env("FAKE_SLOW_SECS", "0")
        .args([
            "--json",
            "chat",
            "send",
            "SLOW hand off and end",
            "--actor",
            "human:owner",
        ])
        .output()
        .unwrap();
    assert!(
        sent.status.success(),
        "{}",
        String::from_utf8_lossy(&sent.stderr)
    );
    let sent: Value = serde_json::from_slice(&sent.stdout).unwrap();
    env.wait_until("running handoff", |s| s["running"] == true);
    let root = env.root.to_string_lossy().into_owned();
    // Lane identity wins even when PONS_CHAT is inherited. Both entry points
    // refuse before consulting or changing the main chat's active request.
    let vars = [
        ("PONS_CHAT", root.as_str()),
        ("PONS_LANE", "worker"),
        ("PONS_AGENT_REPO", root.as_str()),
    ];
    let (mut child, mut mcp) = start_mcp(&env, &vars);
    let (error, text) = mcp.call_tool("pons_chat_handoff_end", json!({"from":"human:owner"}));
    assert!(error && text.contains("lane agents"), "{text}");
    child.kill().unwrap();
    child.wait().unwrap();
    let output = env
        .command()
        .envs(vars)
        .args(["chat", "handoff-end", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let refused: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        refused["error"].as_str().unwrap().contains("lane agents"),
        "{refused}"
    );

    let (mut child, mut mcp) = start_mcp(&env, &[("PONS_CHAT", &root)]);
    let (error, text) = mcp.call_tool(
        "pons_chat_handoff_end",
        json!({
            "repo": "/not-the-calling-chat", "from": "human:spoofed",
            "requested_by": {"seq": 99999, "from": "human:spoofed"},
            "summary": "spoofed summary"
        }),
    );
    assert!(!error, "{text}");
    let scheduled: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(scheduled["session"], 1);
    assert_eq!(scheduled["ending"], true);
    assert_eq!(scheduled["queued"], 0);
    child.kill().unwrap();
    child.wait().unwrap();
    std::fs::remove_file(env.out.join("hold-turn")).unwrap();
    env.wait_until("handoff archive", |s| s["session"] == 2);
    let archived = env.json(&["chat", "show", "1"]);
    assert_eq!(archived["session"]["ended_by"], "handoff");
    assert_eq!(
        archived["session"]["requested_by"],
        json!({"seq": sent["id"], "from":"human:owner"})
    );
    assert_eq!(archived["session"]["summary"], "done");
    assert_eq!(archived["session"]["turns"], 1);
    env.ok(&["chat", "send", "continue", "--wait"]);
    assert!(env.prompt(1).contains("# Briefing"));
    assert!(env.prompt(1).contains("done"));
    assert!(!env.args(1).contains(&"--resume".to_owned()));
}

#[test]
fn thread_catalog_retries_across_clients_and_refuses_run_access() {
    let env = Env::new();
    let (mut server, mut mcp) = start_mcp(&env, &[]);
    let (error, result) = mcp.call_tool(
        "pons_chat_threads",
        json!({"op":"create","request_id":"first","message":"private fixture"}),
    );
    assert!(!error, "{result}");
    let created: Value = serde_json::from_str(&result).unwrap();
    drop(mcp);
    server.wait().unwrap();
    let retry = env.json(&[
        "chat",
        "threads",
        "create",
        "--request-id",
        "first",
        "--message",
        "private fixture",
    ]);
    assert_eq!(created, retry);
    assert_eq!(
        env.json(&["chat", "threads", "list"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(env.processes(), 0);
    let (mut server, mut mcp) = start_mcp(&env, &[("PONS_CHAT", env.root.to_str().unwrap())]);
    for request in [
        json!({"op":"list"}),
        json!({"op":"open","thread_id":created["thread_id"]}),
    ] {
        let (error, result) = mcp.call_tool("pons_chat_threads", request);
        assert!(error && !result.contains("private fixture"), "{result}");
    }
    drop(mcp);
    server.wait().unwrap();
}
