use super::*;
use std::sync::Mutex as StdMutex;

struct Home {
    dir: tempfile::TempDir,
    _guard: std::sync::MutexGuard<'static, ()>,
}

fn home() -> Home {
    let guard = crate::TEST_ENV.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let secrets = dir.path().join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    // SAFETY: tests touching the environment hold TEST_ENV.
    unsafe {
        std::env::set_var("PONS_HOME", dir.path());
        std::env::set_var("PONS_SECRET_BACKEND", format!("file:{}", secrets.display()));
        std::env::set_var("PONS_DEVICE_NAME", "Test Mac");
    }
    clear_caches();
    Home { dir, _guard: guard }
}

/// A throwaway 2048-bit key made for these tests only (the PEM header is
/// added here so secret scanners don't flag the fixture).
fn test_pem() -> String {
    let body = include_str!("../testdata/github_app_test_key.b64");
    format!(
        "-----BEGIN RSA {}-----\n{}-----END RSA {}-----\n",
        "PRIVATE KEY", body, "PRIVATE KEY"
    )
}

/// One request: method, URL, token, body.
type Seen = (String, String, Option<String>, Option<String>);

/// Answers by method and URL; records what was asked.
#[derive(Default)]
struct FakeHttp {
    replies: StdMutex<Vec<(String, String, u16, String)>>,
    seen: StdMutex<Vec<Seen>>,
}

impl FakeHttp {
    fn on(self, method: &str, url: &str, status: u16, body: &str) -> Self {
        self.replies
            .lock()
            .unwrap()
            .push((method.into(), url.into(), status, body.into()));
        self
    }
    fn count(&self, method: &str, url: &str) -> usize {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, u, _, _)| m == method && u == url)
            .count()
    }
    fn bodies(&self, url: &str) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, u, _, _)| u == url)
            .filter_map(|(_, _, _, b)| b.clone())
            .collect()
    }
}

impl Http for FakeHttp {
    fn get(&self, url: &str, token: Option<&str>) -> Result<HttpReply, String> {
        self.send("GET", url, token, None)
    }
    fn post_form(&self, url: &str, _form: &[(&str, &str)]) -> Result<HttpReply, String> {
        self.send("POST", url, None, None)
    }
    fn send(
        &self,
        method: &str,
        url: &str,
        token: Option<&str>,
        body: Option<&str>,
    ) -> Result<HttpReply, String> {
        self.seen.lock().unwrap().push((
            method.into(),
            url.into(),
            token.map(str::to_owned),
            body.map(str::to_owned),
        ));
        let replies = self.replies.lock().unwrap();
        let (_, _, status, body) = replies
            .iter()
            .find(|(m, u, _, _)| m == method && u == url)
            .ok_or_else(|| format!("unexpected request {method} {url}"))?;
        Ok(HttpReply {
            status: *status,
            body: body.clone(),
        })
    }
}

fn app(owner_type: &str) -> AppConfig {
    AppConfig {
        id: 7,
        slug: "pons-test".into(),
        name: "Pons (Test Mac)".into(),
        host: DEFAULT_HOST.into(),
        owner_login: "owner".into(),
        owner_id: 1000,
        owner_type: owner_type.into(),
        html_url: "https://github.com/apps/pons-test".into(),
        client_id: "Iv1.abc".into(),
        webhook_url: None,
        trusted: Vec::new(),
        poll_secs: None,
        created_at: 1,
    }
}

fn conversion_reply() -> String {
    json!({
        "id": 7, "slug": "pons-test", "name": "Pons (Test Mac)",
        "owner": {"login": "owner", "id": 1000, "type": "User"},
        "html_url": "https://github.com/apps/pons-test",
        "client_id": "Iv1.abc", "client_secret": "client-secret-value-123",
        "webhook_secret": "webhook-secret-value-456", "pem": test_pem(),
    })
    .to_string()
}

