//! Long Bash commands go to the background in the chats (#247, L136 part
//! 2a).
//!
//! A live chat is one `claude -p --input-format stream-json` process, and
//! Claude Code reads new input only between steps: while a foreground Bash
//! command runs (a polling loop, a build), the person's messages wait for
//! it. Two things keep that short, for the main chat and the general chat
//! only (lane agents are left alone):
//!
//! - **A PreToolUse hook** ([`settings`], in the chat's `--settings`) runs
//!   `pons chat hook bash` before each Bash call. It sets
//!   `run_in_background` on calls that wait or run long
//!   ([`should_background`]): a timeout over [`FOREGROUND_LIMIT_MS`],
//!   loops that sleep or poll the network, `sleep` of 30 s or more,
//!   `watch`, `tail -f`, `--watch`. Everything else is left alone. It
//!   answers with `updatedInput` only, no permission decision, so the call
//!   still goes through the chat's approvals.
//! - **A safety net** ([`env`]): `CLAUDE_CODE_AUTO_BACKGROUND_TIMEOUT_MS`
//!   makes Claude Code move a foreground command that's still running after
//!   [`FOREGROUND_LIMIT_MS`] to the background (it isn't stopped).
//!
//! Claude Code tells the model when a background command ends, also after
//! its turn ended (it starts a turn by itself), and the model reads the
//! output file to check on it before that.

use serde_json::{Value, json};

/// How long a chat's Bash command may hold the chat in the foreground.
pub const FOREGROUND_LIMIT_MS: u64 = 30_000;

/// Claude Code's setting for moving a long foreground command to the
/// background (main agent only).
pub const AUTO_BACKGROUND_ENV: &str = "CLAUDE_CODE_AUTO_BACKGROUND_TIMEOUT_MS";

/// What the model is told when the hook moves its command.
const CONTEXT: &str = "Pons ran this command in the background so the chat keeps taking \
messages while it runs. You'll be told when it ends; read its output file to check on it before \
that, and don't sleep or poll in the foreground while you wait.";

/// The `hooks` part of the chat's Claude Code settings.
pub fn settings() -> Value {
    let pons = super::pons_bin();
    let command = format!(
        "{} chat hook bash",
        pons_platform::shell::sh_quote(&pons.to_string_lossy())
    );
    json!({
        "PreToolUse": [{
            "matcher": "Bash",
            "hooks": [{ "type": "command", "command": command, "timeout": 10 }],
        }]
    })
}

/// Set the safety net on the chat's `claude` process, unless it's already
/// set in Pons's environment (then that value is inherited).
pub fn env(command: &mut std::process::Command) {
    if std::env::var_os(AUTO_BACKGROUND_ENV).is_none() {
        command.env(AUTO_BACKGROUND_ENV, FOREGROUND_LIMIT_MS.to_string());
    }
}

/// `pons chat hook bash`: read the hook's input on stdin and print the
/// answer. Prints nothing (Claude Code goes on unchanged) for anything it
/// doesn't rewrite or can't read; it never fails, since a hook's error
/// could block the call.
pub fn run_stdio() {
    use std::io::{Read, Write};
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return;
    }
    if let Some(answer) = respond(&input) {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{answer}");
        let _ = out.flush();
    }
}

/// The hook's answer to a PreToolUse input (JSON), if it moves the call to
/// the background.
pub fn respond(hook_input: &str) -> Option<String> {
    let event: Value = serde_json::from_str(hook_input).ok()?;
    if event.get("tool_name").and_then(Value::as_str) != Some("Bash") {
        return None;
    }
    let input = event.get("tool_input")?.as_object()?;
    if !should_background(&Value::Object(input.clone())) {
        return None;
    }
    let mut updated = input.clone();
    updated.insert("run_in_background".into(), Value::Bool(true));
    Some(
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "updatedInput": updated,
                "additionalContext": CONTEXT,
            }
        })
        .to_string(),
    )
}

/// Whether a Bash call (its tool input) should run in the background: it
/// isn't already, and it asks for more than [`FOREGROUND_LIMIT_MS`] or its
/// command waits ([`waits`]).
pub fn should_background(input: &Value) -> bool {
    if input.get("run_in_background").and_then(Value::as_bool) == Some(true) {
        return false;
    }
    let long = input
        .get("timeout")
        .and_then(Value::as_f64)
        .is_some_and(|ms| ms > FOREGROUND_LIMIT_MS as f64);
    long || input
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(waits)
}

