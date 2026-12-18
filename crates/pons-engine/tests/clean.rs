//! Build output cleanup in finished lanes, against real git repos in temp
//! directories: what goes, what stays, symlinks, and the private folder.
//! Unix only: Windows refuses cleanup (it has no `openat`).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use pons_core::{Actor, Provenance};
use pons_engine::{LANE_PRIVATE_DIR, PonsRepo};

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    lanes: PathBuf,
    outside: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A repo whose `.gitignore` ignores the usual build output, with a
/// tracked `build/` (not ignored) and an ignored `dist/` holding a
/// force-added tracked file.
fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    let lanes = tmp.path().join("lanes");
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    write(&root.join(".gitignore"), "target\nnode_modules/\ndist/\n");
    write(&root.join("app.txt"), "one\n");
    write(&root.join("build/keep.txt"), "tracked, not ignored\n");
    write(&root.join("dist/pinned.txt"), "tracked although ignored\n");
    git(&root, &["add", "."]);
    git(&root, &["add", "-f", "dist/pinned.txt"]);
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    write(&outside.join("precious.txt"), "not the lane's\n");
    write(
        &outside.join("node_modules/dep.js"),
        "not the lane's either\n",
    );
    Fixture {
        _tmp: tmp,
        root,
        lanes,
        outside,
    }
}

async fn init(f: &Fixture) -> PonsRepo {
    let mut repo = PonsRepo::init(&f.root).await.unwrap();
    repo.set_lanes_dir(&f.lanes).unwrap();
    repo
}

fn agent() -> Provenance {
    Provenance {
        actor: Actor::agent("claude", Some("claude-opus-5-5".into())),
        thread: None,
    }
}

/// Build output the way a build leaves it.
fn build_in(lane: &Path) {
    write(&lane.join("target/debug/app"), &"x".repeat(4096));
    write(&lane.join("target/CACHEDIR.TAG"), "Signature: cargo\n");
    write(&lane.join("web/node_modules/dep/package.json"), "{}\n");
    write(&lane.join("web/node_modules/dep/index.js"), "module\n");
    write(&lane.join("dist/bundle.js"), "bundle\n");
    write(&lane.join("build/out.o"), "object\n");
}

/// Plan a lane's cleanup the way Pons does: its checked root, the repo's list.
fn plan_lane(repo: &PonsRepo, lane: &str) -> (pons_engine::LaneRoot, pons_engine::CleanPlan) {
    plan_with(repo, lane, &repo.config().lane_clean_paths())
}

fn plan_with(
    repo: &PonsRepo,
    lane: &str,
    rules: &[String],
) -> (pons_engine::LaneRoot, pons_engine::CleanPlan) {
    let root = repo.lane_root(lane).unwrap();
    let plan = pons_engine::lane_clean_plan(&root, rules);
    (root, plan)
}

/// Check, move out and delete, as a cleanup does: what was deleted, and
/// what stayed (in the lane or the trash) with why.
fn clean(
    repo: &PonsRepo,
    lane: &str,
    root: &pons_engine::LaneRoot,
    plan: &pons_engine::CleanPlan,
) -> pons_engine::TakeOut {
    let (ready, mut left) = pons_engine::lane_clean_recheck(root, &plan.items);
    let out = pons_engine::lane_clean_take_out(root, &ready);
    left.extend(out.left);
    let (deleted, kept) = pons_engine::lane_clean_delete(root, out.taken);
    left.extend(kept);
    assert!(pons_engine::empty_trash(&repo.lanes_dir(), lane).is_empty());
    pons_engine::TakeOut {
        taken: deleted,
        left,
    }
}

fn paths(items: &[pons_engine::CleanItem]) -> Vec<String> {
    let mut paths: Vec<String> = items.iter().map(|i| i.path.clone()).collect();
    paths.sort();
    paths
}

