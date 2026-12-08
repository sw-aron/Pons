//! M5 agent controls against real git repos: checkpoints and undo, secret
//! scanning at land, and handoff notes.

use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::{Actor, Provenance};
use pons_engine::{Error, LandOptions, PonsRepo};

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

/// A repo on `main` with `app.txt` and, if given, a `pons.toml`.
async fn fixture(pons_toml: Option<&str>) -> (tempfile::TempDir, PathBuf, PonsRepo) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    // Git for Windows checks files out with CRLF unless told not to.
    git(&root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("app.txt"), "one\ntwo\n").unwrap();
    if let Some(toml) = pons_toml {
        std::fs::write(root.join("pons.toml"), toml).unwrap();
    }
    git(&root, &["add", "."]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    (tmp, root, repo)
}

fn agent(name: &str) -> Provenance {
    Provenance {
        actor: Actor::agent(name, Some("claude-opus-5-5".into())),
        thread: None,
    }
}

fn read(dir: &Path, file: &str) -> Option<String> {
    std::fs::read_to_string(dir.join(file)).ok()
}

#[tokio::test]
async fn undo_restores_a_checkpoint_and_is_itself_undoable() {
    let (_tmp, _root, repo) = fixture(None).await;
    let lane = repo.lane_new("a", "edit app", agent("a")).await.unwrap();
    let dir = PathBuf::from(&lane.lane.path);

    std::fs::write(dir.join("app.txt"), "one\ntwo\nthree\n").unwrap();
    let first = repo.snapshot(Some("a")).await.unwrap();
    assert!(first.changed);
    std::fs::write(dir.join("app.txt"), "broken\n").unwrap();
    std::fs::write(dir.join("junk.txt"), "junk\n").unwrap();
    let second = repo.snapshot(Some("a")).await.unwrap();

    let list = repo.checkpoints("a").await.unwrap();
    assert!(list.checkpoints.len() >= 3, "{:#?}", list.checkpoints);
    assert!(list.checkpoints[0].current);
    assert_eq!(list.checkpoints[0].commit_id, second.commit_id);
    assert!(
        list.checkpoints
            .iter()
            .any(|c| c.commit_id == first.commit_id),
        "the earlier snapshot is a checkpoint"
    );
    let files: Vec<_> = list.checkpoints[0].files.iter().map(|f| &f.path).collect();
    assert_eq!(files, ["app.txt", "junk.txt"]);
    assert!(list.checkpoints[0].summary.contains("added junk.txt"));
    assert!(list.checkpoints[0].time > 0);

    // Default: back to the previous state.
    let undone = repo.undo("a", None).await.unwrap();
    assert_eq!(undone.restored, first.commit_id);
    assert_eq!(undone.previous_commit_id, second.commit_id);
    assert_eq!(read(&dir, "app.txt").unwrap(), "one\ntwo\nthree\n");
    assert_eq!(read(&dir, "junk.txt"), None);
    assert_eq!(repo.lane("a").await.unwrap().files.len(), 1);

    // The undo is a new snapshot, so it can be undone too.
    let redone = repo.undo("a", None).await.unwrap();
    assert_eq!(redone.restored, second.commit_id);
    assert_eq!(read(&dir, "app.txt").unwrap(), "broken\n");
    assert_eq!(read(&dir, "junk.txt").unwrap(), "junk\n");

    // --to a prefix, all the way back to the empty change.
    let oldest = repo.checkpoints("a").await.unwrap();
    let start = oldest.checkpoints.last().unwrap().commit_id.clone();
    repo.undo("a", Some(&start[..10])).await.unwrap();
    assert_eq!(read(&dir, "app.txt").unwrap(), "one\ntwo\n");
    assert!(repo.lane("a").await.unwrap().files.is_empty());
    assert!(matches!(
        repo.undo("a", Some("zzzzzzzz")).await,
        Err(Error::Invalid(_))
    ));

    // Unrecorded edits are snapshotted before undoing, so they're a checkpoint too.
    std::fs::write(dir.join("unsaved.txt"), "keep me\n").unwrap();
    repo.undo("a", None).await.unwrap();
    assert_eq!(read(&dir, "unsaved.txt"), None);
    repo.undo("a", None).await.unwrap();
    assert_eq!(read(&dir, "unsaved.txt").unwrap(), "keep me\n");
    repo.land("a").await.unwrap();
}

#[tokio::test]
async fn undo_after_sync_keeps_trunk_changes() {
    let (_tmp, _root, repo) = fixture(None).await;
    let a = repo.lane_new("a", "a", agent("a")).await.unwrap();
    let b = repo.lane_new("b", "b", agent("b")).await.unwrap();
    let a_dir = PathBuf::from(&a.lane.path);
    let b_dir = PathBuf::from(&b.lane.path);
    std::fs::write(a_dir.join("a.txt"), "v1\n").unwrap();
    repo.snapshot(Some("a")).await.unwrap();
    std::fs::write(a_dir.join("a.txt"), "v2\n").unwrap();
    repo.snapshot(Some("a")).await.unwrap();

    std::fs::write(b_dir.join("b.txt"), "from b\n").unwrap();
    repo.land("b").await.unwrap();
    repo.sync(Some("a")).await.unwrap();
    assert_eq!(read(&a_dir, "b.txt").unwrap(), "from b\n");

    let list = repo.checkpoints("a").await.unwrap();
    let v1 = list
        .checkpoints
        .iter()
        .rev()
        .find(|c| c.files.iter().any(|f| f.path == "a.txt"))
        .unwrap()
        .commit_id
        .clone();
    let undone = repo.undo("a", Some(&v1)).await.unwrap();
    assert!(!undone.has_conflict);
    assert_eq!(read(&a_dir, "a.txt").unwrap(), "v1\n");
    assert_eq!(
        read(&a_dir, "b.txt").unwrap(),
        "from b\n",
        "trunk's newer commit isn't reverted"
    );
    assert!(repo.lane("a").await.unwrap().on_trunk_tip);
}

