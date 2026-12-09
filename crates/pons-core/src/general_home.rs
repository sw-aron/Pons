//! Which of the owner's machines the one General chat lives on (L117).
//!
//! Every machine keeps its own copy of the answer in
//! `~/.pons/general-home.toml` (0600), and they tell each other
//! (`pons_api::machines`), so it's there when a machine is away. Nothing that
//! happens to a machine changes it: only the owner does, or the machine being
//! kept out ([`next`]).
//!
//! Two machines that haven't met may each have an answer. Whichever of the
//! two [`ranks`](Home::outranks) higher is everyone's, so they agree in
//! whatever order they hear of each other.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::registry::pons_home;
use crate::remote::{RemoteError, lock_file, read_toml, write_private};
use crate::tailscale::valid_node_id;

/// How long a machine that hasn't said whether its General was used keeps the
/// others from settling without it: it may be starting or being updated.
pub const PATIENCE_MS: i64 = 10 * 60 * 1000;

/// For a machine whose General hasn't been used.
pub const NEVER: i64 = i64::MAX;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Home {
    /// The machine's stable node ID.
    pub node: String,
    /// What it's called, for when it can't be asked.
    #[serde(default)]
    pub name: String,
    /// When General was first used there (unix milliseconds).
    pub used: i64,
    /// 0 when it settled by itself. The owner's choice is higher than
    /// whatever it replaced.
    #[serde(default)]
    pub version: i64,
}

impl Home {
    /// Whether it's the one, of two machines' answers: the newest choice, or
    /// where General was used first.
    pub fn outranks(&self, other: &Home) -> bool {
        (-self.version, self.used, &self.node) < (-other.version, other.used, &other.node)
    }

    /// One another machine sent, if it makes sense.
    pub fn received(mut self) -> Option<Home> {
        if !valid_node_id(&self.node) || self.used < 0 || self.version < 0 {
            return None;
        }
        self.name = self
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect();
        Some(self)
    }

    fn replacing(mut self, old: Option<&Home>, now: i64) -> Home {
        self.version = now.max(old.map_or(0, |h| h.version.saturating_add(1)));
        self
    }
}

/// A machine, as far as choosing goes. This one is listed too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub node: String,
    pub name: String,
    /// When its General was first used ([`NEVER`]: not yet). None: it hasn't
    /// said, as a Pons from before this doesn't.
    pub used: Option<i64>,
}

