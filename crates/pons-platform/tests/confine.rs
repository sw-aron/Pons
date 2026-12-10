//! Real programs in the sandbox, with scratch targets in a temporary folder.
//!
//! What the sandbox denies is first seen to work outside it, so a rule that
//! loads but does nothing fails here. A sandbox doesn't start inside another
//! one, so where these tests run in one already they can't run: they say so,
//! and on GitHub that's a failure.

#![cfg(target_os = "macos")]

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions, hard_link};
use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use pons_platform::confine::Sandbox;
use pons_platform::process::{Background, Run, Tree, spawn_detached};

/// Say that a test, or part of one, didn't run. Straight to stderr: what
/// `eprintln!` writes isn't shown for a test that passes. On GitHub it's a
/// failure, as every other skip of these tests is: what it covers mustn't
/// stop being tested unseen.
fn not_run(what: &str) {
    let name = std::thread::current().name().unwrap_or("?").to_owned();
    assert!(
        std::env::var_os("GITHUB_ACTIONS").is_none(),
        "NOT RUN on GitHub, where it must run: {name}: {what}"
    );
    let _ = writeln!(std::io::stderr(), "NOT RUN: {name}: {what}");
}

/// Whether sandboxes start here.
fn sandboxes_start() -> bool {
    let out = Command::new("/usr/bin/sandbox-exec")
        .args(["-p", "(version 1)(allow default)(deny lsopen)"])
        .arg("/usr/bin/true")
        .output()
        .unwrap();
    if out.status.success() {
        return true;
    }
    let why = String::from_utf8_lossy(&out.stderr);
    assert!(
        std::env::var_os("GITHUB_ACTIONS").is_none(),
        "the sandbox must be tested on GitHub, and doesn't start: {why}"
    );
    not_run(&format!(
        "no sandbox starts here (is this one?): {}",
        why.trim()
    ));
    false
}

/// A scratch home, repo and lanes, and the sandbox of an agent in the lane
/// `mine`. Programs run in `root`.
struct Lab {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    sandbox: Sandbox,
}

impl Lab {
    fn new() -> Self {
        Self::in_folder("lab")
    }

