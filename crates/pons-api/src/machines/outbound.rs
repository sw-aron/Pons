//! The only way out to the owner's other machines. Everything that goes to
//! one is written here, after the same check ([`check`]); there's no
//! connection to be had otherwise, and none is used twice.
//!
//! An address proves nothing: it may have become another machine's since
//! ponsd looked, or the machine someone else's. So before a token or a
//! request leaves, Tailscale must say that the address is that machine's now,
//! and it must be one this machine deals with (`super::trust`, the rules for
//! letting machines in). Not being able to find out stops it too. What
//! decides is what Tailscale says when asked after connecting, for each
//! connection anew ([`send`]): an answer from before may be about a machine
//! that had the address then.
//!
//! Plain HTTP is fine on a tailnet because WireGuard encrypts it, so the
//! connection must really go over Tailscale. It's made from the address
//! Tailscale says this machine has: with Tailscale off that address doesn't
//! exist and connecting fails, where an ordinary client would reach whoever
//! has the other address on the local network. For the same reason there are
//! no proxies and no redirects.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use pons_core::peers::{PeerToken, test_tailnet};
use pons_core::tailscale::{Tailnet, Whois, is_tailscale_ip};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncWriteExt, BufReader};
use tokio::net::{TcpSocket, TcpStream};

use super::http::{HttpError, PEER_HEADER, failed};
use super::trust::{self, Refusal};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a machine may be silent before it's asked whether it's still
/// there, how often, and how many times: one that goes to sleep or off the
/// network mid-request is noticed in under a minute, where a request may take
/// an hour.
const ALIVE_AFTER: Duration = Duration::from_secs(20);
const ALIVE_EVERY: Duration = Duration::from_secs(10);
const ALIVE_TRIES: u32 = 3;

/// A machine, and where its ponsd was last seen.
#[derive(Clone, Debug)]
pub(super) struct Destination {
    /// Tailscale's stable node ID. This is who's meant; the address is only
    /// used while it's theirs.
    pub node: String,
    pub ip: IpAddr,
    pub port: u16,
}

pub(super) struct Request<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub token: Option<&'a PeerToken>,
    pub body: Option<&'a Value>,
}

/// What comes back. It can't be written to: the next request gets a
/// connection, and a check, of its own.
#[derive(Debug)]
pub(super) struct Reply(BufReader<TcpStream>);

impl Reply {
    pub fn reader(&mut self) -> &mut (impl AsyncBufRead + Unpin + use<>) {
        &mut self.0
    }
}

fn refused(r: Refusal) -> HttpError {
    if let Some(detail) = r.detail {
        eprintln!("pons: machines: {detail}");
    }
    HttpError::Refused(r.why)
}

fn meant(
    to: &Destination,
    admitted: Result<(Tailnet, Whois), Refusal>,
) -> Result<Tailnet, HttpError> {
    let (net, who) = admitted.map_err(refused)?;
    if who.id != to.node {
        return Err(HttpError::Refused(
            "its address belongs to another machine now".into(),
        ));
    }
    Ok(net)
}

/// Whether the machine is one to deal with, as of a few seconds ago. That's
/// enough to connect or to listen to it, not to send it anything.
pub(super) async fn check(to: &Destination) -> Result<Tailnet, HttpError> {
    meant(to, trust::admitted(to.ip).await)
}

/// The same, going only by what Tailscale was asked since `t`.
async fn check_since(to: &Destination, t: Instant, cli: PathBuf) -> Result<Tailnet, HttpError> {
    meant(to, trust::admitted_since(to.ip, t, cli).await)
}

/// The same, as of now: before anything goes to a machine that just acted as
/// if it were another.
pub(super) async fn check_now(to: &Destination) -> Result<(), HttpError> {
    let t = Instant::now();
    let cli = check(to).await?.cli;
    check_since(to, t, cli).await.map(drop)
}

/// Ends when the machine may not be sent anything any more.
pub(super) async fn until_refused(to: &Destination) -> HttpError {
    loop {
        tokio::time::sleep(trust::fresh()).await;
        if let Err(e) = check(to).await {
            return e;
        }
    }
}

/// Send a request, if the machine is who it's meant for.
pub(super) async fn send(to: &Destination, request: Request<'_>) -> Result<Reply, HttpError> {
    // So that a machine that isn't the one meant isn't even knocked at.
    let before = check(to).await?;
    let from = own_address(to, &before.me.ips)?;
    let stream = connect(to, from).await?;
    let connected = Instant::now();
    // This is what counts. Who's at the other end was settled by connecting,
    // so Tailscale must have been asked after it.
    let now = check_since(to, connected, before.cli).await?;
    if !now.me.ips.contains(&from) {
        return Err(HttpError::Refused(
            "this computer's Tailscale address changed".into(),
        ));
    }
    write(stream, from, to, request).await
}

/// Ask whether there's a ponsd. Says nothing but that Pons is asking, so it
/// also goes to machines that are kept out, to list them.
pub(super) async fn probe(to: &Destination) -> Result<Reply, HttpError> {
    let net = trust::listed(&to.node, to.ip).await.map_err(refused)?;
    let from = own_address(to, &net.me.ips)?;
    let stream = connect(to, from).await?;
    let request = Request {
        method: "GET",
        path: "/v1/health",
        token: None,
        body: None,
    };
    write(stream, from, to, request).await
}

fn tailscale_is_off() -> HttpError {
    HttpError::Refused("Tailscale isn't running".into())
}