/// Programs a polling loop waits on.
const POLLERS: &[&str] = &[
    "sleep", "curl", "wget", "dig", "nslookup", "host", "nc", "ping", "gh",
];

/// Whether a shell command waits or polls: a `while`/`until` loop that
/// sleeps or polls the network, a `for` loop that sleeps, `sleep` of 30 s
/// or more, `watch`, `tail -f`, `gh run watch` or a `--watch` flag. A
/// heuristic on words, not a shell parser.
pub fn waits(command: &str) -> bool {
    let segments = segments(command);
    let programs: Vec<(&str, &[&str])> = segments
        .iter()
        .filter_map(|words| {
            let words = strip_prefixes(words);
            words.split_first().map(|(p, rest)| (*p, rest))
        })
        .collect();
    let has = |names: &[&str]| programs.iter().any(|(p, _)| names.contains(&base(p)));
    let opens = |keyword: &str| segments.iter().any(|w| w.first() == Some(&keyword));
    if (opens("while") || opens("until")) && has(POLLERS) {
        return true;
    }
    if opens("for") && has(&["sleep"]) {
        return true;
    }
    if segments.iter().flatten().any(|w| *w == "--watch") {
        return true;
    }
    programs.iter().any(|(program, args)| match base(program) {
        "sleep" => sleep_secs(args).is_none_or(|secs| secs >= 30.0),
        "watch" => true,
        "tail" => args.iter().any(|a| follows(a)),
        "gh" => args.first() == Some(&"run") && args.get(1) == Some(&"watch"),
        _ => false,
    })
}

/// The command's simple commands, as words: split at `;`, `&`, `|`,
/// newlines, parentheses, braces and backticks.
fn segments(command: &str) -> Vec<Vec<&str>> {
    command
        .split([';', '&', '|', '\n', '(', ')', '{', '}', '`'])
        .map(|s| s.split_whitespace().collect::<Vec<_>>())
        .filter(|w| !w.is_empty())
        .collect()
}

/// A simple command's words without what comes before the program: shell
/// keywords (`do`, `then`, `while`, `!`, ...), `time`/`nohup`/`exec`/
/// `command`/`env`, and variable assignments.
fn strip_prefixes<'a, 'b>(mut words: &'b [&'a str]) -> &'b [&'a str] {
    const PREFIXES: &[&str] = &[
        "do", "then", "else", "elif", "while", "until", "if", "!", "time", "nohup", "exec",
        "command", "env", "$",
    ];
    while let Some((first, rest)) = words.split_first() {
        if PREFIXES.contains(first) || super::shell::is_assignment(first) {
            words = rest;
        } else {
            break;
        }
    }
    words
}

/// A program's name without its directory (`/bin/sleep` → `sleep`).
fn base(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// How long `sleep`'s arguments sleep, in seconds (their sum, as GNU
/// `sleep` does); `None` when it can't tell (`infinity`, a variable).
fn sleep_secs(args: &[&str]) -> Option<f64> {
    let mut total = 0.0;
    let mut any = false;
    for arg in args {
        const NUMBER: [char; 11] = ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '.'];
        let unit = arg.trim_start_matches(NUMBER);
        let number = &arg[..arg.len() - unit.len()];
        let scale = match unit {
            "" | "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            "d" => 86400.0,
            _ => return None,
        };
        total += number.parse::<f64>().ok()? * scale;
        any = true;
    }
    any.then_some(total)
}