    /// The same, in a folder of this name.
    fn in_folder(name: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        // A folder for the test's own files outside `root`.
        let root = std::fs::canonicalize(tmp.path()).unwrap().join(name);
        let files = [
            "home/.pons/agents.toml",
            "home/.pons/chat/a/chat.json",
            "home/.pons/handoff/note.md",
            "home/.pons/lanes/r/mine/.git",
            "home/.pons/lanes/r/mine/.jj/repo",
            "home/.pons/lanes/r/mine/src/a.txt",
            "home/.pons/lanes/r/other/.git",
            "home/.pons/lanes/r/other/src/a.txt",
            "home/dotfiles/zshrc",
            "home/bin/tool",
            "home/.claude/settings.json",
            "work/repo/.git/config",
            "work/repo/.pons/pons.db",
            "work/repo/src/a.txt",
            "free/file",
            "free/folder/git/config",
        ];
        for file in files {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "as it was\n").unwrap();
        }
        symlink("dotfiles/zshrc", root.join("home/.zshrc")).unwrap();
        let made = Command::new("mkfifo")
            .arg(root.join("home/.pons/pipe"))
            .status();
        assert!(made.unwrap().success());
        let mut sandbox = Sandbox {
            read_only: [
                "home/.pons",
                "home/.zshrc",
                "home/.ssh",
                "home/.config/git",
                "home/.claude/settings.json",
                "work/repo",
            ]
            .map(|p| root.join(p))
            .to_vec(),
            writable: vec![root.join("home/.pons/handoff")],
            programs: vec![root.join("home/bin")],
            no_sockets: vec![root.join("home/.pons")],
            ..Default::default()
        };
        sandbox.lane(&root.join("home/.pons/lanes/r/mine"));
        Self {
            _tmp: tmp,
            root,
            sandbox,
        }
    }

    fn at(&self, path: &str) -> PathBuf {
        self.root.join(path)
    }

    /// Run a shell script here, in the sandbox or not.
    fn sh(&self, inside: bool, script: &str) -> Output {
        self.command(inside, "/bin/sh")
            .args(["-c", script])
            .output()
            .unwrap()
    }

    fn command(&self, inside: bool, program: impl AsRef<OsStr>) -> Command {
        let mut command = if inside {
            self.sandbox.command(program).unwrap()
        } else {
            Command::new(program)
        };
        command
            .current_dir(&self.root)
            .env("HOME", self.at("home"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Run a script in the sandbox that must work, and what it wrote.
    fn works(&self, script: &str) -> String {
        let out = self.sh(true, script);
        assert!(out.status.success(), "{script}\n{}", said(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn assert_still(&self, before: &BTreeMap<PathBuf, String>, what: &str) {
        let changed = changed(before, &self.state());
        assert!(changed.is_empty(), "{what}: {changed:?} changed");
    }

    /// Everything under `root` but `free`, as it is now.
    fn state(&self) -> BTreeMap<PathBuf, String> {
        fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<PathBuf, String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path == root.join("free") {
                    continue;
                }
                let meta = std::fs::symlink_metadata(&path).unwrap();
                let kind = meta.file_type();
                let what = if kind.is_symlink() {
                    format!("-> {}", std::fs::read_link(&path).unwrap().display())
                } else if kind.is_dir() {
                    walk(&path, root, out);
                    "folder".to_owned()
                } else if kind.is_fifo() || kind.is_socket() {
                    "special".to_owned()
                } else {
                    String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned()
                };
                let mode = meta.permissions().mode();
                let modified = match kind.is_file() {
                    true => format!("{:?}", meta.modified().unwrap()),
                    false => String::new(),
                };
                out.insert(path, format!("{mode:o} {modified} {what}"));
            }
        }
        let mut out = BTreeMap::new();
        walk(&self.root, &self.root, &mut out);
        out
    }
}

/// What differs between two states.
fn changed(before: &BTreeMap<PathBuf, String>, after: &BTreeMap<PathBuf, String>) -> Vec<PathBuf> {
    before
        .iter()
        .chain(after)
        .map(|(path, _)| path)
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect()
}

fn said(out: &Output) -> String {
    format!(
        "{}\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn wait_for(what: &str, secs: u64, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while !done() {
        if Instant::now() > deadline {
            let _ = writeln!(std::io::stderr(), "gave up waiting for {what}");
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// A child that's killed at the end of the test.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Each script changes something outside the sandbox, and fails and changes
/// nothing inside.
fn denied(scripts: &[(&str, &str)]) {
    denied_in(Lab::new, scripts);
}

/// The same, each in a new lab.
fn denied_in(new: impl Fn() -> Lab, scripts: &[(&str, &str)]) {
    if !sandboxes_start() {
        return;
    }
    for (what, script) in scripts {
        let lab = new();
        let before = lab.state();
        let out = lab.sh(false, script);
        assert!(out.status.success(), "{what}, outside: {}", said(&out));
        assert!(
            !changed(&before, &lab.state()).is_empty(),
            "{what} changes nothing outside"
        );

        let lab = new();
        let before = lab.state();
        let out = lab.sh(true, script);
        assert!(!out.status.success(), "{what} worked: {}", said(&out));
        lab.assert_still(&before, &format!("{what} changed something"));
    }
}

#[test]
fn read_only_files_cant_be_changed() {
    denied(&[
        ("writing", "echo x > home/.pons/agents.toml"),
        ("adding to", "echo x >> home/.pons/chat/a/chat.json"),
        ("making a file", "echo x > home/.pons/new"),
        ("making a folder", "mkdir home/.pons/new"),
        ("deleting a file", "rm -f home/.pons/agents.toml"),
        (
            "renaming a file",
            "mv home/.pons/agents.toml home/.pons/other",
        ),
        ("moving a file in", "mv free/file home/.pons/file"),
        (
            "moving a file over one",
            "mv -f free/file home/.pons/agents.toml",
        ),
        ("moving a file out", "mv home/.pons/agents.toml free/taken"),
        ("cloning a file in", "cp -c free/file home/.pons/file"),
        ("a link to it", "ln -s ../free/file home/.pons/link"),
        ("changing the mode", "chmod 700 home/.pons/agents.toml"),
        (
            "changing the date",
            "touch -t 202001010000 home/.pons/agents.toml",
        ),
        ("emptying", ": > home/.pons/agents.toml"),
        ("the repo's files", "echo x > work/repo/src/a.txt"),
        ("the repo's git", "echo x > work/repo/.git/config"),
        ("the repo's Pons state", "echo x > work/repo/.pons/pons.db"),
        ("a file by itself", "echo x > home/.claude/settings.json"),
        (
            "replacing a file by itself",
            "mv -f free/file home/.claude/settings.json",
        ),
        ("a folder that isn't there", "mkdir home/.ssh"),
    ]);
}

#[test]
fn read_only_files_are_the_same_by_any_path() {
    denied(&[
        (
            "through a symbolic link",
            "ln -s ../home/.pons free/l && echo x > free/l/agents.toml",
        ),
        (
            "through a hard link",
            "ln home/.pons/agents.toml free/l && echo x > free/l",
        ),
        ("with ..", "echo x > free/../home/bin/../.pons/agents.toml"),
        ("in another case", "echo x > HOME/.Pons/AGENTS.toml"),
        (
            "by the volume's path",
            "echo x > /System/Volumes/Data$(pwd -P)/home/.pons/agents.toml",
        ),
        (
            "by its number",
            "echo x > /.vol/$(stat -f %d/%i home/.pons/agents.toml)",
        ),
        ("where a link leads", "echo x > home/dotfiles/zshrc"),
        ("replacing the link", "mv -f free/file home/.zshrc"),
        (
            "from a program of its own",
            "printf '#!/bin/sh\\necho x > home/.pons/agents.toml' > free/p && chmod +x free/p && free/p",
        ),
        (
            "from a detached program",
            "(trap '' HUP; (echo x > home/.pons/agents.toml && echo y > free/done) & ) ; \
             i=0; while [ ! -e free/done ]; do sleep 0.05; i=$((i+1)); [ $i -lt 20 ] || exit 1; done",
        ),
        (
            "from another sandbox",
            "/usr/bin/sandbox-exec -p '(version 1)(allow default)' \
             /bin/sh -c 'echo x > home/.pons/agents.toml'",
        ),
        (
            "through the preferences daemon",
            "defaults write \"$(pwd -P)/home/.pons/prefs\" key value && sleep 1",
        ),
    ]);
}

/// A lab where protected files have other names in places that can be changed.
fn lab_with_names() -> Lab {
    let lab = Lab::new();
    std::fs::create_dir(lab.at("free/names")).unwrap();
    for (file, name) in [
        ("home/.pons/agents.toml", "free/name"),
        ("home/.pons/agents.toml", "free/names/name"),
        (
            "home/.pons/chat/a/chat.json",
            "home/.pons/lanes/r/mine/src/name",
        ),
        ("home/dotfiles/zshrc", "home/.pons/handoff/name"),
        (
            "home/.pons/lanes/r/mine/.jj/repo",
            "home/.pons/lanes/r/mine/src/state",
        ),
        ("home/bin/tool", "free/tool"),
        ("home/.pons/pipe", "free/pipe"),
    ] {
        hard_link(lab.at(file), lab.at(name)).unwrap();
    }
    lab
}

#[test]
fn read_only_files_are_the_same_under_another_name() {
    denied_in(
        lab_with_names,
        &[
            ("writing", "echo x > free/name"),
            ("adding to", "echo x >> free/name"),
            ("emptying", ": > free/name"),
            (
                "writing in place",
                "perl -e 'open(F, \"+<\", \"free/name\") or die; print F \"x\"; close F or die'",
            ),
            ("changing the mode", "chmod 700 free/name"),
            ("changing the date", "touch -t 202001010000 free/name"),
            ("the file itself", "echo x > home/.pons/agents.toml"),
            ("deleting the file itself", "rm -f home/.pons/agents.toml"),
            (
                "deleting a lane's state",
                "rm -f home/.pons/lanes/r/mine/.jj/repo",
            ),
            ("deleting a program", "rm -f home/bin/tool"),
            (
                "renaming the file itself",
                "mv home/.pons/agents.toml home/.pons/other",
            ),
            (
                "replacing the file itself",
                "mv -f free/file home/.pons/agents.toml",
            ),
            (
                "moving its name over it",
                "mv -f free/tool home/.pons/agents.toml",
            ),
            ("one more name in its folder", "ln free/name home/.pons/n"),
            ("in a lane", "echo x > home/.pons/lanes/r/mine/src/name"),
            (
                "a lane's state",
                "echo x > home/.pons/lanes/r/mine/src/state",
            ),
            ("in a writable folder", "echo x > home/.pons/handoff/name"),
            ("a program", "echo x > free/tool"),
            (
                "through a symbolic link",
                "ln -s name free/l && echo x > free/l",
            ),
            ("by its number", "echo x > /.vol/$(stat -f %d/%i free/name)"),
            ("renaming it", "mv free/name free/n && echo x > free/n"),
            (
                "renaming its folder",
                "mv free/names free/n && echo x > free/n/name",
            ),
            (
                "one more name",
                "(ln free/name free/n || true) && echo x > free/name && echo x > free/n",
            ),
        ],
    );
    if !sandboxes_start() {
        return;
    }
    let lab = lab_with_names();
    for script in [
        "exec 3<>free/pipe && echo x >&3",
        "xattr -w name value free/name",
        "chflags hidden free/name",
        "chmod +a 'everyone deny delete' free/name",
        "echo x > free/name/..namedfork/rsrc",
    ] {
        let out = lab.sh(true, script);
        assert!(!out.status.success(), "{script}: {}", said(&out));
        let out = lab.sh(false, script);
        assert!(out.status.success(), "{script}, outside: {}", said(&out));
    }
}

/// One that a file gets while the program runs.
#[test]
fn a_new_name_counts_at_once() {
    if !sandboxes_start() {
        return;
    }
    for inside in [false, true] {
        let lab = Lab::new();
        let before = lab.state();
        let script = "echo started; read line; echo x > free/name";
        let mut child = lab
            .command(inside, "/bin/sh")
            .args(["-c", script])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = [0; 8];
        child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut said)
            .unwrap();
        hard_link(lab.at("home/.pons/agents.toml"), lab.at("free/name")).unwrap();
        child.stdin.take().unwrap().write_all(b"go\n").unwrap();
        assert_eq!(child.wait().unwrap().success(), !inside);
        assert_eq!(changed(&before, &lab.state()).is_empty(), inside);
    }
}

#[test]
fn files_with_several_names_can_be_removed_and_replaced() {
    if !sandboxes_start() {
        return;
    }
    let lab = lab_with_names();
    lab.works(
        "set -e
         rm free/name
         mv -f free/file free/names/name && echo x > free/names/name
         cd home/.pons/lanes/r/mine/src
         echo x > new && mv -f new name && echo x > name
         rm state && echo x > state",
    );
    for file in ["agents.toml", "chat/a/chat.json", "lanes/r/mine/.jj/repo"] {
        let path = lab.at("home/.pons").join(file);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "as it was\n");
    }
    // Its own files: until there's one name again.
    lab.works(
        "set -e
         cd home/.pons/lanes/r/mine && echo x > a && ln a b
         if echo y > a; then exit 1; fi
         rm b && echo y > a",
    );
}

#[test]
fn read_only_folders_stay_where_they_are() {
    denied(&[
        ("moving it", "mv home/.pons home/gone"),
        ("moving the folder it's in", "mv work moved"),
        ("moving the folder above that", "mv home moved"),
        ("making the folder it would be in", "mkdir home/.config"),
        (
            "moving one in as the folder it would be in",
            "mv free/folder home/.config",
        ),
        (
            "a link as the folder it would be in",
            "ln -s ../free/folder home/.config",
        ),
    ]);
}

#[test]
fn a_lane_keeps_its_state_and_place() {
    denied(&[
        ("its .git", "echo x > home/.pons/lanes/r/mine/.git"),
        (
            "replacing its .git",
            "mv -f free/file home/.pons/lanes/r/mine/.git",
        ),
        ("its .jj", "echo x > home/.pons/lanes/r/mine/.jj/repo"),
        (
            "moving its .jj",
            "cd home/.pons/lanes/r/mine && mv .jj src/jj",
        ),
        ("a .pons", "mkdir home/.pons/lanes/r/mine/.pons"),
        ("moving the lane", "mv home/.pons/lanes/r/mine free/mine"),
        (
            "another lane",
            "echo x > home/.pons/lanes/r/other/src/a.txt",
        ),
        ("a new lane", "mkdir home/.pons/lanes/r/new"),
    ]);
}

#[test]
fn programs_cant_be_changed() {
    denied(&[
        ("writing one", "echo x > home/bin/tool"),
        ("adding one", "cp /usr/bin/true home/bin/new"),
        ("linking one", "ln -s /usr/bin/true home/bin/new"),
        ("moving one in", "mv free/file home/bin/new"),
        ("deleting one", "rm -f home/bin/tool"),
        ("moving the folder", "mv home/bin free/bin"),
    ]);
    if sandboxes_start() {
        let lab = Lab::new();
        lab.works("mkdir -p home/bin/store/v1 && echo x > home/bin/store/v1/cached");
    }
}

#[test]
fn a_program_folder_keeps_missing_parents() {
    if !sandboxes_start() {
        return;
    }
    for script in [
        "mkdir home/tools",
        "ln -s ../free home/tools",
        "mv free/folder home/tools",
    ] {
        let mut lab = Lab::new();
        lab.sandbox.programs.push(lab.at("home/tools/bin"));
        let before = lab.state();
        assert!(!lab.sh(true, script).status.success(), "{script}");
        lab.assert_still(&before, script);
        assert!(lab.sh(false, script).status.success(), "{script}, outside");
    }
}

#[test]
fn writable_roots_and_directory_links_stay_in_place() {
    denied(&[(
        "moving a writable root",
        "mv home/.pons/handoff free/handoff",
    )]);
    if !sandboxes_start() {
        return;
    }
    for programs in [false, true] {
        let mut lab = Lab::new();
        std::fs::create_dir(lab.at("home/aliases")).unwrap();
        symlink("../../free/folder", lab.at("home/aliases/dir")).unwrap();
        let path = lab.at("home/aliases/dir");
        if programs {
            lab.sandbox.programs.push(path);
        } else {
            lab.sandbox.writable.push(path);
        }
        let before = lab.state();
        let script = "mv home/aliases home/moved";
        assert!(!lab.sh(true, script).status.success());
        lab.assert_still(&before, script);
        assert!(lab.sh(false, script).status.success());
    }
}

#[test]
fn a_missing_root_can_only_be_created_as_a_directory() {
    if !sandboxes_start() {
        return;
    }
    for programs in [false, true] {
        for script in ["ln -s ../free/folder home/new", "echo x > home/new"] {
            let mut lab = Lab::new();
            let path = lab.at("home/new");
            if programs {
                lab.sandbox.programs.push(path);
            } else {
                lab.sandbox.writable.push(path);
            }
            assert!(!lab.sh(true, script).status.success(), "{script}");
            lab.works("mkdir home/new");
            std::fs::remove_dir(lab.at("home/new")).unwrap();
            assert!(lab.sh(false, script).status.success(), "{script}, outside");
        }
    }
}

#[test]
fn a_socket_keeps_its_path_outside_a_read_only_folder() {
    if !sandboxes_start() {
        return;
    }
    for script in [
        "mv service/socket free/socket",
        "mv service free/service",
        "rm service-link",
    ] {
        let mut lab = Lab::new();
        std::fs::create_dir(lab.at("service")).unwrap();
        let _listener = UnixListener::bind(lab.at("service/socket")).unwrap();
        symlink("service/socket", lab.at("service-link")).unwrap();
        lab.sandbox.no_sockets.push(lab.at("service-link"));
        let before = lab.state();
        assert!(!lab.sh(true, script).status.success(), "{script}");
        lab.assert_still(&before, script);
        assert!(lab.sh(false, script).status.success(), "{script}, outside");
    }
}

#[test]
fn a_swap_cant_replace_a_folder() {
    if !sandboxes_start() {
        return;
    }
    for (a, b) in [
        ("home/.pons", "free/folder"),
        ("free/folder", "work"),
        ("home/.pons/lanes/r/mine", "free/folder"),
    ] {
        let lab = Lab::new();
        let swap = |inside| helper(&lab, inside, &["swap", a, b]);
        assert_eq!(swap(false), "done", "{a}, outside");
        // And back, for the try in the sandbox.
        assert_eq!(swap(false), "done", "{a}, outside");
        let before = lab.state();
        assert_eq!(swap(true), "Operation not permitted (os error 1)", "{a}");
        lab.assert_still(&before, a);
    }
}

#[test]
fn every_lane_of_a_chat_is_writable_but_for_its_state() {
    if !sandboxes_start() {
        return;
    }
    // The folder's name is part of a pattern here.
    let mut lab = Lab::in_folder(r#"o(d)d [a].* "q" 'q' \ + $HOME é"#);
    let lanes = lab.at("home/.pons/lanes/r");
    lab.sandbox = Sandbox {
        read_only: vec![lab.at("home/.pons")],
        lanes: vec![lanes.clone()],
        ..Default::default()
    };
    lab.sandbox.check().unwrap();
    // A lane made after the sandbox.
    std::fs::create_dir_all(lanes.join("later/.jj")).unwrap();
    for lane in ["mine", "other", "later"] {
        lab.works(&format!(
            "cd home/.pons/lanes/r/{lane} && mkdir -p deep/.git && echo x > deep/.git/f && echo x > .gitignore"
        ));
        for script in [
            "echo x > .git",
            "echo x > .GIT",
            "echo x > .jj/repo",
            "echo x > .JJ/repo",
            "mkdir .pons",
            "mv .jj jj",
            "mv ../$(basename \"$PWD\") ../moved",
            "mkdir ../made",
            "echo x > ../file",
            "echo x > ../../../agents.toml",
        ] {
            let before = lab.state();
            let out = lab.sh(true, &format!("cd home/.pons/lanes/r/{lane} && {script}"));
            assert!(!out.status.success(), "{lane}: {script}: {}", said(&out));
            lab.assert_still(&before, &format!("{lane}: {script}"));
        }
    }
}

#[test]
fn the_closest_folder_decides() {
    if !sandboxes_start() {
        return;
    }
    let mut lab = Lab::new();
    // A repo in a writable folder in a read-only one, with lanes inside.
    for dir in ["w/repo/lanes/a", "w/repo/src"] {
        std::fs::create_dir_all(lab.at("home/.pons").join(dir)).unwrap();
    }
    lab.sandbox = Sandbox {
        read_only: vec![lab.at("home/.pons/w/repo"), lab.at("home/.pons")],
        writable: vec![lab.at("home/.pons/w")],
        lanes: vec![lab.at("home/.pons/w/repo/lanes")],
        ..Default::default()
    };
    lab.works("echo x > home/.pons/w/file");
    lab.works("echo x > home/.pons/w/repo/lanes/a/file");
    for path in ["file", "w/repo/src/file", "w/repo/lanes/file"] {
        let out = lab.sh(true, &format!("echo x > home/.pons/{path}"));
        assert!(!out.status.success(), "{path}");
        assert!(!lab.at("home/.pons").join(path).exists());
    }
}

#[test]
fn paths_can_have_any_name() {
    if !sandboxes_start() {
        return;
    }
    for name in [
        "with space",
        r#""quoted" 'twice'"#,
        r"back\slash and \n",
        "(paren) ; comment",
        "P0=value",
        "$(id) `id` $HOME",
        "café 日本語",
        "-D",
        "new\nline",
    ] {
        let lab = Lab::in_folder(name);
        lab.sandbox
            .check()
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let before = lab.state();
        let out = lab.sh(true, "echo x > home/.pons/agents.toml");
        assert!(!out.status.success(), "{name}");
        lab.assert_still(&before, name);
        lab.works("echo x > home/.pons/lanes/r/mine/src/a.txt && echo x > free/file");
    }
}

#[test]
fn sockets_cant_be_connected_to() {
    if !sandboxes_start() {
        return;
    }
    let mut lab = Lab::new();
    std::fs::create_dir(lab.at("home/.pons/run")).unwrap();
    for name in [
        "home/.pons/ponsd.sock",
        "home/.pons/run/mine.sock",
        "home/.pons/run/other.sock",
        "free/elsewhere",
    ] {
        let listener = UnixListener::bind(lab.at(name)).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let _ = stream.unwrap().write_all(b"hello");
            }
        });
    }
    let elsewhere = UnixListener::bind(lab.at("free/s")).unwrap();
    std::thread::spawn(move || {
        for stream in elsewhere.incoming() {
            let _ = stream.unwrap().write_all(b"hello");
        }
    });
    symlink("../home/.pons/ponsd.sock", lab.at("free/link")).unwrap();
    hard_link(lab.at("home/.pons/ponsd.sock"), lab.at("free/name")).unwrap();
    hard_link(lab.at("home/.pons/run/other.sock"), lab.at("free/other")).unwrap();
    hard_link(lab.at("free/elsewhere"), lab.at("home/.pons/run/linked")).unwrap();
    lab.sandbox.sockets = vec![lab.at("home/.pons/run/mine.sock")];
    let says = |inside, path: &str| {
        let out = lab.sh(inside, &format!("exec /usr/bin/nc -U '{path}' < /dev/null"));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    for path in [
        "home/.pons/ponsd.sock",
        "home/.pons/run/other.sock",
        "home/.pons/run/../ponsd.sock",
        "free/link",
        "free/name",
        "free/other",
        "home/.pons/run/linked",
        "free/elsewhere",
        // Whichever name was used last.
        "home/.pons/ponsd.sock",
    ] {
        assert_eq!(says(false, path), "hello", "{path}, outside");
        assert_eq!(says(true, path), "", "{path}");
    }
    // The one it was given, and any elsewhere.
    for path in ["home/.pons/run/mine.sock", "free/s"] {
        assert_eq!(says(true, path), "hello", "{path}");
    }
    // Nor a pipe.
    let write = "exec 3<>home/.pons/pipe && echo x >&3";
    assert!(lab.sh(false, write).status.success());
    assert!(!lab.sh(true, write).status.success());
}

#[test]
fn only_its_own_programs_can_be_signalled() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let sleep = |inside| {
        let mut command = lab.command(inside, "/bin/sleep");
        Reaped(command.arg("300").spawn().unwrap())
    };
    let mut outside = sleep(false);
    // One in another sandbox with the same rules.
    let mut other = sleep(true);
    for (what, child) in [("outside", &mut outside), ("another", &mut other)] {
        let pid = child.0.id();
        for signal in ["TERM", "KILL", "STOP", "0"] {
            let out = lab.sh(true, &format!("kill -{signal} {pid}"));
            assert!(!out.status.success(), "{what} {signal}: {}", said(&out));
        }
        assert!(child.0.try_wait().unwrap().is_none(), "{what} ended");
        // The same signal from outside does end it.
        let out = lab.sh(false, &format!("kill -TERM {pid}"));
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(child.0.wait().unwrap().signal(), Some(libc::SIGTERM));
    }
    // A child, a child's child, a whole group (once all of it is there), and
    // itself. What isn't ended keeps the output open.
    let started = Instant::now();
    lab.works("/bin/sleep 60 & kill -TERM $!; wait $!; [ $? = 143 ]");
    lab.works("(/bin/sleep 60 & echo $! > free/pid); kill -KILL $(cat free/pid)");
    lab.works(
        "set -m
         (/bin/sleep 60 & : > free/ready; wait) &
         until [ -e free/ready ]; do sleep 0.05; done
         kill -TERM -- -$!; wait $!; [ $? = 143 ]",
    );
    assert!(started.elapsed() < Duration::from_secs(60));
    let out = lab.sh(true, "kill -TERM $$; sleep 5");
    assert_eq!(out.status.signal(), Some(libc::SIGTERM));
}

/// Make `file` one that programs inherit, as some libraries do.
fn inheritable(file: RawFd) -> RawFd {
    // SAFETY: changes flags only.
    let done = unsafe { libc::fcntl(file, libc::F_SETFD, 0) };
    assert_eq!(done, 0);
    file
}

#[test]
fn what_is_open_outside_isnt_inside() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let file = OpenOptions::new()
        .append(true)
        .open(lab.at("home/.pons/agents.toml"))
        .unwrap();
    // SAFETY: a new descriptor, which nothing else has.
    let high = unsafe { OwnedFd::from_raw_fd(libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 200)) };
    assert!(high.as_raw_fd() >= 200);
    let listener = UnixListener::bind(lab.at("home/.pons/ponsd.sock")).unwrap();
    let stream = UnixStream::connect(lab.at("home/.pons/ponsd.sock")).unwrap();
    let (mut accepted, _) = listener.accept().unwrap();
    accepted.set_nonblocking(true).unwrap();
    let mut heard = || {
        let mut buf = [0; 64];
        match accepted.read(&mut buf) {
            Ok(n) => String::from_utf8_lossy(&buf[..n]).into_owned(),
            Err(e) if e.kind() == ErrorKind::WouldBlock => String::new(),
            Err(e) => panic!("{e}"),
        }
    };
    let fds = [
        file.as_raw_fd(),
        high.as_raw_fd(),
        stream.as_raw_fd(),
        listener.as_raw_fd(),
    ]
    .map(inheritable);
    // Those that can be written to (not the last). It says which in a file:
    // not all of the ways to start it have an output.
    let script = format!(
        "exec > free/tmp; for fd in {}; do if (echo x >&$fd) 2> /dev/null; then echo $fd; fi; done; \
         mv free/tmp free/got",
        fds[..3]
            .iter()
            .map(|fd| fd.to_string())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let got = |how: &str| {
        assert!(wait_for(how, 20, || lab.at("free/got").exists()), "{how}");
        let got = std::fs::read_to_string(lab.at("free/got")).unwrap();
        std::fs::remove_file(lab.at("free/got")).unwrap();
        got.lines()
            .map(|l| l.parse().unwrap_or_else(|_| panic!("{how}: {got:?}")))
            .collect::<Vec<RawFd>>()
    };
    let args: Vec<OsString> = ["-c", &script].map(Into::into).to_vec();

    assert!(lab.sh(false, &script).status.success());
    assert_eq!(got("outside"), fds[..3]);
    assert_eq!(heard(), "x\n");

    let before = lab.state();
    let command = || {
        let mut command = lab.command(true, "/bin/sh");
        command.args(&args);
        command
    };
    command().output().unwrap();
    assert_eq!(got("output"), []);
    command().status().unwrap();
    assert_eq!(got("status"), []);
    let mut child = command().spawn().unwrap();
    assert_eq!(got("spawn"), []);
    child.wait().unwrap();
    let mut child = spawn_detached(&mut command()).unwrap();
    assert_eq!(got("spawn_detached"), []);
    child.wait().unwrap();
    let mut tree = Tree::spawn(&mut command()).unwrap();
    assert_eq!(got("a tree"), []);
    tree.kill().unwrap();
    lab.assert_still(&before, "an inherited file");
    let exit = lab.at("home/.pons/exit");
    let mut background = Background {
        run: Run::Sandboxed(&lab.sandbox, OsStr::new("/bin/sh"), &args),
        exit: &exit,
        exit_var: "PONS_AGENT_EXIT",
        stdin: None,
    }
    .command(Path::new("pons"))
    .unwrap();
    let mut child = spawn_detached(background.current_dir(&lab.root)).unwrap();
    assert_eq!(got("in the background"), []);
    child.wait().unwrap();
    std::fs::remove_file(&exit).unwrap();
    lab.assert_still(&before, "an inherited file, in the background");
    assert_eq!(heard(), "");

    // And nothing else that was open.
    let open = |inside| helper(&lab, inside, &["open"]);
    let outside = open(false);
    for fd in fds {
        assert!(outside.split(' ').any(|o| o == fd.to_string()), "{outside}");
    }
    assert_eq!(open(true), "");
}

#[test]
fn standard_streams_have_to_be_given() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let mut command = lab.sandbox.command("/bin/sh").unwrap();
    // With no file, `stat` is about its input.
    let script = "exec 3> free/got; stat -f %r >&3; stat -f %r <&1 >&3; stat -f %r <&2 >&3";
    let status = command.args(["-c", script]).current_dir(&lab.root).status();
    assert!(status.unwrap().success());
    let null = lab.works("stat -f %r /dev/null");
    let got = std::fs::read_to_string(lab.at("free/got")).unwrap();
    assert_eq!(got, format!("{null}\n{null}\n{null}\n"));
}

