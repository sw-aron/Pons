//! Paths that differ only by case (L132). On a case-insensitive file system
//! (APFS and NTFS by default) only one of `a/Foo.h` and `a/foo.h` can exist
//! in a checkout, so such paths are frozen: no snapshot records a change to
//! them, landing never changes them on trunk, and edits to them on disk are
//! reported and refused, never silently dropped. On a case-sensitive file
//! system nothing is frozen, and the tests check that edits land as usual.

use std::path::{Path, PathBuf};
use std::process::Command;

use pons_core::{Actor, Provenance};
use pons_engine::{Error, LandOptions, PonsRepo};

fn git(dir: &Path, args: &[&str]) -> String {
    git_in(dir, args, None)
}

fn git_in(dir: &Path, args: &[&str], stdin: Option<&str>) -> String {
    use std::io::Write as _;
    let mut child = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("run git");
    let mut input = child.stdin.take().unwrap();
    input.write_all(stdin.unwrap_or("").as_bytes()).unwrap();
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn human() -> Provenance {
    Provenance {
        actor: Actor::human("tester"),
        thread: None,
    }
}

/// Add a file to git's index without it being on disk, so a commit can
/// hold both twins even on a case-insensitive file system.
fn add_blob(root: &Path, path: &str, contents: &str) {
    let blob = git_in(root, &["hash-object", "-w", "--stdin"], Some(contents));
    git(
        root,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},{path}"),
        ],
    );
}

/// A repo whose trunk holds `a/Foo.h` and `a/foo.h` (and, for the folder
/// case, `Dir/one.txt` and `dir/two.txt`), checked out by git the way a
/// clone would be.
async fn fixture() -> (tempfile::TempDir, PathBuf, PonsRepo) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    git(&root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("other.txt"), "other\n").unwrap();
    git(&root, &["add", "."]);
    add_blob(&root, "a/Foo.h", "upper\n");
    add_blob(&root, "a/foo.h", "lower\n");
    add_blob(&root, "Dir/one.txt", "one\n");
    add_blob(&root, "dir/two.txt", "two\n");
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    // Write the files out as git does (on a case-insensitive file system
    // one of each pair wins and git warns).
    git(&root, &["checkout", "--quiet", "--", "."]);
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    (tmp, root, repo)
}

fn ignores_case(dir: &Path) -> bool {
    pons_platform::fs::ignores_case(dir).unwrap()
}

fn trunk_file(root: &Path, path: &str) -> String {
    git(root, &["show", &format!("main:{path}")])
}

/// The names in trunk's tree, in git's order.
fn trunk_tree(root: &Path) -> Vec<String> {
    git(
        root,
        &[
            "-c",
            "core.quotepath=false",
            "ls-tree",
            "-r",
            "--name-only",
            "main",
        ],
    )
    .lines()
    .map(str::to_owned)
    .collect()
}

fn assert_trunk_intact(root: &Path) {
    assert_eq!(trunk_file(root, "a/Foo.h"), "upper");
    assert_eq!(trunk_file(root, "a/foo.h"), "lower");
    assert_eq!(trunk_file(root, "Dir/one.txt"), "one");
    assert_eq!(trunk_file(root, "dir/two.txt"), "two");
}

fn changes(view: &pons_engine::LaneView) -> Vec<(String, String)> {
    let mut changed: Vec<_> = view
        .files
        .iter()
        .map(|f| (f.path.clone(), f.kind.clone()))
        .collect();
    changed.sort();
    changed
}

fn strs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

/// The name on disk, in `dir`, of the entry `name` opens.
fn name_on_disk(dir: &Path, name: &str) -> String {
    // The exact name if it's there: on a case-sensitive file system both
    // spellings exist, and the order of read_dir is arbitrary.
    let names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    if names.iter().any(|n| n == name) {
        return name.to_string();
    }
    names
        .into_iter()
        .find(|n| n.to_lowercase() == name.to_lowercase())
        .unwrap()
}

fn without_frozen_edits() -> LandOptions {
    LandOptions {
        drop_frozen_edits: true,
        ..Default::default()
    }
}

