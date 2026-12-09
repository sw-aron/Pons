//! What leaves this machine for the owner's others (L117): everything goes
//! only to the machine that's meant, while it's the owner's and isn't kept
//! out, going by what Tailscale says at the time. The app's side
//! (`pons_api::machines`) and ponsd's `Poller` run in this process, against a
//! listener that takes whatever it's sent, with a fake Tailscale CLI.
//!
//! One test per file on purpose: it points the environment at a temp dir.

#![cfg(all(unix, debug_assertions))]

#[path = "support/tailnet.rs"]
mod tailnet;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pons_api::machines;
use pons_core::peers;
use serde_json::{Value, json};
use tailnet::{Tailscale, node, routes, whois};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MINI: &str = "100.64.0.1";
/// How long Tailscale's answers are used again, where that's tested.
const FRESH: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, PartialEq)]
enum Does {
    Answer,
    /// Also answers, but its events never come.
    Quiet,
    Redirect,
    /// Says the token is no good.
    Forget,
}

type Then = Box<dyn FnOnce() + Send>;

/// What's at the mini's address: what it got, by connection.
#[derive(Clone)]
struct Host {
    port: u16,
    got: Arc<Mutex<Vec<Vec<u8>>>>,
    does: Arc<Mutex<Does>>,
    /// Run when it gets a request, before it answers.
    then: Arc<Mutex<Option<Then>>>,
}

impl Host {
    async fn start(redirect_to: u16) -> Host {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = Host {
            port: listener.local_addr().unwrap().port(),
            got: Arc::default(),
            does: Arc::new(Mutex::new(Does::Answer)),
            then: Arc::default(),
        };
        let h = host.clone();
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let i = {
                    let mut got = h.got.lock().unwrap();
                    got.push(Vec::new());
                    got.len() - 1
                };
                let h = h.clone();
                tokio::spawn(async move { h.serve(stream, i, redirect_to).await });
            }
        });
        host
    }

    async fn serve(&self, mut stream: TcpStream, i: usize, redirect_to: u16) -> Option<()> {
        let mut raw = Vec::new();
        loop {
            let mut buf = [0; 4096];
            let n = stream.read(&mut buf).await.ok().filter(|n| *n > 0)?;
            raw.extend_from_slice(&buf[..n]);
            *self.got.lock().unwrap().get_mut(i)? = raw.clone();
            let text = String::from_utf8_lossy(&raw);
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = head.split("Content-Length: ").nth(1)?;
                if body.len() >= length.lines().next()?.parse().ok()? {
                    break;
                }
            }
        }
        if let Some(then) = self.then.lock().unwrap().take() {
            then();
        }
        let does = *self.does.lock().unwrap();
        let text = String::from_utf8_lossy(&raw);
        let path = text.split(' ').nth(1)?;
        if path == "/v1/events" && matches!(does, Does::Answer | Does::Quiet) {
            let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
            stream.write_all(head.as_bytes()).await.ok()?;
            loop {
                if does == Does::Answer {
                    let event = "data: {\"type\":\"hello\"}\n\n";
                    let chunk = format!("{:x}\r\n{event}\r\n", event.len());
                    stream.write_all(chunk.as_bytes()).await.ok()?;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        let body = match path {
            "/v1/health" => json!({"name": "ponsd", "version": "1"}),
            "/v1/peers/enroll" => json!({"token": "pons_fake", "node": "nMini"}),
            "/v1/peers/exclusions" => json!({"node": "nMini", "claims": []}),
            "/v1/op/repos" => json!({"result": []}),
            _ => json!({"result": "done"}),
        }
        .to_string();
        let status = match does {
            Does::Redirect => {
                format!("307 Temporary Redirect\r\nLocation: http://127.0.0.1:{redirect_to}{path}")
            }
            Does::Forget => "401 Unauthorized".to_owned(),
            _ => "200 OK".to_owned(),
        };
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).await.ok()
    }

    /// What it got since it was last asked, by connection.
    fn got(&self) -> Vec<String> {
        std::mem::take(&mut *self.got.lock().unwrap())
            .into_iter()
            .map(|raw| String::from_utf8(raw).unwrap())
            .collect()
    }

    fn does(&self, what: Does) {
        *self.does.lock().unwrap() = what;
    }
}