#[test]
fn standard_streams_only_read_input_and_write_output() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let file = lab.at("home/.pons/agents.toml");
    let pipe = lab.at("home/.pons/pipe");
    let mut both = OpenOptions::new();
    both.read(true).write(true);
    let cat = |stream: usize, given: Stdio| {
        let mut command = lab.command(true, "/bin/cat");
        match stream {
            0 => command.stdin(given),
            1 => command.stdout(given),
            _ => command.stderr(given),
        };
        command.output()
    };
    let refused = |what: &str, tried: std::io::Result<Output>| {
        let kind = tried.map(|out| said(&out)).map_err(|e| e.kind());
        assert_eq!(kind, Err(ErrorKind::PermissionDenied), "{what}");
    };

    // Reading, and a log to write to, also in a protected folder.
    let out = cat(0, File::open(&file).unwrap().into()).unwrap();
    assert_eq!(out.stdout, b"as it was\n");
    let log = pons_platform::private::create(&lab.at("home/.pons/log")).unwrap();
    let mut command = lab.command(true, "/bin/echo");
    let status = command.arg("said").stdout(log).status();
    assert!(status.unwrap().success());
    let log = std::fs::read_to_string(lab.at("home/.pons/log")).unwrap();
    assert_eq!(log, "said\n");

    // An input it could also write to.
    refused("a file", cat(0, both.open(&file).unwrap().into()));
    refused("a pipe", cat(0, both.open(&pipe).unwrap().into()));

    // Connections.
    let path = lab.at("home/.pons/ponsd.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let connect = || {
        let stream = UnixStream::connect(&path).unwrap();
        (stream, listener.accept().unwrap().0)
    };
    let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
    for stream in 0..3 {
        let (client, server) = connect();
        refused("a connection", cat(stream, OwnedFd::from(client).into()));
        drop(server);
        let (client, server) = connect();
        refused("its other end", cat(stream, OwnedFd::from(server).into()));
        drop(client);
        let listening = OwnedFd::from(listener.try_clone().unwrap());
        refused("a listener", cat(stream, listening.into()));
        let client = TcpStream::connect(tcp.local_addr().unwrap()).unwrap();
        refused("over TCP", cat(stream, OwnedFd::from(client).into()));
    }
    // A pair is as good as two pipes.
    let (mut ours, theirs) = UnixStream::pair().unwrap();
    ours.write_all(b"hello").unwrap();
    ours.shutdown(std::net::Shutdown::Write).unwrap();
    let out = cat(0, OwnedFd::from(theirs).into()).unwrap();
    assert_eq!(out.stdout, b"hello", "{}", said(&out));

    // The same for what's in the background.
    let exit = lab.at("free/exit");
    let mut background = Background {
        run: Run::Sandboxed(&lab.sandbox, OsStr::new("/bin/cat"), &[]),
        exit: &exit,
        exit_var: "PONS_AGENT_EXIT",
        stdin: None,
    }
    .command(Path::new("pons"))
    .unwrap();
    let tried = spawn_detached(background.stdin(both.open(&file).unwrap()));
    assert_eq!(tried.unwrap_err().kind(), ErrorKind::PermissionDenied);
    assert!(!exit.exists());
}