/// Landing `lane` is refused because of frozen paths, saying so.
async fn assert_land_refused(repo: &PonsRepo, lane: &str) {
    match repo.land(lane).await {
        Err(Error::Invalid(msg)) => assert!(msg.contains("frozen paths"), "{msg}"),
        other => panic!("expected a refusal naming frozen paths, got {other:?}"),
    }
}

#[tokio::test]
async fn a_new_lane_warns_of_frozen_paths_and_landing_keeps_them() {
    for clone in [true, false] {
        let (_tmp, root, repo) = fixture().await;
        if !clone {
            repo.set_lane_clone(Some(false), None).unwrap();
        }
        let view = repo.lane_new("x", "edit other", human()).await.unwrap();
        let path = PathBuf::from(&view.lane.path);
        assert!(view.files.is_empty(), "{:?}", view.files);
        if ignores_case(&path) {
            assert_eq!(
                view.frozen_paths,
                vec![
                    vec!["Dir/".to_owned(), "dir/".to_owned()],
                    vec!["a/Foo.h".to_owned(), "a/foo.h".to_owned()],
                ],
                "the owner is told which paths are frozen"
            );
            let warning = view.frozen_warning().unwrap();
            assert!(warning.contains("a/Foo.h / a/foo.h"), "{warning}");
        } else {
            assert!(view.frozen_paths.is_empty());
            assert!(view.frozen_warning().is_none());
        }

        // Status after a fresh snapshot shows nothing, and no edits.
        let status = repo.lane("x").await.unwrap();
        assert!(status.files.is_empty(), "{:?}", status.files);
        assert!(status.frozen_edits.is_empty(), "{:?}", status.frozen_edits);
        assert_eq!(status.frozen_paths, view.frozen_paths, "status warns too");

        std::fs::write(path.join("other.txt"), "edited\n").unwrap();
        let status = repo.lane("x").await.unwrap();
        assert_eq!(changes(&status), strs(&[("other.txt", "modified")]));
        assert!(status.frozen_edits.is_empty(), "{:?}", status.frozen_edits);
        repo.land("x").await.unwrap();
        assert_trunk_intact(&root);
        assert_eq!(trunk_file(&root, "other.txt"), "edited");
    }
}

#[tokio::test]
async fn edits_under_frozen_paths_are_reported_and_refused_never_recorded() {
    let (_tmp, root, repo) = fixture().await;
    let view = repo.lane_new("x", "edit a twin", human()).await.unwrap();
    let path = PathBuf::from(&view.lane.path);
    let twin = name_on_disk(&path.join("a"), "foo.h");
    std::fs::write(path.join("a").join(&twin), "edited\n").unwrap();
    std::fs::write(path.join("dir/two.txt"), "two edited\n").unwrap();
    std::fs::write(path.join("other.txt"), "edited\n").unwrap();
    let status = repo.lane("x").await.unwrap();
    if !ignores_case(&path) {
        // Nothing is frozen on a case-sensitive file system.
        assert!(status.frozen_paths.is_empty());
        assert_eq!(
            changes(&status),
            strs(&[
                (&format!("a/{twin}"), "modified"),
                ("dir/two.txt", "modified"),
                ("other.txt", "modified"),
            ])
        );
        repo.land("x").await.unwrap();
        assert_eq!(trunk_file(&root, "dir/two.txt"), "two edited");
        return;
    }
    // Only the unfrozen edit is recorded; the others are reported.
    assert_eq!(changes(&status), strs(&[("other.txt", "modified")]));
    let folder = name_on_disk(&path, "dir");
    assert_eq!(
        status.frozen_edits,
        [format!("{folder}/two.txt"), format!("a/{twin}")]
    );
    let warning = status.frozen_edits_warning().unwrap();
    assert!(
        warning.starts_with("2 edits under frozen paths"),
        "{warning}"
    );
    // Reported again by the next snapshot, which records nothing new.
    let again = repo.lane("x").await.unwrap();
    assert_eq!(again.frozen_edits, status.frozen_edits);
    assert_eq!(again.lane.change_id, status.lane.change_id);

    assert_land_refused(&repo, "x").await;
    assert_trunk_intact(&root);
    assert_eq!(trunk_file(&root, "other.txt"), "other");

    // The owner's flag lands the rest, and trunk keeps its frozen paths.
    repo.land_with("x", &without_frozen_edits()).await.unwrap();
    assert_trunk_intact(&root);
    assert_eq!(trunk_file(&root, "other.txt"), "edited");
}

