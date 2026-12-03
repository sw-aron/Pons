//! A repo's git account: commit identity on landings, and pushes and
//! fetches run with the account's credentials (a bare repo stands in for
//! GitHub). Its own test binary because it points `$PONS_HOME` at a temp dir.

use std::path::Path;
use std::process::Command;

use pons_core::accounts::{self, Account};
use pons_core::{Actor, Provenance};
use pons_engine::PonsRepo;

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

#[tokio::test]
async fn landings_use_the_repo_account() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("pons-home");
    let secrets = tmp.path().join("secrets");
    std::fs::create_dir_all(&secrets).unwrap();
    // SAFETY: the only test in this binary.
    unsafe {
        std::env::set_var("PONS_HOME", &home);
        std::env::set_var("PONS_SECRET_BACKEND", format!("file:{}", secrets.display()));
    }
    accounts::add(
        Account {
            id: "work".into(),
            label: Some("Acme".into()),
            name: "Work Person".into(),
            email: "work@acme.test".into(),
            login: Some("work-person".into()),
            host: "github.com".into(),
            ssh_key: None,
            has_token: false,
            created_at: 0,
        },
        Some("ghp_worktoken_never_logged"),
    )
    .unwrap();
    // The first account became the default; make the repo opt in explicitly.
    accounts::set_default(None).unwrap();

    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("app.txt"), "one\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let origin = tmp.path().join("origin.git");
    git(
        tmp.path(),
        &[
            "init",
            "--quiet",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(
        &root,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&root, &["push", "--quiet", "-u", "origin", "main"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();

    assert_eq!(repo.account().unwrap().source, "system");
    assert!(repo.set_account(Some("gone".into())).is_err());
    let set = repo.set_account(Some("work".into())).unwrap();
    assert_eq!(set.source, "repo");
    assert_eq!(set.account.unwrap().login.as_deref(), Some("work-person"));
    let config = std::fs::read_to_string(root.join(".pons/config.toml")).unwrap();
    assert!(config.contains("account = \"work\""), "{config}");
    assert!(!config.contains("ghp_"), "{config}");

    // Land (which pushes trunk) as the account.
    let view = repo
        .lane_new(
            "edit",
            "edit app",
            Provenance {
                actor: Actor::agent("claude", None),
                thread: None,
            },
        )
        .await
        .unwrap();
    std::fs::write(Path::new(&view.lane.path).join("app.txt"), "one\ntwo\n").unwrap();
    repo.land("edit").await.unwrap();
    let who = git(
        &origin,
        &["log", "-1", "--format=%an <%ae> / %cn <%ce>", "main"],
    );
    assert_eq!(
        who,
        "Work Person <work@acme.test> / Work Person <work@acme.test>"
    );

    // Fetch through the account's helper works too.
    repo.fetch().await.unwrap();
    // A reopened repo (the daemon restarting) keeps the account.
    drop(repo);
    let repo = PonsRepo::open(&root).unwrap();
    assert_eq!(repo.account().unwrap().account.unwrap().id, "work");

    // Back to the global setup.
    let system = repo.set_account(Some("system".into())).unwrap();
    assert!(system.account.is_none());
    let cleared = repo.set_account(None).unwrap();
    assert_eq!(cleared.source, "system", "no default account");
}
