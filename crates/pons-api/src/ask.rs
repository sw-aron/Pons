//! Semantic `why`: answer a question about the code from Pons's own history.
//!
//! 1. Pick keywords from the question and find the files that mention them
//!    (`git grep` over the lane's or trunk's commit, plus path matches).
//! 2. For the best lines in the top files, ask `why`: the change, intent,
//!    actor, thread and checks behind them. Add recent landings.
//! 3. Unless only the context was asked for, give all that to a headless
//!    agent that may read but not edit, and return its answer with the
//!    changes it cited.
//!
//! Runs in the caller's process, like checks, so a slow model never holds
//! up the daemon.

use std::collections::{BTreeMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use pons_core::runs::RunUsage;
use serde::{Deserialize, Serialize};

use crate::agents::parse_usage;
use crate::cost::LandingRuns;
use crate::{Request, decode, dispatch};

const MAX_KEYWORDS: usize = 8;
const MAX_FILES: usize = 5;
const LINES_PER_FILE: usize = 2;
const EXCERPT_RADIUS: usize = 8;
const EXCERPT_LIMIT: usize = 4 * 1024;
const RECENT_LANDINGS: usize = 10;
const ASK_TIMEOUT: Duration = Duration::from_secs(600);

/// One matching line in a candidate file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskMatch {
    pub line: usize,
    pub text: String,
}

/// A file that looks relevant to the question.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskFile {
    pub path: String,
    pub score: u32,
    /// Best-matching lines (most keywords first).
    pub matches: Vec<AskMatch>,
    /// Lines around the best match, numbered.
    pub excerpt: String,
}

/// A change behind some of the relevant lines (from `why`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskChange {
    pub change_id: Option<String>,
    pub commit_id: String,
    /// "landed", "unlanded" or "git".
    pub source: String,
    pub lane: Option<String>,
    pub intent: String,
    pub actor: Option<String>,
    pub thread: Option<String>,
    pub checks: Vec<String>,
    /// Where it shows up, e.g. `src/a.rs:10-24`.
    pub locations: Vec<String>,
}

/// Everything gathered to answer a question.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskContext {
    pub question: String,
    /// "trunk" or the lane name.
    pub revision: String,
    pub commit_id: String,
    pub keywords: Vec<String>,
    pub files: Vec<AskFile>,
    pub changes: Vec<AskChange>,
    pub recent_landings: Vec<LandingRuns>,
}

/// Result of `pons ask`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskOutcome {
    pub question: String,
    /// `null` with `--context-only`.
    pub answer: Option<String>,
    /// Change ids from the context that the answer mentions.
    pub cited_change_ids: Vec<String>,
    /// Lanes of the cited changes, and lanes the answer names.
    pub cited_lanes: Vec<String>,
    pub agent: Option<String>,
    pub model: Option<String>,
    /// What the answer cost (claude reports tokens and USD, codex tokens).
    pub usage: Option<RunUsage>,
    pub context: AskContext,
}

/// Options for [`ask`].
#[derive(Debug, Clone, Default)]
pub struct AskOptions {
    /// Ask about a lane's current change instead of trunk.
    pub lane: Option<String>,
    /// "claude" (default) or "codex".
    pub agent: Option<String>,
    pub model: Option<String>,
    /// Return only the gathered context; don't run an agent.
    pub context_only: bool,
}