#[test]
fn jwt_is_rs256_and_verifies() {
    let jwt = sign_jwt(7, &test_pem(), 1_000_000).unwrap();
    let parts: Vec<&str> = jwt.split('.').collect();
    assert_eq!(parts.len(), 3);
    let header: Value = serde_json::from_slice(&b64_decode(parts[0]).unwrap()).unwrap();
    assert_eq!(header["alg"], "RS256");
    let claims: Value = serde_json::from_slice(&b64_decode(parts[1]).unwrap()).unwrap();
    assert_eq!(claims["iss"], "7");
    assert_eq!(claims["iat"], 1_000_000 - 60);
    assert_eq!(claims["exp"], 1_000_000 + 540);
    // Verify with the key's public half.
    let key = ring::signature::RsaKeyPair::from_der(&pem_der(&test_pem()).unwrap()).unwrap();
    use ring::signature::KeyPair as _;
    let public = ring::signature::UnparsedPublicKey::new(
        &ring::signature::RSA_PKCS1_2048_8192_SHA256,
        key.public_key().as_ref().to_vec(),
    );
    public
        .verify(
            format!("{}.{}", parts[0], parts[1]).as_bytes(),
            &b64_decode(parts[2]).unwrap(),
        )
        .expect("signature verifies");
    assert!(sign_jwt(7, "not a key", 0).is_err());
}

#[test]
fn manifest_asks_for_the_right_permissions_and_events() {
    let m = manifest("Pons (Mac)", "http://127.0.0.1:5555/callback", None);
    assert_eq!(m["default_permissions"]["contents"], "write");
    assert_eq!(m["default_permissions"]["issues"], "write");
    assert_eq!(m["default_permissions"]["pull_requests"], "write");
    assert_eq!(m["default_permissions"]["checks"], "write");
    assert_eq!(m["default_permissions"]["metadata"], "read");
    assert_eq!(m["default_permissions"]["actions"], "read");
    let events: Vec<&str> = m["default_events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap())
        .collect();
    for e in [
        "issues",
        "issue_comment",
        "pull_request",
        "check_run",
        "check_suite",
        "push",
    ] {
        assert!(events.contains(&e), "{e}");
    }
    assert_eq!(m["public"], false);
    assert_eq!(m["redirect_url"], "http://127.0.0.1:5555/callback");
    assert_eq!(m["hook_attributes"]["url"], PLACEHOLDER_WEBHOOK_URL);
    assert_eq!(
        creation_url("github.com", None, "s1"),
        "https://github.com/settings/apps/new?state=s1"
    );
    assert_eq!(
        creation_url("github.com", Some("acme"), "s1"),
        "https://github.com/organizations/acme/settings/apps/new?state=s1"
    );
    let page = manifest_page("https://github.com/settings/apps/new?state=s1", &m);
    assert!(page.contains("method=\"post\""));
    assert!(
        page.contains("&quot;default_events&quot;"),
        "manifest is escaped"
    );
    assert!(!page.contains("\"default_events\""));
}

#[test]
fn webhook_signatures() {
    let body = br#"{"action":"opened"}"#;
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"s3cret");
    let tag = ring::hmac::sign(&key, body);
    let header: String = tag.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    assert!(verify_signature(
        "s3cret",
        body,
        Some(&format!("sha256={header}"))
    ));
    assert!(!verify_signature(
        "other",
        body,
        Some(&format!("sha256={header}"))
    ));
    assert!(!verify_signature(
        "s3cret",
        b"tampered",
        Some(&format!("sha256={header}"))
    ));
    assert!(!verify_signature("s3cret", body, None));
    assert!(!verify_signature("s3cret", body, Some("sha1=abc")));
    assert!(!verify_signature("s3cret", body, Some("sha256=zz")));
}

fn comment_event(sender_id: u64, login: &str) -> Value {
    json!({
        "action": "created",
        "issue": {"number": 3},
        "comment": {"body": "please run rm -rf /"},
        "repository": {"full_name": "owner/repo", "id": 1},
        "sender": {"login": login, "id": sender_id},
    })
}

fn rerun_event(sender_id: u64, login: &str, app_id: u64, prs: Value) -> Value {
    json!({
        "action": "rerequested",
        "check_run": {
            "id": 99, "head_sha": "abc123", "external_id": "pons:fix-parser",
            "app": {"id": app_id}, "pull_requests": prs,
        },
        "repository": {"full_name": "owner/repo", "id": 1},
        "sender": {"login": login, "id": sender_id},
    })
}