struct Test {
    home: PathBuf,
    ts: Tailscale,
    host: Host,
}

fn me() -> Value {
    node("nBook", "book", "100.64.0.2")
}

fn mini() -> Value {
    node("nMini", "mini", MINI)
}

/// The mini's `whois`, changed.
fn mini_but(change: impl FnOnce(&mut Value)) -> Value {
    let mut w = whois(&mini());
    change(&mut w);
    w
}

fn someone_elses(w: &mut Value) {
    w["Node"]["User"] = json!(8);
    w["UserProfile"]["ID"] = json!(8);
}

impl Test {
    /// Everything as it should be: the mini is the owner's, and ponsd found
    /// it. What ponsd wrote down about this machine's address is wrong.
    fn reset(&self) {
        for file in ["peers.toml", "devices.toml"] {
            let _ = std::fs::remove_file(self.home.join(file));
        }
        self.ts.status(&me(), &[mini()]);
        self.ts.whois(MINI, &whois(&mini()));
        self.found(pons_core::devices::now());
        self.host.does(Does::Answer);
        self.forget();
        self.host.got();
    }

    fn found(&self, at: i64) {
        let machines = json!({
            "refreshed_at": at,
            "me": {"id": "nBook", "name": "book", "ips": ["100.64.0.99"]},
            "machines": [{"id": "nMini", "name": "mini", "ip": MINI, "port": 7878,
                          "online": true, "state": "connected", "repos": []}]
        });
        peers::write_machines(&machines.to_string()).unwrap();
    }

    /// Something about the tailnet changed, so nothing Tailscale said before
    /// is used any more.
    fn forget(&self) {
        let file = self.ts.dir.join("status.json");
        let now = std::fs::read(&file).unwrap();
        self.ts.status(&me(), &[node("nNew", "new", "100.64.0.50")]);
        machines::trust::tailnet_now().unwrap();
        std::fs::write(&file, now).unwrap();
        let _ = machines::trust::tailnet_now();
    }

    /// Have Tailscale's answers used again for this long.
    fn fresh_for(&self, long: Option<Duration>) {
        const VAR: &str = "PONS_TEST_TAILNET_FRESH_MS";
        // SAFETY: nothing else is going on in this test when it's called.
        unsafe {
            match long {
                Some(long) => std::env::set_var(VAR, long.as_millis().to_string()),
                None => std::env::remove_var(VAR),
            }
        }
    }

    /// What Tailscale was asked since the last time.
    fn calls(&self) -> Vec<String> {
        let file = self.ts.dir.join("calls");
        let calls = std::fs::read_to_string(&file).unwrap_or_default();
        std::fs::write(file, "").unwrap();
        calls.lines().map(str::to_owned).collect()
    }

    /// Have Tailscale do something before it answers.
    fn ts_does(&self, what: &str) {
        let script = std::fs::read_to_string(self.ts.cli()).unwrap();
        let (before, _) = script.split_once("calls\n").unwrap();
        let (_, after) = script.split_once("case ").unwrap();
        std::fs::write(
            self.ts.cli(),
            format!("{before}calls\n{what}\ncase {after}"),
        )
        .unwrap();
    }

    async fn rpc(&self) -> Result<Value, String> {
        let request = json!({"method": "chat_run", "params": {"command": "echo private"}});
        machines::rpc("nMini", "/project", &request).await
    }

    /// Nothing is sent, whoever sends it, and the app is told why.
    async fn refuses(&self, what: &str, why: &str) {
        self.forget();
        self.host.got();
        let op = machines::op("nMini", "tasks", &json!({"repo": "/private"})).await;
        let events = machines::follow_events(
            "nMini",
            || panic!("{what}: following"),
            |e| panic!("{what}: {e}"),
        );
        let events = tokio::time::timeout(Duration::from_secs(10), events).await;
        let events = events.expect("a refusal").map(|()| Value::Null);
        for refused in [self.rpc().await, op, events] {
            let e = refused.expect_err(what);
            assert!(e.contains(why), "{what}: {e}");
            assert!(e.starts_with("Nothing was sent to mini: ") || e.starts_with("mini: "));
            assert!(e.len() < 130 && !e.contains(".json"), "{what}: {e}");
        }
        assert_eq!(self.host.got(), [""; 0], "{what}");

        // ponsd asks whether there's a Pons, and no more.
        let _ = machines::Poller::default().look().await;
        for got in self.host.got() {
            assert!(got.starts_with("GET /v1/health "), "{what}: {got}");
            assert!(!got.contains("Authorization"), "{what}: {got}");
            assert!(got.ends_with("Content-Length: 0\r\n\r\n"), "{what}: {got}");
        }
        // So it was that.
        self.reset();
        self.rpc().await.expect(what);
        self.host.got();
    }