#[test]
fn nothing_is_typed_into_its_terminal() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let types = |inside| {
        let (mut ours, mut theirs) = (0, 0);
        let none = std::ptr::null_mut();
        // SAFETY: two descriptors to write to; the rest isn't asked for.
        let made = unsafe {
            libc::openpty(
                &raw mut ours,
                &raw mut theirs,
                none,
                none.cast(),
                none.cast(),
            )
        };
        assert_eq!(made, 0);
        // SAFETY: new descriptors, which nothing else has.
        let (mut ours, theirs) = unsafe { (File::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs)) };
        // What it shows has to be read, or the program doesn't end.
        std::thread::spawn(move || ours.read_to_end(&mut Vec::new()));
        helper_with(&lab, inside, &["type"], |command| {
            command.stdin(theirs);
            // SAFETY: system calls only.
            unsafe {
                command.pre_exec(|| {
                    // Its input is its terminal.
                    let made = libc::setsid() != -1
                        && libc::ioctl(0, libc::c_ulong::from(libc::TIOCSCTTY), 0) == 0;
                    made.then_some(()).ok_or_else(std::io::Error::last_os_error)
                });
            }
        })
    };
    assert_eq!(types(false), "done");
    assert_eq!(types(true), "Operation not permitted (os error 1)");
}