pub async fn ask(repo: &Path, question: &str, options: &AskOptions) -> Result<AskOutcome, String> {
    if question.trim().is_empty() {
        return Err("ask a question".into());
    }
    let context = gather(repo, question.trim(), options.lane.as_deref()).await?;
    if options.context_only {
        return Ok(AskOutcome {
            question: context.question.clone(),
            answer: None,
            cited_change_ids: Vec::new(),
            cited_lanes: Vec::new(),
            agent: None,
            model: None,
            usage: None,
            context,
        });
    }
    let agent = options.agent.clone().unwrap_or_else(|| "claude".to_owned());
    let argv = ask_argv(&agent, options.model.as_deref(), &ask_prompt(&context))?;
    let workdir = match &options.lane {
        Some(lane) => {
            let view: pons_engine::LaneView =
                decode(dispatch(repo, Request::Status { lane: lane.clone() }).await?)?;
            PathBuf::from(view.lane.path)
        }
        None => pons_engine::find_root(repo).map_err(|e| e.to_string())?,
    };
    let (code, stdout, stderr) =
        tokio::task::spawn_blocking(move || run_with_timeout(&argv, &workdir, ASK_TIMEOUT))
            .await
            .map_err(|e| format!("running {agent} failed: {e}"))??;
    let parsed = parse_usage(&stdout);
    let answer = match parsed.answer.clone() {
        Some(a) if !parsed.is_error => a,
        Some(a) => return Err(format!("{agent} reported an error: {}", a.trim())),
        None if code == Some(0) && !stdout.trim().is_empty() && !looks_like_json(&stdout) => {
            stdout.trim().to_owned()
        }
        None => {
            let detail = if stderr.trim().is_empty() {
                stdout
            } else {
                stderr
            };
            let start = detail.len().saturating_sub(2000);
            let start = (start..=detail.len())
                .find(|&i| detail.is_char_boundary(i))
                .unwrap_or(detail.len());
            return Err(format!(
                "{agent} gave no answer (exit {}): {}",
                code.map_or("signal".to_owned(), |c| c.to_string()),
                detail[start..].trim()
            ));
        }
    };
    // The ask agent gets no secrets, but it reads the repo and could quote
    // one; answers are shown and may be stored, so redact every value in scope.
    let answer = crate::secrets::redact_in_scope(repo, &answer)?;
    let (cited_change_ids, cited_lanes) = citations(&answer, &context);
    Ok(AskOutcome {
        question: context.question.clone(),
        answer: Some(answer.trim().to_owned()),
        cited_change_ids,
        cited_lanes,
        agent: Some(agent),
        model: options.model.clone().or(parsed.model),
        usage: (!parsed.usage.is_empty()).then_some(parsed.usage),
        context,
    })
}

fn looks_like_json(s: &str) -> bool {
    s.trim_start().starts_with('{')
}

/// The read-only, headless command for an ask.
fn ask_argv(agent: &str, model: Option<&str>, prompt: &str) -> Result<Vec<String>, String> {
    let mut argv: Vec<String> = match agent {
        // Plan mode can read and search but not edit or run commands; the
        // disallowed tools are a second lock on the same door.
        "claude" => [
            "claude",
            "--output-format",
            "json",
            "--disallowedTools",
            "Edit,Write,MultiEdit,NotebookEdit",
            "--permission-mode",
            "plan",
        ]
        .map(str::to_owned)
        .to_vec(),
        "codex" => [
            "codex",
            "exec",
            "--ephemeral",
            "--sandbox",
            "read-only",
            "--json",
        ]
        .map(str::to_owned)
        .to_vec(),
        other => {
            return Err(format!(
                "unknown agent {other:?} (use \"claude\" or \"codex\")"
            ));
        }
    };
    if let Some(m) = model {
        argv.push(if agent == "claude" { "--model" } else { "-m" }.to_owned());
        argv.push(m.to_owned());
    }
    if agent == "claude" {
        argv.push("-p".to_owned());
    }
    argv.push(prompt.to_owned());
    Ok(argv)
}

