//! Finding this machine's Tailscale address, for `ponsd`'s Tailscale mode
//! (`tailscale = true` in `~/.pons/remote.toml`; see "Remote access" in
//! docs/SPEC.md).
//!
//! The address comes from the Tailscale CLI's `status --json` when a CLI can
//! be found (`tailscale` on PATH, Homebrew's, or the binary inside the Mac
//! App Store app, `/Applications/Tailscale.app/Contents/MacOS/Tailscale`),
//! else from local interfaces in Tailscale's ranges (100.64.0.0/10 and
//! fd7a:115c:a1e0::/48). Only the CLI knows the MagicDNS name.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

/// Port ponsd serves on in Tailscale mode unless `port` says otherwise.
pub const DEFAULT_PORT: u16 = 7878;

/// Overrides which Tailscale CLI is run (for tests and odd installs).
pub const CLI_ENV: &str = "PONS_TAILSCALE_CLI";

/// The Mac App Store app's binary. `status --json` works from it (`serve`
/// doesn't: it tries to open the app).
const MAC_APP_CLI: &str = "/Applications/Tailscale.app/Contents/MacOS/Tailscale";

/// How long the CLI may take to answer.
const CLI_TIMEOUT: Duration = Duration::from_secs(5);

/// 100.64.0.0/10: Tailscale's IPv4 addresses (the CGNAT range).
pub fn is_tailscale_v4(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 100 && (b & 0xc0) == 64
}

/// fd7a:115c:a1e0::/48: Tailscale's IPv6 addresses.
pub fn is_tailscale_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
}

/// Whether an address is in one of Tailscale's ranges (an IPv4-mapped IPv6
/// address counts as its IPv4 address).
pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_tailscale_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_tailscale_v4(v4),
            None => is_tailscale_v6(v6),
        },
    }
}

/// Who may connect in Tailscale mode: tailnet peers and this machine.
pub fn peer_allowed(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        ip => ip,
    };
    ip.is_loopback() || is_tailscale_ip(ip)
}

/// This machine on the tailnet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TailscaleInfo {
    pub ipv4: Option<Ipv4Addr>,
    pub ipv6: Option<Ipv6Addr>,
    /// MagicDNS name without the trailing dot, e.g. `mac.tail1234.ts.net`.
    /// None when MagicDNS is off or the address came from interfaces.
    pub dns_name: Option<String>,
    /// Where the answer came from: the CLI's path, or `interfaces`.
    pub source: String,
}

impl TailscaleInfo {
    /// The addresses to bind, IPv4 first.
    pub fn addrs(&self) -> Vec<IpAddr> {
        self.ipv4
            .map(IpAddr::V4)
            .into_iter()
            .chain(self.ipv6.map(IpAddr::V6))
            .collect()
    }

    /// `http://<magicdns name>:<port>`, when MagicDNS is known.
    pub fn magicdns_url(&self, port: u16) -> Option<String> {
        self.dns_name
            .as_ref()
            .map(|name| format!("http://{name}:{port}"))
    }

    /// `http://<ip>:<port>`, IPv4 preferred.
    pub fn ip_url(&self, port: u16) -> Option<String> {
        match (self.ipv4, self.ipv6) {
            (Some(v4), _) => Some(format!("http://{v4}:{port}")),
            (None, Some(v6)) => Some(format!("http://[{v6}]:{port}")),
            (None, None) => None,
        }
    }
}

/// Read `tailscale status --json`. None when Tailscale isn't running (or
/// logged out), or the status has no Tailscale address.
pub fn parse_status(json: &Value, source: &str) -> Option<TailscaleInfo> {
    // Older CLIs may not say; anything they do say other than Running means
    // the tailnet isn't up.
    if let Some(state) = json["BackendState"].as_str()
        && state != "Running"
    {
        return None;
    }
    let me = &json["Self"];
    let ips = me["TailscaleIPs"]
        .as_array()
        .or_else(|| json["TailscaleIPs"].as_array())?;
    let mut info = TailscaleInfo {
        source: source.to_owned(),
        ..Default::default()
    };
    for ip in ips
        .iter()
        .filter_map(|v| v.as_str()?.parse::<IpAddr>().ok())
    {
        match ip {
            IpAddr::V4(v4) if is_tailscale_v4(v4) && info.ipv4.is_none() => info.ipv4 = Some(v4),
            IpAddr::V6(v6) if is_tailscale_v6(v6) && info.ipv6.is_none() => info.ipv6 = Some(v6),
            _ => {}
        }
    }
    if info.ipv4.is_none() && info.ipv6.is_none() {
        return None;
    }
    let magicdns = json["CurrentTailnet"]["MagicDNSEnabled"]
        .as_bool()
        .unwrap_or(true);
    if magicdns {
        info.dns_name = me["DNSName"]
            .as_str()
            .map(|n| n.trim_end_matches('.').to_owned())
            .filter(|n| !n.is_empty());
    }
    Some(info)
}