#[tokio::test]
async fn edits_only_under_frozen_paths_are_refused_not_nothing_to_land() {
    let (_tmp, root, repo) = fixture().await;
    let view = repo.lane_new("x", "delete a twin", human()).await.unwrap();
    let path = PathBuf::from(&view.lane.path);
    if !ignores_case(&path) {
        return;
    }
    // Deleting the file on disk removes every spelling.
    let twin = name_on_disk(&path.join("a"), "foo.h");
    std::fs::remove_file(path.join("a").join(&twin)).unwrap();
    let status = repo.lane("x").await.unwrap();
    assert!(status.files.is_empty(), "{:?}", status.files);
    assert_eq!(status.frozen_edits.len(), 1, "{:?}", status.frozen_edits);
    assert_land_refused(&repo, "x").await;
    assert!(matches!(
        repo.land_with("x", &without_frozen_edits()).await,
        Err(Error::NothingToLand { .. })
    ));
    assert_trunk_intact(&root);
}

#[tokio::test]
async fn main_checkout_snapshot_records_no_deletion() {
    let (_tmp, root, repo) = fixture().await;
    let snap = repo.snapshot(None).await.unwrap();
    // The main checkout's change (a git commit jj wrote) deletes nothing.
    let main = git(
        &root,
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--name-status",
            &snap.commit_id,
        ],
    );
    assert!(
        !main.lines().any(|l| l.starts_with('D')),
        "main checkout: {main}"
    );
    let view = repo.lane_new("x", "edit other", human()).await.unwrap();
    std::fs::write(Path::new(&view.lane.path).join("other.txt"), "edited\n").unwrap();
    repo.land("x").await.unwrap();
    assert_trunk_intact(&root);
}

/// A file watcher that reports a fixed list of changed paths.
struct Watcher(Vec<PathBuf>);

impl pons_engine::FsMonitor for Watcher {
    fn begin_snapshot(&self, _workspace: &Path, _tree: &str) -> Option<Vec<PathBuf>> {
        Some(self.0.clone())
    }
    fn end_snapshot(&self, _workspace: &Path, _tree: Option<&str>) {}
}

#[tokio::test]
async fn a_watched_edit_under_frozen_paths_stays_reported() {
    let (_tmp, root, mut repo) = fixture().await;
    let view = repo.lane_new("x", "edit two", human()).await.unwrap();
    let path = PathBuf::from(&view.lane.path);
    repo.lane("x").await.unwrap();
    let folder = name_on_disk(&path, "dir");
    repo.set_fsmonitor(std::sync::Arc::new(Watcher(vec![
        Path::new(&folder).join("two.txt"),
    ])));
    std::fs::write(path.join(&folder).join("two.txt"), "two edited\n").unwrap();
    let status = repo.lane("x").await.unwrap();
    if !ignores_case(&path) {
        assert_eq!(changes(&status), strs(&[("dir/two.txt", "modified")]));
        return;
    }
    assert!(status.files.is_empty(), "{:?}", status.files);
    assert_eq!(status.frozen_edits, [format!("{folder}/two.txt")]);
    // The watcher reports nothing new now; the edit is still counted.
    repo.set_fsmonitor(std::sync::Arc::new(Watcher(Vec::new())));
    let status = repo.lane("x").await.unwrap();
    assert_eq!(status.frozen_edits, [format!("{folder}/two.txt")]);
    assert_land_refused(&repo, "x").await;
    assert_trunk_intact(&root);
}

/// A repo whose trunk holds exactly `files` (plus `other.txt`), checked
/// out by git.
async fn fixture_with(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PonsRepo) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "--quiet", "-b", "main"]);
    git(&root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("other.txt"), "other\n").unwrap();
    git(&root, &["add", "."]);
    for (path, contents) in files {
        add_blob(&root, path, contents);
    }
    git(&root, &["commit", "--quiet", "-m", "initial"]);
    // A file and a folder whose names collide can't both be written: git
    // may fail on one, which leaves the checkout as a clone would.
    let _ = Command::new("git")
        .args(["checkout", "--quiet", "--", "."])
        .current_dir(&root)
        .output();
    let mut repo = PonsRepo::init(&root).await.unwrap();
    repo.set_lanes_dir(&tmp.path().join("lanes")).unwrap();
    (tmp, root, repo)
}

