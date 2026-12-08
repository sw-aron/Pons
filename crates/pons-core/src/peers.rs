//! Your machines (L117): which of the owner's other machines may not come in,
//! and the tokens for the ones this machine reaches.
//!
//! Machines on the owner's Tailscale account let each other in by themselves
//! (`crate::tailscale::Tailnet::admits` says whose a machine is). This is the
//! other half, `~/.pons/peers.toml` (0600):
//!
//! - **removed**: machines the owner took out of Paired devices here. They
//!   stay out of this machine until the owner allows them again.
//! - **excluded**: machines the owner labelled [`SHARED_LABEL`], which get
//!   into none. `own` came from labels on this machine; a `claim` is what
//!   another machine said about its own labels. Machines pass claims on, so
//!   one reaches machines that never meet the one with the label.
//!
//! Nothing here trusts a machine: it only ever keeps one out. Someone may
//! pass on a claim that keeps a machine out, but only the machine that made
//! it (or the owner, here) takes it back, so no machine can talk itself in.
//!
//! The token for reaching a machine is a raw keychain item
//! (`peer:<node id>:token`), like cloud hosts' and devices': never listed,
//! granted, logged or given to agents.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::broker;
use crate::devices::now;
use crate::registry::pons_home;
use crate::remote::{RemoteError, lock_file, read_toml, write_private};
use crate::tailscale::valid_node_id;

/// The owner's label for a machine other people use too. It gets no access
/// to any of the owner's machines.
pub const SHARED_LABEL: &str = "shared";

/// Whether the owner's labels say other people use the machine.
pub fn is_shared(labels: &[String]) -> bool {
    labels.iter().any(|l| l.eq_ignore_ascii_case(SHARED_LABEL))
}

/// Most claims, and machines in one, taken from another machine.
const MAX_CLAIMS: usize = 200;

/// A machine the owner removed from Paired devices here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removed {
    pub node: String,
    pub name: String,
    /// Unix seconds.
    pub at: i64,
}

/// A machine labelled `shared` on this one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnExclusion {
    pub node: String,
    /// The labelled device's id and name (`crate::devices`).
    pub device: String,
    pub name: String,
}

/// Which machines another one says are shared.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Claim {
    /// The machine with the labels.
    origin: String,
    #[serde(default)]
    name: String,
    /// When it was first heard of (unix seconds).
    #[serde(default)]
    at: i64,
    /// The newest version the origin gave itself; 0 if it's only been
    /// passed on by others.
    #[serde(default)]
    direct: i64,
    #[serde(default)]
    nodes: BTreeSet<String>,
}

/// A claim as machines send it to each other.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentClaim {
    pub origin: String,
    /// Higher is newer, per origin.
    pub version: i64,
    pub nodes: BTreeSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PeersFile {
    /// The version of `own`, raised when its machines change.
    #[serde(default)]
    version: i64,
    #[serde(default)]
    removed: Vec<Removed>,
    #[serde(default)]
    own: Vec<OwnExclusion>,
    #[serde(default, rename = "claim")]
    claims: Vec<Claim>,
}

/// How the app writes a project on another machine, where a local one has its
/// path: `@machine:<id>:<path there>`.
pub const REMOTE_REPO: &str = "@machine:";

/// Refuse another machine's project where one on this machine is meant. The
/// app sends those elsewhere, so one that gets here is a mistake, and must
/// never be taken for a path.
pub fn refuse_remote_repo(repo: &std::path::Path) -> Result<(), String> {
    if repo.to_string_lossy().starts_with(REMOTE_REPO) {
        return Err("that project is on another machine".into());
    }
    Ok(())
}

pub fn peers_path() -> PathBuf {
    pons_home().join("peers.toml")
}

fn read() -> Result<PeersFile, RemoteError> {
    read_toml(&peers_path())
}