#[tokio::test]
async fn landed_lane_loses_only_its_build_output() {
    let f = fixture();
    let repo = init(&f).await;
    let view = repo.lane_new("done", "a change", agent()).await.unwrap();
    let lane = PathBuf::from(&view.lane.path);
    write(&lane.join("app.txt"), "two\n");
    build_in(&lane);
    write(
        &lane.join(LANE_PRIVATE_DIR).join("report.md"),
        "for the owner\n",
    );

    // Before landing, the edit is unlanded work.
    let state = repo.lane_clean_state("done").await.unwrap();
    assert!(!state.landed);
    assert!(
        state.blocker.as_deref().unwrap().contains("unlanded work"),
        "{state:?}"
    );

    repo.land("done").await.unwrap();
    let state = repo.lane_clean_state("done").await.unwrap();
    assert!(state.landed, "{state:?}");
    assert_eq!(state.blocker, None);

    let (root, plan) = plan_lane(&repo, "done");
    let items = plan.items.clone();
    // Only what Cargo and npm create; never the folders themselves.
    assert_eq!(
        paths(&items),
        vec![
            "target/CACHEDIR.TAG",
            "target/debug",
            "web/node_modules/dep"
        ]
    );
    let debug = items.iter().find(|i| i.path == "target/debug").unwrap();
    assert_eq!(debug.bytes, 4096);

    let out = pons_engine::lane_clean_take_out(&root, &items);
    assert_eq!(out.taken.len(), 3, "{out:?}");
    assert!(out.left.is_empty(), "{out:?}");
    // Out of the lane at once, deleted with the trash.
    assert!(!lane.join("target/debug").exists());
    assert!(!lane.join("target/CACHEDIR.TAG").exists());
    assert!(!lane.join("web/node_modules/dep").exists());
    assert!(f.lanes.join(".pons-trash").exists());
    assert!(pons_engine::empty_trash(&repo.lanes_dir(), "done").is_empty());
    assert!(!f.lanes.join(".pons-trash").exists());

    // Source, tracked files, other output and the private folder stay.
    assert_eq!(
        std::fs::read_to_string(lane.join("app.txt")).unwrap(),
        "two\n"
    );
    assert!(lane.join("build/keep.txt").exists());
    assert!(lane.join("build/out.o").exists());
    assert!(lane.join("dist/pinned.txt").exists());
    assert!(lane.join("dist/bundle.js").exists());
    assert!(lane.join(LANE_PRIVATE_DIR).join("report.md").exists());
    // And the lane still has nothing unlanded.
    let state = repo.lane_clean_state("done").await.unwrap();
    assert_eq!(state.blocker, None);

    repo.record_lane_cleaned("done", &state.change_id).unwrap();
    assert_eq!(repo.lane_cleaned_at("done"), Some(state.change_id));
}

/// The owner's rule: cleanup deletes only what the build tool creates
/// inside its folder. Notes, reports or anything else someone put in
/// `target/` (or `node_modules/`) survive, wherever they sit.
#[tokio::test]
async fn stray_files_in_target_survive_cleanup() {
    let f = fixture();
    let repo = init(&f).await;
    let view = repo.lane_new("strays", "a change", agent()).await.unwrap();
    let lane = PathBuf::from(&view.lane.path);
    write(&lane.join("app.txt"), "two\n");
    repo.land("strays").await.unwrap();

    // What Cargo makes, for the host and a cross target.
    write(&lane.join("target/debug/deps/libapp.rlib"), "rlib\n");
    write(&lane.join("target/release/app"), "bin\n");
    write(
        &lane.join("target/debug/incremental/app-1/s-1/dep-graph.bin"),
        "g\n",
    );
    write(
        &lane.join("target/aarch64-apple-darwin/release/app"),
        "bin\n",
    );
    write(&lane.join("target/doc/app/index.html"), "<html>\n");
    write(&lane.join("target/tmp/scratch"), "tmp\n");
    write(&lane.join("target/.rustc_info.json"), "{}\n");
    write(&lane.join("target/CACHEDIR.TAG"), "Signature: cargo\n");
    // What someone else put there.
    write(&lane.join("target/review.md"), "a private review\n");
    write(
        &lane.join("target/security-review/findings.md"),
        "findings\n",
    );
    write(
        &lane.join("target/aarch64-apple-darwin/notes.txt"),
        "cross notes\n",
    );
    write(&lane.join("target/design.md"), "the design\n");
    write(&lane.join("web/node_modules/NOTES.md"), "why these deps\n");
    write(
        &lane.join("web/node_modules/stray-dir/todo.txt"),
        "no package.json\n",
    );
    write(&lane.join("web/node_modules/left-pad/package.json"), "{}\n");

    let (root, plan) = plan_lane(&repo, "strays");
    let items = plan.items.clone();
    assert_eq!(
        paths(&items),
        vec![
            "target/.rustc_info.json",
            "target/CACHEDIR.TAG",
            "target/aarch64-apple-darwin/release",
            "target/debug",
            "target/doc",
            "target/release",
            "target/tmp",
            "web/node_modules/left-pad",
        ]
    );
    let out = clean(&repo, "strays", &root, &plan);
    assert!(out.left.is_empty(), "{out:?}");

    for gone in [
        "target/debug",
        "target/release",
        "target/aarch64-apple-darwin/release",
        "target/doc",
        "target/tmp",
        "target/.rustc_info.json",
        "target/CACHEDIR.TAG",
        "web/node_modules/left-pad",
    ] {
        assert!(!lane.join(gone).exists(), "{gone} should be gone");
    }
    for (kept, text) in [
        ("target/review.md", "a private review\n"),
        ("target/security-review/findings.md", "findings\n"),
        ("target/aarch64-apple-darwin/notes.txt", "cross notes\n"),
        ("target/design.md", "the design\n"),
        ("web/node_modules/NOTES.md", "why these deps\n"),
        ("web/node_modules/stray-dir/todo.txt", "no package.json\n"),
    ] {
        assert_eq!(
            std::fs::read_to_string(lane.join(kept)).unwrap(),
            text,
            "{kept} must survive"
        );
    }

    // A rule never names a whole folder, so even a repo's own list can't
    // make cleanup take `target/` itself.
    assert!(
        repo.set_lane_cleanup(None, Some(vec!["target".into()]), false)
            .is_err()
    );
    assert!(
        plan_with(&repo, "strays", &["target".to_owned()])
            .1
            .items
            .is_empty()
    );
}

