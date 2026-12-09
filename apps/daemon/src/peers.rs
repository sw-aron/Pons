//! Your machines (L117), ponsd's side: which of the owner's other machines
//! get in, and looking for them.
//!
//! - `POST /v1/peers/enroll`: a machine asks for a token. There's nothing to
//!   present: Tailscale says whose machine is at the other end of the
//!   connection, so everything rests on that being a real tailnet connection
//!   ([`source`]) and on what `tailscale whois` says about it
//!   (`pons_api::machines::trust`, also the rules for sending to a machine).
//! - `GET /v1/peers/exclusions`: which machines are shared, for the owner's
//!   other machines, and where General lives.
//! - A token is checked the same way whenever it's used ([`check`]), and
//!   works only from the machine it was made for.

use std::net::IpAddr;
use std::time::Duration;

use hyper::header::{HOST, HeaderMap};
use pons_api::machines::trust::{self, Refusal};
use pons_core::peers::test_tailnet;
use pons_core::remote::TokenRecord;
use pons_core::tailscale::{self, Tailnet, Whois};
use serde_json::{Value, json};

use crate::log;
use crate::remote::Conn;

pub fn poll_interval() -> Duration {
    std::env::var("PONS_MACHINES_POLL_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_secs(30))
}

/// Keep looking for the owner's machines.
pub async fn find() {
    let mut poller = pons_api::machines::Poller::default();
    let mut last_error = String::new();
    let mut tick = tokio::time::interval(poll_interval());
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match poller.look().await {
            Ok(changed) => {
                last_error.clear();
                if changed {
                    crate::events::emit(json!({ "type": "machines" }));
                }
            }
            Err(e) if e != last_error => {
                log(&format!("machines: {e}"));
                last_error = e;
            }
            Err(_) => {}
        }
    }
}

/// The tailnet address a request really comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Source(IpAddr);

/// Headers that say a proxy passed the request on, so the other end of the
/// connection isn't who sent it: Cloudflare, `tailscale serve` and Funnel,
/// and any other that says so.
fn is_proxy_header(name: &str) -> bool {
    ["cf-", "x-forwarded-", "tailscale-"]
        .iter()
        .any(|p| name.starts_with(p))
        || ["forwarded", "via", "x-real-ip"].contains(&name)
}

/// Headers only a browser sends. A web page open on one of the owner's
/// machines can make requests from its address, so a browser never counts as
/// the machine.
fn is_browser_header(name: &str) -> bool {
    name.starts_with("sec-") || ["origin", "referer", "cookie"].contains(&name)
}

/// Where a request comes from, if it's straight from another machine on the
/// tailnet. `Err` says why it isn't.
pub fn source(conn: Conn, headers: &HeaderMap) -> Result<Source, String> {
    let claimed = test_tailnet::claimed_from(
        conn.peer,
        headers
            .get(test_tailnet::FROM_HEADER)
            .and_then(|v| v.to_str().ok()),
    );
    let peer = match claimed {
        Some(ip) => ip,
        None => {
            let local = conn.local.ok_or("unknown connection")?;
            if !tailscale::is_tailscale_ip(conn.peer) || !tailscale::is_tailscale_ip(local) {
                return Err("your machines connect only over Tailscale".into());
            }
            conn.peer
        }
    };
    if headers.keys().any(|k| is_proxy_header(k.as_str())) {
        return Err("your machines connect directly, not through a proxy".into());
    }
    if headers.keys().any(|k| is_browser_header(k.as_str()))
        || !headers.contains_key(pons_api::machines::http::PEER_HEADER)
    {
        return Err("only Pons on one of your machines may do this".into());
    }
    // A page whose own name was pointed at this machine's address (DNS
    // rebinding) gives that name. Machines use each other's addresses.
    let host = headers
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !names_a_tailnet_address(host) {
        return Err("your machines use each other's Tailscale addresses".into());
    }
    Ok(Source(peer))
}

/// Whether a `Host` header is a tailnet address (`100.64.0.1:7878`,
/// `[fd7a:…]:7878`), not a name.
fn names_a_tailnet_address(host: &str) -> bool {
    let ip = host
        .parse::<std::net::SocketAddr>()
        .map(|a| a.ip())
        .or_else(|_| host.trim_matches(['[', ']']).parse::<IpAddr>());
    ip.is_ok_and(tailscale::is_tailscale_ip)
}

/// What to tell a machine that's refused.
fn refused(r: Refusal) -> String {
    if let Some(detail) = r.detail {
        log(&format!("machines: {detail}"));
    }
    r.why
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
}

/// A machine that's the owner's and may come in.
async fn admitted(from: Source) -> Result<(Tailnet, Whois), String> {
    trust::admitted(from.0).await.map_err(refused)
}