/// Change the file, one process at a time; written only if it changed.
fn update<T>(change: impl FnOnce(&mut PeersFile) -> T) -> Result<T, RemoteError> {
    let _lock = lock_file("peers.lock")?;
    let old = read()?;
    let mut file = old.clone();
    let out = change(&mut file);
    if file != old {
        let text = toml::to_string(&file).expect("peers file serializes");
        write_private(&peers_path(), &text)?;
    }
    Ok(out)
}

impl PeersFile {
    /// The excluded machines and why, as seen from `me`. A machine that is
    /// itself excluded has no say; when two exclude each other, the one
    /// heard of first does.
    fn excluded(&self, me: &str) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for e in &self.own {
            out.insert(
                e.node.clone(),
                format!("it's marked as shared here (device {})", e.name),
            );
        }
        let mut claims: Vec<&Claim> = self.claims.iter().filter(|c| c.origin != me).collect();
        claims.sort_by(|a, b| (a.at, &a.origin).cmp(&(b.at, &b.origin)));
        for c in claims {
            if out.contains_key(&c.origin) {
                continue;
            }
            for node in &c.nodes {
                out.entry(node.clone())
                    .or_insert_with(|| format!("it's marked as shared on {}", c.name));
            }
        }
        out.remove(me);
        out
    }
}

/// Every excluded machine and why. `me` is this machine's node ID.
pub fn excluded(me: &str) -> Result<BTreeMap<String, String>, RemoteError> {
    Ok(read()?.excluded(me))
}

/// Machines the owner removed here.
pub fn removed() -> Result<Vec<Removed>, RemoteError> {
    Ok(read()?.removed)
}

/// Why a machine may not come in, if so. An unreadable file is an error, so
/// callers refuse.
pub fn refusal(me: &str, node: &str) -> Result<Option<String>, RemoteError> {
    let file = read()?;
    if let Some(why) = file.excluded(me).get(node) {
        return Ok(Some(format!("that machine has no access: {why}")));
    }
    Ok(file.removed.iter().any(|r| r.node == node).then(|| {
        "the owner removed that machine here; `pons machines allow` lets it back in".to_owned()
    }))
}

/// Keep a machine out of this one until [`allow`].
pub fn mark_removed(node: &str, name: &str) -> Result<(), RemoteError> {
    update(|file| {
        file.removed.retain(|r| r.node != node);
        file.removed.push(Removed {
            node: node.to_owned(),
            name: name.to_owned(),
            at: now(),
        });
    })
}

/// Let a removed machine back in, and drop exclusions nobody stands behind
/// any more. One labelled on this machine stays excluded (remove the label);
/// another machine that still has the label will say so again. Returns
/// whether anything changed.
pub fn allow(node: &str, labelled: &[String]) -> Result<bool, RemoteError> {
    update(|file| {
        let before = file.clone();
        file.removed.retain(|r| r.node != node);
        file.own
            .retain(|e| e.node != node || labelled.contains(&e.device));
        if file.own != before.own {
            file.bump();
        }
        for c in &mut file.claims {
            c.nodes.remove(node);
        }
        *file != before
    })
}

impl PeersFile {
    fn bump(&mut self) {
        self.version = now().max(self.version + 1);
    }
}

/// Bring this machine's own exclusions up to date. `devices` is every device
/// with whether it's labelled shared; `found` the machines those labelled
/// ones turned out to be. Once a device is known to be a machine, it stays
/// that machine whatever it's renamed to, and forgetting the device isn't
/// the same as unlabelling it: the machine stays excluded.
pub fn set_own(devices: &[(String, bool)], found: Vec<OwnExclusion>) -> Result<(), RemoteError> {
    let next = |own: &[OwnExclusion]| {
        let mut out: Vec<OwnExclusion> = own
            .iter()
            .filter(|e| {
                !devices
                    .iter()
                    .any(|(id, shared)| *id == e.device && !shared)
            })
            .cloned()
            .collect();
        for f in &found {
            if !out.iter().any(|e| e.node == f.node && e.device == f.device) {
                out.push(f.clone());
            }
        }
        out
    };
    // Usually nothing changed; this runs for every request a machine makes.
    let own = read()?.own;
    if next(&own) == own {
        return Ok(());
    }
    update(|file| {
        let own = next(&file.own);
        let nodes = |l: &[OwnExclusion]| l.iter().map(|e| e.node.clone()).collect::<BTreeSet<_>>();
        if nodes(&own) != nodes(&file.own) {
            file.bump();
        }
        file.own = own;
    })
}