    /// `whois` about the mini's address, changed.
    async fn refuses_whois(&self, what: &str, answer: Value, why: &str) {
        self.ts.whois(MINI, &answer);
        self.refuses(what, why).await;
    }

    async fn the_normal_path(&self) {
        self.reset();
        self.rpc().await.unwrap();
        self.host.got();
        self.calls();
        // One after the other, Tailscale is asked about each.
        for _ in 0..3 {
            assert_eq!(self.rpc().await, Ok(json!("done")));
        }
        let mut calls = self.calls();
        calls.sort();
        let whois = format!("whois --json {MINI}");
        assert_eq!(calls[..3], ["status --json"; 3]);
        assert_eq!(calls[3..], [whois.as_str(); 3]);
        self.host.got();

        // Together, the first to connect asks, and then one does for those who
        // connected while it did.
        self.ts_does("sleep 0.5");
        let began = Instant::now();
        let burst = (0..40).map(|_| {
            tokio::spawn(async {
                let request = json!({"method": "chat_run", "params": {"command": "echo private"}});
                machines::rpc("nMini", "/project", &request).await
            })
        });
        for sent in burst.collect::<Vec<_>>() {
            assert_eq!(sent.await.unwrap(), Ok(json!("done")));
        }
        let took = began.elapsed();
        assert!(took < Duration::from_secs(8), "{took:?}");
        // Once each if all connect before the first asks, usually twice, and
        // more only if connecting takes as long as Tailscale does.
        let calls = self.calls();
        assert!((2..=8).contains(&calls.len()), "{calls:?}");
        self.ts_does("");
        let got = self.host.got();
        assert_eq!(got.len(), 40, "each is sent once");
        for request in got {
            assert!(request.starts_with("POST /v1/rpc HTTP/1.1\r\nHost: 100.64.0.1:7878\r\n"));
            assert!(request.contains("\r\nConnection: close\r\n"), "{request}");
            assert!(request.contains("Authorization: Bearer pons_fake\r\n"));
            assert!(request.contains("echo private"), "{request}");
            // Tailscale's word for this machine's address, not the list's.
            assert!(request.contains("x-pons-test-from: 100.64.0.2\r\n"));
        }
        // ponsd's own requests.
        assert_eq!(machines::Poller::default().look().await, Ok(true));
        let got = self.host.got();
        let paths: Vec<&str> = got.iter().filter_map(|r| r.split(' ').nth(1)).collect();
        assert_eq!(
            paths,
            ["/v1/health", "/v1/peers/exclusions", "/v1/op/repos"]
        );
        peers::forget_token("nMini").unwrap();
        machines::Poller::default().look().await.unwrap();
        let got = self.host.got();
        assert!(
            got.iter().any(|r| r.starts_with("POST /v1/peers/enroll")),
            "{got:?}"
        );

        // With ponsd stopped the list is old, and still good for this.
        self.reset();
        self.found(0);
        assert!(self.rpc().await.is_ok());
    }