#[tokio::test]
async fn a_lane_without_collisions_behaves_as_before() {
    let (_tmp, root, repo) = fixture_with(&[("readme.md", "hi\n"), ("src/lib.rs", "lib\n")]).await;
    let view = repo.lane_new("x", "ordinary", human()).await.unwrap();
    assert!(view.frozen_paths.is_empty());
    let path = PathBuf::from(&view.lane.path);
    // A case-only rename, a deletion, an edit and a new file.
    std::fs::rename(path.join("readme.md"), path.join("README.md")).unwrap();
    std::fs::remove_file(path.join("src/lib.rs")).unwrap();
    std::fs::write(path.join("other.txt"), "edited\n").unwrap();
    std::fs::write(path.join("new.txt"), "new\n").unwrap();
    let status = repo.lane("x").await.unwrap();
    assert!(status.frozen_paths.is_empty() && status.frozen_edits.is_empty());
    assert_eq!(
        changes(&status),
        strs(&[
            ("README.md", "added"),
            ("new.txt", "added"),
            ("other.txt", "modified"),
            ("readme.md", "deleted"),
            ("src/lib.rs", "deleted"),
        ])
    );
    repo.land("x").await.unwrap();
    assert_eq!(trunk_tree(&root), ["README.md", "new.txt", "other.txt"]);
}

/// Start a lane from a trunk holding `files`, check it records nothing,
/// edit only `other.txt`, land, and check trunk still has every file. With
/// `clone` off the lane is written out in full rather than cloned. Returns
/// the lane's frozen groups, or None on a case-sensitive file system.
async fn unrelated_landing_keeps(files: &[(&str, &str)], clone: bool) -> Option<Vec<Vec<String>>> {
    let (_tmp, root, repo) = fixture_with(files).await;
    if !clone {
        repo.set_lane_clone(Some(false), None).unwrap();
    }
    let view = repo.lane_new("x", "edit other", human()).await.unwrap();
    let path = PathBuf::from(&view.lane.path);
    assert!(view.files.is_empty(), "{files:?}: {:?}", view.files);
    let status = repo.lane("x").await.unwrap();
    assert!(status.files.is_empty(), "{files:?}: {:?}", status.files);
    assert!(
        status.frozen_edits.is_empty(),
        "{files:?}: {:?}",
        status.frozen_edits
    );
    std::fs::write(path.join("other.txt"), "edited\n").unwrap();
    let status = repo.lane("x").await.unwrap();
    assert_eq!(
        changes(&status),
        strs(&[("other.txt", "modified")]),
        "{files:?}"
    );
    repo.land("x").await.unwrap();
    for (file, contents) in files {
        assert_eq!(trunk_file(&root, file), contents.trim_end(), "{file}");
    }
    assert_eq!(trunk_file(&root, "other.txt"), "edited");
    if ignores_case(&path) {
        Some(view.frozen_paths)
    } else {
        assert!(view.frozen_paths.is_empty());
        None
    }
}

fn groups(names: &[&str]) -> Option<Vec<Vec<String>>> {
    Some(vec![names.iter().map(|n| (*n).to_owned()).collect()])
}

#[tokio::test]
async fn a_file_and_a_folder_that_differ_only_by_case_are_frozen() {
    for clone in [true, false] {
        let cases = [
            (
                [("Foo", "file\n"), ("foo/child", "child\n")],
                ["Foo", "foo/"],
            ),
            (
                [("Foo/child", "child\n"), ("foo", "file\n")],
                ["Foo/", "foo"],
            ),
        ];
        for (files, group) in cases {
            if let Some(warned) = unrelated_landing_keeps(&files, clone).await {
                assert_eq!(Some(warned), groups(&group), "{files:?}");
            }
        }
    }
}

#[tokio::test]
async fn names_that_differ_only_by_unicode_case_are_frozen() {
    // Case-insensitive file systems fold more than ASCII: long s is s,
    // final sigma is sigma, the theta symbol is theta, sharp s is ss.
    for pair in [
        ["S.txt", "\u{17f}.txt"],
        ["\u{3a3}.txt", "\u{3c2}.txt"],
        ["\u{3b8}.txt", "\u{3d1}.txt"],
        ["ss.txt", "\u{df}.txt"],
    ] {
        let files = [(pair[0], "first\n"), (pair[1], "second\n")];
        if let Some(warned) = unrelated_landing_keeps(&files, true).await {
            assert_eq!(Some(warned), groups(&pair), "{pair:?}");
        }
    }
}