fn run_with_timeout(
    argv: &[String],
    dir: &Path,
    timeout: Duration,
) -> Result<(Option<i32>, String, String), String> {
    let (program, args) = argv.split_first().ok_or("empty command")?;
    let mut command = Command::new(pons_platform::process::program(program));
    command
        .args(args)
        .current_dir(dir)
        .env("PONS_ACTOR", format!("agent:{program}"));
    pons_platform::run_env::clear(&mut command);
    crate::agents::guard_agent_billing(&mut command, program);
    crate::agent_guard::check_command(&command, std::ffi::OsStr::new(program))?;
    // It changes nothing: in the sandbox, when agents' runs are. Codex
    // keeps its own read-only one (one doesn't start inside another), but
    // neither starts if the setting can't be read.
    if crate::sandbox::applies()?
        && program != "codex"
        && let Some(sandbox) = crate::sandbox::for_program(crate::sandbox::Work::Nothing)?
    {
        command = sandbox.contain(&command)?;
    }
    run_command_with_timeout(command, timeout)
}

/// Run `command` with stdout and stderr captured, killing it after `timeout`.
pub(crate) fn run_command_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> Result<(Option<i32>, String, String), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start {program}: {e}"))?;
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = stdout.read_to_end(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = stderr.read_to_end(&mut s);
        s
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{program} didn't answer within {}s",
                    timeout.as_secs()
                ));
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    let stdout = String::from_utf8_lossy(&out.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err.join().unwrap_or_default()).into_owned();
    Ok((status.code(), stdout, stderr))
}

fn ask_prompt(context: &AskContext) -> String {
    format!(
        "Answer a question about the code in this repository using its Pons history: which change wrote \
         the relevant code, its intent (why it was made), who made it (human or agent and model), the \
         conversation thread, and the checks it passed.\n\n\
         Question: {}\n\n\
         Context gathered by Pons (candidate files with excerpts, the changes behind them, recent landings), as JSON:\n\
         {}\n\n\
         You may read files in the current directory to confirm details, but don't change anything. \
         Answer concisely. Cite the changes you rely on by the first 12 characters of their change id, \
         like [change abcdefghijkl], and name lanes where it helps. If the history doesn't explain it, say so.",
        context.question,
        serde_json::to_string_pretty(context).unwrap_or_default()
    )
}

/// Which context changes and lanes the answer mentions.
fn citations(answer: &str, context: &AskContext) -> (Vec<String>, Vec<String>) {
    let lower = answer.to_lowercase();
    let mut ids = Vec::new();
    let mut lanes = Vec::new();
    let push = |v: &mut Vec<String>, s: &str| {
        if !v.iter().any(|x| x == s) {
            v.push(s.to_owned());
        }
    };
    let mut known: Vec<(String, Option<String>)> = context
        .changes
        .iter()
        .filter_map(|c| c.change_id.clone().map(|id| (id, c.lane.clone())))
        .collect();
    known.extend(context.recent_landings.iter().map(|l| {
        (
            l.landing.landing.change_id.clone(),
            Some(l.landing.landing.lane.clone()),
        )
    }));
    for (id, lane) in &known {
        if id.len() >= 8 && lower.contains(&id[..8].to_lowercase()) {
            push(&mut ids, id);
            if let Some(lane) = lane {
                push(&mut lanes, lane);
            }
        }
    }
    for (_, lane) in &known {
        if let Some(lane) = lane
            && lane.len() >= 3
            && !lane.starts_with('(')
            && contains_word(&lower, &lane.to_lowercase())
        {
            push(&mut lanes, lane);
        }
    }
    (ids, lanes)
}

fn contains_word(haystack: &str, word: &str) -> bool {
    haystack.match_indices(word).any(|(i, _)| {
        let before = haystack[..i].chars().next_back();
        let after = haystack[i + word.len()..].chars().next();
        let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
        boundary(before) && boundary(after)
    })
}

const STOPWORDS: &[&str] = &[
    "about", "after", "all", "and", "any", "are", "because", "been", "before", "but", "can",
    "code", "could", "did", "does", "doing", "done", "for", "from", "get", "gets", "had", "has",
    "have", "how", "into", "its", "just", "line", "lines", "made", "make", "more", "not", "now",
    "our", "out", "should", "some", "than", "that", "the", "their", "them", "then", "there",
    "these", "they", "this", "those", "use", "used", "uses", "using", "was", "way", "were", "what",
    "when", "where", "which", "while", "who", "why", "will", "with", "work", "works", "would",
    "you", "your", "file", "files", "function", "exist", "exists", "added", "change", "changed",
    "changes", "happen", "happens", "here", "need", "needed", "repo",
];