    /// The address becomes another machine's while this one connects to it.
    async fn the_address_changes_hands_while_connecting(&self) {
        self.reset();
        self.fresh_for(Some(Duration::ZERO));
        let script = std::fs::read_to_string(self.ts.cli()).unwrap();
        // The right answer `good` times.
        let turns = script.replace(
            "whois) exec",
            "whois) echo x >> asked; [ $(grep -c x asked) -le $(cat good) ] || exec cat theirs.json\nexec",
        );
        std::fs::write(self.ts.cli(), turns).unwrap();
        let theirs = mini_but(|w| w["Node"]["StableID"] = json!("nOther"));
        std::fs::write(self.ts.dir.join("theirs.json"), theirs.to_string()).unwrap();
        let mut connected = 0;
        let mut sent = false;
        for good in 0..10 {
            std::fs::write(self.ts.dir.join("good"), good.to_string()).unwrap();
            let _ = std::fs::remove_file(self.ts.dir.join("asked"));
            let result = self.rpc().await;
            // Let the listener see whatever there is to see.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let got = self.host.got();
            match result {
                Ok(_) => {
                    sent = true;
                    break;
                }
                Err(e) => {
                    assert!(e.contains("another machine"), "{e}");
                    assert!(got.iter().all(String::is_empty), "{got:?}");
                    connected += got.len();
                }
            }
        }
        assert!(sent);
        assert!(connected > 0, "it's checked after connecting, too");
        std::fs::write(self.ts.cli(), script).unwrap();

        // Or between a request and the same one with a newer token.
        self.reset();
        self.host.does(Does::Forget);
        let (dir, answer) = (self.ts.dir.clone(), theirs.to_string());
        *self.host.then.lock().unwrap() = Some(Box::new(move || {
            std::fs::write(dir.join(format!("whois-{MINI}.json")), answer).unwrap();
            peers::store_token("nMini", &peers::PeerToken("pons_newer".into())).unwrap();
        }));
        let e = self.rpc().await.unwrap_err();
        assert!(e.contains("another machine"), "{e}");
        assert_eq!(self.host.got().len(), 1);
        peers::store_token("nMini", &peers::PeerToken("pons_fake".into())).unwrap();
        self.fresh_for(None);
    }

    /// What Tailscale said a while ago doesn't count, though nothing hinted
    /// that it changed.
    async fn answers_go_stale(&self, change: &Value) {
        self.reset();
        self.fresh_for(Some(FRESH));
        self.rpc().await.unwrap();
        self.ts.whois(MINI, change);
        tokio::time::sleep(FRESH).await;
        self.host.got();
        let e = self.rpc().await.unwrap_err();
        assert!(e.contains("someone else"), "{e}");
        assert_eq!(self.host.got(), [""; 0]);
        self.fresh_for(None);
    }

