//! Which machines this one deals with: the one set of rules, for letting a
//! machine in (ponsd) and for sending to one (`super::outbound`).
//!
//! Tailscale says whose machine an address is (`Tailnet::admits`), and
//! `~/.pons/peers.toml` which of the owner's are kept out. Not being able to
//! find out is a refusal.
//!
//! How old Tailscale's answers may be is up to who asks ([`Since`]). Before
//! something is sent it's asked anew ([`admitted_since`]); the rest uses what
//! it said in the last few seconds.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pons_core::peers::{self, test_tailnet};
use pons_core::tailscale::{self, Tailnet, Whois};

/// How long Tailscale's answers are used again, where they may be: how long a
/// machine that's no longer the owner's can still get in.
const FRESH: Duration = Duration::from_secs(5);
/// How long "Tailscale can't say" is, so that a burst of requests doesn't
/// wait for it one by one.
const FAILED_FRESH: Duration = Duration::from_secs(1);

pub(super) fn fresh() -> Duration {
    test_tailnet::fresh().unwrap_or(FRESH)
}

/// Why this machine won't deal with another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// For a person here, and for the other machine.
    pub why: String,
    /// What went wrong, if something did. Only for the log here.
    pub detail: Option<String>,
}

impl From<String> for Refusal {
    fn from(why: String) -> Refusal {
        Refusal { why, detail: None }
    }
}