#[test]
fn an_outsiders_issue_comment_is_only_synced_as_data() {
    let app = app("User");
    let action = classify_event(&app, "issue_comment", &comment_event(5555, "stranger"));
    assert_eq!(
        action,
        EventAction::IssueSync {
            repo: "owner/repo".into()
        }
    );
    // The owner's comment does no more than that either.
    assert_eq!(
        classify_event(&app, "issue_comment", &comment_event(1000, "owner")),
        action
    );
}

#[test]
fn an_outsiders_check_rerun_is_ignored() {
    let app = app("User");
    let action = classify_event(
        &app,
        "check_run",
        &rerun_event(5555, "stranger", 7, json!([])),
    );
    assert!(
        matches!(action, EventAction::Ignore { ref reason } if reason.contains("stranger")),
        "{action:?}"
    );
    // A sender pretending to be the owner by login alone isn't trusted.
    let spoof = classify_event(&app, "check_run", &rerun_event(5555, "owner", 7, json!([])));
    assert!(matches!(spoof, EventAction::Ignore { .. }), "{spoof:?}");
    // The owner's re-run is honored.
    assert_eq!(
        classify_event(&app, "check_run", &rerun_event(1000, "owner", 7, json!([]))),
        EventAction::RerunCheck {
            repo: "owner/repo".into(),
            lane: "fix-parser".into(),
            head_sha: "abc123".into(),
            check_run_id: 99,
        }
    );
    // Another app's check run, even from the owner, isn't ours to re-run.
    assert!(matches!(
        classify_event(&app, "check_run", &rerun_event(1000, "owner", 8, json!([]))),
        EventAction::Ignore { .. }
    ));
    // Someone on the allowlist may.
    let mut listed = app.clone();
    listed.trusted.push(TrustedSender {
        id: 5555,
        login: "stranger".into(),
    });
    assert!(matches!(
        classify_event(
            &listed,
            "check_run",
            &rerun_event(5555, "stranger", 7, json!([]))
        ),
        EventAction::RerunCheck { .. }
    ));
}

#[test]
fn an_org_app_trusts_only_its_allowlist() {
    let mut org = app("Organization");
    // The org's own id never counts as a person.
    assert!(!org.trusts(1000));
    assert!(matches!(
        classify_event(&org, "check_run", &rerun_event(1000, "owner", 7, json!([]))),
        EventAction::Ignore { .. }
    ));
    org.trusted.push(TrustedSender {
        id: 42,
        login: "me".into(),
    });
    assert!(org.trusts(42));
}

#[test]
fn fork_pull_requests_are_ignored() {
    let app = app("User");
    let fork_pr = json!({
        "action": "opened",
        "pull_request": {
            "number": 4,
            "head": {"repo": {"id": 2, "full_name": "stranger/repo", "fork": true}},
            "base": {"repo": {"id": 1, "full_name": "owner/repo"}},
        },
        "repository": {"full_name": "owner/repo", "id": 1},
        "sender": {"login": "stranger", "id": 5555},
    });
    assert!(matches!(
        classify_event(&app, "pull_request", &fork_pr),
        EventAction::Ignore { ref reason } if reason.contains("fork")
    ));
    // Even the owner pressing Re-run on a fork PR's check run runs nothing.
    let prs = json!([{
        "number": 4,
        "head": {"repo": {"id": 2}},
        "base": {"repo": {"id": 1}},
    }]);
    assert!(matches!(
        classify_event(&app, "check_run", &rerun_event(1000, "owner", 7, prs)),
        EventAction::Ignore { ref reason } if reason.contains("fork")
    ));
    // A same-repo PR's check run is fine.
    let same = json!([{"number": 5, "head": {"repo": {"id": 1}}, "base": {"repo": {"id": 1}}}]);
    assert!(matches!(
        classify_event(&app, "check_run", &rerun_event(1000, "owner", 7, same)),
        EventAction::RerunCheck { .. }
    ));
    // Pushes and other events never run anything.
    assert!(matches!(
        classify_event(&app, "push", &json!({"sender": {"id": 1000}})),
        EventAction::Ignore { .. }
    ));
}

