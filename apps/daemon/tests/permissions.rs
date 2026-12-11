//! Runs the real `ponsd` with its HTTP listener and Cloudflare Access on
//! (keys served from a local JWKS server) and checks per-user permissions:
//! roles, per-repo overrides, token scope caps, email principals from
//! verified Access JWTs, and the actors recorded for remote humans.
//!
//! One test per file on purpose: it points `$PONS_HOME` at a temp dir for
//! this process and for ponsd.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pons_core::permissions::{Principal, Role, set_role};
use pons_core::remote::{CfAccess, RemoteConfig, Scope, create_token};
use pons_engine::PonsRepo;
use ring::signature::RsaKeyPair;
use serde_json::{Value, json};
use support::access::{JwksServer, KEY_A, KEY_B, jwks, key, sign};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

const TEAM: &str = "team.cloudflareaccess.com";
const AUD: &str = "test-aud";

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}");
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

struct Client {
    addr: String,
    key: RsaKeyPair,
}

impl Client {
    /// An Access JWT: a person's (with `email`) or a service token's.
    fn assertion(&self, email: Option<&str>) -> String {
        let exp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 600;
        let mut claims = json!({ "aud": [AUD], "iss": format!("https://{TEAM}"), "exp": exp });
        match email {
            Some(email) => claims["email"] = email.into(),
            None => claims["common_name"] = "svc.access".into(),
        }
        sign(&self.key, "k1", &claims)
    }

    async fn http(
        &self,
        method: &str,
        path: &str,
        token: &str,
        jwt: Option<&str>,
        body: Option<&Value>,
    ) -> (u16, Value) {
        let mut stream = TcpStream::connect(&self.addr).await.unwrap();
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\n",
            body.len()
        );
        if let Some(jwt) = jwt {
            req.push_str(&format!("Cf-Access-Jwt-Assertion: {jwt}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(&body);
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let text = String::from_utf8_lossy(&raw);
        let (head, body) = text.split_once("\r\n\r\n").expect("http response");
        let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
        let value = serde_json::from_str(body).unwrap_or(Value::String(body.to_owned()));
        (status, value)
    }

    /// `POST /v1/rpc` as `token`, with an Access JWT for `email` (None: a
    /// service token's JWT, so the token is the principal).
    async fn rpc(
        &self,
        token: &str,
        email: Option<&str>,
        repo: &Path,
        method: &str,
        params: Value,
    ) -> (u16, Value) {
        let jwt = self.assertion(email);
        let mut envelope = json!({ "id": 1, "repo": repo, "method": method });
        if !params.is_null() {
            envelope["params"] = params;
        }
        self.http("POST", "/v1/rpc", token, Some(&jwt), Some(&envelope))
            .await
    }
}

fn lane_new(name: &str) -> Value {
    json!({ "name": name, "intent": format!("{name} work"), "actor": "human:whoever", "thread": null })
}

#[tokio::test]
async fn remote_permissions_by_role_repo_scope_and_email() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    // SAFETY: as above.
    unsafe { std::env::set_var("PONS_HOME", &home) };
    let root = fixture(tmp.path(), "repo").await;
    let other = fixture(tmp.path(), "other").await;
    pons_core::registry::add(&root, None).unwrap();
    pons_core::registry::add(&other, None).unwrap();

    // Every token is admin-scoped except `capped`, so roles decide.
    let viewer = create_token("viewer", Scope::Admin).unwrap().token;
    let contrib = create_token("contrib", Scope::Admin).unwrap().token;
    let maint = create_token("maint", Scope::Admin).unwrap().token;
    let owner = create_token("owner", Scope::Admin).unwrap().token;
    let capped = create_token("capped", Scope::Write).unwrap().token;
    let device = create_token("device", Scope::Admin).unwrap().token;
    let p = |s: &str| s.parse::<Principal>().unwrap();
    set_role(&p("viewer"), Role::Viewer, None).unwrap();
    set_role(&p("contrib"), Role::Contributor, None).unwrap();
    set_role(&p("maint"), Role::Maintainer, None).unwrap();
    set_role(&p("maint"), Role::Viewer, Some(&other)).unwrap();
    set_role(&p("owner"), Role::Owner, None).unwrap();
    set_role(&p("capped"), Role::Owner, None).unwrap();
    set_role(&p("email:alice@example.com"), Role::Maintainer, None).unwrap();
    set_role(&p("email:bob@example.com"), Role::Owner, None).unwrap();
    set_role(&p("*"), Role::Viewer, None).unwrap();

    let jwks_server = JwksServer::start(jwks(&[("k1", &key(KEY_A))]));
    let mut cf = CfAccess::new(TEAM, AUD);
    cf.certs_url = Some(jwks_server.url.clone());
    pons_core::remote::write_config(&RemoteConfig {
        listen: None,
        cf_access: Some(cf),
        repos_dir: None,
        ..Default::default()
    })
    .unwrap();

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
    let c = Client {
        addr,
        key: key(KEY_A),
    };

    // Access is enforced with signatures: missing, or signed by another key.
    let (status, body) = c
        .http(
            "POST",
            "/v1/rpc",
            &owner,
            None,
            Some(&json!({ "id": 1, "repo": root, "method": "lanes" })),
        )
        .await;
    assert_eq!(status, 401, "{body}");
    let forged = Client {
        addr: c.addr.clone(),
        key: key(KEY_B),
    };
    let (status, body) = forged.rpc(&owner, None, &root, "lanes", Value::Null).await;
    assert_eq!(status, 401, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("signature"),
        "{body}"
    );

    // Viewer: reads, nothing else.
    let (status, body) = c.rpc(&viewer, None, &root, "lanes", Value::Null).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = c
        .rpc(&viewer, None, &root, "lane_new", lane_new("v1"))
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("needs contributor"),
        "{body}"
    );

