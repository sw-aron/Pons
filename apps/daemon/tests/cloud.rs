//! The cloud tier end to end (#15): a real `ponsd` serving remote clients
//! is the "cloud host"; this process is a machine that connects to it,
//! clones a repo from it over `/v1/git`, lands a change locally (pushed to
//! the host), and fetches a change landed on the host. Also: tokens never
//! reach files they shouldn't, and git access is checked per role.
//!
//! One test per file: it points `$PONS_HOME` and the secret backend at temp
//! dirs for this process and for ponsd.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_core::remote::Scope;
use pons_core::{Actor, Provenance};
use pons_engine::PonsRepo;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

async fn fixture(tmp: &Path, name: &str) -> PathBuf {
    let root = tmp.join(name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("README.md"), "# demo\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.join(format!("{name}-lanes")))
        .unwrap();
    root
}

async fn http(
    addr: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(&body);
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").expect("http response");
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, body.to_owned())
}

fn me() -> Provenance {
    Provenance {
        actor: Actor::agent("test", Some("claude-opus-5-5".into())),
        thread: None,
    }
}

#[tokio::test]
async fn cloud_host_clone_land_push_fetch() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let secrets = tmp.path().join("secrets");
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe {
        pons_testkit::isolate_process();
        std::env::set_var("PONS_HOME", &home);
        std::env::set_var("PONS_SECRET_BACKEND", format!("file:{}", secrets.display()));
    }
    let host_root = fixture(tmp.path(), "app").await;
    pons_core::registry::add(&host_root, None).unwrap();

    let admin = pons_core::remote::create_token("laptop", Scope::Admin).unwrap();
    let read = pons_core::remote::create_token("viewer", Scope::Read).unwrap();

    let socket = tmp.path().join("ponsd.sock");
    let mut child =
        tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")))
            .arg("--socket")
            .arg(&socket)
            .arg("--http")
            .arg("127.0.0.1:0")
            .env("PONS_HOME", &home)
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("start ponsd");
    let mut log = BufReader::new(child.stderr.take().unwrap()).lines();
    let addr = tokio::time::timeout(Duration::from_secs(15), async {
        while let Some(line) = log.next_line().await.unwrap() {
            if let Some(addr) = line.split("remote: listening on http://").nth(1) {
                return addr.trim().to_owned();
            }
        }
        panic!("ponsd exited before serving HTTP");
    })
    .await
    .expect("ponsd serves HTTP");
    tokio::spawn(async move { while let Ok(Some(_)) = log.next_line().await {} });
    let url = format!("http://{addr}");

    // Git access is authenticated and checked per role.
    let (status, _) = http(
        &addr,
        "GET",
        "/v1/git/app/info/refs?service=git-upload-pack",
        &[],
        None,
    )
    .await;
    assert_eq!(status, 401);
    let read_auth = format!("Bearer {}", read.token);
    let (status, body) = http(
        &addr,
        "GET",
        "/v1/git/app/info/refs?service=git-upload-pack",
        &[("Authorization", &read_auth)],
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("git-upload-pack"), "{body}");
    let (status, _) = http(
        &addr,
        "GET",
        "/v1/git/app/info/refs?service=git-receive-pack",
        &[("Authorization", &read_auth)],
        None,
    )
    .await;
    assert_eq!(status, 403, "a read token can't push");
    let (status, _) = http(
        &addr,
        "GET",
        "/v1/git/nope/info/refs?service=git-upload-pack",
        &[("Authorization", &read_auth)],
        None,
    )
    .await;
    assert_eq!(status, 404);
    let (status, _) = http(
        &addr,
        "GET",
        "/v1/git/app/HEAD",
        &[("Authorization", &read_auth)],
        None,
    )
    .await;
    assert_eq!(status, 404, "dumb HTTP isn't served");

    // A wrong token doesn't connect, and nothing is saved.
    let bad = pons_api::cloud::cloud_connect(pons_api::cloud::ConnectOptions {
        name: None,
        url: url.clone(),
        token: "pons_wrong".into(),
        cf_client_id: None,
        cf_secret: None,
    })
    .unwrap_err();
    assert!(bad.contains("401"), "{bad}");
    assert!(pons_core::cloud::hosts().unwrap().is_empty());

    // Connect.
    let status = pons_api::cloud::cloud_connect(pons_api::cloud::ConnectOptions {
        name: None,
        url: format!("{url}/"),
        token: admin.token.clone(),
        cf_client_id: None,
        cf_secret: None,
    })
    .unwrap();
    assert!(status.reachable);
    assert_eq!(status.whoami.as_ref().unwrap()["name"], "laptop");
    let shown = serde_json::to_string(&status).unwrap();
    assert!(!shown.contains(&admin.token), "status leaks the token");
    let config = std::fs::read_to_string(pons_core::cloud::config_path()).unwrap();
    assert!(!config.contains(&admin.token), "cloud.toml holds the token");
    assert!(config.contains(&url));
    // The token is a keychain item outside the broker: no secret listing
    // (and so no grant or agent injection) can reach it.
    assert!(pons_core::broker::list().unwrap().is_empty());
    let listed = pons_api::cloud::cloud_status(None).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(listed[0].error.is_none(), "{:?}", listed[0].error);

    // The host's repos, and a clone from it.
    let repos = pons_api::cloud::cloud_repos(None).unwrap();
    assert!(
        repos.as_array().unwrap().iter().any(|r| r["name"] == "app"),
        "{repos}"
    );
    // Another name than the host's: this test shares one registry.
    let local_root = tmp.path().join("work").join("app-local");
    let info = pons_api::cloud::cloud_clone(None, "app", &local_root)
        .await
        .unwrap();
    assert_eq!(info["trunk"], "main", "{info}");
    assert_eq!(info["remote"], "cloud");
    assert!(local_root.join("README.md").exists());
    let git_config = std::fs::read_to_string(local_root.join(".git/config")).unwrap();
    assert!(
        !git_config.contains(&admin.token) && !git_config.contains("extraHeader"),
        ".git/config holds credentials: {git_config}"
    );

    // Land locally: the host owns trunk, so landing pushes there.
    let mut local = PonsRepo::open(&local_root).unwrap();
    local.set_lanes_dir(&tmp.path().join("work-lanes")).unwrap();
    let lane = local.lane_new("feature", "add a file", me()).await.unwrap();
    std::fs::write(PathBuf::from(&lane.lane.path).join("hello.txt"), "hi\n").unwrap();
    let landed = local.land("feature").await.unwrap();
    assert_eq!(
        landed.push_error, None,
        "landing should push to the cloud host"
    );
    assert_eq!(landed.pushed_to.as_deref(), Some("cloud"));
    assert_eq!(git(&host_root, &["rev-parse", "main"]), landed.commit_id);

    // The host adopted the push: its trunk (through ponsd) has the file.
    let admin_auth = format!("Bearer {}", admin.token);
    let (status, body) = http(
        &addr,
        "POST",
        "/v1/rpc",
        &[("Authorization", &admin_auth)],
        Some(&json!({ "id": 1, "repo": host_root, "method": "files", "params": {} })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("hello.txt"), "{body}");

    // A change landed on the host comes down with fetch.
    let (status, body) = http(
        &addr,
        "POST",
        "/v1/rpc",
        &[("Authorization", &admin_auth)],
        Some(&json!({
            "id": 2, "repo": host_root, "method": "lane_new",
            "params": { "name": "remote-work", "intent": "on the host", "actor": "agent:test@x", "thread": null }
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let reply: Value = serde_json::from_str(&body).unwrap();
    let host_lane = reply["result"]["path"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
        .to_owned();
    std::fs::write(Path::new(&host_lane).join("from-host.txt"), "cloud\n").unwrap();
    let (status, body) = http(
        &addr,
        "POST",
        "/v1/rpc",
        &[("Authorization", &admin_auth)],
        Some(&json!({ "id": 3, "repo": host_root, "method": "land", "params": { "lane": "remote-work" } })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.contains("\"error\""), "{body}");
    let fetched = local.fetch().await.unwrap();
    assert!(fetched.fast_forwarded, "{fetched:?}");
    assert_eq!(git(&local_root, &["show", "main:from-host.txt"]), "cloud");

    // A deploy secret imported as a token (what apps/cloud's entrypoint
    // does): only its hash is kept, re-importing replaces it, and a
    // malformed one is refused.
    assert!(pons_core::remote::import_token("owner", Scope::Admin, "short").is_err());
    let first = format!("pons_{}", "a".repeat(64));
    let second = format!("pons_{}", "b".repeat(64));
    pons_core::remote::import_token("owner", Scope::Admin, &first).unwrap();
    pons_core::remote::import_token("owner", Scope::Admin, &format!("{second}\n")).unwrap();
    let tokens = std::fs::read_to_string(pons_core::remote::tokens_path()).unwrap();
    assert!(!tokens.contains(&second));
    let owners = pons_core::remote::list_tokens()
        .unwrap()
        .into_iter()
        .filter(|t| t.name == "owner")
        .count();
    assert_eq!(owners, 1);
    let (status, _) = http(
        &addr,
        "GET",
        "/v1/whoami",
        &[("Authorization", &format!("Bearer {first}"))],
        None,
    )
    .await;
    assert_eq!(status, 401, "the replaced token no longer works");
    let (status, body) = http(
        &addr,
        "GET",
        "/v1/whoami",
        &[("Authorization", &format!("Bearer {second}"))],
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"owner\""), "{body}");

    // Disconnecting deletes the token.
    pons_api::cloud::cloud_disconnect(None).unwrap();
    assert!(pons_core::cloud::hosts().unwrap().is_empty());
    let leftovers: Vec<_> = std::fs::read_dir(&secrets)
        .map(|d| d.flatten().map(|e| e.file_name()).collect())
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}