/// Entries holding a tracked file stay, even when a rule names them.
#[tokio::test]
async fn tracked_files_are_never_cleaned() {
    let f = fixture();
    let repo = init(&f).await;
    let view = repo.lane_new("tracked", "a change", agent()).await.unwrap();
    let lane = PathBuf::from(&view.lane.path);
    write(&lane.join("app.txt"), "two\n");
    repo.land("tracked").await.unwrap();
    write(&lane.join("dist/bundle.js"), "bundle\n");
    write(&lane.join("build/out.o"), "object\n");
    let rules = ["dist/*".to_owned(), "build/*".to_owned()];
    let (_, plan) = plan_with(&repo, "tracked", &rules);
    // dist/pinned.txt is tracked; build/ isn't ignored at all.
    assert_eq!(paths(&plan.items), vec!["dist/bundle.js"]);
}

#[tokio::test]
async fn unlanded_and_conflicted_lanes_are_left_alone() {
    let f = fixture();
    let repo = init(&f).await;
    repo.lane_new("wip", "not done", agent()).await.unwrap();
    let wip = f.lanes.join("wip");
    write(&wip.join("new.txt"), "unlanded\n");
    let state = repo.lane_clean_state("wip").await.unwrap();
    assert!(
        state.blocker.as_deref().unwrap().contains("unlanded work"),
        "{state:?}"
    );

    // Two lanes edit the same line; the second conflicts when it lands.
    repo.lane_new("a", "a", agent()).await.unwrap();
    repo.lane_new("b", "b", agent()).await.unwrap();
    write(&f.lanes.join("a/app.txt"), "from a\n");
    write(&f.lanes.join("b/app.txt"), "from b\n");
    repo.land("a").await.unwrap();
    assert!(repo.land("b").await.is_err());
    let state = repo.lane_clean_state("b").await.unwrap();
    assert_eq!(state.blocker.as_deref(), Some("it has conflicts"));

    // A fresh lane with nothing in it hasn't landed (`--finished` skips it).
    repo.lane_new("fresh", "nothing yet", agent())
        .await
        .unwrap();
    let state = repo.lane_clean_state("fresh").await.unwrap();
    assert!(!state.landed);
    assert_eq!(state.blocker, None);
}

#[cfg(unix)]
#[tokio::test]
async fn symlinks_are_never_followed() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    let repo = init(&f).await;
    let view = repo.lane_new("links", "links", agent()).await.unwrap();
    let lane = PathBuf::from(&view.lane.path);
    write(&lane.join("app.txt"), "two\n");
    repo.land("links").await.unwrap();
    // `target` is a link out of the lane (ignored by name, so not a change).
    symlink(&f.outside, lane.join("target")).unwrap();
    // A real node_modules holding a package and links out of the lane, one
    // named like a package manager's folder.
    write(&lane.join("web/node_modules/real/package.json"), "{}\n");
    symlink(&f.outside, lane.join("web/node_modules/escape")).unwrap();
    symlink(&f.outside, lane.join("web/node_modules/.pnpm")).unwrap();
    // A link to a folder that has a node_modules in it.
    symlink(&f.outside, lane.join("linked")).unwrap();

    let (root, plan) = plan_lane(&repo, "links");
    assert_eq!(paths(&plan.items), vec!["web/node_modules/real"]);
    clean(&repo, "links", &root, &plan);

    assert!(!lane.join("web/node_modules/real").exists());
    assert!(lane.join("web/node_modules/escape").is_symlink());
    assert!(lane.join("web/node_modules/.pnpm").is_symlink());
    // The links themselves and everything they point at are untouched.
    assert!(lane.join("target").is_symlink());
    assert!(lane.join("linked").is_symlink());
    assert!(f.outside.join("precious.txt").exists());
    assert!(f.outside.join("node_modules/dep.js").exists());
}