    /// Production freshness settings must not authorize a new connection
    /// using an earlier connection's identity. In particular, do not call
    /// `forget()` or wait for the cache to expire after changing Tailscale's
    /// answers: the app must discover the change before sending anything.
    async fn current_identity_is_required_on_every_connection(&self) {
        let mut violations = Vec::new();
        self.reset();
        self.fresh_for(None);
        self.rpc().await.unwrap();
        self.host.got();

        let mut stranger = node("nStranger", "stranger", MINI);
        stranger["UserID"] = json!(8);
        self.ts.status(&me(), std::slice::from_ref(&stranger));
        self.ts.whois(MINI, &whois(&stranger));
        let calls = self.ts.dir.join("calls");
        std::fs::write(&calls, "").unwrap();

        let rpc = self.rpc().await;
        let op = machines::op("nMini", "tasks", &json!({"repo": "/private"})).await;
        // Refuse the stream at HTTP level so both the initial connection
        // and its reconnect finish, even if they wrongly send a token.
        self.host.does(Does::Forget);
        for _ in 0..2 {
            let following = machines::follow_events("nMini", || {}, |_| {});
            let result = tokio::time::timeout(Duration::from_secs(2), following).await;
            assert!(result.expect("event attempt must finish").is_err());
        }
        let got = self.host.got();
        let paths: Vec<&str> = got.iter().filter_map(|r| r.split(' ').nth(1)).collect();
        let credentials = got.iter().any(|r| r.contains("Authorization: Bearer "));
        let content = got
            .iter()
            .any(|r| r.contains("echo private") || r.contains("/private"));
        let asked = std::fs::read_to_string(calls).unwrap();
        if got.iter().any(|r| !r.is_empty()) || rpc.is_ok() || op.is_ok() {
            violations.push(format!(
                "changed destination received paths={paths:?}, credentials={credentials}, \
                 private_content={content}; rpc={rpc:?}, op={op:?}; fresh Tailscale calls={asked:?}"
            ));
        }

        // Discovery refreshes status, but Expired is not part of its parsed
        // Node. A newly expired destination still has a cached good Whois.
        // No token on disk forces the poller through enrollment as well.
        self.reset();
        self.rpc().await.unwrap();
        self.host.got();
        peers::forget_token("nMini").unwrap();
        let mut expired = mini();
        expired["Expired"] = json!(true);
        self.ts.status(&me(), &[expired]);
        self.ts
            .whois(MINI, &mini_but(|w| w["Node"]["Expired"] = json!(true)));
        let _ = machines::Poller::default().look().await;
        let got = self.host.got();
        let paths: Vec<&str> = got.iter().filter_map(|r| r.split(' ').nth(1)).collect();
        if got
            .iter()
            .any(|r| !r.is_empty() && !r.starts_with("GET /v1/health "))
        {
            violations.push(format!(
                "expired destination received discovery paths={paths:?}"
            ));
        }
        peers::store_token("nMini", &peers::PeerToken("pons_fake".into())).unwrap();

        // The identity changes during the first CLI query, before connect.
        // A post-connect check must ask again, with the production TTL.
        self.reset();
        let script = std::fs::read_to_string(self.ts.cli()).unwrap();
        let changed = self.ts.dir.join("changed.json");
        std::fs::write(&changed, whois(&stranger).to_string()).unwrap();
        let flip = script.replace(
            "whois) exec cat \"whois-$3.json\" ;;",
            "whois) cat \"whois-$3.json\"; cp changed.json \"whois-$3.json\"; exit 0 ;;",
        );
        assert_ne!(script, flip);
        std::fs::write(self.ts.cli(), flip).unwrap();
        let rpc = self.rpc().await;
        std::fs::write(self.ts.cli(), script).unwrap();
        let got = self.host.got();
        if got.iter().any(|r| !r.is_empty()) || rpc.is_ok() {
            violations.push(format!(
                "identity changed before connect: rpc={rpc:?}, requests={}",
                got.len()
            ));
        }

        // A 401 is a safe reason to retry only if the destination is still
        // the same permitted machine when the newer token is sent.
        self.reset();
        self.host.does(Does::Forget);
        let (dir, answer) = (self.ts.dir.clone(), whois(&stranger).to_string());
        *self.host.then.lock().unwrap() = Some(Box::new(move || {
            std::fs::write(dir.join(format!("whois-{MINI}.json")), answer).unwrap();
            peers::store_token("nMini", &peers::PeerToken("pons_review_after_401".into())).unwrap();
        }));
        assert!(self.rpc().await.is_err());
        let got = self.host.got();
        if got.len() != 1 {
            violations.push(format!(
                "identity changed after 401: sent {} requests",
                got.len()
            ));
        }
        peers::store_token("nMini", &peers::PeerToken("pons_fake".into())).unwrap();
        assert!(violations.is_empty(), "{}", violations.join("\n"));
    }

    /// Tailscale hangs, with an answer from a moment ago there to use.
    async fn no_answer_is_a_refusal(&self) {
        self.reset();
        self.rpc().await.unwrap();
        self.host.got();
        self.ts_does("exec sleep 60");
        let began = Instant::now();
        let e = self.rpc().await.unwrap_err();
        let took = began.elapsed();
        assert!(e.contains("Tailscale isn't answering"), "{e}");
        assert!(took < Duration::from_secs(9), "{took:?}");
        assert!(self.host.got().iter().all(String::is_empty));
        self.ts_does("");
    }

    /// A machine whose Tailscale key expired stays listed, and isn't asked
    /// for anything.
    async fn an_expired_machine_is_left_alone(&self) {
        self.reset();
        let mut expired = mini();
        expired["KeyExpiry"] = json!("2020-01-01T00:00:00Z");
        self.ts.status(&me(), &[expired]);
        machines::Poller::default().look().await.unwrap();
        assert_eq!(self.host.got(), [""; 0]);
        let listed = machines::list().unwrap();
        assert_eq!(listed[1].state, machines::State::Offline, "{listed:?}");
        let why = listed[1].error.as_deref().unwrap();
        assert!(why.contains("sign in to Tailscale again"), "{why}");
        // Tailscale saying so in only one of its answers will do.
        self.refuses("expired in status", "expired").await;
    }

