//! A live, replaceable prefix, never an assistant entry or a recovery source.
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

const MAX_BYTES: usize = 64 * 1024;
struct Prefix {
    turn: u64,
    session: String,
    text: String,
    capped: bool,
}
static PREFIXES: LazyLock<Mutex<HashMap<PathBuf, Prefix>>> = LazyLock::new(Default::default);

pub(crate) fn read(dir: &Path, turn: u64, session: &str) -> Option<String> {
    let prefixes = PREFIXES.lock().ok()?;
    let current = prefixes.get(dir)?;
    (current.turn == turn && current.session == session && !current.text.trim().is_empty())
        .then(|| current.text.clone())
}

/// Only the runner holding the chat's exclusive runner lock owns this slot.
pub(super) struct Stream<'a> {
    dir: &'a Path,
    turn: u64,
    session: &'a str,
    native: &'a str,
    active: Option<String>,
    seen: HashSet<String>,
}

impl<'a> Stream<'a> {
    pub(super) fn new(dir: &'a Path, turn: u64, session: &'a str, native: &'a str) -> Self {
        Self {
            dir,
            turn,
            session,
            native,
            active: None,
            seen: HashSet::new(),
        }
    }

    pub(super) fn clear(&mut self) {
        if self.active.take().is_some()
            && let Ok(mut map) = PREFIXES.lock()
        {
            map.remove(self.dir);
        }
    }

    /// Deltas are ephemeral. Skip durable logging even for malformed or
    /// foreign deltas. The canonical completed item still goes through Parser.
    pub(super) fn consume(&mut self, value: &Value) -> bool {
        let method = value["method"].as_str().unwrap_or_default();
        let delta = method == "item/agentMessage/delta";
        let p = &value["params"];
        if p["threadId"] != self.session
            || (p["turnId"] != self.native
                && !(method == "item/completed" && !p["turnId"].is_string()))
        {
            return delta;
        }
        let item = &p["item"];
        if method == "item/started" {
            let Some(id) = item["id"].as_str().filter(|s| !s.is_empty()) else {
                return false;
            };
            if self.seen.insert(id.to_owned()) {
                self.clear();
                if item["type"] == "agentMessage" {
                    self.active = Some(id.to_owned());
                }
            }
        } else if method == "item/completed" {
            if let Some(id) = item["id"].as_str() {
                self.seen.insert(id.to_owned());
                if self.active.as_deref() == Some(id) {
                    self.clear();
                }
            }
        } else if delta
            && self.active.is_some()
            && self.active.as_deref() == p["itemId"].as_str()
            && let Some(text) = p["delta"].as_str().filter(|s| !s.is_empty())
            && let Ok(mut map) = PREFIXES.lock()
        {
            let prefix = map.entry(self.dir.to_owned()).or_insert_with(|| Prefix {
                turn: self.turn,
                session: self.session.to_owned(),
                text: String::new(),
                capped: false,
            });
            if prefix.capped {
                return true;
            }
            let remaining = MAX_BYTES - prefix.text.len();
            let end = text.floor_char_boundary(remaining.min(text.len()));
            prefix.text.push_str(&text[..end]);
            // Freeze the prefix rather than skipping bytes mid-character.
            prefix.capped = end < text.len();
        }
        delta
    }
}

impl Drop for Stream<'_> {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(method: &str, id: &str, kind: &str) -> Value {
        json!({"method":method,"params":{"threadId":"session","turnId":"native","item":{"id":id,"type":kind}}})
    }

    fn delta(text: &str) -> Value {
        json!({"method":"item/agentMessage/delta","params":{"threadId":"session","turnId":"native","itemId":"one","delta":text}})
    }

    #[test]
    fn replaceable_prefix_is_isolated_and_clears_at_boundaries() {
        let dir = Path::new("preview-boundaries");
        let mut s = Stream::new(dir, 7, "session", "native");
        let read_here = || read(dir, 7, "session");
        assert!(s.consume(&delta("before start")));
        assert!(read_here().is_none());
        let start = item("item/started", "one", "agentMessage");
        assert!(!s.consume(&start));
        for field in ["threadId", "turnId", "itemId"] {
            let mut foreign = delta("wrong");
            foreign["params"][field] = json!("different");
            assert!(s.consume(&foreign));
        }
        let mut reasoning = delta("private");
        reasoning["method"] = json!("item/reasoning/textDelta");
        assert!(!s.consume(&reasoning));
        assert!(read_here().is_none());
        s.consume(&delta("First"));
        assert_eq!(read_here().as_deref(), Some("First"));
        s.consume(&start);
        s.consume(&delta(" phrase"));
        for _ in 0..2 {
            assert_eq!(read_here().as_deref(), Some("First phrase"));
        }
        assert!(read(dir, 8, "session").is_none());
        assert!(read(dir, 7, "other").is_none());
        assert!(read(Path::new("unrelated"), 7, "session").is_none());
        s.consume(&item("item/started", "tool", "mcpToolCall"));
        assert!(read_here().is_none());
        s.consume(&item("item/completed", "one", "agentMessage"));
        s.consume(&start);
        s.consume(&delta("late"));
        assert!(read_here().is_none());
    }

    #[test]
    fn bounded_utf8_and_failed_stream_cleanup() {
        let dir = Path::new("preview-cap");
        for finish in [false, true] {
            let mut s = Stream::new(dir, 1, "session", "native");
            s.consume(&item("item/started", "one", "agentMessage"));
            s.consume(&delta(&"x".repeat(MAX_BYTES - 1)));
            s.consume(&delta("🦀"));
            s.consume(&delta("y"));
            assert_eq!(read(dir, 1, "session").unwrap().len(), MAX_BYTES - 1);
            if finish {
                s.consume(&item("item/completed", "one", "agentMessage"));
                assert!(read(dir, 1, "session").is_none());
            }
            drop(s);
            assert!(read(dir, 1, "session").is_none());
        }
    }
}