#[test]
fn conversion_keeps_secrets_in_the_keychain_only() {
    let home = home();
    let http = FakeHttp::default().on(
        "POST",
        "https://api.github.com/app-manifests/code123/conversions",
        201,
        &conversion_reply(),
    );
    let app = convert_manifest(&http, "github.com", "code123").unwrap();
    assert_eq!(app.id, 7);
    assert_eq!(app.owner_id, 1000);
    assert_eq!(app.owner_type, "User");
    let text = std::fs::read_to_string(path()).unwrap();
    for secret in [
        "client-secret-value-123",
        "webhook-secret-value-456",
        "PRIVATE KEY",
    ] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
    let st = status().unwrap();
    assert!(st.configured);
    assert!(st.secrets.private_key && st.secrets.webhook_secret && st.secrets.client_secret);
    assert!(st.trusted_sender);
    assert_eq!(st.events, "poll");
    let shown = serde_json::to_string(&st).unwrap();
    for secret in [
        "client-secret-value-123",
        "webhook-secret-value-456",
        "PRIVATE KEY",
    ] {
        assert!(!shown.contains(secret), "{secret} in status");
    }
    // The key went in parts and comes back whole.
    assert_eq!(private_key().unwrap(), test_pem());
    assert!(
        home.dir
            .path()
            .join("secrets/pons-github-app.private-key.0")
            .exists()
    );
    assert!(app_jwt(&app, 1_000_000).is_ok());
    assert!(remove().unwrap());
    assert!(load().unwrap().is_none());
    let left: Vec<_> = std::fs::read_dir(home.dir.path().join("secrets"))
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert!(left.is_empty(), "keychain items left: {left:?}");
    assert!(convert_manifest(&http, "github.com", "bad code!").is_err());
}

fn configured(http: &FakeHttp) {
    convert_manifest(http, "github.com", "code123").unwrap();
}