fn own_address(to: &Destination, own: &[IpAddr]) -> Result<IpAddr, HttpError> {
    own.iter()
        .find(|ip| ip.is_ipv4() == to.ip.is_ipv4())
        .copied()
        .ok_or_else(tailscale_is_off)
}

async fn connect(to: &Destination, from: IpAddr) -> Result<TcpStream, HttpError> {
    let unreachable = |e: std::io::Error| HttpError::Unreachable(e.to_string());
    let connecting = async {
        if let Some(addr) = test_tailnet::route(to.ip) {
            return TcpStream::connect(addr).await.map_err(unreachable);
        }
        if !is_tailscale_ip(to.ip) || !is_tailscale_ip(from) {
            return Err(HttpError::Refused("not a Tailscale address".into()));
        }
        let socket = if to.ip.is_ipv4() {
            TcpSocket::new_v4()
        } else {
            TcpSocket::new_v6()
        }
        .map_err(unreachable)?;
        socket
            .bind(SocketAddr::new(from, 0))
            .map_err(|_| tailscale_is_off())?;
        socket
            .connect(SocketAddr::new(to.ip, to.port))
            .await
            .map_err(unreachable)
    };
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, connecting)
        .await
        .map_err(|_| HttpError::Unreachable("it didn't answer".into()))??;
    keep_alive(&stream);
    Ok(stream)
}

/// Notice when the other machine is gone. It may say nothing for long.
fn keep_alive(stream: &TcpStream) {
    let alive = socket2::TcpKeepalive::new()
        .with_time(ALIVE_AFTER)
        .with_interval(ALIVE_EVERY)
        .with_retries(ALIVE_TRIES);
    // Without it, only slower to notice.
    let _ = socket2::SockRef::from(stream).set_tcp_keepalive(&alive);
}

async fn write(
    mut stream: TcpStream,
    from: IpAddr,
    to: &Destination,
    request: Request<'_>,
) -> Result<Reply, HttpError> {
    let Request {
        method,
        path,
        token,
        body,
    } = request;
    let host = SocketAddr::new(to.ip, to.port);
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{PEER_HEADER}: 1\r\n"
    );
    if test_tailnet::active() {
        head.push_str(&format!("{}: {from}\r\n", test_tailnet::FROM_HEADER));
    }
    if let Some(token) = token {
        head.push_str(&format!("Authorization: Bearer {}\r\n", token.0));
    }
    let body = body.map(Value::to_string).unwrap_or_default();
    head.push_str(&format!(
        "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    ));
    stream.write_all(head.as_bytes()).await.map_err(failed)?;
    // ponsd may refuse without reading the body; its answer is still there.
    let _ = stream.write_all(body.as_bytes()).await;
    Ok(Reply(BufReader::new(stream)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_machine_that_goes_away_is_noticed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stream = TcpStream::connect(addr).await.unwrap();
        keep_alive(&stream);
        let socket = socket2::SockRef::from(&stream);
        assert!(socket.keepalive().unwrap());
        #[cfg(unix)]
        {
            assert_eq!(socket.tcp_keepalive_time().unwrap(), ALIVE_AFTER);
            assert_eq!(socket.tcp_keepalive_interval().unwrap(), ALIVE_EVERY);
            assert_eq!(socket.tcp_keepalive_retries().unwrap(), ALIVE_TRIES);
        }
    }

    #[tokio::test]
    async fn never_connects_outside_the_tailnet() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let to = |ip: &str| Destination {
            node: "nMini".into(),
            ip: ip.parse().unwrap(),
            port,
        };
        let error =
            async |ip: &str, from: &str| connect(&to(ip), from.parse().unwrap()).await.unwrap_err();
        let not = HttpError::Refused("not a Tailscale address".into());
        for ip in ["127.0.0.1", "192.168.1.5"] {
            assert_eq!(error(ip, "100.64.0.1").await, not);
        }
        assert_eq!(error("100.64.0.2", "127.0.0.1").await, not);
        // An address this machine doesn't have, as when Tailscale is off.
        assert_eq!(error("100.64.0.2", "100.64.0.1").await, tailscale_is_off());
        let v6 = own_address(&to("100.64.0.2"), &["fd7a:115c:a1e0::1".parse().unwrap()]);
        assert_eq!(v6, Err(tailscale_is_off()));
    }

    /// A caller that made its own connection, or read a token to send some
    /// other way, would skip the check.
    #[test]
    fn nothing_else_sends_to_machines() {
        fn scan(dir: &std::path::Path, found: &mut Vec<(String, String)>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if path.is_dir() {
                    if !["tests", "target", "node_modules"].contains(&name.as_str()) {
                        scan(&path, found);
                    }
                } else if name.ends_with(".rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let path = path.to_string_lossy().replace('\\', "/");
                    found.push((path, text));
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        for dir in ["crates", "apps"] {
            scan(&root.join(dir), &mut files);
        }
        assert!(files.len() > 50, "{}", files.len());
        let with = |text: &str| -> Vec<&str> {
            files
                .iter()
                .filter(|(_, t)| t.contains(text))
                .map(|(p, _)| p.rsplit_once("/src/").map_or(p.as_str(), |(_, f)| f))
                .collect()
        };
        // Written in two pieces, so this file isn't found by its own test.
        assert_eq!(with(concat!("peers::", "token(")), ["machines.rs"]);
        for connecting in [
            concat!("TcpStream::", "connect("),
            concat!("TcpSocket::", "new"),
        ] {
            for file in with(connecting) {
                assert!(
                    !file.starts_with("machines") && file != "peers.rs"
                        || file == "machines/outbound.rs",
                    "{file}"
                );
            }
        }
    }
}