/// Pick Tailscale addresses out of a list of local interface addresses.
pub fn from_interfaces(addrs: &[IpAddr]) -> Option<TailscaleInfo> {
    let mut info = TailscaleInfo {
        source: "interfaces".to_owned(),
        ..Default::default()
    };
    for ip in addrs {
        match *ip {
            IpAddr::V4(v4) if is_tailscale_v4(v4) && info.ipv4.is_none() => info.ipv4 = Some(v4),
            IpAddr::V6(v6) if is_tailscale_v6(v6) && info.ipv6.is_none() => info.ipv6 = Some(v6),
            _ => {}
        }
    }
    (info.ipv4.is_some() || info.ipv6.is_some()).then_some(info)
}

/// Tailscale CLIs worth trying, in order: `$PONS_TAILSCALE_CLI`, `tailscale`
/// on PATH, Homebrew's and the usual standalone locations, then the Mac
/// App Store app. (launchd gives services a minimal PATH, hence the fixed
/// locations.)
pub fn cli_candidates() -> Vec<PathBuf> {
    if let Some(cli) = std::env::var_os(CLI_ENV) {
        return vec![PathBuf::from(cli)];
    }
    let mut out = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            out.push(dir.join(pons_platform::exe_name("tailscale")));
        }
    }
    for fixed in [
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
        "/usr/bin/tailscale",
        MAC_APP_CLI,
    ] {
        out.push(PathBuf::from(fixed));
    }
    #[cfg(windows)]
    out.push(PathBuf::from(WINDOWS_CLI));
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| p.is_file() && seen.insert(p.clone()));
    out
}

/// Run `<cli> <args>`, giving up after a few seconds, and read its JSON.
/// Also says whether it exited with success.
fn run_json(cli: &Path, args: &[&str]) -> Result<(Value, bool), String> {
    use std::io::Read as _;
    let what = args.join(" ");
    let mut child = pons_platform::process::no_window(&mut Command::new(cli))
        .args(args)
        // The Mac app's binary is also its CLI; say which one is meant, since
        // there's no terminal here for it to guess from.
        .env("TAILSCALE_BE_CLI", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("running {}: {e}", cli.display()))?;
    // Read while it runs: a big tailnet's status is more than a pipe holds.
    let mut stdout = child.stdout.take().expect("piped stdout");
    let (done, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        let _ = done.send(out);
    });
    let deadline = Instant::now() + CLI_TIMEOUT;
    // Its output ending is the sign that it's done. Neither that nor its exit
    // is waited for longer, whichever is missing.
    let out = read.recv_timeout(CLI_TIMEOUT).ok();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if out.is_some() && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => break None,
        }
    };
    let (Some(out), Some(status)) = (out, status) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("{} {what} timed out", cli.display()));
    };
    let json =
        serde_json::from_slice(&out).map_err(|e| format!("{} {what}: {e}", cli.display()))?;
    Ok((json, status.success()))
}

/// Run `<cli> status --json`. A stopped tailscaled still prints JSON
/// (BackendState "Stopped") with a non-zero exit, so take whatever came out.
fn run_status(cli: &Path) -> Result<Value, String> {
    run_json(cli, &["status", "--json"]).map(|(json, _)| json)
}

/// This machine's Tailscale address, if Tailscale is up: from the first CLI
/// that answers, else from interfaces. Blocks for up to a few seconds per
/// CLI tried.
pub fn discover() -> Option<TailscaleInfo> {
    for cli in cli_candidates() {
        if let Ok(json) = run_status(&cli) {
            // The CLI answered, so trust it: a stopped tailnet means no
            // address, even if an interface still has one.
            return parse_status(&json, &cli.display().to_string());
        }
    }
    from_interfaces(&pons_platform::net::interface_addrs())
}

/// Where Tailscale stands on this machine, for the app's guided setup
/// ("Use Pons from your phone"): whether it's installed, signed in and
/// running, and which device and tailnet it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MachineState {
    /// `not_installed`, `stopped` (installed, not running or not reachable),
    /// `signed_out` (needs a login) or `running`.
    pub state: String,
    /// The Mac app bundle, when present.
    pub app: Option<String>,
    /// The CLI that answered (or the first one found).
    pub cli: Option<String>,
    /// `BackendState` as Tailscale reported it.
    pub backend_state: Option<String>,
    /// This device's name on the tailnet (`Self.HostName`).
    pub device: Option<String>,
    /// MagicDNS name without the trailing dot.
    pub dns_name: Option<String>,
    /// The tailnet's name (`CurrentTailnet.Name`): an email for personal
    /// tailnets, an organization's domain for company ones.
    pub tailnet: Option<String>,
    pub magicdns_suffix: Option<String>,
    pub ipv4: Option<Ipv4Addr>,
}

/// Where Tailscale's installer puts the CLI on Windows.
#[cfg(windows)]
const WINDOWS_CLI: &str = r"C:\Program Files\Tailscale\tailscale.exe";