/// Whether a `tail` argument follows the file (`-f`, `-F`, `--follow`, or
/// short flags with `f` in them, like `-qf`).
fn follows(arg: &str) -> bool {
    if let Some(long) = arg.strip_prefix("--") {
        return long == "follow" || long.starts_with("follow=");
    }
    arg.strip_prefix('-').is_some_and(|flags| {
        flags.chars().all(|c| c.is_ascii_alphabetic()) && flags.contains(['f', 'F'])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polling_and_waiting_commands_go_to_the_background() {
        for command in [
            "while ! curl -sf localhost:3000; do sleep 2; done",
            "until gh run view 123 --json status | grep -q completed; do sleep 10; done",
            "until [ -f /tmp/done ]; do sleep 1; done; cat /tmp/done",
            "for i in $(seq 1 60); do dig +short example.com && break; sleep 5; done",
            "for i in 1 2 3; do\n  echo $i\n  sleep 20\ndone",
            "while true; do ping -c1 host && break; done",
            "cd app && sleep 45 && curl localhost",
            "sleep 30",
            "sleep 1m",
            "sleep 10 20",
            "sleep infinity",
            "sleep $DELAY",
            "/bin/sleep 120",
            "watch -n 5 kubectl get pods",
            "tail -f server.log",
            "tail -n 100 -F log.txt",
            "tail --follow=name log.txt",
            "tail -qf a b",
            "npx vitest --watch",
            "gh run watch 123",
            "gh pr checks 7 --watch",
            "FOO=1 nohup sleep 300",
            "(sleep 60; echo hi)",
            "echo start; time sleep 90",
        ] {
            assert!(waits(command), "should wait: {command}");
        }
    }

    #[test]
    fn ordinary_commands_stay_in_the_foreground() {
        for command in [
            "ls -la",
            "git status && git log --oneline | head",
            "cargo test -p pons-api",
            "while read line; do echo \"$line\"; done < list.txt",
            "for f in *.rs; do wc -l \"$f\"; done",
            "sleep 2 && curl -s localhost:3000/health",
            "sleep 0.5",
            "tail -n 50 server.log",
            "tail -100 log",
            "curl -s https://example.com",
            "gh run view 123",
            "grep -rn watch src/",
            "echo sleeping",
            "",
        ] {
            assert!(!waits(command), "should not wait: {command}");
        }
    }

    #[test]
    fn long_timeouts_go_to_the_background_and_backgrounded_calls_are_left_alone() {
        let call = |input: Value| should_background(&input);
        assert!(call(json!({"command": "make", "timeout": 120000})));
        assert!(call(json!({"command": "make", "timeout": 30001.0})));
        assert!(!call(json!({"command": "make", "timeout": 30000})));
        assert!(!call(json!({"command": "make"})));
        assert!(!call(
            json!({"command": "sleep 60", "run_in_background": true})
        ));
        assert!(call(
            json!({"command": "sleep 60", "run_in_background": false})
        ));
        assert!(!call(json!({"timeout": "soon"})));
    }

    #[test]
    fn the_answer_keeps_the_input_and_only_adds_run_in_background() {
        let input = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "tail -f log", "description": "Follow the log", "timeout": 5000},
        });
        let answer: Value = serde_json::from_str(&respond(&input.to_string()).unwrap()).unwrap();
        let out = &answer["hookSpecificOutput"];
        assert_eq!(out["hookEventName"], "PreToolUse");
        assert_eq!(
            out["updatedInput"],
            json!({"command": "tail -f log", "description": "Follow the log", "timeout": 5000, "run_in_background": true})
        );
        // No permission decision: the call still goes through approvals.
        assert!(out.get("permissionDecision").is_none());
        assert!(
            out["additionalContext"]
                .as_str()
                .unwrap()
                .contains("background")
        );
    }

    #[test]
    fn other_calls_and_bad_input_get_no_answer() {
        let ask = |v: Value| respond(&v.to_string());
        assert_eq!(
            ask(json!({"tool_name": "Bash", "tool_input": {"command": "ls"}})),
            None
        );
        assert_eq!(
            ask(json!({"tool_name": "Read", "tool_input": {"command": "sleep 99"}})),
            None
        );
        assert_eq!(ask(json!({"tool_name": "Bash"})), None);
        assert_eq!(respond("not json"), None);
        assert_eq!(respond(""), None);
    }

    #[test]
    fn the_hook_runs_pons_for_bash_calls() {
        let hooks = settings();
        let entry = &hooks["PreToolUse"][0];
        assert_eq!(entry["matcher"], "Bash");
        let command = entry["hooks"][0]["command"].as_str().unwrap();
        assert!(command.ends_with("' chat hook bash"), "{command}");
        assert_eq!(entry["hooks"][0]["type"], "command");
    }

    #[test]
    fn the_safety_net_is_set_unless_pons_has_its_own() {
        let mut command = std::process::Command::new("claude");
        env(&mut command);
        let set = command
            .get_envs()
            .find(|(k, _)| *k == AUTO_BACKGROUND_ENV)
            .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()));
        if std::env::var_os(AUTO_BACKGROUND_ENV).is_some() {
            assert_eq!(set, None, "inherited instead");
        } else {
            assert_eq!(set.as_deref(), Some("30000"));
        }
    }
}