/// Let one of the owner's machines in: its token. `Err` says why not.
pub async fn enroll(conn: Conn, headers: &HeaderMap) -> Result<Value, String> {
    let from = source(conn, headers)?;
    let (net, who) = admitted(from).await?;
    let node = who.id.clone();
    let known = blocking(move || {
        let tokens = pons_core::remote::list_tokens().map_err(|e| e.to_string())?;
        Ok(tokens
            .iter()
            .any(|t| t.is_peer() && t.node.as_deref() == Some(node.as_str())))
    })
    .await?;
    if !known {
        // It may be labelled on a machine that hasn't said so yet.
        pons_api::machines::ask_around(&net, &who.id).await?;
    }
    // Asking around took time.
    let (net, still) = admitted(from).await?;
    if still.id != who.id {
        return Err("that address belongs to another machine now".into());
    }
    let created = blocking(move || {
        let created = pons_core::remote::create_peer_token(&who.id, who.short_name())
            .map_err(|e| e.to_string())?;
        Ok((created, net.me.id))
    })
    .await?;
    let (created, me) = created;
    log(&format!("machines: let {} in", created.record.name));
    Ok(json!({
        "token": created.token,
        "name": created.record.name,
        "node": me,
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// Tell one of the owner's machines which ones are shared, and where this
/// one thinks General lives.
pub async fn exclusions(conn: Conn, headers: &HeaderMap) -> Result<Value, String> {
    let from = source(conn, headers)?;
    let (net, _) = admitted(from).await?;
    let claims = pons_core::peers::claims_to_send(&net.me.id).map_err(|e| e.to_string())?;
    let mut said = json!({ "node": net.me.id, "claims": claims });
    match blocking(pons_api::machines::general::say).await {
        Ok(general) => said["general"] = json!(general),
        // The same as not having said: nobody settles anything without it.
        Err(e) => log(&format!("machines: {e}")),
    }
    Ok(said)
}

/// Why a machine's token isn't accepted.
#[derive(Debug, PartialEq, Eq)]
pub enum No {
    /// It's another machine's.
    NotThatMachine,
    Refused(String),
}

/// Whether a machine's token may be used from where it's being used.
pub async fn check(token: &TokenRecord, from: Result<Source, String>) -> Result<(), No> {
    let Some(node) = token.node.clone() else {
        return Err(No::NotThatMachine);
    };
    let from = from.map_err(No::Refused)?;
    let (_, who) = admitted(from).await.map_err(No::Refused)?;
    if who.id == node {
        Ok(())
    } else {
        Err(No::NotThatMachine)
    }
}

/// Whether a machine that's connected may stay.
pub async fn still_in(token: &TokenRecord, from: &Result<Source, String>) -> bool {
    let there = pons_core::remote::list_tokens().is_ok_and(|tokens| {
        tokens
            .iter()
            .any(|t| t.id == token.id && t.hash == token.hash)
    });
    there && check(token, from.clone()).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(list: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(HOST, "100.64.0.1:7878".parse().unwrap());
        h.insert("x-pons-peer", "1".parse().unwrap());
        for (k, v) in list {
            h.insert(*k, v.parse().unwrap());
        }
        h
    }

    fn conn(peer: &str, local: &str) -> Conn {
        Conn {
            peer: peer.parse().unwrap(),
            local: Some(local.parse().unwrap()),
        }
    }

    #[test]
    fn only_direct_tailnet_connections_count() {
        let ok = conn("100.64.0.2", "100.64.0.1");
        assert_eq!(
            source(ok, &headers(&[])),
            Ok(Source("100.64.0.2".parse().unwrap()))
        );
        // Loopback (programs here, cloudflared, `tailscale serve`), the local
        // network, and a tailnet-looking address on another interface.
        for (peer, local) in [
            ("127.0.0.1", "127.0.0.1"),
            ("::1", "::1"),
            ("127.0.0.1", "100.64.0.1"),
            ("192.168.1.5", "192.168.1.2"),
            ("100.64.0.2", "192.168.1.2"),
        ] {
            assert!(source(conn(peer, local), &headers(&[])).is_err(), "{peer}");
        }
        let unknown = Conn { local: None, ..ok };
        assert!(source(unknown, &headers(&[])).is_err());
    }

    #[test]
    fn proxies_and_browsers_dont_count() {
        let ok = conn("100.64.0.2", "100.64.0.1");
        for (name, value) in [
            ("cf-connecting-ip", "1.2.3.4"),
            ("cf-ray", "x"),
            ("x-forwarded-for", "1.2.3.4"),
            ("x-forwarded-proto", "https"),
            ("forwarded", "for=1.2.3.4"),
            ("x-real-ip", "1.2.3.4"),
            ("via", "1.1 x"),
            ("tailscale-user-login", "me@example.com"),
            ("tailscale-funnel-request", "?1"),
            ("origin", "https://evil.example"),
            ("sec-fetch-site", "cross-site"),
            ("referer", "https://evil.example/"),
        ] {
            assert!(source(ok, &headers(&[(name, value)])).is_err(), "{name}");
        }
        let mut plain = headers(&[]);
        plain.remove("x-pons-peer");
        assert!(source(ok, &plain).is_err());
    }

    /// A page whose name resolves to this machine's address still gives its
    /// own name.
    #[test]
    fn a_rebound_name_doesnt_count() {
        let ok = conn("100.64.0.2", "100.64.0.1");
        for host in ["evil.example:7878", "evil.example", "", "127.0.0.1:7878"] {
            assert!(source(ok, &headers(&[("host", host)])).is_err(), "{host}");
        }
        for host in [
            "100.64.0.1",
            "[fd7a:115c:a1e0::1]:7878",
            "[fd7a:115c:a1e0::1]",
        ] {
            assert!(source(ok, &headers(&[("host", host)])).is_ok(), "{host}");
        }
    }

    #[tokio::test]
    async fn a_token_without_a_machine_is_no_good() {
        let token = TokenRecord {
            id: "1".into(),
            name: "x".into(),
            scope: pons_core::remote::Scope::Admin,
            hash: String::new(),
            created_at: 0,
            purpose: Some(pons_core::remote::PURPOSE_PEER.into()),
            node: None,
        };
        let from = Ok(Source("100.64.0.2".parse().unwrap()));
        assert_eq!(check(&token, from).await, Err(No::NotThatMachine));
    }
}