/// What this machine tells the owner's others: its own exclusions and the
/// ones it heard of.
pub fn claims_to_send(me: &str) -> Result<Vec<SentClaim>, RemoteError> {
    let file = read()?;
    let mut out = vec![SentClaim {
        origin: me.to_owned(),
        version: file.version,
        nodes: file.own.iter().map(|e| e.node.clone()).collect(),
    }];
    out.extend(
        file.claims
            .iter()
            .filter(|c| c.origin != me && !c.nodes.is_empty())
            .map(|c| SentClaim {
                origin: c.origin.clone(),
                version: c.direct,
                nodes: c.nodes.clone(),
            }),
    );
    Ok(out)
}

/// Take in what another of the owner's machines said. What it says about its
/// own labels replaces what was known of them. What it passes on is only
/// heard from a machine that's been let in here (`trusted`), and only adds.
pub fn hear(
    me: &str,
    from: &str,
    from_name: &str,
    trusted: bool,
    claims: &[SentClaim],
) -> Result<(), RemoteError> {
    let clean = |nodes: &BTreeSet<String>| -> BTreeSet<String> {
        nodes
            .iter()
            .filter(|n| valid_node_id(n))
            .take(MAX_CLAIMS)
            .cloned()
            .collect()
    };
    update(|file| {
        for sent in claims.iter().take(MAX_CLAIMS) {
            if sent.origin == me || !valid_node_id(&sent.origin) {
                continue;
            }
            let direct = sent.origin == from;
            if !direct && !trusted {
                continue;
            }
            let nodes = clean(&sent.nodes);
            let known = file.claims.iter().position(|c| c.origin == sent.origin);
            let i = match known {
                Some(i) => i,
                None if nodes.is_empty() || file.claims.len() >= MAX_CLAIMS => continue,
                None => {
                    file.claims.push(Claim {
                        origin: sent.origin.clone(),
                        name: sent.origin.clone(),
                        at: now(),
                        direct: 0,
                        nodes: BTreeSet::new(),
                    });
                    file.claims.len() - 1
                }
            };
            let claim = &mut file.claims[i];
            if direct {
                claim.name = from_name.to_owned();
                claim.direct = sent.version;
                claim.nodes = nodes;
            } else if sent.version > claim.direct || claim.direct == 0 {
                claim.nodes.extend(nodes);
            }
        }
    })
}

/// What ponsd last found out about the owner's machines (0600), for the app
/// and `pons machines`. Its contents are `pons_api::machines`' business.
pub fn machines_path() -> PathBuf {
    pons_home().join("machines.json")
}

pub fn write_machines(text: &str) -> Result<(), RemoteError> {
    write_private(&machines_path(), text)
}

fn token_account(node: &str) -> Result<String, RemoteError> {
    // Part of a command line for the keychain, so check it every time.
    if valid_node_id(node) {
        Ok(format!("peer:{node}:token"))
    } else {
        Err(RemoteError::Invalid(format!("{node:?} isn't a machine ID")))
    }
}

/// The token for reaching one of the owner's machines. Stays inside Pons
/// (no `Debug`).
#[derive(Clone, PartialEq, Eq)]
pub struct PeerToken(pub String);

pub fn token(node: &str) -> Result<Option<PeerToken>, RemoteError> {
    Ok(broker::raw_fetch(&token_account(node)?)
        .map_err(RemoteError::Invalid)?
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .map(PeerToken))
}

