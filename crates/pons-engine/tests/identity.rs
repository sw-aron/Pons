//! Commit identity (#179): an open repo commits as whoever git would use in
//! that repo (its own config first, then global), picks up config edits
//! without being reopened, and an assigned Pons git account still wins.
//! Its own test binary because it points `$PONS_HOME` and git's global
//! config at temp files.

use std::path::Path;
use std::process::Command;

use pons_core::accounts::{self, Account};
use pons_core::{Actor, Provenance};
use pons_engine::PonsRepo;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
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

fn prov() -> Provenance {
    Provenance {
        actor: Actor::agent("claude", None),
        thread: None,
    }
}

/// Land one edit in a fresh lane and return the trunk tip's
/// `author / committer`.
async fn land_edit(repo: &PonsRepo, root: &Path, n: usize) -> String {
    let lane = format!("edit-{n}");
    let view = repo.lane_new(&lane, "edit app", prov()).await.unwrap();
    std::fs::write(
        Path::new(&view.lane.path).join("app.txt"),
        format!("edit {n}\n"),
    )
    .unwrap();
    repo.land(&lane).await.unwrap();
    git(
        root,
        &["log", "-1", "--format=%an <%ae> / %cn <%ce>", "main"],
    )
}

#[tokio::test]
async fn identity_follows_repo_and_global_git_config() {
    let tmp = tempfile::tempdir().unwrap();
    let global = tmp.path().join("gitconfig");
    std::fs::write(
        &global,
        "[user]\n\tname = Global Person\n\temail = global@example.test\n",
    )
    .unwrap();
    // SAFETY: the only test in this binary, before anything reads them.
    unsafe {
        std::env::set_var("PONS_HOME", tmp.path().join("pons-home"));
        std::env::set_var(
            "PONS_SECRET_BACKEND",
            format!("file:{}", tmp.path().join("secrets").display()),
        );
        std::env::set_var("GIT_CONFIG_GLOBAL", &global);
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
    }

    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    std::fs::write(root.join("app.txt"), "one\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();

    // Global config.
    let id = repo.commit_identity().unwrap();
    assert_eq!(
        (id.name.as_str(), id.email.as_str(), id.source.as_str()),
        ("Global Person", "global@example.test", "global-config")
    );
    assert_eq!(id.origin.as_deref(), Some(global.to_str().unwrap()));
    assert_eq!(
        land_edit(&repo, &root, 1).await,
        "Global Person <global@example.test> / Global Person <global@example.test>"
    );

    // The repo's own config wins, and applies to the open repo at once.
    git(&root, &["config", "user.name", "Repo Person"]);
    git(&root, &["config", "user.email", "repo@example.test"]);
    let account = repo.account().unwrap();
    assert_eq!(account.source, "system");
    let id = account.identity.unwrap();
    assert_eq!(
        (id.name.as_str(), id.email.as_str(), id.source.as_str()),
        ("Repo Person", "repo@example.test", "repo-config")
    );
    assert!(
        id.origin.as_deref().unwrap().ends_with("config"),
        "{:?}",
        id.origin
    );
    assert_eq!(
        land_edit(&repo, &root, 2).await,
        "Repo Person <repo@example.test> / Repo Person <repo@example.test>"
    );

    // Back to global, then the global identity changes (the CI incident in
    // #179): the open repo follows without being reopened.
    git(&root, &["config", "--unset", "user.name"]);
    git(&root, &["config", "--unset", "user.email"]);
    std::fs::write(
        &global,
        "[user]\n\tname = Restored Owner\n\temail = restored-owner@example.test\n",
    )
    .unwrap();
    assert_eq!(
        land_edit(&repo, &root, 3).await,
        "Restored Owner <restored-owner@example.test> / Restored Owner <restored-owner@example.test>"
    );

    // An `includeIf` in the global config that matches this repo counts as
    // what git would use there.
    // Git reads `\\` in its config as an escape, so paths there use `/`.
    let slashed = |p: &Path| pons_platform::paths::to_slash(p);
    let work = tmp.path().join("work.gitconfig");
    std::fs::write(&work, "[user]\n\temail = included@example.test\n").unwrap();
    std::fs::write(
        &global,
        format!(
            "[user]\n\tname = Restored Owner\n\temail = restored-owner@example.test\n[includeIf \"gitdir:{}/\"]\n\tpath = {}\n",
            slashed(repo.root()),
            slashed(&work)
        ),
    )
    .unwrap();
    let id = repo.commit_identity().unwrap();
    assert_eq!(id.email, "included@example.test");
    assert_eq!(id.origin.as_deref(), Some(slashed(&work).as_str()));
    // Editing only the included file is noticed too.
    std::fs::write(&work, "[user]\n\temail = included-2@example.test\n").unwrap();
    assert_eq!(
        repo.commit_identity().unwrap().email,
        "included-2@example.test"
    );

    // An assigned Pons git account still wins over git config.
    git(&root, &["config", "user.email", "repo@example.test"]);
    accounts::add(
        Account {
            id: "work".into(),
            label: None,
            name: "Work Person".into(),
            email: "work@acme.test".into(),
            login: Some("work-person".into()),
            host: "github.com".into(),
            ssh_key: None,
            has_token: false,
            created_at: 0,
        },
        None,
    )
    .unwrap();
    // Adding the first account made it the default, which the open repo
    // picks up as well.
    let id = repo.commit_identity().unwrap();
    assert_eq!(
        (id.email.as_str(), id.source.as_str(), id.origin.as_deref()),
        ("work@acme.test", "account", Some("work"))
    );
    let set = repo.set_account(Some("system".into())).unwrap();
    assert_eq!(set.identity.unwrap().email, "repo@example.test");
    repo.set_account(Some("work".into())).unwrap();
    assert_eq!(
        land_edit(&repo, &root, 4).await,
        "Work Person <work@acme.test> / Work Person <work@acme.test>"
    );

    // A reopened repo (ponsd restarting) agrees.
    drop(repo);
    let repo = PonsRepo::open(&root).unwrap();
    assert_eq!(repo.commit_identity().unwrap().source, "account");
}