/// The Mac App Store / standalone app bundle.
pub const MAC_APP: &str = "/Applications/Tailscale.app";

/// Read a `tailscale status --json` into a [`MachineState`] (installed is a
/// given: a CLI answered).
pub fn parse_machine(json: &Value, cli: &str) -> MachineState {
    let backend = json["BackendState"].as_str().map(str::to_owned);
    let state = match backend.as_deref() {
        Some("Running") | None => "running",
        Some("NeedsLogin") | Some("NeedsMachineAuth") => "signed_out",
        _ => "stopped",
    };
    let me = &json["Self"];
    let tailnet = &json["CurrentTailnet"];
    let running = state == "running";
    let text = |v: &Value| {
        v.as_str()
            .map(|n| n.trim_end_matches('.').to_owned())
            .filter(|n| !n.is_empty())
    };
    let info = parse_status(json, cli);
    MachineState {
        state: if running && info.is_none() && backend.is_none() {
            "stopped".to_owned()
        } else {
            state.to_owned()
        },
        app: None,
        cli: Some(cli.to_owned()),
        backend_state: backend,
        device: running.then(|| text(&me["HostName"])).flatten(),
        dns_name: running.then(|| text(&me["DNSName"])).flatten(),
        tailnet: running.then(|| text(&tailnet["Name"])).flatten(),
        magicdns_suffix: running
            .then(|| text(&tailnet["MagicDNSSuffix"]).or_else(|| text(&json["MagicDNSSuffix"])))
            .flatten(),
        ipv4: info.and_then(|i| i.ipv4),
    }
}

/// Where Tailscale stands on this machine. Runs `tailscale status --json`
/// (a few seconds at most per CLI tried); never starts or changes anything.
pub fn machine_state() -> MachineState {
    let app = Path::new(MAC_APP)
        .is_dir()
        .then(|| MAC_APP.to_owned())
        .filter(|_| std::env::var_os(CLI_ENV).is_none());
    let clis = cli_candidates();
    for cli in &clis {
        if let Ok(json) = run_status(cli) {
            return MachineState {
                app,
                ..parse_machine(&json, &cli.display().to_string())
            };
        }
    }
    let installed = app.is_some() || !clis.is_empty();
    MachineState {
        state: if installed {
            "stopped"
        } else {
            "not_installed"
        }
        .to_owned(),
        app,
        cli: clis.first().map(|c| c.display().to_string()),
        ..Default::default()
    }
}

/// Whether a string can be a Tailscale stable node ID. They name keychain
/// items and go into files, so nothing but letters and digits.
pub fn valid_node_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric())
}

fn clean_dns(name: &str) -> String {
    name.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// The tailnet part of a MagicDNS name (`mac.tail1.ts.net` -> `tail1.ts.net`).
fn dns_suffix(name: &str) -> &str {
    name.split_once('.').map_or("", |(_, rest)| rest)
}

/// Whether a JSON field that should be absent, null, false, zero or empty
/// says anything else. Unknown shapes count as set, so a check built on it
/// refuses rather than admits.
fn is_set(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64() != Some(0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(_) => true,
    }
}

/// Seconds since 1970 of an RFC 3339 time, as Go writes them.
fn unix_time(time: &str) -> Option<i64> {
    let number = |from: usize, len: usize| -> Option<i64> {
        let digits = time.get(from..from + len)?;
        let plain = digits.bytes().all(|b| b.is_ascii_digit());
        plain.then(|| digits.parse().ok())?
    };
    let (year, month, day) = (number(0, 4)?, number(5, 2)?, number(8, 2)?);
    let (hour, minute, second) = (number(11, 2)?, number(14, 2)?, number(17, 2)?);
    let zone = time
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match zone.as_bytes() {
        b"Z" => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let at = time.len() - 5;
            let minutes = number(at, 2)? * 60 + number(at + 3, 2)?;
            if *sign == b'+' { minutes } else { -minutes }
        }
        _ => return None,
    };
    // Days since 1970 in years that start in March, so a leap day is the last.
    let y = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days =
        365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + day_of_year - 719_468;
    Some(days * 86_400 + hour * 3600 + (minute - offset) * 60 + second)
}

/// Whether a node's key has expired: Tailscale says so, or it says when and
/// that's past. A time that can't be read counts as past.
fn is_expired(node: &Value) -> bool {
    // Go's zero time: it never does.
    const NEVER: i64 = -62_135_596_800;
    if is_set(&node["Expired"]) {
        return true;
    }
    let expiry = &node["KeyExpiry"];
    is_set(expiry)
        && match expiry.as_str().and_then(unix_time) {
            Some(at) => at != NEVER && at <= crate::devices::now(),
            None => true,
        }
}