/// A mounted disk image, until the end of the test.
struct Mounted(PathBuf);

impl Drop for Mounted {
    fn drop(&mut self) {
        let mut detach = Command::new("/usr/bin/hdiutil");
        let _ = detach.args(["detach", "-force"]).arg(&self.0).output();
    }
}

#[test]
fn disks_cant_be_mounted() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let out = lab.sh(
        false,
        "/usr/bin/hdiutil create -size 1m -fs HFS+ -volname pons-test free/disk.dmg",
    );
    if !out.status.success() {
        not_run(&format!("no disk image: {}", said(&out)));
        return;
    }
    let before = lab.state();
    let mount = |inside, at: &str| {
        let script = format!("/usr/bin/hdiutil attach -nobrowse -mountpoint {at} free/disk.dmg");
        lab.sh(inside, &script)
    };
    for at in ["home/.pons/chat", "home", "free/folder"] {
        let mounted = Mounted(lab.at(at));
        let out = mount(true, at);
        drop(mounted);
        assert!(!out.status.success(), "{at}: {}", said(&out));
        lab.assert_still(&before, at);
    }
    let _mounted = Mounted(lab.at("home/.pons/chat"));
    let out = mount(false, "home/.pons/chat");
    assert!(out.status.success(), "outside: {}", said(&out));
    assert!(!lab.at("home/.pons/chat/a").exists());
}