const AWS_KEY: &str = "AKIAQ3EGTX7PLMNB2KZD";

#[tokio::test]
async fn secrets_block_landing_until_waived() {
    let (_tmp, root, repo) = fixture(Some("[secrets]\nallow = [\"fixtures/**\"]\n")).await;
    let lane = repo.lane_new("s", "add config", agent("s")).await.unwrap();
    let dir = PathBuf::from(&lane.lane.path);
    std::fs::write(
        dir.join("config.env"),
        format!("REGION=eu\nAWS_ACCESS_KEY_ID={AWS_KEY}\n"),
    )
    .unwrap();
    std::fs::create_dir(dir.join("fixtures")).unwrap();
    std::fs::write(
        dir.join("fixtures/fake.pem"),
        "-----BEGIN OPENSSH PRIVATE KEY-----\n",
    )
    .unwrap();

    let scan = repo.scan_secrets("s").await.unwrap();
    assert_eq!(scan.findings.len(), 1, "{scan:#?}");
    assert_eq!(scan.findings[0].location(), "config.env:2");
    assert_eq!(scan.findings[0].kind, "AWS access key");
    assert_eq!(scan.allowed.len(), 1, "fixtures are allowed by pons.toml");

    let review = repo.review("s").await.unwrap();
    assert!(!review.ready);
    assert_eq!(review.secrets.len(), 1);
    assert!(
        review.blockers.iter().any(|b| b.contains("config.env:2")),
        "{:?}",
        review.blockers
    );

    let err = repo.land("s").await.unwrap_err();
    assert!(matches!(err, Error::SecretsFound { .. }), "{err}");
    let message = err.to_string();
    assert!(message.contains("config.env:2"), "{message}");
    assert!(message.contains("AWS access key"), "{message}");
    assert!(message.contains("AKIA…"), "redacted prefix: {message}");
    assert!(
        !message.contains(AWS_KEY),
        "never prints the secret: {message}"
    );
    assert!(!message.contains(&AWS_KEY[4..]), "{message}");
    let main_before = git(&root, &["rev-parse", "main"]);

    // A waiver for another line doesn't help.
    let wrong = LandOptions {
        allow_secrets: vec!["config.env:1".into()],
        ..Default::default()
    };
    assert!(repo.land_with("s", &wrong).await.is_err());
    assert_eq!(git(&root, &["rev-parse", "main"]), main_before);

    let waived = LandOptions {
        allow_secrets: vec!["config.env:2".into()],
        ..Default::default()
    };
    let landed = repo.land_with("s", &waived).await.unwrap();
    assert_eq!(git(&root, &["rev-parse", "main"]), landed.commit_id);
}

#[tokio::test]
async fn handoff_notes_round_trip_and_show_in_review() {
    let (_tmp, _root, repo) = fixture(None).await;
    let lane = repo.lane_new("n", "parser work", agent("n")).await.unwrap();
    assert!(lane.note.is_none());
    assert!(repo.note("n").unwrap().is_none());

    let note = repo
        .set_note(
            "n",
            "Done: tokenizer. Next: error recovery. Gotcha: tests need LANG=C.",
            "agent:claude@claude-opus-5-5",
        )
        .unwrap();
    assert_eq!(note.actor, "agent:claude@claude-opus-5-5");
    assert_eq!(note.change_id, lane.lane.change_id);
    assert!(note.updated_at > 0);
    assert_eq!(repo.note("n").unwrap(), Some(note.clone()));

    std::fs::write(PathBuf::from(&lane.lane.path).join("p.txt"), "p\n").unwrap();
    let review = repo.review("n").await.unwrap();
    assert_eq!(review.view.note.as_ref().unwrap().text, note.text);
    let json = serde_json::to_value(&review).unwrap();
    assert_eq!(json["note"]["text"], note.text.as_str());
    let shown = serde_json::to_value(repo.lane("n").await.unwrap()).unwrap();
    assert_eq!(shown["note"]["actor"], "agent:claude@claude-opus-5-5");

    assert!(repo.set_note("n", "  ", "agent:claude").is_err());
    assert!(repo.set_note("missing", "x", "agent:claude").is_err());
    assert!(repo.clear_note("n").unwrap());
    assert!(!repo.clear_note("n").unwrap());
    let shown = serde_json::to_value(repo.lane("n").await.unwrap()).unwrap();
    assert!(shown["note"].is_null(), "null when unset: {shown}");

    // Removing the lane removes its note.
    repo.set_note("n", "bye", "human:me").unwrap();
    repo.lane_remove("n").await.unwrap();
    repo.lane_new("n", "again", agent("n")).await.unwrap();
    assert!(repo.note("n").unwrap().is_none());
}