/// A machine on the tailnet, from `tailscale status --json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Node {
    /// Tailscale's stable node ID.
    pub id: String,
    /// The Tailscale user it belongs to.
    pub user: i64,
    /// What the machine calls itself.
    pub host_name: String,
    /// Its full MagicDNS name, lowercase, without the trailing dot. Known
    /// even when MagicDNS is off.
    pub dns_name: String,
    pub ips: Vec<IpAddr>,
    /// As Tailscale says: `macOS`, `windows`, `linux`, `iOS`, `android`.
    pub os: String,
    /// It has ACL tags, so it belongs to no user.
    pub tagged: bool,
    /// It's on another tailnet and was shared into this one (or is here
    /// because a node was shared out to it).
    pub shared_in: bool,
    /// Its Tailscale key has expired.
    pub expired: bool,
    pub online: bool,
}

impl Node {
    fn parse(json: &Value) -> Option<Node> {
        let id = json["ID"].as_str().filter(|id| valid_node_id(id))?;
        Some(Node {
            id: id.to_owned(),
            user: json["UserID"].as_i64().unwrap_or(0),
            host_name: json["HostName"].as_str().unwrap_or("").trim().to_owned(),
            dns_name: clean_dns(json["DNSName"].as_str().unwrap_or("")),
            ips: json["TailscaleIPs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str()?.parse().ok())
                .filter(|ip| is_tailscale_ip(*ip))
                .collect(),
            os: json["OS"].as_str().unwrap_or("").to_owned(),
            tagged: is_set(&json["Tags"]),
            shared_in: is_set(&json["ShareeNode"]) || is_set(&json["AltSharerUserID"]),
            expired: is_expired(json),
            online: json["Online"].as_bool().unwrap_or(false),
        })
    }

    /// The first label of the MagicDNS name: unique on the tailnet.
    pub fn short_name(&self) -> &str {
        self.dns_name.split('.').next().unwrap_or("")
    }

    /// What to call it: its own name, else its MagicDNS one.
    pub fn display_name(&self) -> String {
        [self.host_name.as_str(), self.short_name(), self.id.as_str()]
            .into_iter()
            .find(|n| !n.is_empty() && *n != "localhost")
            .unwrap_or("machine")
            .to_owned()
    }

    /// The address to reach it at, IPv4 first.
    pub fn ip(&self) -> Option<IpAddr> {
        self.ips
            .iter()
            .find(|ip| ip.is_ipv4())
            .or(self.ips.first())
            .copied()
    }
}

/// This machine and the others on its tailnet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tailnet {
    pub me: Node,
    pub peers: Vec<Node>,
    /// The CLI that answered; `whois` goes to the same one.
    pub cli: PathBuf,
}

impl Tailnet {
    /// Whether "the same user as this machine" means anything here: a tagged
    /// machine belongs to no one, and shares its user ID with every other
    /// tagged machine.
    pub fn owner(&self) -> Result<i64, String> {
        if self.me.tagged {
            return Err(
                "this machine is tagged in Tailscale, so it doesn't belong to a person".into(),
            );
        }
        if self.me.expired {
            return Err("this machine's Tailscale key has expired".into());
        }
        if self.me.user == 0 || dns_suffix(&self.me.dns_name).is_empty() {
            return Err("Tailscale didn't say who this machine belongs to".into());
        }
        Ok(self.me.user)
    }

    /// Whether another node looks like the owner's own machine, going by
    /// `status`. Only for finding machines: what lets one in is [`admits`].
    ///
    /// [`admits`]: Tailnet::admits
    pub fn is_mine(&self, node: &Node) -> bool {
        self.owner().is_ok_and(|me| node.user == me)
            && !node.tagged
            && !node.shared_in
            && node.id != self.me.id
            && dns_suffix(&node.dns_name) == dns_suffix(&self.me.dns_name)
    }

    /// Whether the machine `whois` named for a connection from `ip` is
    /// another machine of this one's owner. Anything missing refuses.
    pub fn admits(&self, who: &Whois, ip: IpAddr) -> Result<(), String> {
        let mine = self.owner()?;
        let ip = unmapped(ip);
        // A program here connecting to this machine's own tailnet address
        // comes from that address. It isn't another machine.
        if who.id == self.me.id || self.me.ips.contains(&ip) {
            return Err("that's this machine".into());
        }
        if !who.ips.contains(&ip) {
            return Err("Tailscale's answer is about another address".into());
        }
        if who.tagged {
            return Err("that machine is tagged in Tailscale, so it isn't the owner's".into());
        }
        if who.user != mine {
            return Err("that machine belongs to someone else".into());
        }
        if who.shared_in || dns_suffix(&who.dns_name) != dns_suffix(&self.me.dns_name) {
            return Err("that machine is shared in from another tailnet".into());
        }
        let listed = self.peers.iter().find(|n| n.id == who.id);
        if who.expired || listed.is_some_and(|n| n.expired) {
            return Err("that machine's Tailscale key has expired".into());
        }
        Ok(())
    }
}

fn unmapped(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        ip => ip,
    }
}