pub fn store_token(node: &str, token: &PeerToken) -> Result<(), RemoteError> {
    broker::raw_store(&token_account(node)?, token.0.trim()).map_err(RemoteError::Invalid)
}

pub fn forget_token(node: &str) -> Result<(), RemoteError> {
    broker::raw_delete(&token_account(node)?).map_err(RemoteError::Invalid)
}

/// Running several machines' ponsd on one for tests. A tailnet address then
/// stands for a loopback one, and a loopback connection may say which
/// tailnet address it's from. Compiled out of release builds, and off in
/// others unless `$PONS_TEST_TAILNET` is set
/// (`100.64.0.1=127.0.0.1:4001,100.64.0.2=127.0.0.1:4002`).
pub mod test_tailnet {
    use std::net::{IpAddr, SocketAddr};

    /// The header with the address a test connection is from.
    pub const FROM_HEADER: &str = "x-pons-test-from";

    #[cfg(debug_assertions)]
    fn routes() -> Vec<(IpAddr, SocketAddr)> {
        std::env::var("PONS_TEST_TAILNET")
            .unwrap_or_default()
            .split(',')
            .filter_map(|r| {
                let (ip, addr) = r.trim().split_once('=')?;
                let addr: SocketAddr = addr.parse().ok()?;
                addr.ip().is_loopback().then_some((ip.parse().ok()?, addr))
            })
            .collect()
    }

    #[cfg(not(debug_assertions))]
    fn routes() -> Vec<(IpAddr, SocketAddr)> {
        Vec::new()
    }

    pub fn active() -> bool {
        !routes().is_empty()
    }

    /// The loopback address that stands for a tailnet one.
    pub fn route(ip: IpAddr) -> Option<SocketAddr> {
        routes().into_iter().find(|(i, _)| *i == ip).map(|(_, a)| a)
    }

    /// How long Tailscale's answers are used again, if not as long as usual
    /// (`$PONS_TEST_TAILNET_FRESH_MS`).
    pub fn fresh() -> Option<std::time::Duration> {
        if !active() {
            return None;
        }
        let ms = std::env::var("PONS_TEST_TAILNET_FRESH_MS").ok()?;
        Some(std::time::Duration::from_millis(ms.parse().ok()?))
    }

