//! Which of the owner's machines get into another (L117), with the real
//! `ponsd` and a made-up tailnet. Nothing here touches the real one: the
//! Tailscale CLI is a fake and every connection is loopback.

// The made-up tailnet isn't in release builds, and the fake CLI is a script.
#![cfg(all(unix, debug_assertions))]

#[path = "support/tailnet.rs"]
mod tailnet;

use std::path::Path;
use std::time::Duration;

use pons_api::{Client, Request};
use serde_json::{Value, json};
use tailnet::{Machine, node, routes, wait_for, whois};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const NEVER: u64 = 3_600_000;

fn mini() -> Value {
    node("nMini", "mini", "100.64.0.1")
}

fn macbook() -> Value {
    node("nBook", "macbook", "100.64.0.2")
}

fn laptop() -> Value {
    node("nLaptop", "laptop", "100.64.0.9")
}

/// A host that's up, with these machines on its tailnet.
async fn host(tmp: &Path, peers: &[Value]) -> Machine {
    let mut m = Machine::new(tmp, "mini", &mini(), peers);
    let routes = routes(&[("100.64.0.1", m.port)]);
    m.start(&routes, NEVER).await;
    m
}

#[tokio::test]
async fn the_owners_machine_gets_in_and_is_an_owners_device() {
    let tmp = tempfile::tempdir().unwrap();
    let other = node("nOther", "othermac", "100.64.0.3");
    let m = host(tmp.path(), &[macbook(), other]).await;
    let (status, reply) = m.enroll(Some("100.64.0.2"), &[]).await;
    assert_eq!(status, 200, "{reply}");
    let token = reply["token"].as_str().unwrap().to_owned();

    let as_book = async |method: &str, path: &str, body: Value| {
        m.request(Some("100.64.0.2"), method, path, Some(&token), &[], &body)
            .await
    };
    let (status, who) = as_book("GET", "/v1/whoami", json!({})).await;
    assert_eq!(status, 200, "{who}");
    assert_eq!(who["name"], "macbook");
    assert_eq!(who["scope"], "admin");
    assert_eq!(who["effective"], "owner");
    let (status, reply) = as_book("POST", "/v1/op/repos", json!({})).await;
    assert_eq!((status, &reply["result"]), (200, &json!([])));
    let ping = json!({"id": 1, "repo": "/", "method": "ping"});
    let (status, reply) = as_book("POST", "/v1/rpc", ping).await;
    assert_eq!((status, &reply["result"]["name"]), (200, &json!("ponsd")));
    // What's the host's stays the host's.
    let init = json!({"id": 1, "repo": "/tmp", "method": "init", "params": {"lanes_dir": null}});
    for (method, path, body) in [
        ("POST", "/v1/rpc", init),
        ("GET", "/v1/device/info", json!({})),
        ("POST", "/v1/device/run", json!({})),
        (
            "GET",
            "/v1/git/x/info/refs?service=git-upload-pack",
            json!({}),
        ),
    ] {
        let (status, reply) = as_book(method, path, body).await;
        assert_eq!(status, 403, "{path}: {reply}");
    }
    // permissions.toml applies, by the machine's name.
    std::fs::write(
        m.home().join("permissions.toml"),
        "[users]\nmacbook = \"viewer\"\n",
    )
    .unwrap();
    let (_, who) = as_book("GET", "/v1/whoami", json!({})).await;
    assert_eq!(who["effective"], "viewer");
    let set = json!({"kind": "landed", "enabled": false});
    assert_eq!(as_book("POST", "/v1/op/notify_set", set).await.0, 403);

    // The token is nowhere but with the machine it's for.
    let stored = std::fs::read_to_string(m.home().join("remote-tokens.toml")).unwrap();
    assert!(stored.contains("nBook") && stored.contains("peer"));
    assert!(!stored.contains(&token));
    assert!(!m.log.lock().unwrap().contains(&token));
    let (_, listed) = as_book("POST", "/v1/op/paired_devices", json!({})).await;
    assert!(!listed.to_string().contains(&token), "{listed}");
    assert_eq!(listed["result"]["devices"][0]["kind"], "machine");

    // A copy is no good anywhere else: on another of the owner's machines,
    // on this one, or through a proxy.
    assert_eq!(m.repos(Some("100.64.0.3"), &token).await.0, 401);
    assert_eq!(m.repos(None, &token).await.0, 403);
    let cf = [("Cf-Connecting-IP", "100.64.0.2")];
    let (status, _) = m
        .request(
            Some("100.64.0.2"),
            "POST",
            "/v1/op/repos",
            Some(&token),
            &cf,
            &json!({}),
        )
        .await;
    assert_eq!(status, 403);

    // Asking again gives a new one in place of the old.
    let (_, reply) = m.enroll(Some("100.64.0.2"), &[]).await;
    assert_ne!(reply["token"], json!(token));
    assert_eq!(m.repos(Some("100.64.0.2"), &token).await.0, 401);
}