/// Read a `tailscale status --json` into a [`Tailnet`].
pub fn parse_tailnet(json: &Value, cli: &Path) -> Result<Tailnet, String> {
    if json["BackendState"].as_str() != Some("Running") {
        return Err("Tailscale isn't running".into());
    }
    let me = Node::parse(&json["Self"])
        .filter(|n| !n.ips.is_empty())
        .ok_or("Tailscale didn't say which machine this is")?;
    let peers = json["Peer"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, p)| Node::parse(p))
        .collect();
    Ok(Tailnet {
        me,
        peers,
        cli: cli.to_owned(),
    })
}

/// This machine's tailnet, from the first CLI that answers. Unlike
/// [`discover`] there's no falling back to interfaces: who a machine belongs
/// to can't be guessed. Blocks for up to a few seconds.
pub fn tailnet() -> Result<Tailnet, String> {
    let start = Instant::now();
    for cli in cli_candidates() {
        if let Ok(json) = run_status(&cli) {
            return parse_tailnet(&json, &cli);
        }
        // It hangs. Another would most likely do the same.
        if start.elapsed() >= CLI_TIMEOUT {
            return Err("Tailscale isn't answering".into());
        }
    }
    Err("Tailscale isn't running".into())
}

/// Who's behind a tailnet address, from `tailscale whois --json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Whois {
    pub id: String,
    pub user: i64,
    /// Full MagicDNS name, lowercase, without the trailing dot.
    pub dns_name: String,
    pub ips: Vec<IpAddr>,
    pub tagged: bool,
    pub shared_in: bool,
    pub expired: bool,
}

impl Whois {
    pub fn short_name(&self) -> &str {
        self.dns_name.split('.').next().unwrap_or("")
    }
}

/// Read a `tailscale whois --json`. Anything that matters for letting a
/// machine in must be there.
pub fn parse_whois(json: &Value) -> Result<Whois, String> {
    let node = &json["Node"];
    let missing = |what: &str| format!("tailscale whois didn't say {what}");
    let id = node["StableID"]
        .as_str()
        .filter(|id| valid_node_id(id))
        .ok_or_else(|| missing("which machine it is"))?;
    let user = node["User"]
        .as_i64()
        .filter(|u| *u != 0)
        .ok_or_else(|| missing("whose machine it is"))?;
    let profile = &json["UserProfile"];
    if profile["ID"].as_i64() != Some(user) {
        return Err(missing("whose machine it is"));
    }
    let dns_name = clean_dns(node["Name"].as_str().unwrap_or(""));
    if dns_name.is_empty() {
        return Err(missing("the machine's name"));
    }
    // Only whole addresses: a route the node advertises isn't the node.
    let ips: Vec<IpAddr> = node["Addresses"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let (ip, bits) = v.as_str()?.split_once('/')?;
            let ip: IpAddr = ip.parse().ok()?;
            let whole = if ip.is_ipv4() { "32" } else { "128" };
            (bits == whole && is_tailscale_ip(ip)).then_some(ip)
        })
        .collect();
    if ips.is_empty() {
        return Err(missing("the machine's address"));
    }
    Ok(Whois {
        id: id.to_owned(),
        user,
        dns_name,
        ips,
        tagged: is_set(&node["Tags"]) || profile["LoginName"].as_str() == Some("tagged-devices"),
        shared_in: is_set(&node["Sharer"]),
        expired: is_expired(node),
    })
}

