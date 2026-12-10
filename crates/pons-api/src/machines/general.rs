//! The one General chat on all the owner's machines (L117): which one it
//! lives on. The rules are `pons_core::general_home`'s; this is where its
//! facts come from. Machines say when their own General was first used and
//! where they think it lives along with their exclusions
//! (`/v1/peers/exclusions`), so there's nothing more to ask, and a Pons from
//! before this just doesn't say.
//!
//! Only the owner chooses another one ([`choose`]), and not in a chat or a
//! lane agent. The chat itself is followed with `super::rpc`, like a
//! project's.

use std::collections::{BTreeMap, HashMap};

use pons_core::general_home::{self, Candidate, Home, NEVER, PATIENCE_MS};
use pons_core::peers::{self, Removed};
use pons_core::tailscale::{Node, Tailnet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Cache, Known, State, err};
use crate::chat::now_ms;

/// What a machine says about General.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Said {
    /// When its own General was first used (unix milliseconds).
    #[serde(default)]
    pub first_used: Option<i64>,
    /// Where it thinks General lives.
    #[serde(default)]
    pub home: Option<Home>,
    /// Its Pons takes the messages General sends its projects as General's
    /// (`agent:general-chat`), not the owner's word (L117, release B part 2).
    /// An older one doesn't say, and General doesn't direct its projects.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub directed: bool,
}

impl Said {
    /// From a machine's reply. None: it has an older Pons.
    pub(super) fn from_reply(body: &Value) -> Option<Said> {
        serde_json::from_value(body.get("general")?.clone()).ok()
    }
}

/// What the machines that answered said. None: one has an older Pons.
pub(super) type Heard = HashMap<String, Option<Said>>;

/// What this machine says.
pub fn say() -> Result<Said, String> {
    Ok(Said {
        first_used: crate::chat::general::first_used()?,
        home: general_home::read().map_err(err)?.home,
        directed: true,
    })
}

/// Machines are kept out by a label or by being removed, and chats don't run
/// on Windows.
struct May {
    excluded: BTreeMap<String, String>,
    removed: Vec<Removed>,
    windows: Vec<String>,
}

impl May {
    fn read(me: &str) -> Result<May, String> {
        Ok(May {
            excluded: peers::excluded(me).map_err(err)?,
            removed: peers::removed().map_err(err)?,
            windows: Vec::new(),
        })
    }

    fn kept_out(&self, node: &str) -> bool {
        self.excluded.contains_key(node) || self.removed.iter().any(|r| r.node == node)
    }

    fn be_home(&self, node: &str) -> bool {
        !self.kept_out(node) && !self.windows.iter().any(|w| w == node)
    }
}

fn is_windows(os: &str) -> bool {
    os.eq_ignore_ascii_case("windows")
}

/// The machine General lives on, going by what's known here. None: each has
/// its own.
pub(super) fn home(cache: &Cache) -> Result<Option<Home>, String> {
    let Some(home) = general_home::read().map_err(err)?.home else {
        return Ok(None);
    };
    let me = cache.me.as_ref().map(|m| m.id.as_str()).unwrap_or_default();
    let mut may = May::read(me)?;
    may.windows = windows(cache);
    Ok(may.be_home(&home.node).then_some(home))
}

fn windows(cache: &Cache) -> Vec<String> {
    let others = cache
        .machines
        .iter()
        .filter(|m| m.os.as_deref().is_some_and(is_windows))
        .map(|m| m.id.clone());
    let me = cache
        .me
        .iter()
        .filter(|_| cfg!(windows))
        .map(|m| m.id.clone());
    others.chain(me).collect()
}