/// Identifier-like words from the question, most specific first.
pub(crate) fn keywords(question: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut words: Vec<String> = question
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| w.len() >= 3)
        .map(str::to_lowercase)
        .filter(|w| !STOPWORDS.contains(&w.as_str()))
        .filter(|w| seen.insert(w.clone()))
        .collect();
    // Identifier-looking words (snake_case, digits, long) are the best clues.
    words.sort_by_key(|w| {
        let specific = w.contains('_') || w.chars().any(|c| c.is_ascii_digit());
        (
            std::cmp::Reverse(specific),
            std::cmp::Reverse(w.len().min(12)),
        )
    });
    words.truncate(MAX_KEYWORDS);
    words
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = pons_platform::git::command()
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    // `git grep` exits 1 for "no matches".
    (out.status.success() || out.status.code() == Some(1))
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn gather(repo: &Path, question: &str, lane: Option<&str>) -> Result<AskContext, String> {
    let root = pons_engine::find_root(repo).map_err(|e| e.to_string())?;
    let list: pons_engine::FileList = decode(
        dispatch(
            repo,
            Request::Files {
                lane: lane.map(str::to_owned),
            },
        )
        .await?,
    )?;
    let commit = list.commit_id.clone();
    let keywords = keywords(question);

    // Score files: each keyword found in the content or the path.
    let tracked: HashSet<&str> = list.files.iter().map(String::as_str).collect();
    let mut scores: BTreeMap<String, u32> = BTreeMap::new();
    for kw in &keywords {
        if let Some(out) = git(
            &root,
            &["grep", "-I", "-i", "-c", "-F", "-e", kw, &commit, "--"],
        ) {
            for line in out.lines() {
                let rest = line.strip_prefix(&format!("{commit}:")).unwrap_or(line);
                let Some((path, count)) = rest.rsplit_once(':') else {
                    continue;
                };
                if !tracked.contains(path) {
                    continue;
                }
                let count: u32 = count.parse().unwrap_or(1);
                *scores.entry(path.to_owned()).or_default() += 10 + count.min(10);
            }
        }
        for path in &list.files {
            let name = path.to_lowercase();
            if name.contains(kw.as_str()) {
                let in_file_name = name
                    .rsplit('/')
                    .next()
                    .is_some_and(|f| f.contains(kw.as_str()));
                *scores.entry(path.clone()).or_default() += if in_file_name { 25 } else { 12 };
            }
        }
    }
    let mut ranked: Vec<(String, u32)> = scores.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    ranked.truncate(MAX_FILES);

    let mut files = Vec::new();
    let mut changes: Vec<AskChange> = Vec::new();
    for (path, score) in ranked {
        let mut args: Vec<&str> = vec!["grep", "-n", "-I", "-i", "-F"];
        for kw in &keywords {
            args.extend(["-e", kw.as_str()]);
        }
        args.extend([commit.as_str(), "--", path.as_str()]);
        let mut matches: Vec<(usize, AskMatch)> = git(&root, &args)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let rest = l.strip_prefix(&format!("{commit}:{path}:"))?;
                let (n, text) = rest.split_once(':')?;
                let lower = text.to_lowercase();
                let hits = keywords
                    .iter()
                    .filter(|k| lower.contains(k.as_str()))
                    .count();
                Some((
                    hits,
                    AskMatch {
                        line: n.parse().ok()?,
                        text: text.trim().chars().take(200).collect(),
                    },
                ))
            })
            .collect();
        matches.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.line.cmp(&b.1.line)));
        let matches: Vec<AskMatch> = matches.into_iter().map(|(_, m)| m).take(5).collect();
        let best = matches.first().map_or(1, |m| m.line);
        let excerpt = git(&root, &["show", &format!("{commit}:{path}")])
            .map(|text| excerpt(&text, best))
            .unwrap_or_default();

        let mut why_lines: Vec<usize> = matches
            .iter()
            .map(|m| m.line)
            .take(LINES_PER_FILE)
            .collect();
        if why_lines.is_empty() {
            why_lines.push(1);
        }
        for line in why_lines {
            let Ok(value) = dispatch(
                repo,
                Request::Why {
                    path: path.clone(),
                    line: Some(line),
                    lane: lane.map(str::to_owned),
                },
            )
            .await
            else {
                continue;
            };
            let Ok(why) = decode::<pons_engine::WhyOutcome>(value) else {
                continue;
            };
            for h in why.hunks {
                let location = if h.start_line == h.end_line {
                    format!("{path}:{}", h.start_line)
                } else {
                    format!("{path}:{}-{}", h.start_line, h.end_line)
                };
                let same = |c: &&mut AskChange| {
                    c.commit_id == h.commit_id
                        && (c.change_id == h.change_id || h.change_id.is_none())
                };
                match changes.iter_mut().find(|c| same(c)) {
                    Some(c) => {
                        if !c.locations.contains(&location) {
                            c.locations.push(location);
                        }
                    }
                    None => changes.push(AskChange {
                        change_id: h.change_id,
                        commit_id: h.commit_id,
                        source: h.source,
                        lane: h.lane,
                        intent: h.intent,
                        actor: h.actor.or(Some(format!("{} (git author)", h.author))),
                        thread: h.thread,
                        checks: h.checks,
                        locations: vec![location],
                    }),
                }
            }
        }
        files.push(AskFile {
            path,
            score,
            matches,
            excerpt,
        });
    }

    let recent_landings: Vec<LandingRuns> = decode(
        dispatch(
            repo,
            Request::Log {
                limit: RECENT_LANDINGS,
            },
        )
        .await?,
    )?;
    Ok(AskContext {
        question: question.to_owned(),
        revision: list.revision,
        commit_id: commit,
        keywords,
        files,
        changes,
        recent_landings,
    })
}