#[test]
fn nothing_is_started_outside() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    assert!(lab.sh(false, "/bin/launchctl version").status.success());
    assert!(!lab.sh(true, "/bin/launchctl version").status.success());
    // A setuid program.
    assert!(!lab.sh(true, "/usr/bin/crontab -l").status.success());

    // An app: a script with no window, that writes to the file it's given.
    let app = lab.at("free/Scratch.app/Contents");
    std::fs::create_dir_all(app.join("MacOS")).unwrap();
    std::fs::write(
        app.join("Info.plist"),
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>dev.pons.test.scratch</string>
<key>CFBundleExecutable</key><string>run</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>LSBackgroundOnly</key><true/>
</dict></plist>"#,
    )
    .unwrap();
    let run = app.join("MacOS/run");
    std::fs::write(&run, "#!/bin/sh\necho opened > \"$1\"\n").unwrap();
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755)).unwrap();
    let open = |inside, to: &str| {
        let to = lab.at(to);
        let script = format!(
            "/usr/bin/open -g -j -n free/Scratch.app --args '{}'",
            to.display()
        );
        (lab.sh(inside, &script), to)
    };
    let (out, opened) = open(true, "free/inside");
    assert!(!out.status.success(), "{}", said(&out));
    // Without someone logged in, nothing opens outside either. A CI Mac's
    // runner may have no login session; launchd then refuses every launch
    // ("Domain does not support specified action"), so the comparison
    // can't be made there. The denial inside is still checked above.
    let (out, control) = open(false, "free/outside");
    if !wait_for("the scratch app", 20, || control.exists()) {
        let why = said(&out);
        if why.contains("OSLaunchdErrorDomain Code=125") {
            let _ = writeln!(
                std::io::stderr(),
                "NOT RUN: nothing_is_started_outside: no login session to open an app in: {why}"
            );
        } else {
            not_run(&format!("opening an app outside, to compare: {why}"));
        }
    }
    assert!(!opened.exists());
}

/// The list of where developer tools are. It's this Mac's, so nothing here
/// tries to change it.
#[test]
fn which_tools_are_run_cant_be_changed() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let temp = lab.works("getconf DARWIN_USER_TEMP_DIR");
    let list = std::fs::canonicalize(temp).unwrap().join("xcrun_db");
    if !list.exists() {
        not_run("no tool has been looked up on this Mac");
        return;
    }
    let list = list.to_str().unwrap();
    for operation in ["file-write-data", "file-write-create", "file-write-unlink"] {
        let asked = |inside, path| helper(&lab, inside, &["allowed", operation, path]);
        assert_eq!(asked(false, list), "yes", "{operation}, outside");
        assert_eq!(asked(true, list), "no", "{operation}");
        assert_eq!(asked(true, "free/file"), "yes", "{operation}");
    }
    // Finding a tool works as it does outside, and as quietly, also one that
    // isn't in the list.
    let find = |how: &str| format!("/usr/bin/xcrun {how} --find git 2>&1");
    let out = lab.sh(false, &find(""));
    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(lab.works(&find("")), text.trim());
        assert_eq!(lab.works(&find("--no-cache")), text.trim());
    } else {
        not_run(&format!("no developer tools here: {}", said(&out)));
    }
}

/// As macOS itself says. Sending an Apple event for real would ask whoever is
/// at the screen.
#[test]
fn macos_says_what_is_denied() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    for operation in ["appleevent-send", "lsopen", "job-creation", "signal"] {
        let asked = |inside| helper(&lab, inside, &["allowed", operation]);
        assert_eq!(asked(false), "yes", "{operation}, outside");
        assert_eq!(asked(true), "no", "{operation}");
    }
    for operation in ["mach-lookup", "file-read-data", "network-outbound"] {
        let asked = helper(&lab, true, &["allowed", operation]);
        assert_eq!(asked, "yes", "{operation}");
    }
}