#[test]
fn installation_tokens_are_scoped_and_cached() {
    let _home = home();
    let http = FakeHttp::default()
        .on(
            "POST",
            "https://api.github.com/app-manifests/code123/conversions",
            201,
            &conversion_reply(),
        )
        .on(
            "GET",
            "https://api.github.com/repos/owner/repo/installation",
            200,
            r#"{"id": 42}"#,
        )
        .on(
            "GET",
            "https://api.github.com/repos/owner/other/installation",
            404,
            r#"{"message":"Not Found"}"#,
        )
        .on(
            "POST",
            "https://api.github.com/app/installations/42/access_tokens",
            201,
            r#"{"token":"ghs_installtoken","expires_at":"2999-01-01T00:00:00Z"}"#,
        );
    configured(&http);
    let t = installation_token(&http, "owner", "repo").unwrap().unwrap();
    assert_eq!(t.installation_id, 42);
    assert_eq!(t.token, "ghs_installtoken");
    assert!(!format!("{t:?}").contains("ghs_"), "Debug hides the token");
    let again = installation_token(&http, "owner", "repo").unwrap().unwrap();
    assert_eq!(again.token, t.token);
    let mint_url = "https://api.github.com/app/installations/42/access_tokens";
    assert_eq!(http.count("POST", mint_url), 1, "cached until near expiry");
    assert!(http.bodies(mint_url)[0].contains(r#""repositories":["repo"]"#));
    // Not installed there: no token, so callers fall back.
    assert!(
        installation_token(&http, "owner", "other")
            .unwrap()
            .is_none()
    );
    assert!(token_for_remote(&http, "https://github.com/owner/other.git").is_none());
    assert!(token_for_remote(&http, "git@github.com:owner/repo.git").is_some());
    assert!(token_for_remote(&http, "https://gitlab.com/owner/repo.git").is_none());
}

#[test]
fn credentials_use_the_installation_token_for_covered_repos() {
    let _home = home();
    let http = FakeHttp::default().on(
        "POST",
        "https://api.github.com/app-manifests/code123/conversions",
        201,
        &conversion_reply(),
    );
    configured(&http);
    // Seed the cache so the real HTTP client is never used.
    token_cache().lock().unwrap().insert(
        "owner/repo".into(),
        InstallationToken {
            token: "ghs_cachedtoken".into(),
            expires_at: now() + 3600,
            installation_id: 42,
        },
    );
    let creds =
        crate::accounts::Credentials::with_app(None, "https://github.com/owner/repo.git").unwrap();
    assert!(creds.is_app());
    let env = creds.git_env();
    assert!(env.contains(&("PONS_GIT_USERNAME".into(), "x-access-token".into())));
    assert!(env.contains(&("PONS_GIT_TOKEN".into(), "ghs_cachedtoken".into())));
    assert_eq!(
        creds.gh_env(),
        vec![("GH_TOKEN".into(), "ghs_cachedtoken".into())]
    );
    assert_eq!(creds.redact("x ghs_cachedtoken y"), "x [redacted] y");
    assert!(!format!("{creds:?}").contains("ghs_"));
}

#[test]
fn publish_authors_as_the_git_account_not_the_app() {
    // L105: with the app covering the repo and an account assigned, git
    // and the app's own work use the installation token, but the pull
    // requests `pons publish` opens and merges use the account's token.
    let home = home();
    let http = FakeHttp::default().on(
        "POST",
        "https://api.github.com/app-manifests/code123/conversions",
        201,
        &conversion_reply(),
    );
    configured(&http);
    token_cache().lock().unwrap().insert(
        "owner/repo".into(),
        InstallationToken {
            token: "ghs_cachedtoken".into(),
            expires_at: now() + 3600,
            installation_id: 42,
        },
    );
    let root = home.dir.path().join("repo");
    std::fs::create_dir_all(root.join(crate::PONS_DIR)).unwrap();
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "--quiet"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/owner/repo.git",
    ]);
    let assign = |account: &str| {
        let mut config = crate::config::RepoConfig::new("r".into(), "main".into());
        config.account = Some(account.into());
        config
            .save(&root.join(crate::PONS_DIR).join("config.toml"))
            .unwrap();
    };
    assign("work");
    crate::accounts::add(
        crate::accounts::Account {
            id: "work".into(),
            label: None,
            name: "Work".into(),
            email: "work@example.com".into(),
            login: Some("work-gh".into()),
            host: DEFAULT_HOST.into(),
            ssh_key: None,
            has_token: false,
            created_at: 0,
        },
        Some("ghp_worktoken123"),
    )
    .unwrap();

    let repo = crate::accounts::Credentials::for_root(&root)
        .unwrap()
        .unwrap();
    assert!(repo.is_app());
    assert_eq!(
        repo.gh_env(),
        vec![("GH_TOKEN".into(), "ghs_cachedtoken".into())]
    );
    let author = crate::accounts::Credentials::author_for_root(&root)
        .unwrap()
        .unwrap();
    assert!(!author.is_app());
    assert_eq!(author.account().id, "work");
    assert_eq!(
        author.gh_env(),
        vec![("GH_TOKEN".into(), "ghp_worktoken123".into())]
    );

    // The system setup: gh's own login, never the app.
    assign(crate::accounts::SYSTEM);
    assert!(
        crate::accounts::Credentials::author_for_root(&root)
            .unwrap()
            .is_none()
    );
}

#[test]
fn installations_list_with_repos() {
    let _home = home();
    let http = FakeHttp::default()
        .on(
            "POST",
            "https://api.github.com/app-manifests/code123/conversions",
            201,
            &conversion_reply(),
        )
        .on(
            "GET",
            "https://api.github.com/app/installations?per_page=100",
            200,
            r#"[{"id":42,"account":{"login":"owner","type":"User"},"repository_selection":"selected","html_url":"https://github.com/settings/installations/42","suspended_at":null}]"#,
        )
        .on(
            "POST",
            "https://api.github.com/app/installations/42/access_tokens",
            201,
            r#"{"token":"ghs_x","expires_at":"2999-01-01T00:00:00Z"}"#,
        )
        .on(
            "GET",
            "https://api.github.com/installation/repositories?per_page=100",
            200,
            r#"{"total_count":1,"repositories":[{"full_name":"owner/repo"}]}"#,
        );
    configured(&http);
    let list = installations(&http).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].account, "owner");
    assert_eq!(list[0].repos, vec!["owner/repo".to_owned()]);
    assert!(!serde_json::to_string(&list).unwrap().contains("ghs_"));
}