fn unknown(why: &str, detail: impl std::fmt::Display) -> Refusal {
    Refusal {
        why: why.to_owned(),
        detail: Some(detail.to_string()),
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How old an answer may be. What counts is when Tailscale was asked: an
/// answer may be about any moment after that.
#[derive(Clone, Copy)]
struct Since {
    said: Instant,
    /// For "Tailscale can't say".
    failed: Instant,
}

impl Since {
    /// Nothing from before `t`.
    fn exactly(t: Instant) -> Since {
        Since { said: t, failed: t }
    }

    /// From the last few seconds.
    fn recently() -> Since {
        let now = Instant::now();
        let ago = |d| now.checked_sub(d).unwrap_or(now);
        Since {
            said: ago(fresh()),
            failed: ago(fresh().min(FAILED_FRESH)),
        }
    }
}

/// Something to ask Tailscale, and what it last said.
struct Question<T> {
    /// When it was asked, and the answer.
    last: Mutex<Option<(Instant, Result<T, String>)>>,
    /// Held while asking.
    asking: Mutex<()>,
}

impl<T: Clone> Question<T> {
    const fn new() -> Self {
        Question {
            last: Mutex::new(None),
            asking: Mutex::new(()),
        }
    }

    fn known(&self, since: Since) -> Option<Result<T, String>> {
        let last = lock(&self.last);
        let (asked, said) = last.as_ref()?;
        let oldest = match said {
            Ok(_) => since.said,
            Err(_) => since.failed,
        };
        (*asked >= oldest).then(|| said.clone())
    }

    /// An answer from no longer ago than `since`. One at a time asks, so those
    /// who come while one does wait, and then one of them asks for them all:
    /// what was asked before they came may not be recent enough for them.
    /// Blocks.
    fn answer(&self, since: Since, ask: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        if let Some(said) = self.known(since) {
            return said;
        }
        let _asking = lock(&self.asking);
        if let Some(said) = self.known(since) {
            return said;
        }
        let asked = Instant::now();
        let said = ask();
        *lock(&self.last) = Some((asked, said.clone()));
        said
    }
}

static NET: Question<Tailnet> = Question::new();
type Who = HashMap<(PathBuf, IpAddr), Arc<Question<Whois>>>;
/// By who's asked, and the address. The answer names the machine, which is
/// compared every time.
static WHO: LazyLock<Mutex<Who>> = LazyLock::new(Default::default);

/// A tailnet without who's online, which says nothing about whose it is.
fn settled(net: &Tailnet) -> Tailnet {
    let mut net = net.clone();
    for node in net.peers.iter_mut().chain([&mut net.me]) {
        node.online = false;
    }
    net
}

fn tailnet(since: Since) -> Result<Tailnet, String> {
    NET.answer(since, || {
        let said = tailscale::tailnet();
        let same = match (&*lock(&NET.last), &said) {
            (Some((_, Ok(before))), Ok(now)) => settled(before) == settled(now),
            _ => false,
        };
        // Something changed, so nothing known about any machine counts.
        if !same {
            lock(&WHO).clear();
        }
        said
    })
}

/// This machine's tailnet right now. Blocks.
pub fn tailnet_now() -> Result<Tailnet, String> {
    tailnet(Since::exactly(Instant::now()))
}

fn whois(cli: &Path, ip: IpAddr, since: Since) -> Result<Whois, String> {
    let question = {
        let mut who = lock(&WHO);
        // Except those in use.
        let recent = Since::recently();
        who.retain(|_, q| Arc::strong_count(q) > 1 || q.known(recent).is_some());
        who.entry((cli.to_owned(), ip))
            .or_insert_with(|| Arc::new(Question::new()))
            .clone()
    };
    question.answer(since, || tailscale::whois(cli, ip))
}

/// Which of the owner's machines is at a tailnet address, and that it isn't
/// kept out. Labels and removals are read every time, so they work at once.
/// With a `cli` that's likely to be the one to ask, both questions are asked
/// at once. Blocks.
fn admit(ip: IpAddr, since: Since, cli: Option<&Path>) -> Result<(Tailnet, Whois), Refusal> {
    let (net, early) = std::thread::scope(|s| {
        let early = cli.map(|cli| (cli, s.spawn(move || whois(cli, ip, since))));
        let net = tailnet(since);
        (net, early.map(|(cli, asking)| (cli, asking.join())))
    });
    let net = net?;
    let who = match early {
        Some((cli, Ok(said))) if cli == net.cli => said,
        _ => whois(&net.cli, ip, since),
    }
    .map_err(|e| unknown("Tailscale didn't say whose machine has that address", e))?;
    net.admits(&who, ip)?;
    not_kept_out(&net, &who.id)?;
    Ok((net, who))
}

/// Blocks.
fn not_kept_out(net: &Tailnet, node: &str) -> Result<(), Refusal> {
    let cant_tell = |e| unknown("this machine can't tell which machines may connect", e);
    super::update_exclusions(net).map_err(cant_tell)?;
    match peers::refusal(&net.me.id, node) {
        Ok(None) => Ok(()),
        Ok(Some(why)) => Err(why.into()),
        Err(e) => Err(cant_tell(e.to_string())),
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| unknown("this machine can't tell which machines may connect", e))?
}

/// The owner's machine at a tailnet address, if this one deals with it, going
/// by what Tailscale said in the last few seconds. Not for sending anything.
pub async fn admitted(ip: IpAddr) -> Result<(Tailnet, Whois), Refusal> {
    blocking(move || admit(ip, Since::recently(), None)).await
}

/// The same, going only by what Tailscale was asked since `t`. `cli` is the
/// one that answered last time.
pub(super) async fn admitted_since(
    ip: IpAddr,
    t: Instant,
    cli: PathBuf,
) -> Result<(Tailnet, Whois), Refusal> {
    blocking(move || admit(ip, Since::exactly(t), Some(&cli))).await
}

/// Whether Tailscale lists a machine as the owner's, at this address: enough
/// to see if it has Pons, not to tell it anything.
pub(super) async fn listed(node: &str, ip: IpAddr) -> Result<Tailnet, Refusal> {
    let node = node.to_owned();
    blocking(move || {
        let net = tailnet(Since::recently())?;
        let there = net
            .peers
            .iter()
            .any(|n| n.id == node && n.ips.contains(&ip) && net.is_mine(n));
        if !there {
            return Err("Tailscale doesn't say that machine is yours"
                .to_owned()
                .into());
        }
        Ok(net)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    /// What was asked before someone came doesn't count for them, though the
    /// answer comes later; one question then does for everyone waiting.
    #[test]
    fn an_answer_counts_from_when_it_was_asked() {
        static Q: Question<usize> = Question::new();
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        let (started, starts) = mpsc::channel();
        let (finish, finishes) = mpsc::channel::<()>();
        let first = std::thread::spawn(move || {
            Q.answer(Since::exactly(Instant::now()), || {
                started.send(()).unwrap();
                finishes.recv().unwrap();
                Ok(ASKED.fetch_add(1, Ordering::SeqCst))
            })
        });
        starts.recv().unwrap();
        // All of these connect while it's being asked.
        let waiting: Vec<_> = (0..20)
            .map(|_| {
                let connected = Since::exactly(Instant::now());
                std::thread::spawn(move || {
                    Q.answer(connected, || Ok(ASKED.fetch_add(1, Ordering::SeqCst)))
                })
            })
            .collect();
        finish.send(()).unwrap();
        assert_eq!(first.join().unwrap(), Ok(0));
        for w in waiting {
            assert_eq!(w.join().unwrap(), Ok(1));
        }
        assert_eq!(ASKED.load(Ordering::SeqCst), 2);

        // It's recent, which is enough where that is.
        let nobody = || -> Result<usize, String> { panic!("asked again") };
        assert_eq!(Q.answer(Since::recently(), nobody), Ok(1));
        let now = Since::exactly(Instant::now());
        assert_eq!(Q.answer(now, || Err("hm".into())), Err("hm".into()));
        // Not being able to say is an answer, for those who were waiting.
        assert_eq!(Q.answer(now, nobody), Err("hm".into()));
        let now = Since::exactly(Instant::now());
        assert_eq!(Q.answer(now, || Ok(7)), Ok(7));
    }

    /// Someone with only an old answer to go by doesn't wait for a new one.
    #[test]
    fn a_recent_answer_is_there_while_another_is_asked_for() {
        let q = Question::<u8>::new();
        q.answer(Since::exactly(Instant::now()), || Ok(1)).unwrap();
        let said = q.answer(Since::exactly(Instant::now()), || {
            let nobody = || panic!("asked again");
            assert_eq!(q.answer(Since::recently(), nobody), Ok(1));
            Ok(2)
        });
        assert_eq!(said, Ok(2));
    }
}