    /// The tailnet address a loopback connection says it's from.
    pub fn claimed_from(peer: IpAddr, header: Option<&str>) -> Option<IpAddr> {
        if !peer.is_loopback() || !active() {
            return None;
        }
        header?
            .parse()
            .ok()
            .filter(|ip| crate::tailscale::is_tailscale_ip(*ip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_home(test: impl FnOnce()) {
        let _guard = crate::TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let old = std::env::var_os("PONS_HOME");
        // SAFETY: tests that touch the environment hold TEST_ENV.
        unsafe { std::env::set_var("PONS_HOME", tmp.path()) };
        test();
        // SAFETY: as above.
        unsafe {
            match old {
                Some(v) => std::env::set_var("PONS_HOME", v),
                None => std::env::remove_var("PONS_HOME"),
            }
        }
    }

    fn own(node: &str, device: &str) -> OwnExclusion {
        OwnExclusion {
            node: node.into(),
            device: device.into(),
            name: device.into(),
        }
    }

    fn sent(origin: &str, version: i64, nodes: &[&str]) -> SentClaim {
        SentClaim {
            origin: origin.into(),
            version,
            nodes: nodes.iter().map(|n| n.to_string()).collect(),
        }
    }

    fn is_out(node: &str) -> bool {
        refusal("me", node).unwrap().is_some()
    }

    #[test]
    fn a_removed_machine_stays_out_until_allowed() {
        with_home(|| {
            use crate::remote::{create_peer_token, list_tokens, revoke_token};
            let t = create_peer_token("nLaptop", "laptop").unwrap();
            assert!(t.record.is_peer());
            assert!(!is_out("nLaptop"));
            revoke_token(&t.record.id).unwrap();
            assert!(list_tokens().unwrap().is_empty());
            assert!(is_out("nLaptop"));
            assert!(allow("nLaptop", &[]).unwrap());
            assert!(!is_out("nLaptop"));
            assert!(!allow("nLaptop", &[]).unwrap());
            // Other tokens aren't machines.
            let phone = crate::remote::create_token("phone", crate::remote::Scope::Admin).unwrap();
            revoke_token(&phone.record.id).unwrap();
            assert!(removed().unwrap().is_empty());
        });
    }

    #[test]
    fn peer_tokens_are_one_per_machine() {
        with_home(|| {
            use crate::remote::*;
            create_token("studio", Scope::Read).unwrap();
            let a = create_peer_token("nA", "studio").unwrap();
            assert_eq!(a.record.name, "studio-2", "its own principal");
            assert_eq!(a.record.node.as_deref(), Some("nA"));
            set_token_scope(&a.record.id, Scope::Read).unwrap();
            let again = create_peer_token("nA", "renamed").unwrap();
            assert_eq!(again.record.id, a.record.id);
            assert_eq!(again.record.name, "studio-2");
            assert_eq!(again.record.scope, Scope::Read, "the owner's choice stays");
            let tokens = list_tokens().unwrap();
            assert_eq!(tokens.len(), 2);
            assert!(
                find_token(&tokens, &a.token).is_none(),
                "the old one is gone"
            );
            assert!(find_token(&tokens, &again.token).is_some());
            assert!(
                !std::fs::read_to_string(tokens_path())
                    .unwrap()
                    .contains(&again.token)
            );
            assert!(create_peer_token("../x", "x").is_err());
            let odd = create_peer_token("nB", "Aron’s Mac").unwrap();
            assert_eq!(odd.record.name, "AronsMac");
        });
    }

    #[test]
    fn remote_access_turns_on_only_if_never_set_up() {
        with_home(|| {
            use crate::remote::*;
            assert!(configure_tailscale_by_default().unwrap());
            assert!(read_config().unwrap().tailscale);
            assert!(!configure_tailscale_by_default().unwrap());
            // Off, however it was written: by this version, or as the empty
            // file earlier ones left.
            let off = RemoteConfig {
                off: true,
                ..Default::default()
            };
            write_config(&off).unwrap();
            assert!(!configure_tailscale_by_default().unwrap());
            std::fs::write(config_path(), "").unwrap();
            assert!(!configure_tailscale_by_default().unwrap());
            std::fs::write(config_path(), "listen = \"127.0.0.1:7878\"\n").unwrap();
            assert!(!configure_tailscale_by_default().unwrap());
            assert!(!read_config().unwrap().tailscale);
        });
    }

    #[test]
    fn a_shared_label_excludes_until_its_removed() {
        with_home(|| {
            let labelled = [("d1".to_owned(), true)];
            set_own(&labelled, vec![own("nShared", "d1")]).unwrap();
            assert!(is_out("nShared"));
            let v1 = claims_to_send("me").unwrap()[0].version;
            // It went by another name since: still the same machine.
            set_own(&labelled, vec![]).unwrap();
            assert!(is_out("nShared"));
            assert_eq!(claims_to_send("me").unwrap()[0].version, v1);
            // Forgetting the device doesn't let the machine in...
            set_own(&[], vec![]).unwrap();
            assert!(is_out("nShared"));
            // ...and `allow` doesn't override a label that's there.
            allow("nShared", &["d1".to_owned()]).unwrap();
            assert!(is_out("nShared"));
            set_own(&[("d1".to_owned(), false)], vec![]).unwrap();
            assert!(!is_out("nShared"));
            assert!(claims_to_send("me").unwrap()[0].version > v1);
            // This machine never excludes itself.
            set_own(&labelled, vec![own("me", "d1")]).unwrap();
            assert!(!is_out("me"));
        });
    }

    #[test]
    fn exclusions_reach_other_machines() {
        with_home(|| {
            // From the machine with the label.
            hear(
                "me",
                "nMini",
                "Mac mini",
                false,
                &[sent("nMini", 5, &["nShared"])],
            )
            .unwrap();
            assert!(is_out("nShared"));
            assert!(excluded("me").unwrap()["nShared"].contains("Mac mini"));
            // Passed on to the next one.
            assert_eq!(
                claims_to_send("me").unwrap()[1],
                sent("nMini", 5, &["nShared"])
            );
            // Nobody else can take it back, whatever version they make up...
            hear("me", "nBad", "bad", true, &[sent("nMini", 999, &[])]).unwrap();
            assert!(is_out("nShared"));
            // ...an old copy doesn't bring it back, and the owner of the
            // label can.
            hear("me", "nMini", "Mac mini", true, &[sent("nMini", 6, &[])]).unwrap();
            assert!(!is_out("nShared"));
            hear("me", "nOld", "old", true, &[sent("nMini", 5, &["nShared"])]).unwrap();
            assert!(!is_out("nShared"));
        });
    }

    #[test]
    fn hearsay_counts_only_from_machines_let_in() {
        with_home(|| {
            let claim = [sent("nMini", 5, &["nShared"])];
            hear("me", "nStranger", "x", false, &claim).unwrap();
            assert!(!is_out("nShared"));
            hear("me", "nFriend", "x", true, &claim).unwrap();
            assert!(is_out("nShared"));
            // Nonsense is dropped.
            hear(
                "me",
                "nFriend",
                "x",
                true,
                &[sent("nFriend", 1, &["a b", ""])],
            )
            .unwrap();
            assert_eq!(excluded("me").unwrap().len(), 1);
            // What others say about this machine's labels is ignored.
            hear("me", "nFriend", "x", true, &[sent("me", 9, &["nFriend"])]).unwrap();
            assert!(!is_out("nFriend"));
        });
    }

    #[test]
    fn an_excluded_machine_has_no_say() {
        with_home(|| {
            hear(
                "me",
                "nShared",
                "shared",
                true,
                &[sent("nShared", 1, &["nMini"])],
            )
            .unwrap();
            assert!(is_out("nMini"));
            set_own(&[("d".to_owned(), true)], vec![own("nShared", "d")]).unwrap();
            assert!(is_out("nShared"));
            assert!(!is_out("nMini"));
        });
    }

    #[test]
    fn an_unreadable_file_refuses() {
        with_home(|| {
            std::fs::write(peers_path(), "nope = [").unwrap();
            assert!(refusal("me", "nAny").is_err());
        });
    }

    #[test]
    fn tokens_stay_in_the_keychain() {
        with_home(|| {
            let dir = pons_home().join("keychain");
            let old = std::env::var_os("PONS_SECRET_BACKEND");
            // SAFETY: with_home holds TEST_ENV.
            unsafe { std::env::set_var("PONS_SECRET_BACKEND", format!("file:{}", dir.display())) };
            assert!(token("nA").unwrap().is_none());
            store_token("nA", &PeerToken("pons_x".into())).unwrap();
            assert!(token("nA").unwrap().is_some_and(|t| t.0 == "pons_x"));
            forget_token("nA").unwrap();
            assert!(token("nA").unwrap().is_none());
            assert!(store_token("nA -w x", &PeerToken("y".into())).is_err());
            // SAFETY: as above.
            unsafe {
                match old {
                    Some(v) => std::env::set_var("PONS_SECRET_BACKEND", v),
                    None => std::env::remove_var("PONS_SECRET_BACKEND"),
                }
            }
        });
    }

    #[cfg(not(debug_assertions))]
    #[test]
    fn the_test_tailnet_isnt_in_release_builds() {
        // SAFETY: nothing else reads this variable.
        unsafe { std::env::set_var("PONS_TEST_TAILNET", "100.64.0.1=127.0.0.1:1") };
        assert!(!test_tailnet::active());
    }
}