#[tokio::test]
async fn nobody_else_gets_in() {
    let tmp = tempfile::tempdir().unwrap();
    let mut theirs = node("nTheirs", "theirs", "100.64.0.3");
    theirs["UserID"] = json!(8);
    let tagged = node("nTagged", "ci", "100.64.0.4");
    let shared_in = node("nAway", "away", "100.64.0.5");
    let m = host(
        tmp.path(),
        &[macbook(), theirs, tagged.clone(), shared_in.clone()],
    )
    .await;
    let mut w = whois(&tagged);
    w["Node"]["Tags"] = json!(["tag:ci"]);
    m.tailscale.whois("100.64.0.4", &w);
    let mut w = whois(&shared_in);
    w["Node"]["Name"] = json!("away.tail2.ts.net.");
    w["Node"]["Sharer"] = json!(12);
    m.tailscale.whois("100.64.0.5", &w);

    assert!(m.refused("100.64.0.3").await.contains("someone else"));
    assert!(m.refused("100.64.0.4").await.contains("tagged"));
    assert!(m.refused("100.64.0.5").await.contains("another tailnet"));
    // Tailscale doesn't know the address.
    m.refused("100.64.0.6").await;
    // This machine, through its own tailnet address: what a program here
    // (an agent) would try.
    assert!(m.refused("100.64.0.1").await.contains("this machine"));
    // Loopback, which is also what `tailscale serve` and a tunnel look like.
    assert_eq!(m.enroll(None, &[]).await.0, 403);
    // From the owner's own machine, but not by its Pons.
    for header in [
        ("X-Forwarded-For", "1.2.3.4"),
        ("Tailscale-User-Login", "me@example.com"),
        ("Origin", "https://evil.example"),
    ] {
        let (status, reply) = m.enroll(Some("100.64.0.2"), &[header]).await;
        assert_eq!(status, 403, "{header:?}: {reply}");
    }
    assert!(!m.home().join("remote-tokens.toml").exists());
    // Trying over and over is cut off.
    assert_eq!(m.enroll(Some("100.64.0.3"), &[]).await.0, 403);
    assert_eq!(m.enroll(Some("100.64.0.3"), &[]).await.0, 429);
}

/// Whoever gets hold of a machine's token, wherever they use it.
#[tokio::test]
async fn a_copied_token_opens_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let mut theirs = node("nTheirs", "theirs", "100.64.0.3");
    theirs["UserID"] = json!(8);
    let tagged = node("nTagged", "ci", "100.64.0.4");
    let away = node("nAway", "away", "100.64.0.5");
    let other = node("nOther", "othermac", "100.64.0.6");
    let peers = [
        macbook(),
        theirs,
        tagged.clone(),
        away.clone(),
        other,
        laptop(),
    ];
    let m = host(tmp.path(), &peers).await;
    let mut w = whois(&tagged);
    w["Node"]["Tags"] = json!(["tag:ci"]);
    m.tailscale.whois("100.64.0.4", &w);
    let mut w = whois(&away);
    w["Node"]["Sharer"] = json!(12);
    m.tailscale.whois("100.64.0.5", &w);
    m.share("me@laptop.tail1.ts.net");
    let (_, reply) = m.enroll(Some("100.64.0.2"), &[]).await;
    let token = reply["token"].as_str().unwrap().to_owned();

    let ping = json!({"id": 1, "repo": "/", "method": "ping"});
    let doors = [
        ("GET", "/v1/whoami", json!({})),
        ("POST", "/v1/rpc", ping),
        ("POST", "/v1/op/repos", json!({})),
        ("GET", "/v1/events", json!({})),
    ];
    let used =
        async |from, headers: &[(&str, &str)], (method, path, body): &(&str, &str, Value)| {
            m.request(from, method, path, Some(&token), headers, body)
                .await
        };
    for (who, from) in [
        ("another user", Some("100.64.0.3")),
        ("a tagged machine", Some("100.64.0.4")),
        ("one shared in", Some("100.64.0.5")),
        ("a shared one", Some("100.64.0.9")),
        ("nobody Tailscale knows", Some("100.64.0.7")),
        ("this machine", Some("100.64.0.1")),
        ("loopback", None),
    ] {
        for door in &doors {
            let (status, reply) = used(from, &[], door).await;
            assert_eq!(status, 403, "{who}, {}: {reply}", door.1);
            assert!(reply.get("result").is_none(), "{who}: {reply}");
        }
    }
    // Another of the owner's own machines.
    for door in &doors {
        assert_eq!(used(Some("100.64.0.6"), &[], door).await.0, 401);
    }
    // Saying it comes from the right one.
    for header in [
        ("X-Forwarded-For", "100.64.0.2"),
        ("Forwarded", "for=100.64.0.2"),
        ("X-Real-IP", "100.64.0.2"),
        ("Cf-Connecting-IP", "100.64.0.2"),
        ("Tailscale-User-Login", "me@example.com"),
        ("Origin", "http://100.64.0.1:7878"),
        ("Sec-Fetch-Site", "same-origin"),
        ("Cookie", "a=b"),
    ] {
        for from in [None, Some("100.64.0.2")] {
            for door in &doors {
                let (status, reply) = used(from, &[header], door).await;
                assert_eq!(status, 403, "{header:?}, {}: {reply}", door.1);
            }
        }
    }
    // None of which spoiled it for the machine it's for.
    assert_eq!(used(Some("100.64.0.2"), &[], &doors[1]).await.0, 200);
}