#[tokio::test]
async fn colliding_folders_are_frozen_although_no_file_is_skipped() {
    for clone in [true, false] {
        let files = [("Dir/one.txt", "one\n"), ("dir/two.txt", "two\n")];
        if let Some(warned) = unrelated_landing_keeps(&files, clone).await {
            assert_eq!(Some(warned), groups(&["Dir/", "dir/"]), "clone {clone}");
        }
    }
}

/// Start a lane from `files`, run `change` in it (and edit `other.txt`),
/// and check the outcome: on a case-insensitive file system nothing but
/// `other.txt` is recorded, the change is reported under frozen paths,
/// landing refuses it, and landing without it keeps trunk's frozen paths.
/// On a case-sensitive one, the change is recorded as `sensitive` and lands.
async fn frozen_change_is_refused(
    files: &[(&str, &str)],
    clone: bool,
    change: impl Fn(&Path),
    sensitive: &[(&str, &str)],
) {
    let (_tmp, root, repo) = fixture_with(files).await;
    if !clone {
        repo.set_lane_clone(Some(false), None).unwrap();
    }
    let view = repo.lane_new("x", "change", human()).await.unwrap();
    let path = PathBuf::from(&view.lane.path);
    assert!(view.files.is_empty(), "{files:?}: {:?}", view.files);
    let before = trunk_tree(&root);
    change(&path);
    std::fs::write(path.join("other.txt"), "edited\n").unwrap();
    let status = repo.lane("x").await.unwrap();
    if !ignores_case(&path) {
        assert!(status.frozen_paths.is_empty());
        let mut expected = sensitive.to_vec();
        expected.push(("other.txt", "modified"));
        expected.sort();
        assert_eq!(changes(&status), strs(&expected), "{files:?}");
        repo.land("x").await.unwrap();
        return;
    }
    assert!(!status.frozen_paths.is_empty(), "{files:?}");
    assert_eq!(
        changes(&status),
        strs(&[("other.txt", "modified")]),
        "{files:?}"
    );
    assert!(
        !status.frozen_edits.is_empty(),
        "{files:?}: the change is reported"
    );
    assert_land_refused(&repo, "x").await;
    assert_eq!(trunk_tree(&root), before, "{files:?}");
    repo.land_with("x", &without_frozen_edits()).await.unwrap();
    assert_eq!(trunk_tree(&root), before, "{files:?}");
    for (file, contents) in files {
        assert_eq!(trunk_file(&root, file), contents.trim_end(), "{file}");
    }
    assert_eq!(trunk_file(&root, "other.txt"), "edited");
}

#[tokio::test]
async fn names_only_folding_equates_are_frozen_too() {
    // Folding equates `I` and dotless `ı` (as NTFS does) though APFS keeps
    // them apart: frozen all the same, loudly (reviewer cases
    // rereview-edge and final-rename-edge).
    for clone in [true, false] {
        frozen_change_is_refused(
            &[("I", "old\n"), ("\u{131}/child", "child\n")],
            clone,
            |path| {
                std::fs::remove_file(path.join("I")).unwrap();
                std::fs::create_dir(path.join("I")).unwrap();
                std::fs::write(path.join("I/new.txt"), "new\n").unwrap();
            },
            &[("I", "deleted"), ("I/new.txt", "added")],
        )
        .await;
        frozen_change_is_refused(
            &[("I/child", "rename me\n"), ("\u{131}/other", "keep me\n")],
            clone,
            |path| std::fs::rename(path.join("I"), path.join("i")).unwrap(),
            &[("I/child", "deleted"), ("i/child", "added")],
        )
        .await;
    }
}