#[tokio::test]
async fn private_folder_is_ignored_and_never_cleaned() {
    let f = fixture();
    let repo = init(&f).await;
    let view = repo.lane_new("notes", "notes", agent()).await.unwrap();
    let lane = PathBuf::from(&view.lane.path);
    let private = lane.join(LANE_PRIVATE_DIR);
    assert!(private.join(".gitignore").exists(), "made with the lane");

    // Notes there are no change, for jj or git, even a `target` inside it
    // and even if its .gitignore is gone (the base ignores still cover it).
    write(&private.join("review.md"), "private\n");
    write(&private.join("target/old-report.md"), "private too\n");
    assert!(repo.lane("notes").await.unwrap().files.is_empty());
    assert_eq!(git(&lane, &["status", "--porcelain"]), "");
    std::fs::remove_file(private.join(".gitignore")).unwrap();
    assert!(repo.lane("notes").await.unwrap().files.is_empty());

    let (_, plan) = plan_with(
        &repo,
        "notes",
        &["target/*".to_owned(), ".pons-private/*".to_owned()],
    );
    assert!(
        plan.items
            .iter()
            .all(|i| !i.path.starts_with(LANE_PRIVATE_DIR)),
        "{plan:?}"
    );
    assert!(private.join("target/old-report.md").exists());

    // Nor is it cloned into new lanes from a main checkout that has one.
    write(&f.root.join(LANE_PRIVATE_DIR).join("mine.md"), "main's\n");
    let next = repo.lane_new("next", "next", agent()).await.unwrap();
    assert!(
        !Path::new(&next.lane.path)
            .join(LANE_PRIVATE_DIR)
            .join("mine.md")
            .exists()
    );
}

#[tokio::test]
async fn cleanup_settings_round_trip() {
    let f = fixture();
    let repo = init(&f).await;
    let config = repo
        .set_lane_cleanup(
            Some(false),
            Some(vec![" target/debug/ ".into(), "".into()]),
            false,
        )
        .unwrap();
    assert!(!config.lane_clean_auto);
    assert_eq!(config.lane_clean_paths(), vec!["target/debug"]);
    assert!(
        repo.set_lane_cleanup(None, Some(vec!["../x".into()]), false)
            .is_err()
    );
    let config = repo.set_lane_cleanup(None, None, true).unwrap();
    assert_eq!(config.lane_clean, None);
    assert!(
        config
            .lane_clean_paths()
            .contains(&"node_modules/.bin".to_owned())
    );
}

/// A landed lane with a build's worth of output, ready to plan.
async fn landed(f: &Fixture, repo: &PonsRepo, name: &str) -> PathBuf {
    let view = repo.lane_new(name, "a change", agent()).await.unwrap();
    let lane = PathBuf::from(&view.lane.path);
    write(&lane.join("app.txt"), &format!("{name}\n"));
    repo.land(name).await.unwrap();
    let _ = f;
    build_in(&lane);
    lane
}