/// Settle where General lives, after a look at the machines. `cache` is what
/// was found, `heard` what they said just now. Blocks.
pub(super) fn settle(
    net: &Tailnet,
    was: Option<&str>,
    cache: &Cache,
    heard: &Heard,
) -> Result<(), String> {
    let me = &net.me;
    let mut may = May::read(&me.id)?;
    may.windows = windows(cache);
    let mine = |id: &str| id == me.id || super::candidates(net).any(|n: &Node| n.id == id);
    let homes: Vec<Home> = heard
        .iter()
        .filter(|(node, _)| !may.kept_out(node))
        .filter_map(|(_, said)| said.as_ref()?.home.clone()?.received())
        .filter(|h| mine(&h.node))
        .collect();
    let others: Vec<Candidate> = cache
        .machines
        .iter()
        .filter(|m| may.be_home(&m.id) && m.state != State::Refused)
        .map(candidate)
        .collect();
    let this = Candidate {
        node: me.id.clone(),
        name: me.display_name(),
        used: Some(crate::chat::general::first_used()?.unwrap_or(NEVER)),
    };
    let now = now_ms();
    general_home::update(|file| {
        // This machine signed in to Tailscale as a new one. It's the same.
        if let (Some(was), Some(home)) = (was, &mut file.home)
            && was != me.id
            && home.node == was
        {
            home.node = me.id.clone();
            home.version = now.max(home.version.saturating_add(1));
        }
        let next = |waited| {
            let current = file.home.as_ref();
            let may = |n: &str| may.be_home(n);
            general_home::next(current, &homes, may, &this, &others, waited, now)
        };
        // Whether all that's missing is a machine that hasn't said.
        let waiting = next(false) != next(true);
        let since = file.waiting_since.filter(|at| *at <= now).unwrap_or(now);
        let home = next(now - since >= PATIENCE_MS);
        file.waiting_since = waiting.then_some(since);
        if let Some(home) = home {
            file.home = Some(home);
        }
    })
    .map_err(|e| format!("couldn't save where General lives: {e}"))?;
    Ok(())
}

fn candidate(m: &Known) -> Candidate {
    Candidate {
        node: m.id.clone(),
        name: m.name.clone(),
        used: m.general.as_ref().map(|g| g.first_used.unwrap_or(NEVER)),
    }
}

/// Have General live on a machine (its id or name), for the owner. The other
/// machines hear of it when they next look.
pub fn choose(machine: &str) -> Result<Value, String> {
    crate::chat::approvals::refuse_owner_only_in_runs("which computer General lives on")?;
    let cache = super::read_cache();
    let me = cache
        .me
        .as_ref()
        .ok_or("there are no other machines yet: General lives on this one")?;
    let is = |id: &str, name: &str| id == machine || name.eq_ignore_ascii_case(machine);
    let mut found: Vec<Candidate> = cache
        .machines
        .iter()
        .filter(|m| is(&m.id, &m.name))
        .map(candidate)
        .collect();
    if is(&me.id, &me.name) || machine == super::THIS {
        found.push(Candidate {
            node: me.id.clone(),
            name: me.name.clone(),
            used: Some(crate::chat::general::first_used()?.unwrap_or(NEVER)),
        });
    }
    // An id is only ever one machine's.
    if let Some(exact) = found.iter().position(|c| c.node == machine) {
        found = vec![found.swap_remove(exact)];
    }
    let to = match found.len() {
        0 => {
            return Err(format!(
                "no machine named {machine:?} (see `pons machines`)"
            ));
        }
        1 => found.remove(0),
        _ => {
            let ids: Vec<String> = found.into_iter().map(|c| c.node).collect();
            return Err(format!(
                "several machines are called {machine:?}; use an id: {}",
                ids.join(", ")
            ));
        }
    };
    let mut may = May::read(&me.id)?;
    if may.kept_out(&to.node) {
        return Err(format!("General can't live on {}: it's kept out", to.name));
    }
    may.windows = windows(&cache);
    if !may.be_home(&to.node) {
        return Err(format!(
            "General can't live on {}: chats don't run on Windows yet",
            to.name
        ));
    }
    let used = to
        .used
        .ok_or_else(|| format!("{} has an older Pons. Update it there first.", to.name))?;
    let now = now_ms();
    general_home::choose(&to.node, &to.name, used, now).map_err(err)?;
    Ok(json!({ "machine": to.node, "name": to.name }))
}