#[tokio::test]
async fn a_machine_that_leaves_the_account_is_out() {
    let tmp = tempfile::tempdir().unwrap();
    let m = host(tmp.path(), &[macbook()]).await;
    let (_, reply) = m.enroll(Some("100.64.0.2"), &[]).await;
    let token = reply["token"].as_str().unwrap().to_owned();
    assert_eq!(m.repos(Some("100.64.0.2"), &token).await.0, 200);
    let mut gone = whois(&macbook());
    gone["Node"]["User"] = json!(8);
    gone["UserProfile"]["ID"] = json!(8);
    m.tailscale.whois("100.64.0.2", &gone);
    tokio::time::sleep(Duration::from_millis(5500)).await;
    assert_eq!(m.repos(Some("100.64.0.2"), &token).await.0, 403);
    m.refused("100.64.0.2").await;
    // Tailscale not answering is no way in either.
    std::fs::remove_file(m.tailscale.dir.join("whois-100.64.0.2.json")).unwrap();
    tokio::time::sleep(Duration::from_millis(5500)).await;
    assert_eq!(m.repos(Some("100.64.0.2"), &token).await.0, 403);
}

#[tokio::test]
async fn a_removed_machine_stays_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let m = host(tmp.path(), &[macbook()]).await;
    let (_, reply) = m.enroll(Some("100.64.0.2"), &[]).await;
    let token = reply["token"].as_str().unwrap().to_owned();
    let from = Some("100.64.0.2");
    let (_, who) = m
        .request(from, "GET", "/v1/whoami", Some(&token), &[], &json!({}))
        .await;
    let path = "/v1/op/paired_device_remove";
    let body = json!({ "id": who["id"] });
    let (status, reply) = m
        .request(from, "POST", path, Some(&token), &[], &body)
        .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(m.repos(from, &token).await.0, 401);
    assert!(m.refused("100.64.0.2").await.contains("removed"));
}

#[tokio::test]
async fn a_shared_machine_is_out_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let m = host(tmp.path(), &[macbook(), laptop()]).await;
    // An alias in the owner's ssh config.
    std::fs::write(
        m.dir.join("ssh"),
        "#!/bin/sh\necho 'user me'\necho 'hostname laptop.tail1.ts.net'\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(m.dir.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();

    let (_, reply) = m.enroll(Some("100.64.0.9"), &[]).await;
    let token = reply["token"].as_str().unwrap().to_owned();
    assert_eq!(m.repos(Some("100.64.0.9"), &token).await.0, 200);
    let mut events = tokio::net::TcpStream::connect(m.addr()).await.unwrap();
    events
        .write_all(
            format!("GET /v1/events HTTP/1.1\r\nHost: 100.64.0.1:7878\r\nX-Pons-Peer: 1\r\nX-Pons-Test-From: 100.64.0.9\r\nAuthorization: Bearer {token}\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut start = [0; 64];
    let n = events.read(&mut start).await.unwrap();
    assert!(start[..n].starts_with(b"HTTP/1.1 200"));

    m.share("me@lap");
    let (status, reply) = m.repos(Some("100.64.0.9"), &token).await;
    assert_eq!(status, 403, "{reply}");
    assert!(reply["error"].as_str().unwrap().contains("windows-laptop"));
    m.refused("100.64.0.9").await;
    // What it was following ends too.
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut rest = [0; 1024];
        while events.read(&mut rest).await.is_ok_and(|n| n > 0) {
            let text = String::from_utf8_lossy(&rest);
            if text.contains("\r\n0\r\n\r\n") || text.starts_with("0\r\n\r\n") {
                break;
            }
        }
    })
    .await
    .expect("the events end");
    // Others are fine.
    assert_eq!(m.enroll(Some("100.64.0.2"), &[]).await.0, 200);
    // It can't find out what's shared by asking, either.
    let path = "/v1/peers/exclusions";
    let ask = |from| m.request(Some(from), "GET", path, None, &[], &Value::Null);
    assert_eq!(ask("100.64.0.9").await.0, 403);
    let (status, reply) = ask("100.64.0.2").await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["claims"][0]["nodes"], json!(["nLaptop"]));
}

