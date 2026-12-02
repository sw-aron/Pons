//! The shared-assets inventory: MCP servers, skills, agent definitions,
//! agent instructions and environment keys, across the user's own config and
//! every registered repo.
//!
//! It finds and lists them, so you can see what each project has and what's
//! duplicated, and marks each against the shared library
//! ([`crate::library`]), which is how they are shared between projects.
//!
//! Nothing secret is returned: MCP servers show only their command name or
//! URL host, and `.env` files only their variable names, never values.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    McpServer,
    Skill,
    Agent,
    Instructions,
    EnvKeys,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asset {
    pub kind: AssetKind,
    pub name: String,
    /// "user" for the user's own config, else the repo root it belongs to.
    pub scope: String,
    /// Which tool reads it: "claude", "codex", "agents" (the shared
    /// `.agents/` convention) or "any".
    pub tool: String,
    /// The file it was found in.
    pub source: String,
    /// A short, non-secret description.
    pub detail: String,
    /// Compared with the Pons library (`pons library`): "same", "differs" or
    /// "missing" for MCP servers, skills and agents; null for other kinds.
    #[serde(default)]
    pub library: Option<String>,
}

/// Find every asset in the user's config and in the given repo roots.
pub fn inventory(repos: &[PathBuf]) -> Vec<Asset> {
    let mut out = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(home) = &home {
        let claude_json = read_json(&home.join(".claude.json"));
        if let Some(json) = &claude_json {
            mcp_from_json(
                &mut out,
                json.get("mcpServers"),
                "user",
                "claude",
                &home.join(".claude.json"),
            );
        }
        mcp_from_codex(&mut out, &home.join(".codex").join("config.toml"), "user");
        skills_in(
            &mut out,
            &home.join(".claude").join("skills"),
            "user",
            "claude",
        );
        skills_in(
            &mut out,
            &home.join(".codex").join("skills"),
            "user",
            "codex",
        );
        skills_in(
            &mut out,
            &home.join(".agents").join("skills"),
            "user",
            "agents",
        );
        agents_in(
            &mut out,
            &home.join(".claude").join("agents"),
            "user",
            "claude",
        );
        instructions(
            &mut out,
            &home.join(".claude").join("CLAUDE.md"),
            "user",
            "claude",
        );
        instructions(
            &mut out,
            &home.join(".codex").join("AGENTS.md"),
            "user",
            "codex",
        );

        for repo in repos {
            let scope = repo.to_string_lossy().into_owned();
            // Claude Code's per-project ("local" scope) servers live in ~/.claude.json.
            if let Some(json) = &claude_json {
                let local = json.get("projects").and_then(|p| p.get(scope.as_str()));
                mcp_from_json(
                    &mut out,
                    local.and_then(|p| p.get("mcpServers")),
                    &scope,
                    "claude",
                    &home.join(".claude.json"),
                );
            }
        }
    }
    for repo in repos {
        let scope = repo.to_string_lossy().into_owned();
        if let Some(json) = read_json(&repo.join(".mcp.json")) {
            mcp_from_json(
                &mut out,
                json.get("mcpServers"),
                &scope,
                "claude",
                &repo.join(".mcp.json"),
            );
        }
        mcp_from_codex(&mut out, &repo.join(".codex").join("config.toml"), &scope);
        skills_in(
            &mut out,
            &repo.join(".claude").join("skills"),
            &scope,
            "claude",
        );
        skills_in(
            &mut out,
            &repo.join(".agents").join("skills"),
            &scope,
            "agents",
        );
        agents_in(
            &mut out,
            &repo.join(".claude").join("agents"),
            &scope,
            "claude",
        );
        instructions(&mut out, &repo.join("AGENTS.md"), &scope, "any");
        instructions(&mut out, &repo.join("CLAUDE.md"), &scope, "claude");
        env_keys(&mut out, repo, &scope);
    }
    for asset in &mut out {
        asset.library = crate::library::library_status(asset);
    }
    out
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Describe an MCP server without its arguments, env or headers (which often
/// hold tokens).
fn describe_server(command: Option<&str>, url: Option<&str>, kind: Option<&str>) -> String {
    if let Some(url) = url {
        let host = url
            .split("://")
            .nth(1)
            .unwrap_or(url)
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("")
            .rsplit('@')
            .next()
            .unwrap_or("");
        return format!("{}: {host}", kind.unwrap_or("http"));
    }
    match command {
        Some(cmd) => {
            let base = Path::new(cmd)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            format!("stdio: {base}")
        }
        None => "unknown transport".to_owned(),
    }
}

fn mcp_from_json(
    out: &mut Vec<Asset>,
    servers: Option<&serde_json::Value>,
    scope: &str,
    tool: &str,
    source: &Path,
) {
    let Some(servers) = servers.and_then(|s| s.as_object()) else {
        return;
    };
    for (name, spec) in servers {
        let get = |k: &str| spec.get(k).and_then(|v| v.as_str());
        out.push(Asset {
            library: None,
            kind: AssetKind::McpServer,
            name: name.clone(),
            scope: scope.to_owned(),
            tool: tool.to_owned(),
            source: display(source),
            detail: describe_server(get("command"), get("url"), get("type")),
        });
    }
}

fn mcp_from_codex(out: &mut Vec<Asset>, path: &Path, scope: &str) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(value) = text.parse::<toml::Table>() else {
        return;
    };
    let Some(servers) = value.get("mcp_servers").and_then(|s| s.as_table()) else {
        return;
    };
    for (name, spec) in servers {
        let get = |k: &str| spec.get(k).and_then(|v| v.as_str());
        out.push(Asset {
            library: None,
            kind: AssetKind::McpServer,
            name: name.clone(),
            scope: scope.to_owned(),
            tool: "codex".to_owned(),
            source: display(path),
            detail: describe_server(get("command"), get("url"), None),
        });
    }
}

/// `<dir>/<skill>/SKILL.md`, with the `description:` from its front matter.
fn skills_in(out: &mut Vec<Asset>, dir: &Path, scope: &str, tool: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut found: Vec<_> = entries
        .flatten()
        .filter(|e| e.path().join("SKILL.md").is_file())
        .collect();
    found.sort_by_key(|e| e.file_name());
    for entry in found {
        let file = entry.path().join("SKILL.md");
        out.push(Asset {
            library: None,
            kind: AssetKind::Skill,
            name: entry.file_name().to_string_lossy().into_owned(),
            scope: scope.to_owned(),
            tool: tool.to_owned(),
            detail: front_matter(&file, "description").unwrap_or_default(),
            source: display(&file),
        });
    }
}

/// `<dir>/*.md` agent definitions.
fn agents_in(out: &mut Vec<Asset>, dir: &Path, scope: &str, tool: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut found: Vec<_> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
        .collect();
    found.sort_by_key(|e| e.file_name());
    for entry in found {
        let file = entry.path();
        out.push(Asset {
            library: None,
            kind: AssetKind::Agent,
            name: file
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            scope: scope.to_owned(),
            tool: tool.to_owned(),
            detail: front_matter(&file, "description").unwrap_or_default(),
            source: display(&file),
        });
    }
}

fn instructions(out: &mut Vec<Asset>, file: &Path, scope: &str, tool: &str) {
    let Ok(text) = std::fs::read_to_string(file) else {
        return;
    };
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .trim_start_matches('#')
        .trim();
    out.push(Asset {
        library: None,
        kind: AssetKind::Instructions,
        name: file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        scope: scope.to_owned(),
        tool: tool.to_owned(),
        detail: format!("{} lines; {}", text.lines().count(), clip(first, 120)),
        source: display(file),
    });
}

/// `.env*` files at the repo root: variable names only.
fn env_keys(out: &mut Vec<Asset>, repo: &Path, scope: &str) {
    let Ok(entries) = std::fs::read_dir(repo) else {
        return;
    };
    let mut found: Vec<_> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (name == ".env" || name.starts_with(".env.")) && e.path().is_file()
        })
        .collect();
    found.sort_by_key(|e| e.file_name());
    for entry in found {
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let keys: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                l.trim_start_matches("export ")
                    .split_once('=')
                    .map(|(k, _)| k.trim())
            })
            .filter(|k| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .collect();
        out.push(Asset {
            library: None,
            kind: AssetKind::EnvKeys,
            name: entry.file_name().to_string_lossy().into_owned(),
            scope: scope.to_owned(),
            tool: "any".to_owned(),
            detail: clip(&format!("{} keys: {}", keys.len(), keys.join(", ")), 300),
            source: display(&entry.path()),
        });
    }
}