    // Contributor: lanes and snapshots, but not landing, and agents only
    // scoped (refused here before anything starts).
    let (status, lane) = c
        .rpc(&contrib, None, &root, "lane_new", lane_new("c1"))
        .await;
    assert_eq!(status, 200, "{lane}");
    assert!(lane["error"].is_null(), "{lane}");
    // The recorded actor is the token, not what the client claimed.
    assert_eq!(
        lane["result"]["provenance"]["actor"]["name"], "contrib",
        "{lane}"
    );
    let lane_path = PathBuf::from(lane["result"]["path"].as_str().unwrap());
    std::fs::write(lane_path.join("c1.md"), "from a contributor\n").unwrap();
    let (status, snap) = c
        .rpc(&contrib, None, &root, "snapshot", json!({ "lane": "c1" }))
        .await;
    assert_eq!(status, 200, "{snap}");
    assert!(snap["error"].is_null(), "{snap}");
    let (status, body) = c
        .rpc(&contrib, None, &root, "land", json!({ "lane": "c1" }))
        .await;
    assert_eq!(status, 403, "{body}");
    let jwt = c.assertion(None);
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/agent_start",
            &contrib,
            Some(&jwt),
            Some(&json!({ "repo": root, "lane": "a1", "task": "t" })),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(body["error"].as_str().unwrap().contains("scoped"), "{body}");
    // Queueing an agent into an existing lane (#80) is checked against the
    // lane's own scope (c1 has none), not the scope the caller passes.
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/agent_start",
            &contrib,
            Some(&jwt),
            Some(&json!({
                "repo": root, "lane": "c1", "task": "t", "queue": true,
                "scope": ["docs/**"], "role": "tester",
            })),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(body["error"].as_str().unwrap().contains("scoped"), "{body}");
    // Viewers can list a lane's agent queue but not change it.
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/agent_queue",
            &viewer,
            Some(&jwt),
            Some(&json!({ "repo": root, "lane": "c1" })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["items"], json!([]), "{body}");
    for (op, args) in [
        (
            "agent_unqueue",
            json!({ "repo": root, "lane": "c1", "id": "q1" }),
        ),
        (
            "agent_queue",
            json!({ "repo": root, "lane": "c1", "resume": true }),
        ),
    ] {
        let (status, body) = c
            .http(
                "POST",
                &format!("/v1/op/{op}"),
                &viewer,
                Some(&jwt),
                Some(&args),
            )
            .await;
        assert_eq!(status, 403, "{op}: {body}");
    }
    // A contributor can't resume an unscoped lane's queue either.
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/agent_queue",
            &contrib,
            Some(&jwt),
            Some(&json!({ "repo": root, "lane": "c1", "resume": true })),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/land_tested",
            &contrib,
            Some(&jwt),
            Some(&json!({ "repo": root, "lane": "c1" })),
        )
        .await;
    assert_eq!(status, 403, "{body}");

    // Previews run the lane's code in a shell: contributors can't start
    // one, maintainers can; anyone with read sees them.
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/preview_start",
            &contrib,
            Some(&jwt),
            Some(&json!({ "repo": root, "lane": "c1", "command": "sleep 5" })),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("needs maintainer"),
        "{body}"
    );
    let (status, started) = c
        .http(
            "POST",
            "/v1/op/preview_start",
            &maint,
            Some(&jwt),
            Some(&json!({
                "repo": root,
                "lane": "c1",
                "command": "exec python3 -u -m http.server $PORT --bind 127.0.0.1",
            })),
        )
        .await;
    assert_eq!(status, 200, "{started}");
    assert_eq!(started["result"]["ready"], true, "{started}");
    let (status, list) = c
        .http(
            "POST",
            "/v1/op/previews",
            &viewer,
            Some(&jwt),
            Some(&json!({ "repo": root })),
        )
        .await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["result"][0]["lane"], "c1", "{list}");
    let (status, stopped) = c
        .http(
            "POST",
            "/v1/op/preview_stop",
            &contrib,
            Some(&jwt),
            Some(&json!({ "repo": root, "lane": "c1" })),
        )
        .await;
    assert_eq!(status, 200, "{stopped}");
    assert_eq!(stopped["result"]["running"], false, "{stopped}");

    // Agent settings (#90): anyone with read sees them; changing them needs
    // maintainer.
    let (status, options) = c
        .http(
            "POST",
            "/v1/op/agent_options",
            &viewer,
            Some(&jwt),
            Some(&json!({})),
        )
        .await;
    assert_eq!(status, 200, "{options}");
    assert_eq!(
        options["result"]["settings"]["subscriptions"]["claude"]["enabled"], true,
        "{options}"
    );
    let set = json!({ "key": "soft_cap", "value": "4" });
    for (who, token) in [("viewer", &viewer), ("contrib", &contrib)] {
        let (status, body) = c
            .http(
                "POST",
                "/v1/op/agent_config_set",
                token,
                Some(&jwt),
                Some(&set),
            )
            .await;
        assert_eq!(status, 403, "{who}: {body}");
    }
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/agent_config_unset",
            &contrib,
            Some(&jwt),
            Some(&json!({ "key": "soft_cap" })),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/agent_config_set",
            &maint,
            Some(&jwt),
            Some(&set),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["soft_cap"], 4, "{body}");
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/agent_config_set",
            &maint,
            Some(&jwt),
            Some(&json!({ "key": "subscriptions.claude.default_model", "value": "nope" })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("unknown model"),
        "{body}"
    );

    // Maintainer: lands, but can't approve.
    let (status, body) = c
        .rpc(
            &maint,
            None,
            &root,
            "approve",
            json!({ "lane": "c1", "actor": "human:x" }),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("approve needs owner"),
        "{body}"
    );
    let (status, landed) = c
        .rpc(&maint, None, &root, "land", json!({ "lane": "c1" }))
        .await;
    assert_eq!(status, 200, "{landed}");
    assert!(landed["error"].is_null(), "{landed}");

    // Per-repo override: maint is only a viewer in `other`.
    let (status, body) = c.rpc(&maint, None, &other, "lanes", Value::Null).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = c
        .rpc(&maint, None, &other, "lane_new", lane_new("m1"))
        .await;
    assert_eq!(status, 403, "{body}");

    // General chat uses host permissions and the same chat-start gate.
    // Target overrides also apply to watches, which allow later sends.
    let general = Path::new(pons_api::chat::general::GENERAL_ID);
    let (status, opened) = c.rpc(&viewer, None, general, "chat_open", json!({})).await;
    assert_eq!(status, 200, "{opened}");
    assert_eq!(opened["result"]["status"]["general"], true);
    for (method, params) in [
        ("chat_send", json!({ "text": "hi" })),
        ("general_send", json!({ "repo": root, "text": "hi" })),
        (
            "general_watch",
            json!({ "repos": [root], "instructions": "watch" }),
        ),
    ] {
        let (status, body) = c.rpc(&contrib, None, general, method, params).await;
        assert_eq!(status, 403, "{method}: {body}");
    }
    for role in [Role::Viewer, Role::Contributor] {
        set_role(&p("maint"), role, Some(&other)).unwrap();
        for (method, params) in [
            ("general_send", json!({ "repo": other, "text": "hi" })),
            (
                "general_watch",
                json!({ "repos": ["other"], "instructions": "watch" }),
            ),
        ] {
            let (status, body) = c.rpc(&maint, None, general, method, params).await;
            assert_eq!(status, 403, "{role} in target repo, {method}: {body}");
        }
    }
    set_role(&p("maint"), Role::Viewer, Some(&other)).unwrap();
    let (status, watched) = c
        .rpc(
            &maint,
            None,
            general,
            "general_watch",
            json!({ "repos": [root], "instructions": "watch", "by": "human:spoofed" }),
        )
        .await;
    assert_eq!(status, 200, "{watched}");
    assert_eq!(watched["result"]["by"], "human:maint");
    let (status, body) = c
        .rpc(
            &maint,
            None,
            general,
            "general_unwatch",
            json!({ "all": true }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = c
        .rpc(
            &owner,
            None,
            general,
            "chat_send",
            json!({ "text": "file", "attachments": [{ "path": "/etc/passwd" }] }),
        )
        .await;
    assert_eq!(
        status, 400,
        "general chat refuses remote local-file paths: {body}"
    );

    // Decisions (L116): anyone may read them; the rest needs what chat_send
    // does. The person is the principal, and an agent isn't one.
    let decision =
        json!({ "question": "Pay?", "options": [{ "label": "Yes" }, { "label": "No" }] });
    let add = json!({ "decisions": [decision], "by": "agent:general-chat" });
    for (method, params) in [
        ("chat_decision_add", add.clone()),
        ("chat_decision_withdraw", json!({ "ids": [1] })),
        ("chat_decision_mark", json!({ "id": 1, "answer": "Yes" })),
        ("chat_decision_answer", json!({ "id": 1, "option": "Yes" })),
        ("chat_decision_dismiss", json!({ "id": 1 })),
    ] {
        for token in [&viewer, &contrib] {
            let (status, body) = c.rpc(token, None, general, method, params.clone()).await;
            assert_eq!(status, 403, "{method}: {body}");
        }
    }
    let (status, body) = c.rpc(&maint, None, general, "chat_decision_add", add).await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = c
        .rpc(&viewer, None, general, "chat_decisions", json!({}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"][0]["question"], "Pay?", "{body}");
    for (method, params) in [
        (
            "chat_decision_answer",
            json!({ "id": 1, "option": "Yes", "by": "agent:x" }),
        ),
        ("chat_decision_dismiss", json!({ "id": 1, "by": "agent:x" })),
    ] {
        let (_, body) = c.rpc(&maint, None, general, method, params).await;
        assert!(
            body["error"].as_str().unwrap().contains("only a person"),
            "{method}: {body}"
        );
    }
    let (status, body) = c
        .rpc(
            &maint,
            None,
            general,
            "chat_decision_dismiss",
            json!({ "id": 1, "by": "human:spoofed", "via": { "client": "desktop", "pid": 1 } }),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["closed_by"], "human:maint", "{body}");
    // Which client (L138) is the token's, whatever the request claims.
    let via = &body["result"]["closed_via"];
    assert_eq!(via["client"], "remote", "{body}");
    assert_eq!(via["checked"], true, "{body}");
    assert_eq!(via["said"], "desktop", "{body}");
    assert_eq!(via["device"], "maint", "{body}");
    assert!(
        via["token"].is_string() && via.get("pid").is_none(),
        "{body}"
    );

    // A change set spanning both repos can't be used to land in `other`.
    let member = |repo: &Path, name: &str| pons_core::sets::SetMember {
        repo: repo.to_string_lossy().into_owned(),
        repo_name: name.to_owned(),
        lane: "x1".to_owned(),
        change_id: None,
        commit_id: None,
        pr_url: None,
    };
    let set = pons_core::sets::create(pons_core::sets::ChangeSet {
        id: pons_core::sets::new_id(),
        name: "cross".to_owned(),
        intent: "both repos".to_owned(),
        status: Default::default(),
        created_at: 0,
        landed_at: None,
        members: vec![member(&root, "repo"), member(&other, "other")],
    })
    .unwrap();
    let jwt = c.assertion(None);
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/set_land",
            &maint,
            Some(&jwt),
            Some(&json!({ "set": set.id })),
        )
        .await;
    assert_eq!(
        status, 403,
        "a per-repo viewer can't land through a set: {body}"
    );
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/set_status",
            &maint,
            Some(&jwt),
            Some(&json!({ "set": set.id })),
        )
        .await;
    assert_eq!(status, 200, "reading the set is fine: {body}");

    // Tasks (#79): reading needs read; creating a root task is a write;
    // splitting starts agents (unscoped needs more than a contributor);
    // landing a task lands.
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/tasks",
            &viewer,
            Some(&jwt),
            Some(&json!({ "repo": root })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/task_new",
            &viewer,
            Some(&jwt),
            Some(&json!({ "repo": root, "goal": "viewer's tree" })),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("needs contributor"),
        "{body}"
    );
    let (status, created) = c
        .http(
            "POST",
            "/v1/op/task_new",
            &contrib,
            Some(&jwt),
            Some(&json!({ "repo": root, "goal": "contributor's tree" })),
        )
        .await;
    assert_eq!(status, 200, "{created}");
    let task = created["result"]["id"].as_str().unwrap().to_owned();
    // Recorded as the token, not a claimed actor.
    assert_eq!(
        created["result"]["created_by"], "human:contrib",
        "{created}"
    );
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/task_split",
            &contrib,
            Some(&jwt),
            Some(&json!({ "repo": root, "task": task, "tasks": [{ "goal": "unscoped work" }] })),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(body["error"].as_str().unwrap().contains("scoped"), "{body}");
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/task_land",
            &contrib,
            Some(&jwt),
            Some(&json!({ "repo": root, "task": task })),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/task_new",
            &maint,
            Some(&jwt),
            Some(&json!({ "repo": other, "goal": "not here" })),
        )
        .await;
    assert_eq!(status, 403, "a per-repo viewer can't create tasks: {body}");
    let (status, body) = c
        .http(
            "POST",
            "/v1/op/task_status",
            &viewer,
            Some(&jwt),
            Some(&json!({ "repo": root, "task": task })),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["result"]["status"], "planning", "{body}");

    // Owner approves, recorded as the token's name.
    let (status, lane) = c.rpc(&owner, None, &root, "lane_new", lane_new("o1")).await;
    assert_eq!(status, 200, "{lane}");
    let lane_path = PathBuf::from(lane["result"]["path"].as_str().unwrap());
    std::fs::write(lane_path.join("o1.md"), "from the owner\n").unwrap();
    let (_, snap) = c
        .rpc(&owner, None, &root, "snapshot", json!({ "lane": "o1" }))
        .await;
    assert!(snap["error"].is_null(), "{snap}");
    let (status, approval) = c
        .rpc(
            &owner,
            None,
            &root,
            "approve",
            json!({ "lane": "o1", "actor": "human:someone-else" }),
        )
        .await;
    assert_eq!(status, 200, "{approval}");
    assert_eq!(approval["result"]["actor"]["name"], "owner", "{approval}");

    // The token scope caps the role: an owner with a write token can't approve.
    let (status, body) = c
        .rpc(
            &capped,
            None,
            &root,
            "approve",
            json!({ "lane": "o1", "actor": "human:x" }),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("capped by a write token"),
        "{body}"
    );
    let (status, body) = c
        .rpc(&capped, None, &root, "lane_new", lane_new("cap1"))
        .await;
    assert_eq!(status, 200, "{body}");

    // Email principals from verified JWTs: the device token is only the
    // credential (and the cap); the person's role decides.
    let alice = Some("Alice@Example.com");
    let (status, me) = c
        .http(
            "GET",
            "/v1/whoami",
            &device,
            Some(&c.assertion(alice)),
            None,
        )
        .await;
    assert_eq!(status, 200, "{me}");
    assert_eq!(me["principal"], "email:alice@example.com");
    assert_eq!(me["effective"], "maintainer");
    assert_eq!(me["name"], "device");
    let (status, lane) = c
        .rpc(&device, alice, &root, "lane_new", lane_new("e1"))
        .await;
    assert_eq!(status, 200, "{lane}");
    assert_eq!(
        lane["result"]["provenance"]["actor"]["name"], "alice@example.com",
        "{lane}"
    );
    let lane_path = PathBuf::from(lane["result"]["path"].as_str().unwrap());
    std::fs::write(lane_path.join("e1.md"), "from alice\n").unwrap();
    let (_, snap) = c
        .rpc(&device, alice, &root, "snapshot", json!({ "lane": "e1" }))
        .await;
    assert!(snap["error"].is_null(), "{snap}");
    let (status, body) = c
        .rpc(
            &device,
            alice,
            &root,
            "approve",
            json!({ "lane": "e1", "actor": "human:x" }),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    let (status, approval) = c
        .rpc(
            &device,
            Some("bob@example.com"),
            &root,
            "approve",
            json!({ "lane": "e1", "actor": "human:x" }),
        )
        .await;
    assert_eq!(status, 200, "{approval}");
    assert_eq!(
        approval["result"]["actor"]["name"], "bob@example.com",
        "{approval}"
    );
    // No entry: `*` (viewer).
    let (status, body) = c
        .rpc(
            &device,
            Some("carol@example.com"),
            &root,
            "lane_new",
            lane_new("e2"),
        )
        .await;
    assert_eq!(status, 403, "{body}");

    // Permission changes apply without restarting ponsd.
    set_role(&p("viewer"), Role::Contributor, None).unwrap();
    let (status, body) = c
        .rpc(&viewer, None, &root, "lane_new", lane_new("v2"))
        .await;
    assert_eq!(status, 200, "{body}");

    child.kill().await.unwrap();
}