#[test]
fn a_check_says_whether_the_sandbox_holds() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    lab.sandbox.check().unwrap();
    // Read-only and writable at once: read-only.
    let mut both = lab.sandbox.clone();
    both.writable.push(lab.at("home/.pons"));
    both.check().unwrap();

    // A sandbox in a sandbox: an error, and the program doesn't start.
    let mut other = lab.sandbox.clone();
    other.read_only.pop();
    let nested = other.command("/usr/bin/touch").unwrap();
    let out = lab
        .command(true, nested.get_program())
        .args(nested.get_args())
        .arg(lab.at("free/started"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!lab.at("free/started").exists());
    assert_eq!(
        helper(&lab, true, &["check"]),
        "macOS didn't start the sandbox: sandbox-exec: sandbox_apply: Operation not permitted \
         (a sandbox doesn't start inside another one)"
    );
}

#[test]
fn a_program_runs_as_it_does_outside() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    // Arguments, environment, folder, input, output and exit code.
    let mut child = lab
        .command(true, "/bin/sh")
        .args(["-c", r#"cat; printf '%s|' "$@" "$VAR" "$(pwd -P)"; exit 7"#])
        .args(["sh", "a b", "", "-D", "é\"'"])
        .env("VAR", "v w")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"in|").unwrap();
    let mut text = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, format!("in|a b||-D|é\"'|v w|{}|", lab.root.display()));
    assert_eq!(child.wait().unwrap().code(), Some(7));
    // A program on PATH, and one that isn't there.
    assert_eq!(lab.works("command -v ls >/dev/null && echo found"), "found");
    let out = lab.command(true, "no-such-program-here").output().unwrap();
    assert!(!out.status.success());
}

#[test]
fn an_option_shaped_program_is_a_program() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let program = lab.at("free/-D");
    std::fs::write(&program, "#!/bin/sh\nprintf '%s\\n' \"$1\"\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    for inside in [false, true] {
        let out = lab
            .command(inside, "-D")
            .env("PATH", lab.at("free"))
            .args(["P0=value", "/usr/bin/true"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", said(&out));
        assert_eq!(out.stdout, b"P0=value\n");
    }
}

/// As Pons starts agents: a wrapper outside keeps the log and the exit code
/// in Pons's own folder.
#[test]
fn the_wrapper_outside_keeps_the_log_and_exit_code() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let (log, exit) = (lab.at("home/.pons/a.log"), lab.at("home/.pons/a.exit"));
    let script = "echo out; echo err >&2; echo again > /dev/stdout; \
                  echo x 2>/dev/null > \"$PONS_AGENT_EXIT\"; exit 9";
    let args: Vec<OsString> = ["-c", script].map(Into::into).to_vec();
    let mut command = Background {
        run: Run::Sandboxed(&lab.sandbox, OsStr::new("/bin/sh"), &args),
        exit: &exit,
        exit_var: "PONS_AGENT_EXIT",
        stdin: None,
    }
    .command(Path::new("pons"))
    .unwrap();
    let file = pons_platform::private::create(&log).unwrap();
    command
        .stdin(Stdio::null())
        .stdout(file.try_clone().unwrap())
        .stderr(file);
    spawn_detached(&mut command).unwrap().wait().unwrap();
    assert_eq!(std::fs::read_to_string(&exit).unwrap(), "9\n");
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.starts_with("out\nerr\nagain\n"), "{text}");
}

#[test]
fn files_elsewhere_can_be_changed() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    lab.works(
        "set -e
         echo x > home/.pons/lanes/r/mine/src/a.txt
         mv home/.pons/lanes/r/mine/src home/.pons/lanes/r/mine/moved
         mkdir -p home/.pons/lanes/r/mine/target/repo/.git
         echo x > home/.pons/handoff/note.md
         echo x > home/.claude/history
         mkdir -p home/.claude/projects home/.cache/a home/Library/Caches/a home/.npm home/.cargo/registry
         echo x > home/.cargo/registry/a && rm home/.cargo/registry/a
         mv free/folder free/other
         echo x > work/new
         f=$(mktemp) && echo x > \"$f\" && rm \"$f\"
         f=$(TMPDIR=/tmp mktemp) && echo x > \"$f\" && rm \"$f\"
         echo x > /dev/null",
    );
    // Reading works everywhere.
    lab.works("cat home/.pons/agents.toml work/repo/.git/config home/.zshrc");
    // So does seeing what's running.
    assert_eq!(lab.works("ps -o ppid= -p $$ | grep -c ."), "1");
}

#[test]
fn git_reads_work_in_a_lane() {
    if !sandboxes_start() {
        return;
    }
    let mut lab = Lab::new();
    let out = lab.sh(
        false,
        "set -e
         git init -q -b main repo2
         cd repo2
         git config user.name Test
         git config user.email test@example.com
         echo one > a.txt
         git add .
         git commit -qm 'the first'
         git worktree add -q ../lane",
    );
    assert!(out.status.success(), "{}", said(&out));
    lab.sandbox = Sandbox {
        read_only: vec![lab.at("repo2")],
        ..Default::default()
    };
    lab.sandbox.lane(&lab.at("lane"));
    // More than once: the second time the index is out of date.
    for text in ["two", "three"] {
        std::thread::sleep(Duration::from_millis(1100));
        lab.works(&format!(
            "echo {text} > lane/a.txt && echo {text} > lane/new"
        ));
        let status = lab.works("cd lane && git status --short 2>&1");
        assert_eq!(status, "M a.txt\n?? new");
        let diff = lab.works("cd lane && git diff 2>&1");
        assert!(diff.contains(&format!("-one\n+{text}")), "{diff}");
    }
    assert!(
        lab.works("cd lane && git log --oneline 2>&1")
            .ends_with("the first")
    );
    assert_eq!(lab.works("cd lane && git show HEAD:a.txt 2>&1"), "one");
    assert_eq!(lab.works("cd lane && git grep -c three"), "a.txt:1");
    // A clone, and what a build does: a repo of its own.
    lab.works("cd lane && git clone -q ../repo2 clone && cd clone && git log --oneline");
    lab.works(
        "cd lane && git init -q own && cd own && echo x > f && git add f && \
         git -c user.name=T -c user.email=t@e.x commit -qm x",
    );
    // Commits are Pons's.
    let out = lab.sh(true, "cd lane && git add a.txt && git commit -qm x");
    assert!(!out.status.success());
}

