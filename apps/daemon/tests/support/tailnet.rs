//! Several machines' `ponsd` on this one, on a made-up tailnet (L117): each
//! has its own home, port and fake Tailscale CLI, and `$PONS_TEST_TAILNET`
//! (debug builds only) has their tailnet addresses stand for loopback ones.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

/// What a Pons chat or lane running the tests leaves in the environment. The
/// machines here are made up and aren't part of that run, and mustn't reach
/// its ponsd.
pub const RUN_ENV: [&str; 6] = [
    "PONS_CHAT",
    "PONS_LANE",
    "PONS_ACTOR",
    "PONS_THREAD",
    "PONS_SOCKET",
    "PONS_DAEMON",
];

/// A port nothing uses just now.
pub fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The addresses of `(tailnet address, port)` machines for `$PONS_TEST_TAILNET`.
pub fn routes(machines: &[(&str, u16)]) -> String {
    machines
        .iter()
        .map(|(ip, port)| format!("{ip}=127.0.0.1:{port}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// A machine in `tailscale status --json`.
pub fn node(id: &str, name: &str, ip: &str) -> Value {
    json!({
        "ID": id, "UserID": 7, "HostName": name, "OS": "macOS", "Online": true,
        "DNSName": format!("{name}.tail1.ts.net."), "TailscaleIPs": [ip],
    })
}

/// What `tailscale whois --json` says about a [`node`].
pub fn whois(node: &Value) -> Value {
    json!({
        "Node": {
            "StableID": node["ID"], "Name": node["DNSName"], "User": node["UserID"],
            "Addresses": [format!("{}/32", node["TailscaleIPs"][0].as_str().unwrap())],
        },
        "UserProfile": {"ID": node["UserID"], "LoginName": "me@example.com"},
    })
}

/// A fake Tailscale CLI in `dir`, answering from files there. What it's asked
/// is in `calls`.
pub struct Tailscale {
    pub dir: PathBuf,
}

impl Tailscale {
    pub fn new(dir: &Path, me: &Value, peers: &[Value]) -> Tailscale {
        std::fs::create_dir_all(dir).unwrap();
        let t = Tailscale {
            dir: dir.to_owned(),
        };
        let script = format!(
            "#!/bin/sh\ncd '{}' || exit 1\necho \"$*\" >> calls\ncase \"$1\" in\nstatus) exec cat status.json ;;\nwhois) exec cat \"whois-$3.json\" ;;\nesac\nexit 1\n",
            dir.display()
        );
        std::fs::write(t.cli(), script).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(t.cli(), std::fs::Permissions::from_mode(0o755)).unwrap();
        t.status(me, peers);
        for n in peers.iter().chain([me]) {
            t.whois(n["TailscaleIPs"][0].as_str().unwrap(), &whois(n));
        }
        t
    }

    pub fn cli(&self) -> PathBuf {
        self.dir.join("tailscale")
    }

    pub fn status(&self, me: &Value, peers: &[Value]) {
        let peers: serde_json::Map<String, Value> = peers
            .iter()
            .map(|p| (format!("nodekey:{}", p["ID"]), p.clone()))
            .collect();
        let status = json!({
            "BackendState": "Running", "Self": me, "Peer": peers,
            "CurrentTailnet": {"MagicDNSEnabled": false},
        });
        self.write("status.json", &status);
    }

    pub fn whois(&self, ip: &str, answer: &Value) {
        self.write(&format!("whois-{ip}.json"), answer);
    }

    /// Replaced whole, so ponsd never reads half of one.
    fn write(&self, name: &str, value: &Value) {
        let tmp = self.dir.join(format!("{name}.tmp"));
        std::fs::write(&tmp, value.to_string()).unwrap();
        std::fs::rename(tmp, self.dir.join(name)).unwrap();
    }
}

/// A machine: its `ponsd` and everything that's its own.
pub struct Machine {
    /// Stops what its `ponsd` left running from its dir (live chats, agents)
    /// when the test ends (#249).
    _reaper: pons_testkit::Reaper,
    pub dir: PathBuf,
    pub tailscale: Tailscale,
    pub port: u16,
    pub child: Option<tokio::process::Child>,
    pub log: Arc<Mutex<String>>,
    /// More environment for its `ponsd`.
    pub env: Vec<(String, String)>,
}

impl Machine {
    pub fn new(tmp: &Path, name: &str, me: &Value, peers: &[Value]) -> Machine {
        let dir = tmp.join(name);
        std::fs::create_dir_all(dir.join("home")).unwrap();
        Machine {
            _reaper: pons_testkit::Reaper::new(&dir),
            tailscale: Tailscale::new(&dir.join("tailscale"), me, peers),
            dir,
            port: free_port(),
            child: None,
            log: Arc::default(),
            env: Vec::new(),
        }
    }

    pub fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    pub fn addr(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// `ponsd`, set up to be this machine's, to add to.
    pub fn command(&self, routes: &str) -> tokio::process::Command {
        let mut cmd =
            tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")));
        for var in RUN_ENV {
            cmd.env_remove(var);
        }
        cmd.arg("--socket")
            .arg(self.dir.join("sock"))
            .env("PONS_HOME", self.home())
            .env("PONS_TAILSCALE_CLI", self.tailscale.cli())
            .env("PONS_TEST_TAILNET", routes)
            .env(
                "PONS_SECRET_BACKEND",
                format!("file:{}", self.dir.join("keychain").display()),
            )
            .envs(self.env.iter().cloned())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }

    /// Start it, looking for other machines every `poll_ms`.
    pub async fn start(&mut self, routes: &str, poll_ms: u64) {
        let mut cmd = self.command(routes);
        cmd.arg("--http")
            .arg(self.addr())
            .env("PONS_MACHINES_POLL_MS", poll_ms.to_string())
            .env("PONS_SSH", self.dir.join("ssh"));
        self.run(cmd).await;
        let log = self.log.clone();
        wait_for("ponsd to listen", || {
            log.lock().unwrap().contains("remote: listening on")
        })
        .await;
    }

    pub async fn run(&mut self, mut cmd: tokio::process::Command) {
        let mut child = cmd.spawn().expect("start ponsd");
        let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let log = self.log.clone();
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                let mut log = log.lock().unwrap();
                log.push_str(&line);
                log.push('\n');
            }
        });
        self.child = Some(child);
    }

    pub async fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
        }
    }

    /// Label an ssh device `shared`.
    pub fn share(&self, target: &str) {
        std::fs::write(
            self.home().join("devices.toml"),
            format!("[[device]]\nid = \"d1\"\nname = \"windows-laptop\"\nconnection = \"ssh\"\nssh = \"{target}\"\nlabels = [\"shared\"]\n"),
        )
        .unwrap();
    }

    /// A request from a machine on the tailnet (`from`), as Pons makes them.
    pub async fn request(
        &self,
        from: Option<&str>,
        method: &str,
        path: &str,
        token: Option<&str>,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> (u16, Value) {
        let mut stream = TcpStream::connect(self.addr()).await.unwrap();
        let body = body.to_string();
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 100.64.0.1:7878\r\nConnection: close\r\nX-Pons-Peer: 1\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(from) = from {
            req.push_str(&format!("X-Pons-Test-From: {from}\r\n"));
        }
        if let Some(token) = token {
            req.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(&body);
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw).await;
        let text = String::from_utf8_lossy(&raw);
        let (head, body) = text.split_once("\r\n\r\n").expect("http response");
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    pub async fn enroll(&self, from: Option<&str>, headers: &[(&str, &str)]) -> (u16, Value) {
        self.request(from, "POST", "/v1/peers/enroll", None, headers, &json!({}))
            .await
    }

    /// Enroll, and what it's refused with.
    pub async fn refused(&self, from: &str) -> String {
        let (status, reply) = self.enroll(Some(from), &[]).await;
        assert_eq!(status, 403, "{reply}");
        assert!(reply.get("token").is_none(), "{reply}");
        reply["error"].as_str().unwrap().to_owned()
    }

    pub async fn repos(&self, from: Option<&str>, token: &str) -> (u16, Value) {
        self.request(from, "POST", "/v1/op/repos", Some(token), &[], &json!({}))
            .await
    }
}

pub async fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}