/// Numbered lines around `line` (1-based), capped in size.
fn excerpt(text: &str, line: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = line.saturating_sub(EXCERPT_RADIUS + 1);
    let end = (line + EXCERPT_RADIUS).min(lines.len());
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate().take(end).skip(start) {
        let row = format!("{:>5}  {}\n", i + 1, l);
        if out.len() + row.len() > EXCERPT_LIMIT {
            out.push_str("  [...]\n");
            break;
        }
        out.push_str(&row);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_ask_uses_temporary_sessions() {
        let argv = ask_argv("codex", None, "example").unwrap();
        assert_eq!(&argv[..3], ["codex", "exec", "--ephemeral"]);
    }

    #[test]
    fn picks_identifier_keywords() {
        let k = keywords("Why does refresh_token retry 3 times in the auth client?");
        assert_eq!(k[0], "refresh_token");
        assert!(k.contains(&"retry".to_owned()));
        assert!(k.contains(&"auth".to_owned()));
        assert!(!k.contains(&"why".to_owned()));
        assert!(!k.contains(&"the".to_owned()));
    }

    #[test]
    fn excerpt_is_numbered() {
        let text: String = (1..=30).map(|i| format!("l{i}\n")).collect();
        let e = excerpt(&text, 15);
        assert!(e.starts_with("    7  l7\n"), "{e}");
        assert!(e.contains("   15  l15\n"));
        assert!(e.ends_with("   23  l23\n"), "{e}");
    }

    #[test]
    fn word_boundaries() {
        assert!(contains_word("see lane auth-fix.", "auth-fix"));
        assert!(!contains_word("see lane auth-fixes", "auth-fix"));
    }
}