/// Protected folders and nested repositories are never taken, at any
/// depth, and a candidate holding one is left whole, with the reason.
#[tokio::test]
async fn protected_folders_and_nested_repos_stay_at_any_depth() {
    let f = fixture();
    let repo = init(&f).await;
    let lane = landed(&f, &repo, "nested").await;
    // A package installed from git, still holding its repository.
    write(&lane.join("web/node_modules/gitdep/package.json"), "{}\n");
    write(&lane.join("web/node_modules/gitdep/.git/HEAD"), "ref\n");
    // A worktree-style `.git` file deep inside build output.
    write(&lane.join("target/release/sub/.git"), "gitdir: elsewhere\n");
    // Private notes and Pons's own folders deep inside build output.
    write(&lane.join("target/doc/x/.pons-private/notes.md"), "mine\n");
    // A nested repository (ignored by the lane) with build output of its own.
    let sub = lane.join("vendor/sub");
    write(&sub.join("README"), "sub\n");
    git(&sub, &["init", "--quiet", "-b", "main"]);
    git(&sub, &["add", "."]);
    git(&sub, &["commit", "--quiet", "-m", "sub"]);
    write(&sub.join("target/debug/app"), "theirs\n");
    write(&sub.join("node_modules/dep/package.json"), "{}\n");
    write(&f.root.join(".git/info/exclude"), "vendor/\n");
    // The private folder deep down, named like build output.
    write(
        &lane.join("app/.pons-private/target/debug/report.md"),
        "mine\n",
    );

    let (root, plan) = plan_lane(&repo, "nested");
    assert_eq!(
        paths(&plan.items),
        vec![
            "target/CACHEDIR.TAG",
            "target/debug",
            "web/node_modules/dep"
        ],
        "{plan:?}"
    );
    let mut left: Vec<(&str, &str)> = plan
        .left
        .iter()
        .map(|l| (l.path.as_str(), l.reason.as_str()))
        .collect();
    left.sort();
    assert_eq!(left.len(), 3, "{left:?}");
    assert!(left[0].0 == "target/doc" && left[0].1.contains(".pons-private"));
    assert!(left[1].0 == "target/release" && left[1].1.contains(".git"));
    assert!(left[2].0 == "web/node_modules/gitdep" && left[2].1.contains(".git"));

    let out = clean(&repo, "nested", &root, &plan);
    assert_eq!(out.taken.len(), 3, "{out:?}");
    for kept in [
        "web/node_modules/gitdep/.git/HEAD",
        "target/release/sub/.git",
        "target/doc/x/.pons-private/notes.md",
        "vendor/sub/target/debug/app",
        "vendor/sub/node_modules/dep/package.json",
        "vendor/sub/README",
        "app/.pons-private/target/debug/report.md",
    ] {
        assert!(lane.join(kept).exists(), "{kept} must stay");
    }
}

/// Names git could read as patterns, and odd characters, are handled
/// literally: a tracked file in a folder named like a glob protects it.
#[tokio::test]
async fn odd_names_are_taken_literally() {
    let f = fixture();
    // Tracked although ignored, in a folder named like a pattern.
    write(&f.root.join("dist/[ab]/keep.txt"), "tracked\n");
    git(&f.root, &["add", "-f", "dist/[ab]/keep.txt"]);
    git(&f.root, &["commit", "--quiet", "-m", "odd"]);
    let repo = init(&f).await;
    let view = repo.lane_new("odd", "odd names", agent()).await.unwrap();
    let lane = PathBuf::from(&view.lane.path);
    write(&lane.join("app.txt"), "odd\n");
    repo.land("odd").await.unwrap();
    write(&lane.join("dist/a/out.js"), "would match [ab]\n");
    write(&lane.join("dist/[ab]/out.js"), "beside a tracked file\n");
    write(&lane.join("dist/*/out.js"), "a star\n");
    write(&lane.join("dist/:(top)x/out.js"), "pathspec magic\n");
    write(&lane.join("dist/with space/out.js"), "space\n");
    let (root, plan) = plan_with(&repo, "odd", &["dist/*".to_owned()]);
    assert_eq!(
        paths(&plan.items),
        vec!["dist/:(top)x", "dist/a", "dist/with space"],
        "{plan:?}"
    );
    // git won't say a name with `*` is ignored, and a folder holding a
    // tracked file never is: both stay (erring on keeping).
    let mut left: Vec<&str> = plan.left.iter().map(|l| l.path.as_str()).collect();
    left.sort();
    assert_eq!(
        left,
        vec!["dist/*", "dist/[ab]", "dist/pinned.txt"],
        "{plan:?}"
    );
    clean(&repo, "odd", &root, &plan);
    assert!(lane.join("dist/[ab]/keep.txt").exists());
    assert!(lane.join("dist/[ab]/out.js").exists());
    assert!(lane.join("dist/pinned.txt").exists());
    assert!(lane.join("dist/*/out.js").exists());
    assert!(!lane.join("dist/a").exists());
    assert!(!lane.join("dist/:(top)x").exists());
    assert!(!lane.join("dist/with space").exists());
}