    /// Events that are being followed stop, and aren't followed again.
    async fn events_are_cut(&self, what: &str, does: Does, why: &str, change: impl AsyncFn()) {
        self.reset();
        self.fresh_for(Some(FRESH));
        self.host.does(does);
        let seen: Mutex<usize> = Mutex::default();
        let open: Mutex<bool> = Mutex::default();
        let following = machines::follow_events(
            "nMini",
            || *open.lock().unwrap() = true,
            |_| *seen.lock().unwrap() += 1,
        );
        let mut following = std::pin::pin!(following);
        // It goes on for as long as it should.
        let long = Instant::now();
        let opened = || *open.lock().unwrap() && (*seen.lock().unwrap() > 0 || does == Does::Quiet);
        while !opened() || long.elapsed() < FRESH * 4 {
            let early = tokio::time::timeout(FRESH, &mut following).await;
            assert!(early.is_err(), "{what}: {early:?}");
            assert!(long.elapsed() < Duration::from_secs(20), "{what}");
        }
        assert_eq!(*seen.lock().unwrap() > 0, does == Does::Answer, "{what}");
        change().await;
        let cut = tokio::time::timeout(Duration::from_secs(10), following).await;
        let e = cut.expect(what).unwrap_err();
        assert!(e.contains(why), "{what}: {e}");
        assert_eq!(self.host.got().len(), 1, "{what}");
        self.fresh_for(None);
        // Reconnecting, which the app does.
        self.host.does(Does::Answer);
        self.refuses(what, why).await;
    }
}