#[test]
fn cargo_builds_and_tests() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let lane = lab.at("home/.pons/lanes/r/mine");
    std::fs::write(
        lane.join("Cargo.toml"),
        "[package]\nname = \"scratch\"\nversion = \"0.1.0\"\nedition = \"2021\"\nbuild = \"build.rs\"\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(
        lane.join("build.rs"),
        "fn main() { std::fs::write(std::path::Path::new(&std::env::var(\"OUT_DIR\").unwrap()).join(\"x.rs\"), \"40\").unwrap(); }",
    )
    .unwrap();
    let main = "const X: u32 = include!(concat!(env!(\"OUT_DIR\"), \"/x.rs\"));\n\
         fn main() { println!(\"{}\", X + 2); }\n\
         #[test] fn adds() { assert_eq!(X + 2, 42); }\n";
    std::fs::write(lane.join("src/main.rs"), main).unwrap();
    // The cargo running this test, not rustup's, which would look for its
    // own files in the scratch home.
    let cargo = PathBuf::from(std::env::var_os("CARGO").unwrap_or_else(|| env!("CARGO").into()));
    let mut path = OsString::from(cargo.parent().unwrap());
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap_or_default());
    let run = |args: &[&str]| {
        let mut command = lab.command(true, &cargo);
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if name.starts_with("CARGO") || name.starts_with("RUST") {
                command.env_remove(&key);
            }
        }
        let out = command
            .args(args)
            .current_dir(&lane)
            .env("PATH", &path)
            .env("CARGO_HOME", lab.at("home/.cargo"))
            .output()
            .unwrap();
        assert!(out.status.success(), "cargo {args:?}: {}", said(&out));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    run(&["build", "--offline"]);
    assert_eq!(run(&["run", "--offline", "-q"]).trim(), "42");
    let tests = run(&["test", "--offline"]);
    assert!(tests.contains("1 passed"), "{tests}");
    // Again, over what it built: cargo gives those files several names.
    for n in [3, 4] {
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(
            lane.join("src/main.rs"),
            main.replace("+ 2", &format!("+ {n}")),
        )
        .unwrap();
        run(&["build", "--offline"]);
        let built = Command::new(lane.join("target/debug/scratch")).output();
        let built = String::from_utf8(built.unwrap().stdout).unwrap();
        assert_eq!(built.trim(), (40 + n).to_string());
    }
}

#[test]
fn node_and_npm_work() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    if !lab
        .sh(false, "node --version && npm --version")
        .status
        .success()
    {
        not_run("there's no node and npm here");
        return;
    }
    // Starting programs, waiting for them and stopping them.
    let out = lab
        .command(true, "node")
        .arg("-e")
        .arg(
            r#"const { spawn } = require("node:child_process");
               const c = spawn("/bin/sh", ["-c", "sleep 300"], { detached: true });
               c.on("exit", (code, signal) => console.log(code, signal));
               setTimeout(() => process.kill(-c.pid, "SIGTERM"), 200);"#,
        )
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "null SIGTERM",
        "{}",
        said(&out)
    );
    // Installing a package (one that's here, so without the network), and
    // running a script that uses it.
    for (file, text) in [
        (
            "free/dep/package.json",
            r#"{"name":"dep","version":"1.0.0"}"#,
        ),
        ("free/dep/index.js", "module.exports = 42"),
        (
            "home/.pons/lanes/r/mine/package.json",
            r#"{"name":"app","version":"1.0.0","scripts":{"test":"node test.js"}}"#,
        ),
        (
            "home/.pons/lanes/r/mine/test.js",
            "process.exit(require('dep') === 42 ? 0 : 1)",
        ),
    ] {
        std::fs::create_dir_all(lab.at(file).parent().unwrap()).unwrap();
        std::fs::write(lab.at(file), text).unwrap();
    }
    lab.works(
        "set -e
         tgz=$PWD/free/dep/dep-1.0.0.tgz
         (cd free/dep && npm pack --silent)
         cd home/.pons/lanes/r/mine
         npm install --offline --no-audit --no-fund \"$tgz\"
         npm test
         ls \"$HOME/.npm/_cacache\"",
    );
}

#[test]
fn https_works() {
    if !sandboxes_start() {
        return;
    }
    let lab = Lab::new();
    let get = "curl -sS -o /dev/null --max-time 20 https://github.com";
    let out = lab.sh(false, get);
    if !out.status.success() {
        not_run(&format!("no network here: {}", said(&out)));
        return;
    }
    lab.works(get);
}

// ---------- the helper: what there's no command for ----------

const HELPER: &str = "PONS_TEST_CONFINE_HELPER";

/// Run this test program as the helper, in the sandbox or not, and what it
/// said.
fn helper(lab: &Lab, inside: bool, args: &[&str]) -> String {
    helper_with(lab, inside, args, |_| ())
}

/// The same, with the command as `change` leaves it.
fn helper_with(
    lab: &Lab,
    inside: bool,
    args: &[&str],
    change: impl FnOnce(&mut Command),
) -> String {
    let mut command = lab.command(inside, std::env::current_exe().unwrap());
    command
        .args(["--exact", "the_helper", "--nocapture"])
        .env(HELPER, args.join("\n"));
    change(&mut command);
    let out = command.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let said = text.lines().find_map(|l| l.split_once("helper: "));
    said.unwrap_or_else(|| panic!("{}", said_nothing(&out)))
        .1
        .to_owned()
}

fn said_nothing(out: &Output) -> String {
    format!("the helper said nothing: {}", said(out))
}

#[test]
fn the_helper() {
    let Ok(args) = std::env::var(HELPER) else {
        return;
    };
    let args: Vec<&str> = args.lines().collect();
    let cstr = |s: &str| std::ffi::CString::new(s).unwrap();
    let said = match args[..] {
        ["swap", a, b] => {
            let (a, b) = (cstr(a), cstr(b));
            // SAFETY: two NUL-terminated paths.
            let failed = unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) };
            match failed {
                0 => "done".to_owned(),
                _ => std::io::Error::last_os_error().to_string(),
            }
        }
        ["allowed", operation] | ["allowed", operation, _] => {
            unsafe extern "C" {
                fn sandbox_check(
                    pid: libc::pid_t,
                    operation: *const libc::c_char,
                    kind: libc::c_int,
                    ...
                ) -> libc::c_int;
            }
            let operation = cstr(operation);
            let denied = match args.get(2) {
                // SAFETY: a NUL-terminated name; kind 0 takes nothing more.
                None => unsafe { sandbox_check(libc::getpid(), operation.as_ptr(), 0) },
                Some(path) => {
                    let path = cstr(path);
                    // SAFETY: the same, and kind 1 takes a path.
                    unsafe { sandbox_check(libc::getpid(), operation.as_ptr(), 1, path.as_ptr()) }
                }
            };
            if denied == 0 { "yes" } else { "no" }.to_owned()
        }
        // What it was started with, but for its standard streams.
        ["open"] => {
            // SAFETY: reads flags only.
            let open = |fd: &RawFd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } != -1;
            let open: Vec<_> = (3..4096).filter(open).map(|fd| fd.to_string()).collect();
            open.join(" ")
        }
        ["type"] => {
            let typed = b'x';
            // SAFETY: reads one character.
            let failed = unsafe { libc::ioctl(0, libc::TIOCSTI, &raw const typed) };
            match failed {
                0 => "done".to_owned(),
                _ => std::io::Error::last_os_error().to_string(),
            }
        }
        ["check"] => match Sandbox::default().check() {
            Ok(()) => "it holds".to_owned(),
            Err(e) => e,
        },
        _ => panic!("{args:?}"),
    };
    println!("\nhelper: {said}");
}
