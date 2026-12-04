use super::*;
use pons_core::accounts::{Account, Http, HttpReply};
use pons_core::github_app;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

const ACCOUNT_TOKEN: &str = "ghp_publish_test_account";
const APP_TOKEN: &str = "ghs_publish_test_app";

struct FakeHttp;

impl Http for FakeHttp {
    fn get(&self, url: &str, token: Option<&str>) -> Result<HttpReply, String> {
        self.send("GET", url, token, None)
    }

    fn post_form(&self, _: &str, _: &[(&str, &str)]) -> Result<HttpReply, String> {
        panic!("unexpected form request")
    }

    fn send(
        &self,
        method: &str,
        url: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<HttpReply, String> {
        let (status, body) = match (method, url) {
            ("POST", "https://api.github.com/app-manifests/test/conversions") => {
                let key =
                    include_str!("../../../../pons-core/src/testdata/github_app_test_key.b64");
                let pem = format!(
                    "-----BEGIN RSA {}-----\n{key}-----END RSA {}-----\n",
                    "PRIVATE KEY", "PRIVATE KEY"
                );
                (
                    201,
                    json!({
                        "id": 7, "slug": "test", "name": "Test App", "pem": pem,
                        "owner": {"login": "owner", "id": 1, "type": "User"}
                    }),
                )
            }
            ("GET", "https://api.github.com/repos/owner/repo/installation") => {
                (200, json!({"id": 42}))
            }
            ("POST", "https://api.github.com/app/installations/42/access_tokens") => (
                201,
                json!({"token": APP_TOKEN, "expires_at": "2999-01-01T00:00:00Z"}),
            ),
            _ => panic!("unexpected request {method} {url}"),
        };
        Ok(HttpReply {
            status,
            body: body.to_string(),
        })
    }
}

// Run in a child so account storage, App caches and inherited credentials
// are isolated from other API tests, without mutating the process environment.
#[test]
fn publish_credentials_and_errors() {
    const CHILD: &str = "PONS_TEST_PUBLISH_AUTH_CHILD";
    if std::env::var_os(CHILD).is_some() {
        exercise_credentials();
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::fs::create_dir(home.path().join("secrets")).unwrap();
    let fake = home.path().join("gh");
    std::fs::write(
        &fake,
        r#"#!/bin/sh
set -eu
test "${GH_TOKEN:-none}" = "$(cat expected)" || { echo 'wrong credential' >&2; exit 1; }
case "$1 $2" in
  'pr create'|'pr merge')
    test -z "${GITHUB_TOKEN:-}${GH_ENTERPRISE_TOKEN:-}${GITHUB_ENTERPRISE_TOKEN:-}" || exit 2 ;;
esac
case "$(cat mode)" in
  logged-out) echo 'To get started with GitHub CLI, please run: gh auth login' >&2; exit 1 ;;
  rejected) echo "HTTP 401 Bad credentials: $GH_TOKEN" >&2; exit 1 ;;
esac
echo "https://github.com/owner/repo/pull/1/${GH_TOKEN:-system}"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "publish::tests::auth::publish_credentials_and_errors",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("HOME", home.path())
        .env("PONS_HOME", home.path())
        .env(
            "PONS_SECRET_BACKEND",
            format!("file:{}", home.path().join("secrets").display()),
        )
        .env("PONS_GH", fake)
        .env("PONS_TEST_FORBID_REAL_AGENTS", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GH_TOKEN", APP_TOKEN)
        .env("GITHUB_TOKEN", "inherited-app-token")
        .env("GH_ENTERPRISE_TOKEN", "inherited-enterprise-app-token")
        .env("GITHUB_ENTERPRISE_TOKEN", "inherited-enterprise-fallback")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn exercise_credentials() {
    let root = std::path::PathBuf::from(std::env::var_os("PONS_HOME").unwrap()).join("repo");
    std::fs::create_dir_all(root.join(pons_core::PONS_DIR)).unwrap();
    for args in [
        vec!["init", "--quiet"],
        vec![
            "remote",
            "add",
            "origin",
            "https://github.com/owner/repo.git",
        ],
    ] {
        assert!(
            Command::new("git")
                .args(args)
                .current_dir(&root)
                .output()
                .unwrap()
                .status
                .success()
        );
    }
    // Populate the real App cache using fake HTTP; gh_for must then use it.
    github_app::convert_manifest(&FakeHttp, "github.com", "test").unwrap();
    github_app::installation_token(&FakeHttp, "owner", "repo")
        .unwrap()
        .unwrap();
    for (id, token) in [("work", Some(ACCOUNT_TOKEN)), ("no-token", None)] {
        pons_core::accounts::add(
            Account {
                id: id.into(),
                label: None,
                name: "Person".into(),
                email: "person@example.com".into(),
                login: Some("person".into()),
                host: "github.com".into(),
                ssh_key: None,
                has_token: false,
                created_at: 0,
            },
            token,
        )
        .unwrap();
    }
    let assign = |id: &str| {
        let mut config = pons_core::config::RepoConfig::new("test".into(), "main".into());
        config.account = Some(id.into());
        config
            .save(&root.join(pons_core::PONS_DIR).join("config.toml"))
            .unwrap();
    };
    let expect = |token: &str, mode: &str| {
        std::fs::write(root.join("expected"), token).unwrap();
        std::fs::write(root.join("mode"), mode).unwrap();
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for (id, token) in [
                ("work", ACCOUNT_TOKEN),
                ("system", "none"),
                ("no-token", "none"),
            ] {
                assign(id);
                expect(token, "ok");
                let url = gh_create(&root, "main", "branch", "title", "body")
                    .await
                    .unwrap();
                assert!(!url.contains(ACCOUNT_TOKEN) && !url.contains(APP_TOKEN));
                if id == "work" {
                    assert!(url.contains("[redacted]"), "{url}");
                } else {
                    assert!(url.ends_with("system"), "{url}");
                }
                gh_merge(&root, 1, "title", "body", "sha").await.unwrap();

                // Read/edit and issue calls retain App auth, with redacted stdout.
                expect(APP_TOKEN, "ok");
                for args in [
                    ["pr", "view"],
                    ["pr", "edit"],
                    ["issue", "list"],
                    ["issue", "comment"],
                ] {
                    let out = gh_for(&root, args.map(str::to_owned).to_vec(), "test")
                        .await
                        .unwrap();
                    assert!(
                        out.contains("[redacted]") && !out.contains(APP_TOKEN),
                        "{out}"
                    );
                }
            }

            assign("system");
            expect("none", "logged-out");
            for result in [
                gh_create(&root, "main", "branch", "title", "body")
                    .await
                    .map(|_| ()),
                gh_merge(&root, 1, "title", "body", "sha").await,
            ] {
                let error = result.unwrap_err();
                assert!(error.contains("not the Pons GitHub App"), "{error}");
                assert!(
                    error.contains("pons account login") && error.contains("gh auth login"),
                    "{error}"
                );
            }

            assign("work");
            expect(ACCOUNT_TOKEN, "rejected");
            for result in [
                gh_create(&root, "main", "branch", "title", "body")
                    .await
                    .map(|_| ()),
                gh_merge(&root, 1, "title", "body", "sha").await,
            ] {
                let error = result.unwrap_err();
                assert!(error.contains("pons account login --id work"), "{error}");
                assert!(
                    error.contains("[redacted]") && !error.contains(ACCOUNT_TOKEN),
                    "{error}"
                );
            }
            expect(APP_TOKEN, "rejected");
            let error = gh_for(&root, vec!["issue".into(), "list".into()], "test")
                .await
                .unwrap_err();
            assert!(
                error.contains("[redacted]") && !error.contains(APP_TOKEN),
                "{error}"
            );
            assert!(!error.contains("pons account login"), "{error}");
        });
}