#[tokio::test]
async fn nothing_leaves_for_a_machine_that_isnt_the_one_meant() {
    // SAFETY: the only test in this process, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    // Where a proxy or a redirect would have it go.
    let elsewhere = Host::start(0).await;
    let host = Host::start(elsewhere.port).await;
    let ts = Tailscale::new(&tmp.path().join("tailscale"), &me(), &[mini()]);
    let keychain = format!("file:{}", tmp.path().join("keychain").display());
    // SAFETY: no other task reads the environment.
    unsafe {
        for var in tailnet::RUN_ENV {
            std::env::remove_var(var);
        }
        for var in ["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"] {
            std::env::set_var(var, format!("http://127.0.0.1:{}", elsewhere.port));
        }
        std::env::remove_var("no_proxy");
        std::env::remove_var("NO_PROXY");
        std::env::set_var("PONS_HOME", &home);
        std::env::set_var("PONS_TAILSCALE_CLI", ts.cli());
        std::env::set_var("PONS_TEST_TAILNET", routes(&[(MINI, host.port)]));
        std::env::set_var("PONS_SECRET_BACKEND", keychain);
        std::env::set_var("PONS_SSH", tmp.path().join("no-ssh"));
    }
    peers::store_token("nMini", &peers::PeerToken("pons_fake".into())).unwrap();
    let t = Test { home, ts, host };
    t.the_normal_path().await;
    t.reset();

    // Another machine has the address, the owner's own or not.
    let other = mini_but(|w| w["Node"]["StableID"] = json!("nOther"));
    t.refuses_whois("reassigned", other, "another machine")
        .await;
    let stranger = mini_but(|w| {
        w["Node"]["StableID"] = json!("nStranger");
        someone_elses(w);
    });
    t.refuses_whois("a stranger's", stranger.clone(), "someone else")
        .await;
    let moved = mini_but(|w| w["Node"]["Addresses"] = json!(["100.64.0.5/32"]));
    t.refuses_whois("another address", moved, "another address")
        .await;
    // ponsd stopped long ago, and the mini has moved since.
    t.found(0);
    let mut moved = node("nMini", "mini", "100.64.0.5");
    moved["Online"] = json!(false);
    let mut theirs = node("nStranger", "stranger", MINI);
    theirs["UserID"] = json!(8);
    t.ts.status(&me(), &[moved, theirs]);
    t.refuses_whois("an old list", stranger, "someone else")
        .await;

    // It's the same machine, but not the owner's, or not only theirs.
    let sold = mini_but(someone_elses);
    t.refuses_whois("a new owner", sold.clone(), "someone else")
        .await;
    let tagged = mini_but(|w| w["Node"]["Tags"] = json!(["tag:ci"]));
    t.refuses_whois("tagged", tagged, "tagged").await;
    let shared_in = mini_but(|w| w["Node"]["Sharer"] = json!(12));
    t.refuses_whois("shared in", shared_in, "another tailnet")
        .await;
    let expired = mini_but(|w| w["Node"]["Expired"] = json!(true));
    t.refuses_whois("expired", expired, "expired").await;
    let expiry = mini_but(|w| w["Node"]["KeyExpiry"] = json!("2020-01-01T00:00:00Z"));
    t.refuses_whois("past its expiry", expiry, "expired").await;
    t.an_expired_machine_is_left_alone().await;
    // Or this one isn't.
    let mut other_me = me();
    other_me["UserID"] = json!(8);
    t.ts.status(&other_me, &[mini()]);
    t.refuses("signed in as someone else", "someone else").await;
    let mut tagged_me = me();
    tagged_me["Tags"] = json!(["tag:ci"]);
    t.ts.status(&tagged_me, &[mini()]);
    t.refuses("tagged itself", "tagged").await;

    // The owner keeps it out.
    let labelled = "[[device]]\nid = \"d1\"\nname = \"desk\"\nconnection = \"ssh\"\nssh = \"me@mini.tail1.ts.net\"\nlabels = [\"shared\"]\n";
    std::fs::write(t.home.join("devices.toml"), labelled).unwrap();
    t.refuses("excluded", "shared").await;
    // ...as another machine heard.
    let sent = peers::SentClaim {
        origin: "nOther".into(),
        version: 1,
        nodes: ["nMini".to_owned()].into(),
    };
    peers::hear("nBook", "nOther", "other", true, &[sent]).unwrap();
    t.refuses("excluded elsewhere", "shared on other").await;
    peers::mark_removed("nMini", "mini").unwrap();
    assert!(machines::connected().is_empty());
    let listed = machines::list().unwrap();
    assert_eq!(listed[1].state, machines::State::Refused, "{listed:?}");
    t.refuses("removed", "removed").await;
    assert_eq!(machines::connected(), ["nMini"]);
    std::fs::write(t.home.join("peers.toml"), "nope = [").unwrap();
    t.refuses("unreadable exclusions", "can't tell").await;

    // Tailscale can't say.
    std::fs::remove_file(t.ts.dir.join(format!("whois-{MINI}.json"))).unwrap();
    t.refuses("whois fails", "didn't say").await;
    t.refuses_whois("whois says nothing", json!({}), "didn't say")
        .await;
    let unsure = mini_but(|w| w["UserProfile"] = Value::Null);
    t.refuses_whois("whois doesn't say whose", unsure, "didn't say")
        .await;
    let stopped = json!({"BackendState": "Stopped", "Self": me()});
    std::fs::write(t.ts.dir.join("status.json"), stopped.to_string()).unwrap();
    t.refuses("Tailscale is off", "Tailscale isn't running")
        .await;
    std::fs::rename(t.ts.cli(), t.ts.dir.join("gone")).unwrap();
    let _ = machines::trust::tailnet_now();
    let e = t.rpc().await.unwrap_err();
    assert!(e.contains("Tailscale isn't running"), "{e}");
    assert_eq!(t.host.got(), [""; 0]);
    std::fs::rename(t.ts.dir.join("gone"), t.ts.cli()).unwrap();

    t.the_address_changes_hands_while_connecting().await;

    t.answers_go_stale(&sold).await;
    for does in [Does::Answer, Does::Quiet] {
        t.events_are_cut(
            "events from a sold machine",
            does,
            "someone else",
            async || {
                t.ts.whois(MINI, &sold);
            },
        )
        .await;
        t.events_are_cut(
            "events from a removed machine",
            does,
            "removed",
            async || {
                peers::mark_removed("nMini", "mini").unwrap();
            },
        )
        .await;
        t.events_are_cut(
            "events without Tailscale",
            does,
            "isn't running",
            async || {
                std::fs::write(t.ts.dir.join("status.json"), stopped.to_string()).unwrap();
            },
        )
        .await;
    }

    // It isn't sent on, and nothing goes by way of a proxy.
    t.reset();
    t.host.does(Does::Redirect);
    let e = t.rpc().await.unwrap_err();
    assert!(e.contains("307"), "{e}");
    assert_eq!(t.host.got().len(), 1);
    assert_eq!(elsewhere.got(), [""; 0]);

    t.no_answer_is_a_refusal().await;
    t.current_identity_is_required_on_every_connection().await;
}