#[tokio::test]
async fn a_file_turned_into_a_folder_under_a_colliding_folder_is_refused() {
    // Reviewer case audit-type-edge, both directions.
    for clone in [true, false] {
        frozen_change_is_refused(
            &[("Dir/q", "q\n"), ("dir/F", "old\n")],
            clone,
            |path| {
                // Opens whichever folder is on disk where case is ignored.
                let f = path.join("dir/F");
                std::fs::remove_file(&f).unwrap();
                std::fs::create_dir(&f).unwrap();
                std::fs::write(f.join("new"), "new\n").unwrap();
            },
            &[("dir/F", "deleted"), ("dir/F/new", "added")],
        )
        .await;
        frozen_change_is_refused(
            &[("Dir/q", "q\n"), ("dir/F/child", "old\n")],
            clone,
            |path| {
                let f = path.join("dir/F");
                std::fs::remove_dir_all(&f).unwrap();
                std::fs::write(&f, "new\n").unwrap();
            },
            &[("dir/F", "added"), ("dir/F/child", "deleted")],
        )
        .await;
    }
}

#[tokio::test]
async fn renames_and_new_files_inside_a_colliding_folder_are_refused() {
    for clone in [true, false] {
        frozen_change_is_refused(
            &[("Dir/a/F", "f\n"), ("dir/q", "q\n")],
            clone,
            |path| {
                let a = path.join("Dir/a");
                std::fs::rename(a.join("F"), a.join("f")).unwrap();
            },
            &[("Dir/a/F", "deleted"), ("Dir/a/f", "added")],
        )
        .await;
        frozen_change_is_refused(
            &[("Dir/one.txt", "one\n"), ("dir/two.txt", "two\n")],
            clone,
            |path| std::fs::write(path.join("dir/new.txt"), "new\n").unwrap(),
            &[("dir/new.txt", "added")],
        )
        .await;
    }
}