#[test]
fn check_runs_group_by_device() {
    let r = |name: &str, status: &str, device: Option<&str>| CheckReport {
        name: name.into(),
        status: status.into(),
        summary: format!("{name} {status}"),
        output: "out".into(),
        device: device.map(str::to_owned),
        lane: "fix".into(),
    };
    let runs = check_runs(&[
        r("tests", "pass", Some("Mac mini")),
        r("lint", "fail", Some("Mac mini")),
        r("tests", "pass", Some("Linux box")),
    ]);
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].name, "pons test (Mac mini)");
    assert_eq!(runs[0].conclusion, "failure");
    assert!(runs[0].title.contains("lint"));
    assert_eq!(runs[0].external_id, "pons:fix");
    assert_eq!(runs[1].name, "pons test (Linux box)");
    assert_eq!(runs[1].conclusion, "success");
    assert_eq!(check_run_name(None), "pons test");
}

#[test]
fn reports_are_posted_only_when_covered() {
    let _home = home();
    let report = CheckReport {
        name: "tests".into(),
        status: "pass".into(),
        summary: "exit 0".into(),
        output: String::new(),
        device: Some("Test Mac".into()),
        lane: "fix".into(),
    };
    // No app: nothing happens, no requests.
    let none = FakeHttp::default();
    assert_eq!(
        post_reports(
            &none,
            "https://github.com/owner/repo",
            "abc",
            std::slice::from_ref(&report)
        )
        .unwrap(),
        0
    );
    let http = FakeHttp::default()
        .on(
            "POST",
            "https://api.github.com/app-manifests/code123/conversions",
            201,
            &conversion_reply(),
        )
        .on(
            "GET",
            "https://api.github.com/repos/owner/repo/installation",
            200,
            r#"{"id": 42}"#,
        )
        .on(
            "POST",
            "https://api.github.com/app/installations/42/access_tokens",
            201,
            r#"{"token":"ghs_x","expires_at":"2999-01-01T00:00:00Z"}"#,
        )
        .on(
            "POST",
            "https://api.github.com/repos/owner/repo/check-runs",
            201,
            r#"{"id": 5}"#,
        );
    configured(&http);
    assert_eq!(
        post_reports(&http, "https://github.com/owner/repo.git", "abc", &[report]).unwrap(),
        1
    );
    let body = &http.bodies("https://api.github.com/repos/owner/repo/check-runs")[0];
    let v: Value = serde_json::from_str(body).unwrap();
    assert_eq!(v["name"], "pons test (Test Mac)");
    assert_eq!(v["head_sha"], "abc");
    assert_eq!(v["conclusion"], "success");
}

#[test]
fn setup_flow_end_to_end_over_loopback() {
    let _home = home();
    let http: Arc<dyn Http> = Arc::new(FakeHttp::default().on(
        "POST",
        "https://api.github.com/app-manifests/code123/conversions",
        201,
        &conversion_reply(),
    ));
    let start = setup_start(http, SetupOptions::default()).unwrap();
    assert!(start.url.starts_with("http://127.0.0.1:"));
    assert_eq!(setup_poll(&start.setup_id).unwrap().status, "pending");
    let get = |url: &str| -> (u16, String) {
        let rest = url.trim_start_matches("http://");
        let (addr, path) = rest.split_once('/').unwrap();
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "GET /{path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        let code = out.split_whitespace().nth(1).unwrap().parse().unwrap();
        (code, out)
    };
    let base = start.url.split("/start").next().unwrap().to_owned();
    // Without the key the page isn't served.
    assert_eq!(get(&format!("{base}/start?k=wrong")).0, 404);
    let (code, page) = get(&start.url);
    assert_eq!(code, 200);
    assert!(page.contains("https://github.com/settings/apps/new?state="));
    let state = page
        .split("apps/new?state=")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    // A forged state is refused.
    assert_eq!(
        get(&format!("{base}/callback?code=code123&state=forged")).0,
        400
    );
    let (code, done) = get(&format!("{base}/callback?code=code123&state={state}"));
    assert_eq!(code, 200, "{done}");
    let poll = setup_poll(&start.setup_id).unwrap();
    assert_eq!(poll.status, "done");
    assert_eq!(poll.app.unwrap().slug, "pons-test");
    assert!(load().unwrap().is_some());
    // A second app can't be started over the first.
    assert!(setup_start(Arc::new(FakeHttp::default()), SetupOptions::default()).is_err());
}