/// A `key: value` line in a file's `---` front matter.
fn front_matter(file: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(file).ok()?;
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if let Some(value) = line.strip_prefix(key).and_then(|r| r.strip_prefix(':')) {
            return Some(clip(value.trim().trim_matches('"').trim_matches('\''), 200));
        }
    }
    None
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut s: String = text.chars().take(max).collect();
    s.push('…');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_assets_without_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().to_owned();
        std::fs::write(
            repo.join(".mcp.json"),
            r#"{"mcpServers":{"db":{"command":"/usr/local/bin/pg-mcp","args":["--password","hunter2"]},
               "remote":{"type":"http","url":"https://user:tok@mcp.example.com/v1?key=abc"}}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(repo.join(".claude/skills/deploy")).unwrap();
        std::fs::write(
            repo.join(".claude/skills/deploy/SKILL.md"),
            "---\nname: deploy\ndescription: Ship it\n---\nbody",
        )
        .unwrap();
        std::fs::write(repo.join("AGENTS.md"), "# Working here\n\nrules").unwrap();
        std::fs::write(
            repo.join(".env"),
            "# c\nAPI_KEY=secret123\nexport DB_URL=postgres://x\n",
        )
        .unwrap();

        let assets = inventory(std::slice::from_ref(&repo));
        let mine: Vec<_> = assets
            .iter()
            .filter(|a| a.scope == repo.to_string_lossy())
            .collect();
        let all = format!("{mine:?}");
        assert!(
            !all.contains("hunter2")
                && !all.contains("secret123")
                && !all.contains("tok")
                && !all.contains("key=abc"),
            "{all}"
        );
        let find = |name: &str| mine.iter().find(|a| a.name == name).unwrap();
        assert_eq!(find("db").detail, "stdio: pg-mcp");
        assert_eq!(find("remote").detail, "http: mcp.example.com");
        assert_eq!(find("deploy").detail, "Ship it");
        assert!(find("AGENTS.md").detail.contains("Working here"));
        assert_eq!(find(".env").detail, "2 keys: API_KEY, DB_URL");
    }
}