#[tokio::test]
async fn landing_refuses_a_change_to_a_path_trunk_has_since_frozen() {
    let (_tmp, root, repo) = fixture_with(&[("notes.txt", "notes\n")]).await;
    let view = repo.lane_new("x", "edit notes", human()).await.unwrap();
    let path = PathBuf::from(&view.lane.path);
    std::fs::write(path.join("notes.txt"), "edited\n").unwrap();
    std::fs::write(path.join("other.txt"), "edited\n").unwrap();
    let status = repo.lane("x").await.unwrap();
    assert_eq!(
        changes(&status),
        strs(&[("notes.txt", "modified"), ("other.txt", "modified")])
    );
    // Meanwhile someone on a case-sensitive machine adds a case twin.
    add_blob(&root, "NOTES.txt", "twin\n");
    git(&root, &["commit", "--quiet", "-m", "add a twin"]);
    if !ignores_case(&path) {
        repo.land("x").await.unwrap();
        assert_eq!(trunk_file(&root, "notes.txt"), "edited");
        return;
    }
    match repo.land("x").await {
        Err(Error::Invalid(msg)) => assert!(msg.contains("notes.txt"), "{msg}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(trunk_file(&root, "notes.txt"), "notes");
    repo.land_with("x", &without_frozen_edits()).await.unwrap();
    assert_eq!(trunk_file(&root, "notes.txt"), "notes");
    assert_eq!(trunk_file(&root, "NOTES.txt"), "twin");
    assert_eq!(trunk_file(&root, "other.txt"), "edited");
}

/// A lane `x` on a trunk holding `files`, cloned or written out.
async fn lane_on(
    files: &[(&str, &str)],
    clone: bool,
) -> (tempfile::TempDir, PathBuf, PonsRepo, PathBuf) {
    let (tmp, root, repo) = fixture_with(files).await;
    if !clone {
        repo.set_lane_clone(Some(false), None).unwrap();
    }
    let view = repo.lane_new("x", "change", human()).await.unwrap();
    let path = PathBuf::from(&view.lane.path);
    assert!(view.files.is_empty(), "{files:?}: {:?}", view.files);
    (tmp, root, repo, path)
}

#[tokio::test]
async fn syncing_never_overwrites_an_unrecorded_frozen_edit() {
    // Reviewer case freeze-extra sync-edit: an edit under a frozen path,
    // trunk's version of it changed meanwhile, and `pons sync` without a
    // look at status first.
    for clone in [true, false] {
        let files = [("Dir/a", "a\n"), ("dir/b", "b\n")];
        let (_tmp, root, repo, path) = lane_on(&files, clone).await;
        std::fs::write(path.join("dir/b"), "UNIQUE USER EDIT\n").unwrap();
        add_blob(&root, "dir/b", "new trunk b\n");
        git(&root, &["commit", "--quiet", "-m", "external trunk change"]);
        let synced = repo.sync(Some("x")).await;
        let on_disk = std::fs::read_to_string(path.join("dir/b")).unwrap();
        if !ignores_case(&path) {
            // A conflict that keeps both.
            assert!(synced.unwrap().has_conflict, "clone {clone}");
            assert!(
                on_disk.contains("UNIQUE USER EDIT"),
                "clone {clone}: {on_disk}"
            );
            continue;
        }
        match synced {
            Err(Error::Invalid(msg)) => {
                assert!(msg.contains("frozen paths"), "{msg}");
                assert!(msg.contains("two") || msg.contains("/b"), "{msg}");
            }
            other => panic!("clone {clone}: expected a refusal, got {other:?}"),
        }
        assert_eq!(on_disk, "UNIQUE USER EDIT\n", "clone {clone}");
        let status = repo.lane("x").await.unwrap();
        assert!(
            !status.frozen_edits.is_empty(),
            "clone {clone}: still reported"
        );
        assert_land_refused(&repo, "x").await;
    }
}

#[tokio::test]
async fn deleting_one_of_two_distinct_entries_that_fold_alike_is_refused() {
    // Reviewer case freeze-extra distinct-delete: APFS keeps `I` and
    // dotless `ı` apart though folding equates them; deleting `I` leaves
    // `ı`, which mustn't stand in for it.
    for clone in [true, false] {
        let files = [("I", "upper\n"), ("\u{131}", "dotless\n")];
        let (_tmp, root, repo, path) = lane_on(&files, clone).await;
        std::fs::remove_file(path.join("I")).unwrap();
        std::fs::write(path.join("other.txt"), "edited\n").unwrap();
        let status = repo.lane("x").await.unwrap();
        if !ignores_case(&path) {
            assert_eq!(
                changes(&status),
                strs(&[("I", "deleted"), ("other.txt", "modified")])
            );
            repo.land("x").await.unwrap();
            assert_eq!(trunk_tree(&root), ["other.txt", "\u{131}"]);
            continue;
        }
        assert_eq!(changes(&status), strs(&[("other.txt", "modified")]));
        assert_eq!(status.frozen_edits, ["I"], "clone {clone}");
        assert_land_refused(&repo, "x").await;
        assert_eq!(trunk_file(&root, "other.txt"), "other");
        // The owner's flag lands the rest; trunk keeps both.
        repo.land_with("x", &without_frozen_edits()).await.unwrap();
        assert_eq!(trunk_file(&root, "I"), "upper");
        assert_eq!(trunk_file(&root, "\u{131}"), "dotless");
        assert_eq!(trunk_file(&root, "other.txt"), "edited");
    }
}

#[tokio::test]
async fn a_record_of_frozen_edits_that_cant_be_written_blocks_landing() {
    // Reviewer case freeze-extra save-failure: something else where the
    // record of edits under frozen paths goes.
    for clone in [true, false] {
        let files = [("a/Foo", "upper\n"), ("a/foo", "lower\n")];
        let (_tmp, root, repo, path) = lane_on(&files, clone).await;
        std::fs::write(path.join("a/foo"), "UNIQUE USER EDIT\n").unwrap();
        std::fs::write(path.join("other.txt"), "edited\n").unwrap();
        std::fs::create_dir(path.join(".jj/pons-frozen-edits.json")).unwrap();
        if !ignores_case(&path) {
            repo.land("x").await.unwrap();
            assert_eq!(trunk_file(&root, "a/foo"), "UNIQUE USER EDIT");
            continue;
        }
        if let Ok(status) = repo.lane("x").await {
            assert!(!status.frozen_edits.is_empty(), "clone {clone}");
        }
        match repo.land("x").await {
            Err(e) => assert!(e.to_string().contains("frozen paths"), "{e}"),
            Ok(_) => panic!("clone {clone}: landed without knowing the frozen edits"),
        }
        assert_eq!(trunk_file(&root, "other.txt"), "other");
        assert_eq!(trunk_file(&root, "a/foo"), "lower");
        assert_eq!(
            std::fs::read_to_string(path.join("a/foo")).unwrap(),
            "UNIQUE USER EDIT\n"
        );
    }
}

#[tokio::test]
async fn a_folder_turned_into_a_file_matching_a_distinct_twin_is_refused() {
    // L132 recheck: APFS keeps `I` and dotless `ı` apart though folding
    // equates them. A folder replaced by a file holding exactly the other
    // one's contents is still a folder turned into a file.
    for clone in [true, false] {
        frozen_change_is_refused(
            &[("I", "twin contents\n"), ("\u{131}/child", "child\n")],
            clone,
            |path| {
                std::fs::remove_dir_all(path.join("\u{131}")).unwrap();
                std::fs::write(path.join("\u{131}"), "twin contents\n").unwrap();
            },
            &[("\u{131}", "added"), ("\u{131}/child", "deleted")],
        )
        .await;
        frozen_change_is_refused(
            &[("I/child", "child\n"), ("\u{131}", "twin contents\n")],
            clone,
            |path| {
                std::fs::remove_dir_all(path.join("I")).unwrap();
                std::fs::write(path.join("I"), "twin contents\n").unwrap();
            },
            &[("I", "added"), ("I/child", "deleted")],
        )
        .await;
    }
}

/// Run `f` with the lane's `.jj` folder read-only (its subfolders stay
/// writable), so the case probe can't create its file there, and Pons
/// probing afresh.
#[cfg(unix)]
async fn with_read_only_jj<T>(path: &Path, f: impl std::future::Future<Output = T>) -> T {
    use std::os::unix::fs::PermissionsExt as _;
    let jj = path.join(".jj");
    std::fs::set_permissions(&jj, std::fs::Permissions::from_mode(0o555)).unwrap();
    pons_engine::forget_case_probe(path);
    let out = f.await;
    std::fs::set_permissions(&jj, std::fs::Permissions::from_mode(0o755)).unwrap();
    pons_engine::forget_case_probe(path);
    out
}

#[cfg(unix)]
#[tokio::test]
async fn a_case_probe_that_cant_write_still_freezes() {
    // L132 recheck: a case probe that failed (a read-only `.jj`) counted
    // as a case-sensitive file system, so nothing was frozen and landing an
    // unrelated edit deleted the twin that wasn't on disk.
    for clone in [true, false] {
        let files = [("a/Foo", "upper\n"), ("a/foo", "lower\n")];
        let (_tmp, root, repo, path) = lane_on(&files, clone).await;
        std::fs::write(path.join("other.txt"), "edited\n").unwrap();
        with_read_only_jj(&path, async { repo.land("x").await.unwrap() }).await;
        assert_eq!(trunk_file(&root, "a/Foo"), "upper", "clone {clone}");
        assert_eq!(trunk_file(&root, "a/foo"), "lower", "clone {clone}");
        assert_eq!(trunk_file(&root, "other.txt"), "edited", "clone {clone}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_frozen_edit_with_a_case_probe_that_cant_write_is_refused() {
    for clone in [true, false] {
        let files = [("a/Foo", "upper\n"), ("a/foo", "lower\n")];
        let (_tmp, root, repo, path) = lane_on(&files, clone).await;
        let twin = name_on_disk(&path.join("a"), "foo");
        std::fs::write(path.join("a").join(&twin), "UNIQUE USER EDIT\n").unwrap();
        std::fs::write(path.join("other.txt"), "edited\n").unwrap();
        let landed = with_read_only_jj(&path, repo.land("x")).await;
        if !ignores_case(&path) {
            landed.unwrap();
            assert_eq!(trunk_file(&root, &format!("a/{twin}")), "UNIQUE USER EDIT");
            continue;
        }
        match landed {
            Err(e) => assert!(e.to_string().contains("frozen paths"), "{e}"),
            Ok(_) => panic!("clone {clone}: landed past an edit under frozen paths"),
        }
        assert_eq!(trunk_file(&root, "a/Foo"), "upper", "clone {clone}");
        assert_eq!(trunk_file(&root, "a/foo"), "lower", "clone {clone}");
        assert_eq!(trunk_file(&root, "other.txt"), "other", "clone {clone}");
        assert_eq!(
            std::fs::read_to_string(path.join("a").join(&twin)).unwrap(),
            "UNIQUE USER EDIT\n"
        );
    }
}