/// Ask Tailscale which machine is behind a tailnet address. Any failure is
/// an error. Blocks for up to a few seconds.
pub fn whois(cli: &Path, ip: IpAddr) -> Result<Whois, String> {
    let (json, ok) = run_json(cli, &["whois", "--json", &unmapped(ip).to_string()])?;
    if !ok {
        return Err("tailscale whois doesn't know that address".into());
    }
    parse_whois(&json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn ranges() {
        for yes in [
            "100.64.0.1",
            "100.101.102.103",
            "100.127.255.255",
            "fd7a:115c:a1e0::1",
            "fd7a:115c:a1e0:ab12::53",
            "::ffff:100.100.1.2",
        ] {
            assert!(is_tailscale_ip(ip(yes)), "{yes}");
        }
        for no in [
            "100.63.255.255",
            "100.128.0.0",
            "10.0.0.1",
            "192.168.1.5",
            "8.8.8.8",
            "127.0.0.1",
            "fd7a:115c:a1e1::1",
            "fe80::1",
            "::1",
        ] {
            assert!(!is_tailscale_ip(ip(no)), "{no}");
        }
    }

    #[test]
    fn peer_filter() {
        assert!(peer_allowed(ip("100.101.102.103")));
        assert!(peer_allowed(ip("fd7a:115c:a1e0::9")));
        assert!(peer_allowed(ip("127.0.0.1")));
        assert!(peer_allowed(ip("::1")));
        assert!(peer_allowed(ip("::ffff:127.0.0.1")));
        assert!(peer_allowed(ip("::ffff:100.64.0.7")));
        assert!(!peer_allowed(ip("192.168.1.20")));
        assert!(!peer_allowed(ip("203.0.113.9")));
        assert!(!peer_allowed(ip("::ffff:192.168.1.20")));
        assert!(!peer_allowed(ip("2001:db8::1")));
    }

    /// Trimmed from a real `tailscale status --json`.
    fn sample() -> Value {
        json!({
            "Version": "1.76.1",
            "BackendState": "Running",
            "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::1234:5678"],
            "Self": {
                "ID": "n123",
                "HostName": "Arons-MacBook-Pro",
                "DNSName": "arons-macbook-pro.tail1a2b3.ts.net.",
                "OS": "macOS",
                "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::1234:5678"],
                "Online": true
            },
            "MagicDNSSuffix": "tail1a2b3.ts.net",
            "CurrentTailnet": {
                "Name": "someone@example.com",
                "MagicDNSSuffix": "tail1a2b3.ts.net",
                "MagicDNSEnabled": true
            },
            "Peer": {}
        })
    }

    #[test]
    fn status_json() {
        let info = parse_status(&sample(), "tailscale").unwrap();
        assert_eq!(info.ipv4, Some("100.101.102.103".parse().unwrap()));
        assert_eq!(
            info.ipv6,
            Some("fd7a:115c:a1e0::1234:5678".parse().unwrap())
        );
        assert_eq!(
            info.dns_name.as_deref(),
            Some("arons-macbook-pro.tail1a2b3.ts.net")
        );
        assert_eq!(
            info.magicdns_url(7878).as_deref(),
            Some("http://arons-macbook-pro.tail1a2b3.ts.net:7878")
        );
        assert_eq!(
            info.ip_url(7878).as_deref(),
            Some("http://100.101.102.103:7878")
        );
        assert_eq!(info.addrs().len(), 2);
    }

    #[test]
    fn status_json_not_running_or_no_magicdns() {
        let mut stopped = sample();
        stopped["BackendState"] = json!("Stopped");
        assert_eq!(parse_status(&stopped, "tailscale"), None);
        let mut login = sample();
        login["BackendState"] = json!("NeedsLogin");
        login["Self"]["TailscaleIPs"] = json!(null);
        login["TailscaleIPs"] = json!(null);
        assert_eq!(parse_status(&login, "tailscale"), None);

        let mut no_dns = sample();
        no_dns["CurrentTailnet"]["MagicDNSEnabled"] = json!(false);
        let info = parse_status(&no_dns, "tailscale").unwrap();
        assert_eq!(info.dns_name, None);
        assert_eq!(info.magicdns_url(7878), None);

        let mut v6_only = sample();
        v6_only["Self"]["TailscaleIPs"] = json!(["fd7a:115c:a1e0::1"]);
        let info = parse_status(&v6_only, "tailscale").unwrap();
        assert_eq!(
            info.ip_url(80).as_deref(),
            Some("http://[fd7a:115c:a1e0::1]:80")
        );
    }

    /// A tagged node in a container with `tailscaled
    /// --tun=userspace-networking` (the cloud host, #109): same shape, the
    /// addresses come from the CLI since there's no tun interface.
    #[test]
    fn status_json_userspace_tagged_node() {
        let json = json!({
            "Version": "1.104.7",
            "TUN": false,
            "BackendState": "Running",
            "TailscaleIPs": ["100.88.1.20", "fd7a:115c:a1e0::5d01:114"],
            "Self": {
                "HostName": "pons-cloud",
                "DNSName": "pons-cloud.tail1a2b3.ts.net.",
                "OS": "linux",
                "UserID": 1,
                "Tags": ["tag:pons"],
                "TailscaleIPs": ["100.88.1.20", "fd7a:115c:a1e0::5d01:114"],
                "Online": true
            },
            "CurrentTailnet": {
                "Name": "someone@example.com",
                "MagicDNSSuffix": "tail1a2b3.ts.net",
                "MagicDNSEnabled": true
            }
        });
        let info = parse_status(&json, "/usr/local/bin/tailscale").unwrap();
        assert_eq!(
            info.magicdns_url(7878).as_deref(),
            Some("http://pons-cloud.tail1a2b3.ts.net:7878")
        );
        assert_eq!(info.ipv4, Some("100.88.1.20".parse().unwrap()));
    }

    #[test]
    fn machine_states() {
        let m = parse_machine(&sample(), "tailscale");
        assert_eq!(m.state, "running");
        assert_eq!(m.device.as_deref(), Some("Arons-MacBook-Pro"));
        assert_eq!(m.tailnet.as_deref(), Some("someone@example.com"));
        assert_eq!(
            m.dns_name.as_deref(),
            Some("arons-macbook-pro.tail1a2b3.ts.net")
        );
        assert_eq!(m.magicdns_suffix.as_deref(), Some("tail1a2b3.ts.net"));
        assert_eq!(m.ipv4, Some("100.101.102.103".parse().unwrap()));

        let mut login = sample();
        login["BackendState"] = json!("NeedsLogin");
        let m = parse_machine(&login, "tailscale");
        assert_eq!(m.state, "signed_out");
        assert_eq!(m.device, None);
        assert_eq!(m.tailnet, None);

        for s in ["Stopped", "NoState", "Starting"] {
            let mut stopped = sample();
            stopped["BackendState"] = json!(s);
            assert_eq!(parse_machine(&stopped, "tailscale").state, "stopped", "{s}");
        }
        // An old CLI that says nothing useful at all.
        assert_eq!(parse_machine(&json!({}), "tailscale").state, "stopped");
    }

    #[test]
    fn interfaces() {
        let addrs = [
            ip("127.0.0.1"),
            ip("192.168.1.5"),
            ip("fe80::1"),
            ip("100.90.1.2"),
            ip("fd7a:115c:a1e0::5"),
        ];
        let info = from_interfaces(&addrs).unwrap();
        assert_eq!(info.ipv4, Some("100.90.1.2".parse().unwrap()));
        assert_eq!(info.ipv6, Some("fd7a:115c:a1e0::5".parse().unwrap()));
        assert_eq!(info.dns_name, None);
        assert_eq!(from_interfaces(&addrs[..3]), None);
        // The real call works and includes loopback.
        assert!(
            pons_platform::net::interface_addrs()
                .iter()
                .any(|a| a.is_loopback())
        );
    }

    fn my_tailnet() -> Tailnet {
        let json = json!({
            "BackendState": "Running",
            "Self": {
                "ID": "nSelfCNTRL", "UserID": 7, "HostName": "Mac mini", "OS": "macOS",
                "DNSName": "mac-mini.tail1.ts.net.", "Online": true,
                "TailscaleIPs": ["100.64.0.1", "fd7a:115c:a1e0::1"],
            },
            // MagicDNS being off changes nothing: names are still given.
            "CurrentTailnet": {"MagicDNSEnabled": false},
            "Peer": {
                "nodekey:a": {"ID": "nMine", "UserID": 7, "HostName": "MacBook", "OS": "macOS",
                    "DNSName": "macbook.tail1.ts.net.", "TailscaleIPs": ["100.64.0.2"], "Online": true},
                "nodekey:b": {"ID": "nOther", "UserID": 8, "HostName": "theirs",
                    "DNSName": "theirs.tail1.ts.net.", "TailscaleIPs": ["100.64.0.3"]},
                "nodekey:c": {"ID": "nTagged", "UserID": 7, "HostName": "ci", "Tags": ["tag:ci"],
                    "DNSName": "ci.tail1.ts.net.", "TailscaleIPs": ["100.64.0.4"]},
                "nodekey:d": {"ID": "nAway", "UserID": 7, "HostName": "away",
                    "DNSName": "away.tail2.ts.net.", "TailscaleIPs": ["100.64.0.5"]},
                "nodekey:e": {"ID": "nSharee", "UserID": 7, "HostName": "sharee", "ShareeNode": true,
                    "DNSName": "sharee.tail1.ts.net.", "TailscaleIPs": ["100.64.0.6"]},
                "nodekey:f": {"ID": "../bad id", "UserID": 7, "DNSName": "bad.tail1.ts.net."},
            },
        });
        parse_tailnet(&json, Path::new("tailscale")).unwrap()
    }

    fn whois_json() -> Value {
        json!({
            "Node": {
                "ID": 1, "StableID": "nMine", "Name": "macbook.tail1.ts.net.", "User": 7,
                "Addresses": ["100.64.0.2/32", "fd7a:115c:a1e0::2/128"],
                "AllowedIPs": ["100.64.0.2/32", "192.168.1.0/24"],
            },
            "UserProfile": {"ID": 7, "LoginName": "me@example.com"},
            "CapMap": null,
        })
    }

    #[test]
    fn finds_only_the_owners_machines() {
        let net = my_tailnet();
        assert_eq!(net.peers.len(), 5, "a malformed ID isn't a node");
        let mine: Vec<&str> = net
            .peers
            .iter()
            .filter(|p| net.is_mine(p))
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(mine, ["nMine"]);
        let stopped = json!({"BackendState": "Stopped", "Self": {"ID": "nSelf"}});
        assert!(parse_tailnet(&stopped, Path::new("t")).is_err());
        assert!(parse_tailnet(&json!({}), Path::new("t")).is_err());
    }

    #[test]
    fn admits_the_owners_machine_and_no_other() {
        let net = my_tailnet();
        let from = ip("100.64.0.2");
        let refused = |change: &dyn Fn(&mut Value)| {
            let mut j = whois_json();
            change(&mut j);
            parse_whois(&j)
                .and_then(|w| net.admits(&w, from))
                .unwrap_err()
        };
        let who = parse_whois(&whois_json()).unwrap();
        assert_eq!(net.admits(&who, from), Ok(()));
        assert_eq!(net.admits(&who, ip("::ffff:100.64.0.2")), Ok(()));
        assert_eq!(net.admits(&who, ip("fd7a:115c:a1e0::2")), Ok(()));
        // An answer about another address, or a route rather than the node.
        assert!(net.admits(&who, ip("100.64.0.9")).is_err());
        assert!(net.admits(&who, ip("192.168.1.5")).is_err());

        let other_user = |j: &mut Value| {
            j["Node"]["User"] = json!(8);
            j["UserProfile"]["ID"] = json!(8);
        };
        assert!(refused(&other_user).contains("someone else"));
        // A tagged node, even if it carried the owner's user ID.
        assert!(refused(&|j| j["Node"]["Tags"] = json!(["tag:ci"])).contains("tagged"));
        assert!(
            refused(&|j| j["UserProfile"]["LoginName"] = json!("tagged-devices"))
                .contains("tagged")
        );
        assert!(refused(&|j| j["Node"]["Sharer"] = json!(9)).contains("another tailnet"));
        assert!(
            refused(&|j| j["Node"]["Name"] = json!("macbook.tail2.ts.net."))
                .contains("another tailnet")
        );
        assert!(refused(&|j| j["Node"]["Expired"] = json!(true)).contains("expired"));
        assert!(
            refused(&|j| j["Node"]["KeyExpiry"] = json!("2020-01-01T00:00:00Z"))
                .contains("expired")
        );
        for missing in ["StableID", "User", "Name", "Addresses"] {
            refused(&|j| j["Node"][missing] = Value::Null);
        }
        refused(&|j| j["UserProfile"] = Value::Null);
        refused(&|j| j["UserProfile"]["ID"] = json!(8));
        refused(&|j| j["Node"]["StableID"] = json!("x -w evil"));
        refused(&|j| *j = json!({}));

        // This machine itself, through its own tailnet address.
        let mut me = whois_json();
        me["Node"]["StableID"] = json!("nSelfCNTRL");
        me["Node"]["Addresses"] = json!(["100.64.0.1/32"]);
        let me = parse_whois(&me).unwrap();
        assert!(
            net.admits(&me, ip("100.64.0.1"))
                .unwrap_err()
                .contains("this machine")
        );
    }

    #[test]
    fn expired_keys() {
        let now = crate::devices::now();
        assert_eq!(unix_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_time("2000-02-29T12:34:56.789Z"), Some(951_827_696));
        assert_eq!(
            unix_time("2026-12-08T01:30:00+02:00"),
            unix_time("2026-12-07T23:30:00Z")
        );
        assert_eq!(
            unix_time("2026-12-07T18:30:00-05:00"),
            unix_time("2026-12-07T23:30:00Z")
        );
        assert!(unix_time("2126-01-01T00:00:00Z").unwrap() > now);
        for not in [
            "",
            "soon",
            "2026-12-08",
            "2026-12-08T01:30:00",
            "2026-12-08T01:30:00+2",
            "é",
        ] {
            assert_eq!(unix_time(not), None, "{not}");
        }
        for (node, expired) in [
            (json!({}), false),
            (json!({"Expired": false, "KeyExpiry": null}), false),
            (json!({"KeyExpiry": "0001-01-01T00:00:00Z"}), false),
            (json!({"KeyExpiry": "2126-01-01T00:00:00Z"}), false),
            (json!({"KeyExpiry": "2020-01-01T00:00:00Z"}), true),
            (json!({"KeyExpiry": "soon"}), true),
            (json!({"Expired": true}), true),
            (
                json!({"Expired": true, "KeyExpiry": "2126-01-01T00:00:00Z"}),
                true,
            ),
        ] {
            assert_eq!(is_expired(&node), expired, "{node}");
        }

        // `status` saying so is enough, about either machine.
        let who = parse_whois(&whois_json()).unwrap();
        let mut net = my_tailnet();
        net.peers
            .iter_mut()
            .find(|n| n.id == "nMine")
            .unwrap()
            .expired = true;
        let e = net.admits(&who, ip("100.64.0.2")).unwrap_err();
        assert!(
            e.contains("that machine's Tailscale key has expired"),
            "{e}"
        );
        let mut net = my_tailnet();
        net.me.expired = true;
        let e = net.admits(&who, ip("100.64.0.2")).unwrap_err();
        assert!(
            e.contains("this machine's Tailscale key has expired"),
            "{e}"
        );
    }

    /// Every tagged machine has the same user, so a tagged host would
    /// otherwise let all of them in.
    #[test]
    fn a_tagged_host_admits_nobody() {
        let mut net = my_tailnet();
        net.me.tagged = true;
        let who = parse_whois(&whois_json()).unwrap();
        assert!(
            net.admits(&who, ip("100.64.0.2"))
                .unwrap_err()
                .contains("tagged")
        );
        assert!(!net.peers.iter().any(|p| net.is_mine(p)));
        let mut net = my_tailnet();
        net.me.user = 0;
        assert!(net.admits(&who, ip("100.64.0.2")).is_err());
    }
}