/// Something replaced after planning isn't what was planned: it stays,
/// and so does everything when the lane folder itself changed.
#[tokio::test]
async fn entries_that_change_after_planning_stay() {
    let f = fixture();
    let repo = init(&f).await;
    let lane = landed(&f, &repo, "moving").await;
    let (root, plan) = plan_lane(&repo, "moving");
    assert_eq!(plan.items.len(), 3, "{plan:?}");
    // target/debug is now something else (say, a new build's or a person's).
    std::fs::rename(lane.join("target/debug"), lane.join("target/old")).unwrap();
    write(&lane.join("target/debug/new"), "new\n");
    let out = clean(&repo, "moving", &root, &plan);
    assert_eq!(paths(&out.taken).len(), 2, "{out:?}");
    assert!(
        out.left
            .iter()
            .any(|l| l.path == "target/debug" && l.reason.contains("changed")),
        "{out:?}"
    );
    assert!(lane.join("target/debug/new").exists());

    // The whole lane folder replaced (same path, another folder).
    let lane2 = landed(&f, &repo, "swapped").await;
    let (root, plan) = plan_lane(&repo, "swapped");
    std::fs::rename(&lane2, f.lanes.join("swapped-old")).unwrap();
    copy_dir(&f.lanes.join("swapped-old"), &lane2);
    assert!(!root.unchanged());
    let (ready, left) = pons_engine::lane_clean_recheck(&root, &plan.items);
    assert!(ready.is_empty());
    assert_eq!(left.len(), plan.items.len());
    let out = pons_engine::lane_clean_take_out(&root, &plan.items);
    assert!(out.taken.is_empty(), "{out:?}");
    assert!(lane2.join("target/debug/app").exists());
    assert!(f.lanes.join("swapped-old/target/debug/app").exists());
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        let dest = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &dest);
        } else if kind.is_file() {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// The lane root must be a real folder directly in the lanes folder, and
/// never the main checkout.
#[cfg(unix)]
#[tokio::test]
async fn lane_roots_are_checked() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    let repo = init(&f).await;
    let lane = landed(&f, &repo, "rooted").await;
    assert!(repo.lane_root("rooted").is_ok());

    // The lane folder swapped for a link to somewhere else.
    std::fs::rename(&lane, f.lanes.join("elsewhere")).unwrap();
    symlink(f.lanes.join("elsewhere"), &lane).unwrap();
    let why = repo.lane_root("rooted").unwrap_err();
    assert!(why.contains("link"), "{why}");
    let state = repo.lane_clean_state("rooted").await.unwrap();
    assert!(state.blocker.unwrap().contains("link"));
    std::fs::remove_file(&lane).unwrap();
    std::fs::rename(f.lanes.join("elsewhere"), &lane).unwrap();

    // The lanes folder reached through a link resolves to the same place.
    let alias = f._tmp.path().join("alias");
    symlink(&f.lanes, &alias).unwrap();
    let mut other = PonsRepo::open(&f.root).unwrap();
    other.set_lanes_dir(&alias).unwrap();
    assert!(other.lane_root("rooted").is_ok());
    // A lane outside the lanes folder (it moved since) is left alone.
    let elsewhere = f._tmp.path().join("other-lanes");
    std::fs::create_dir(&elsewhere).unwrap();
    other.set_lanes_dir(&elsewhere).unwrap();
    let why = other.lane_root("rooted").unwrap_err();
    assert!(why.contains("lanes folder"), "{why}");
}

/// A trash folder that's a link (or anything but the owner's real folder in
/// the lanes folder) is never used: nothing is moved there or deleted
/// through it, and what was planned stays in the lane.
#[cfg(unix)]
#[tokio::test]
async fn a_trash_folder_that_is_a_link_is_never_used() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    let repo = init(&f).await;
    let lane = landed(&f, &repo, "trashy").await;
    let (root, plan) = plan_lane(&repo, "trashy");
    std::fs::create_dir_all(f.outside.join("trash")).unwrap();
    symlink(f.outside.join("trash"), f.lanes.join(".pons-trash")).unwrap();
    let out = pons_engine::lane_clean_take_out(&root, &plan.items);
    assert!(out.taken.is_empty(), "{out:?}");
    assert_eq!(out.left.len(), plan.items.len());
    assert!(out.left[0].reason.contains("link"), "{out:?}");
    assert!(lane.join("target/debug/app").exists());

    // Emptying through the link deletes nothing outside.
    write(&f.outside.join("trash/trashy/precious/file"), "outside\n");
    let left = pons_engine::empty_trash(&repo.lanes_dir(), "trashy");
    assert!(!left.is_empty());
    assert!(f.outside.join("trash/trashy/precious/file").exists());
    assert!(pons_engine::empty_all_trash(&repo.lanes_dir()).len() == 1);
    assert!(f.outside.join("trash/trashy/precious/file").exists());

    // A real trash folder whose lane entry is a link: same.
    std::fs::remove_file(f.lanes.join(".pons-trash")).unwrap();
    std::fs::create_dir(f.lanes.join(".pons-trash")).unwrap();
    symlink(
        f.outside.join("trash/trashy"),
        f.lanes.join(".pons-trash/trashy"),
    )
    .unwrap();
    assert!(!pons_engine::empty_trash(&repo.lanes_dir(), "trashy").is_empty());
    assert!(f.outside.join("trash/trashy/precious/file").exists());
    let out = pons_engine::lane_clean_take_out(&root, &plan.items);
    assert!(out.taken.is_empty(), "{out:?}");
}