/// What the home becomes. None: there's none yet, so each machine has its
/// own General, as one on its own does.
///
/// - `current` is the one that's stored, `heard` what other machines say.
/// - `may` is whether a machine may be it at all.
/// - `others` are the machines besides `me`, without those kept out.
/// - `waited`: those that haven't said anything had their chance.
pub fn next(
    current: Option<&Home>,
    heard: &[Home],
    may: impl Fn(&str) -> bool,
    me: &Candidate,
    others: &[Candidate],
    waited: bool,
    now: i64,
) -> Option<Home> {
    // One that may not be it any more. It's kept until there's another, and
    // what replaces it outranks it, so that it doesn't come back by itself.
    let gone = current.filter(|h| !may(&h.node));
    let replace = |home: Home| match gone {
        Some(old) if home.version <= old.version => home.replacing(Some(old), now),
        _ => home,
    };
    let known = current
        .into_iter()
        .chain(heard)
        .filter(|h| may(&h.node))
        .reduce(|a, b| if b.outranks(a) { b } else { a });
    if let Some(home) = known {
        return Some(replace(home.clone()));
    }
    let said = |c: &&Candidate| c.used.is_some();
    let alone = !others.iter().any(|c| said(&c));
    let waiting = !waited && !others.iter().all(|c| said(&c));
    if alone || waiting {
        return current.cloned();
    }
    let first = others
        .iter()
        .chain([me])
        .filter(|c| may(&c.node) && c.used.is_some_and(|at| at != NEVER))
        .min_by(|a, b| (a.used, &a.node).cmp(&(b.used, &b.node)));
    match first {
        Some(c) => Some(replace(Home {
            node: c.node.clone(),
            name: c.name.clone(),
            used: c.used.unwrap_or(NEVER),
            version: 0,
        })),
        None => current.cloned(),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeFile {
    /// Since when it could have been settled, but for a machine that hasn't
    /// said anything (unix milliseconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<Home>,
}

pub fn path() -> PathBuf {
    pons_home().join("general-home.toml")
}

/// What's stored. Only a missing file means no home has been recorded.
/// An unreadable file must not cause a second General to be opened locally.
pub fn read() -> Result<HomeFile, RemoteError> {
    read_toml(&path())
}

/// Change it, one process at a time; written only if it changed.
pub fn update(change: impl FnOnce(&mut HomeFile)) -> Result<HomeFile, RemoteError> {
    let _lock = lock_file("general-home.lock")?;
    let old = read()?;
    let mut file = old.clone();
    change(&mut file);
    if file != old {
        let text = toml::to_string(&file).expect("general home serializes");
        write_private(&path(), &text)?;
    }
    Ok(file)
}

/// The owner's choice.
pub fn choose(node: &str, name: &str, used: i64, now: i64) -> Result<(), RemoteError> {
    update(|file| {
        let old = file.home.take();
        let home = Home {
            node: node.to_owned(),
            name: name.to_owned(),
            used,
            version: 0,
        };
        file.home = Some(home.replacing(old.as_ref(), now));
        file.waiting_since = None;
    })
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000_000;

    fn machine(node: &str, used: Option<i64>) -> Candidate {
        Candidate {
            node: node.into(),
            name: node.to_lowercase(),
            used,
        }
    }

    fn home(node: &str, used: i64, version: i64) -> Home {
        Home {
            node: node.into(),
            name: node.to_lowercase(),
            used,
            version,
        }
    }

    fn pick(me: (&str, i64), others: &[(&str, Option<i64>)]) -> Option<String> {
        let others: Vec<Candidate> = others.iter().map(|(n, u)| machine(n, *u)).collect();
        let me = machine(me.0, Some(me.1));
        next(None, &[], |_| true, &me, &others, false, NOW).map(|h| h.node)
    }

    #[test]
    fn a_machine_on_its_own_has_no_home() {
        assert_eq!(pick(("nBook", 5), &[]), None);
        // Nor one whose others all have an older Pons.
        assert_eq!(pick(("nBook", 5), &[("nMini", None)]), None);
    }

    #[test]
    fn the_one_used_first() {
        // Only one has history.
        assert_eq!(
            pick(("nBook", NEVER), &[("nMini", Some(5))]).unwrap(),
            "nMini"
        );
        assert_eq!(
            pick(("nBook", 5), &[("nMini", Some(NEVER))]).unwrap(),
            "nBook"
        );
        // Several, seen from either side; a tie goes the same way too.
        assert_eq!(pick(("nBook", 9), &[("nMini", Some(5))]).unwrap(), "nMini");
        assert_eq!(pick(("nMini", 5), &[("nBook", Some(9))]).unwrap(), "nMini");
        assert_eq!(pick(("nBook", 5), &[("nMini", Some(5))]).unwrap(), "nBook");
        assert_eq!(pick(("nMini", 5), &[("nBook", Some(5))]).unwrap(), "nBook");
        // None: the first message decides.
        assert_eq!(pick(("nBook", NEVER), &[("nMini", Some(NEVER))]), None);
    }

    #[test]
    fn it_waits_a_while_for_a_machine_that_hasnt_said() {
        let me = machine("nBook", Some(9));
        let others = [machine("nMini", None), machine("nStudio", Some(7))];
        let at = |waited| next(None, &[], |_| true, &me, &others, waited, NOW).map(|h| h.node);
        assert_eq!(at(false), None);
        assert_eq!(at(true).unwrap(), "nStudio");
    }

    #[test]
    fn once_settled_it_stays() {
        let me = machine("nBook", Some(9));
        let mini = home("nMini", 5, 0);
        let stays = |others: &[Candidate]| {
            assert_eq!(
                next(Some(&mini), &[], |_| true, &me, others, false, NOW).as_ref(),
                Some(&mini)
            );
        };
        // Away, back with nothing to say, and a newcomer with older history.
        stays(&[]);
        stays(&[machine("nMini", None)]);
        stays(&[machine("nMini", Some(5)), machine("nOld", Some(1))]);
        // A newcomer takes the others' answer over its own history.
        let old = machine("nOld", Some(1));
        let heard = [mini.clone()];
        let others = [machine("nMini", Some(5))];
        assert_eq!(
            next(None, &heard, |_| true, &old, &others, false, NOW),
            Some(mini)
        );
    }

    #[test]
    fn two_answers_become_one_in_any_order() {
        let me = machine("nBook", Some(9));
        let answers = [
            home("nMini", 5, 0),
            home("nBook", 9, 0),
            home("nStudio", 2, 0),
            home("nBook", 9, 70),
            home("nMini", 5, 80),
        ];
        for group in [
            &answers[..2],
            &answers[..3],
            &answers[..4],
            &answers[..],
            &[answers[3].clone(), home("nMini", 5, 70)],
        ] {
            let settle = |first: usize| {
                let mut rest = group.to_vec();
                let mine = rest.remove(first);
                rest.reverse();
                next(Some(&mine), &rest, |_| true, &me, &[], false, NOW).unwrap()
            };
            for i in 1..group.len() {
                assert_eq!(settle(i), settle(0));
            }
        }
        // The owner's choice is what counts, and the latest of those.
        let all = next(Some(&answers[2]), &answers, |_| true, &me, &[], false, NOW);
        assert_eq!(all.unwrap(), answers[4]);
    }

    #[test]
    fn one_thats_kept_out_is_never_it() {
        let may = |n: &str| n != "nMini";
        let me = machine("nBook", Some(9));
        let others = [machine("nMini", Some(5)), machine("nStudio", Some(7))];
        let fresh = next(None, &[home("nMini", 5, 0)], may, &me, &others, false, NOW).unwrap();
        assert_eq!((fresh.node.as_str(), fresh.version), ("nStudio", 0));
        // It was the home: another takes over, and stays when it's let in
        // again, and those who still think so come round.
        let mini = home("nMini", 5, 40);
        let after = next(Some(&mini), &[], may, &me, &others, false, NOW).unwrap();
        assert_eq!((after.node.as_str(), after.version), ("nStudio", NOW));
        assert_eq!(
            next(
                Some(&after),
                std::slice::from_ref(&mini),
                |_| true,
                &me,
                &others,
                false,
                NOW
            )
            .unwrap(),
            after
        );
        // With nobody else, it's the home again once it's let in again.
        assert_eq!(
            next(Some(&mini), &[], may, &me, &[], false, NOW),
            Some(mini)
        );
    }

    #[test]
    fn nonsense_isnt_taken() {
        assert!(home("n Mini", 5, 0).received().is_none());
        assert!(home("nMini", -1, 0).received().is_none());
        assert!(home("nMini", 5, -1).received().is_none());
        let mut named = home("nMini", 5, i64::MAX);
        named.name = "Mac\u{1b}mini".into();
        let named = named.received().unwrap();
        assert_eq!(named.name, "Macmini");
        assert_eq!(
            home("nBook", 1, 0).replacing(Some(&named), 1).version,
            i64::MAX
        );
    }

    #[test]
    fn the_owners_choice_is_kept() {
        let _guard = crate::TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let old = std::env::var_os("PONS_HOME");
        // SAFETY: tests that touch the environment hold TEST_ENV.
        unsafe { std::env::set_var("PONS_HOME", tmp.path()) };
        assert_eq!(read().unwrap(), HomeFile::default());
        update(|f| f.home = Some(home("nMini", 5, 0))).unwrap();
        choose("nBook", "book", NEVER, 50).unwrap();
        let first = read().unwrap().home.unwrap();
        assert_eq!((first.node.as_str(), first.version), ("nBook", 50));
        assert!(first.outranks(&home("nMini", 5, 0)));
        // Whatever the clock says.
        choose("nMini", "mini", 5, 10).unwrap();
        assert_eq!(read().unwrap().home.unwrap().version, 51);
        std::fs::write(path(), "home = 7").unwrap();
        assert!(read().is_err());
        assert!(choose("nBook", "book", NEVER, 60).is_err());
        assert_eq!(std::fs::read_to_string(path()).unwrap(), "home = 7");
        // SAFETY: as above.
        unsafe {
            match old {
                Some(v) => std::env::set_var("PONS_HOME", v),
                None => std::env::remove_var("PONS_HOME"),
            }
        }
    }
}