/// The label is on the mini; the laptop tries the MacBook, which has never
/// heard of it.
#[tokio::test]
async fn a_machine_asks_the_others_before_letting_one_in() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mini_ = Machine::new(tmp.path(), "mini", &mini(), &[macbook(), laptop()]);
    let mut book = Machine::new(tmp.path(), "book", &macbook(), &[mini(), laptop()]);
    let net = routes(&[("100.64.0.1", mini_.port), ("100.64.0.2", book.port)]);
    mini_.share("me@laptop.tail1.ts.net");
    // The MacBook looks around before the mini is up, then not again.
    book.start(&net, NEVER).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    mini_.start(&net, NEVER).await;

    let why = book.refused("100.64.0.9").await;
    assert!(why.contains("shared on mini"), "{why}");
    // It remembers with the mini gone.
    mini_.stop().await;
    book.refused("100.64.0.9").await;
    let saved = std::fs::read_to_string(book.home().join("peers.toml")).unwrap();
    assert!(saved.contains("nLaptop"), "{saved}");
}

/// A readable exclusion file isn't enough when newly heard labels could not
/// be saved. Refuse the enrollment instead of losing the other host's veto.
#[tokio::test]
async fn enrollment_refuses_when_exclusions_cannot_be_saved() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mini_ = Machine::new(tmp.path(), "mini", &mini(), &[macbook(), laptop()]);
    let mut book = Machine::new(tmp.path(), "book", &macbook(), &[mini(), laptop()]);
    let net = routes(&[("100.64.0.1", mini_.port), ("100.64.0.2", book.port)]);
    mini_.share("me@laptop.tail1.ts.net");
    book.start(&net, NEVER).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    mini_.start(&net, NEVER).await;

    // Fail a write without making the existing peers file unreadable. This
    // works without relying on filesystem modes or the test user's rights.
    std::fs::create_dir(book.home().join("peers.lock")).unwrap();
    let (status, reply) = book.enroll(Some("100.64.0.9"), &[]).await;
    assert_eq!(
        status, 403,
        "must not enroll without saving exclusions: {reply}"
    );
    assert!(reply.get("token").is_none());
    std::fs::remove_dir(book.home().join("peers.lock")).unwrap();
    assert!(book.refused("100.64.0.9").await.contains("shared on mini"));
}

async fn listener(m: &Machine) -> Option<Value> {
    let mut client = Client::connect(&m.dir.join("sock")).await.ok()?;
    let ping = client.call(Path::new("/"), Request::Ping).await.ok()?;
    Some(ping["remote"].clone())
}

#[tokio::test]
async fn remote_access_turns_itself_on() {
    let tmp = tempfile::tempdir().unwrap();
    let mut m = Machine::new(tmp.path(), "mini", &mini(), &[]);
    let mut cmd = m.command("");
    cmd.env("PONS_MACHINES_POLL_MS", "100");
    m.run(cmd).await;
    let config = m.home().join("remote.toml");
    wait_for("remote access to be on", || config.exists()).await;
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("tailscale = true")
    );
    let mut mode = Value::Null;
    for _ in 0..100 {
        mode = listener(&m).await.unwrap_or_default()["mode"].clone();
        if !mode.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(mode, "tailscale");
}

#[tokio::test]
async fn remote_access_stays_as_the_owner_set_it() {
    let mut tagged = mini();
    tagged["Tags"] = json!(["tag:server"]);
    let off = Some("off = true\n");
    for (what, config, me) in [
        ("off", off, mini()),
        // As versions before 0.2.14 left it when it was turned off.
        ("off, older", Some(""), mini()),
        ("unreadable", Some("tailscale = ["), mini()),
        ("a tagged machine", None, tagged),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let mut m = Machine::new(tmp.path(), "mini", &me, &[]);
        let path = m.home().join("remote.toml");
        if let Some(config) = config {
            std::fs::write(&path, config).unwrap();
        }
        let mut cmd = m.command("");
        cmd.env("PONS_MACHINES_POLL_MS", "50");
        m.run(cmd).await;
        let log = m.log.clone();
        wait_for("ponsd", || log.lock().unwrap().contains("listening on")).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(listener(&m).await, Some(Value::Null), "{what}");
        assert_eq!(
            std::fs::read_to_string(&path).ok().as_deref(),
            config,
            "{what}"
        );
    }
}