/// A rename that fails leaves the entry in the lane, reported; it's never
/// deleted in place instead.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_rename_leaves_the_entry_in_place() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let repo = init(&f).await;
    let lane = landed(&f, &repo, "stuck").await;
    let (root, plan) = plan_lane(&repo, "stuck");
    let target = lane.join("target");
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o555)).unwrap();
    let writable = std::fs::write(target.join("probe"), "").is_ok();
    let out = pons_engine::lane_clean_take_out(&root, &plan.items);
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    if writable {
        return; // running as root: permissions don't stop the rename
    }
    assert_eq!(paths(&out.taken), vec!["web/node_modules/dep"], "{out:?}");
    // Directory enumeration order varies by filesystem.
    let mut stuck: Vec<&str> = out.left.iter().map(|l| l.path.as_str()).collect();
    stuck.sort_unstable();
    assert_eq!(
        stuck,
        vec!["target/CACHEDIR.TAG", "target/debug"],
        "{out:?}"
    );
    for entry in &out.left {
        assert!(entry.reason.contains("couldn't be moved"), "{out:?}");
    }
    assert!(lane.join("target/debug/app").exists());
    assert!(lane.join("target/CACHEDIR.TAG").exists());
    assert!(pons_engine::empty_trash(&repo.lanes_dir(), "stuck").is_empty());
}

/// Trash holding a repository (moved there by a race, say) isn't deleted.
#[tokio::test]
async fn trash_is_inspected_before_it_is_deleted() {
    let f = fixture();
    let repo = init(&f).await;
    let lane = landed(&f, &repo, "late").await;
    let (root, plan) = plan_lane(&repo, "late");
    let out = pons_engine::lane_clean_take_out(&root, &plan.items);
    assert_eq!(out.taken.len(), 3);
    let trash = f.lanes.join(".pons-trash/late");
    let entry = std::fs::read_dir(&trash)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .unwrap();
    write(&entry.join("inner/.git/HEAD"), "ref\n");
    let left = pons_engine::empty_trash(&repo.lanes_dir(), "late");
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].reason.contains(".git"), "{left:?}");
    assert!(entry.join("inner/.git/HEAD").exists());
    assert!(std::fs::read_dir(&trash).unwrap().count() == 1);
    let _ = lane;
}

/// The protected names spelled another way: on a case-insensitive file
/// system (APFS, NTFS) `.PONS-PRIVATE` is the private folder and `.GIT` a
/// repository's own (git finds it), and APFS also folds `ſ` to `s`. They
/// are protected however they are spelled, so the entries holding them stay.
#[tokio::test]
async fn protected_names_in_other_spellings_stay() {
    let f = fixture();
    let repo = init(&f).await;
    let lane = landed(&f, &repo, "spelled").await;
    write(
        &lane.join("target/debug/sub/.PONS-PRIVATE/note.md"),
        "private\n",
    );
    // A real repository whose `.git` is spelled `.GIT`.
    let sub = lane.join("target/release/sub");
    write(&sub.join("tracked.txt"), "committed\n");
    git(&sub, &["init", "--quiet", "-b", "main"]);
    git(&sub, &["add", "."]);
    git(&sub, &["commit", "--quiet", "-m", "sub"]);
    std::fs::rename(sub.join(".git"), sub.join(".GIT")).unwrap();
    write(
        &lane.join("target/doc/x/.pon\u{17f}-private/note.md"),
        "private too\n",
    );

    let (root, plan) = plan_lane(&repo, "spelled");
    assert_eq!(
        paths(&plan.items),
        vec!["target/CACHEDIR.TAG", "web/node_modules/dep"],
        "{plan:?}"
    );
    let mut left: Vec<(&str, &str)> = plan
        .left
        .iter()
        .map(|l| (l.path.as_str(), l.reason.as_str()))
        .collect();
    left.sort();
    assert_eq!(left.len(), 3, "{left:?}");
    assert!(left[0].0 == "target/debug" && left[0].1.contains(".PONS-PRIVATE"));
    assert!(left[1].0 == "target/doc" && left[1].1.contains("private"));
    assert!(left[2].0 == "target/release" && left[2].1.contains(".GIT"));

    clean(&repo, "spelled", &root, &plan);
    for kept in [
        "target/debug/sub/.PONS-PRIVATE/note.md",
        "target/debug/app",
        "target/release/sub/tracked.txt",
        "target/release/sub/.GIT/HEAD",
        "target/doc/x/.pon\u{17f}-private/note.md",
    ] {
        assert!(lane.join(kept).exists(), "{kept} must stay");
    }
}

