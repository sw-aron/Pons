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

/// How long `tailscale status --json` may take.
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
            out.push(dir.join("tailscale"));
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
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| p.is_file() && seen.insert(p.clone()));
    out
}

/// Run `<cli> status --json`, giving up after a few seconds.
fn run_status(cli: &Path) -> Result<Value, String> {
    let mut child = Command::new(cli)
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("running {}: {e}", cli.display()))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > CLI_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{} status --json timed out", cli.display()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    // A stopped tailscaled still prints JSON (BackendState "Stopped") with a
    // non-zero exit, so parse whatever came out.
    serde_json::from_slice(&out.stdout).map_err(|e| format!("{} status --json: {e}", cli.display()))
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
    from_interfaces(&interface_addrs())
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

/// Every address on a local interface that is up.
pub fn interface_addrs() -> Vec<IpAddr> {
    let mut out = Vec::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `head` with a list we free below; each entry
    // and its address are valid until then.
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            cur = ifa.ifa_next;
            if ifa.ifa_addr.is_null() || (ifa.ifa_flags & libc::IFF_UP as libc::c_uint) == 0 {
                continue;
            }
            match i32::from((*ifa.ifa_addr).sa_family) {
                libc::AF_INET => {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    out.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                        sin.sin_addr.s_addr,
                    ))));
                }
                libc::AF_INET6 => {
                    let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    out.push(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)));
                }
                _ => {}
            }
        }
        libc::freeifaddrs(head);
    }
    out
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
            "100.83.123.19",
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
            "TailscaleIPs": ["100.83.123.19", "fd7a:115c:a1e0::7a01:7b13"],
            "Self": {
                "ID": "n123",
                "HostName": "Arons-MacBook-Pro",
                "DNSName": "arons-macbook-pro.tail1a2b3.ts.net.",
                "OS": "macOS",
                "TailscaleIPs": ["100.83.123.19", "fd7a:115c:a1e0::7a01:7b13"],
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
        assert_eq!(info.ipv4, Some("100.83.123.19".parse().unwrap()));
        assert_eq!(
            info.ipv6,
            Some("fd7a:115c:a1e0::7a01:7b13".parse().unwrap())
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
            Some("http://100.83.123.19:7878")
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
        assert_eq!(m.ipv4, Some("100.83.123.19".parse().unwrap()));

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
        assert!(interface_addrs().iter().any(|a| a.is_loopback()));
    }
}
