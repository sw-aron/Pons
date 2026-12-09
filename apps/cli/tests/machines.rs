//! `pons machines` (L117): anyone can list; only the owner, never a chat or
//! a lane's agent, changes which machines may connect.

use std::path::Path;
use std::process::Output;

use serde_json::Value;

fn pons(home: &Path, run: Option<&str>, args: &[&str]) -> Output {
    let mut cmd = pons_testkit::command(env!("CARGO_BIN_EXE_pons"));
    for var in ["PONS_CHAT", "PONS_LANE", "PONS_ACTOR", "PONS_THREAD"] {
        cmd.env_remove(var);
    }
    if let Some(var) = run {
        cmd.env(var, "x");
    }
    cmd.args(args)
        .env("PONS_HOME", home)
        .env("PONS_SOCKET", home.join("sock"))
        .env("PONS_DAEMON", "off")
        .output()
        .expect("run pons")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn machines_are_listed_by_anyone_and_changed_by_the_owner() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    for run in [None, Some("PONS_LANE")] {
        let out = pons(home, run, &["machines", "--json"]);
        assert!(out.status.success(), "{}", stderr(&out));
        let list: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
        assert_eq!(list[0]["this"], true, "{list}");
    }

    let peers = home.join("peers.toml");
    let removed = "[[removed]]\nnode = \"nBook\"\nname = \"macbook\"\nat = 1\n";
    std::fs::write(&peers, removed).unwrap();
    std::fs::write(
        home.join("devices.toml"),
        "[[device]]\nid = \"d1\"\nname = \"laptop\"\nconnection = \"ssh\"\nssh = \"me@laptop\"\nlabels = [\"shared\"]\n",
    )
    .unwrap();
    // It's listed, so the app can offer to allow it.
    let listed = || -> Value {
        let out = pons(home, None, &["machines", "--json"]);
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let list = listed();
    assert_eq!(list[1]["id"], "nBook", "{list}");
    assert_eq!(list[1]["removed"], true, "{list}");
    assert_eq!(list[0]["removed"], false, "{list}");
    let out = pons(home, None, &["machines"]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("pons machines allow nBook"), "{text}");
    for var in ["PONS_CHAT", "PONS_LANE"] {
        let out = pons(home, Some(var), &["machines", "allow", "macbook"]);
        assert!(!out.status.success());
        assert!(stderr(&out).contains("owner"), "{}", stderr(&out));
        for label in ["shared", "Shared"] {
            let args = ["device", "label", "laptop", "--remove", label];
            let out = pons(home, Some(var), &args);
            assert!(!out.status.success());
            assert!(stderr(&out).contains("owner"), "{}", stderr(&out));
        }
    }
    assert_eq!(std::fs::read_to_string(&peers).unwrap(), removed);
    assert!(
        std::fs::read_to_string(home.join("devices.toml"))
            .unwrap()
            .contains("shared")
    );

    let out = pons(home, None, &["machines", "allow", "macbook"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!std::fs::read_to_string(&peers).unwrap().contains("nBook"));
    assert_eq!(listed().as_array().unwrap().len(), 1);
    let out = pons(home, None, &["machines", "allow", "nobody"]);
    assert!(!out.status.success());
}