/// A backslash is an ordinary character in a Unix file name: what a dry
/// run lists, the real run takes.
#[cfg(unix)]
#[tokio::test]
async fn backslashes_in_names_plan_and_move_alike() {
    let f = fixture();
    let repo = init(&f).await;
    let lane = landed(&f, &repo, "slashes").await;
    write(&lane.join("dist/back\\slash/out.js"), "out\n");
    write(&lane.join("dist/plain/out.js"), "out\n");
    let (root, plan) = plan_with(&repo, "slashes", &["dist/*".to_owned()]);
    assert_eq!(
        paths(&plan.items),
        vec!["dist/back\\slash", "dist/bundle.js", "dist/plain"],
        "{plan:?}"
    );
    let out = clean(&repo, "slashes", &root, &plan);
    assert_eq!(paths(&out.taken), paths(&plan.items), "{out:?}");
    assert!(out.left.is_empty(), "{out:?}");
    assert!(!lane.join("dist/back\\slash").exists());
    assert!(lane.join("dist/pinned.txt").exists());
}

/// A cleanup's last check and moves hold the lane's lock alone. Whatever
/// changes the lane (recording new work, landing, unlanding, syncing,
/// undoing, removing it) waits for it and gives up if it takes too long;
/// the cleanup's own check doesn't wait for itself.
#[tokio::test]
async fn lane_changes_wait_for_a_cleanup_holding_the_lane() {
    let f = fixture();
    let repo = init(&f).await;
    let lane = landed(&f, &repo, "held").await;
    landed(&f, &repo, "other").await;
    let cleanup = pons_engine::reserve_lane(&f.root, "held", Duration::ZERO)
        .unwrap()
        .unwrap();
    pons_engine::set_lane_hold_wait(Duration::from_millis(100));
    write(&lane.join("new.txt"), "new work\n");
    let busy = |what: &str, result: Result<(), pons_engine::Error>| {
        assert!(
            matches!(&result, Err(pons_engine::Error::Busy(why)) if why.contains("cleaned")),
            "{what}: {result:?}"
        );
    };
    busy("snapshot", repo.snapshot(Some("held")).await.map(|_| ()));
    busy("status", repo.lane("held").await.map(|_| ()));
    busy("land", repo.land("held").await.map(|_| ()));
    busy("unland", repo.unland("held", "").await.map(|_| ()));
    busy("sync", repo.sync(Some("held")).await.map(|_| ()));
    busy("undo", repo.undo("held", None).await.map(|_| ()));
    busy("remove", repo.lane_remove("held").await.map(|_| ()));
    // A second cleanup doesn't get it either.
    assert!(
        pons_engine::reserve_lane(&f.root, "held", Duration::ZERO)
            .unwrap()
            .is_none()
    );
    // The cleanup's own last check sees the new work without waiting.
    let state = repo.lane_clean_state_held("held", &cleanup).await.unwrap();
    assert!(
        state.blocker.as_deref().unwrap().contains("unlanded"),
        "{state:?}"
    );
    // Other lanes and the main checkout don't wait.
    repo.snapshot(Some("other")).await.unwrap();
    repo.snapshot(None).await.unwrap();
    drop(cleanup);
    pons_engine::set_lane_hold_wait(Duration::from_secs(120));
    let files = repo.lane("held").await.unwrap().files;
    assert!(files.iter().any(|f| f.path == "new.txt"), "{files:?}");
    repo.lane_remove("held").await.unwrap();
}
