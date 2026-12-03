//! Paired devices (#146) over HTTP, end to end: the real `ponsd`, devices
//! listing themselves (and only themselves unless they may manage tokens),
//! last seen being recorded, renaming and removing themselves, an owner
//! renaming, changing access of and removing others (which unregisters the
//! removed device's pushes), and no secret or hash in any reply.
//!
//! One test per file on purpose: it points `$PONS_HOME` at a temp dir.

use std::process::Stdio;
use std::time::Duration;

use pons_core::remote::Scope;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

async fn http(addr: &str, path: &str, token: &str, body: &Value) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let body = body.to_string();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nContent-Length: {}\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text.split_once("\r\n\r\n").expect("http response");
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    (
        status,
        serde_json::from_str(body).unwrap_or(Value::String(body.to_owned())),
    )
}

const EXPO: &str = "ExponentPushToken[abcdefghijklmnop1234]";

#[tokio::test]
async fn devices_list_rename_rescope_and_remove() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    // SAFETY: as above.
    unsafe { std::env::set_var("PONS_HOME", &home) };
    let owner = pons_core::remote::create_token_with("phone", Scope::Admin, Some("phone")).unwrap();
    let laptop = pons_core::remote::create_token("laptop", Scope::Write).unwrap();
    let tablet = pons_core::remote::create_token("tablet", Scope::Read).unwrap();
    pons_core::permissions::set_role(
        &pons_core::permissions::Principal::Token("laptop".into()),
        pons_core::permissions::Role::Maintainer,
        None,
    )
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
    .expect("ponsd started");
    tokio::spawn(async move { while let Ok(Some(_)) = log.next_line().await {} });

    // The laptop (write scope) sees only itself, marked as this device.
    let (status, reply) = http(&addr, "/v1/op/paired_devices", &laptop.token, &json!({})).await;
    assert_eq!(status, 200, "{reply}");
    let rows = reply["result"]["devices"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{reply}");
    assert_eq!(rows[0]["name"], "laptop");
    assert_eq!(rows[0]["this_device"], true);
    assert_eq!(reply["result"]["can_manage"], false);

    // The owner's phone registers for pushes and sees everyone, with no
    // secrets or hashes anywhere.
    let (_, reply) = http(
        &addr,
        "/v1/op/push_register",
        &owner.token,
        &json!({ "expo_token": EXPO, "platform": "ios" }),
    )
    .await;
    assert!(reply["result"].is_object(), "{reply}");
    let (_, reply) = http(&addr, "/v1/op/paired_devices", &owner.token, &json!({})).await;
    let text = reply.to_string();
    for t in [&owner, &laptop, &tablet] {
        assert!(!text.contains(&t.token), "{text}");
        assert!(!text.contains(&t.record.hash), "{text}");
    }
    let rows = reply["result"]["devices"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["kind"], "phone");
    assert_eq!(rows[0]["pushes"], 1);
    assert_eq!(rows[0]["push_platforms"], json!(["ios"]));
    assert_eq!(rows[1]["kind"], "other");
    assert_eq!(reply["result"]["can_manage"], true);

    // Last seen was recorded (written off the request path).
    let mut seen = None;
    for _ in 0..50 {
        let all = pons_core::remote::read_seen().unwrap();
        if all.contains_key(&laptop.record.id) && all.contains_key(&owner.record.id) {
            seen = Some(all);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let seen = seen.expect("last seen recorded");
    assert_eq!(
        seen[&laptop.record.id].addr.as_deref(),
        Some("127.0.0.1"),
        "{seen:?}"
    );
    let (_, reply) = http(&addr, "/v1/op/paired_devices", &owner.token, &json!({})).await;
    assert!(
        reply["result"]["devices"][1]["last_seen_at"].is_i64(),
        "{reply}"
    );

    // A non-owner can't rename, rescope or remove another device...
    let (status, _) = http(
        &addr,
        "/v1/op/paired_device_rename",
        &laptop.token,
        &json!({ "id": tablet.record.id, "name": "mine" }),
    )
    .await;
    assert_eq!(status, 403);
    let (status, _) = http(
        &addr,
        "/v1/op/paired_device_remove",
        &laptop.token,
        &json!({ "id": owner.record.id }),
    )
    .await;
    assert_eq!(status, 403);
    let (status, _) = http(
        &addr,
        "/v1/op/paired_device_scope",
        &laptop.token,
        &json!({ "id": laptop.record.id, "scope": "admin" }),
    )
    .await;
    assert_eq!(status, 403);

    // ...but may rename itself; its permissions entry follows the name.
    let (status, reply) = http(
        &addr,
        "/v1/op/paired_device_rename",
        &laptop.token,
        &json!({ "id": laptop.record.id, "name": "work-laptop" }),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(reply["result"]["name"], "work-laptop", "{reply}");
    let perms = pons_core::permissions::read_permissions().unwrap();
    assert!(
        perms
            .users
            .contains_key(&pons_core::permissions::Principal::Token(
                "work-laptop".into()
            ))
    );
    // A taken name is refused.
    let (_, reply) = http(
        &addr,
        "/v1/op/paired_device_rename",
        &owner.token,
        &json!({ "id": tablet.record.id, "name": "phone" }),
    )
    .await;
    assert!(reply["error"].as_str().unwrap().contains("already named"));

    // The owner changes the tablet's access, then removes the phone it
    // paired with pushes: the token and its pushes go.
    let (_, reply) = http(
        &addr,
        "/v1/op/paired_device_scope",
        &owner.token,
        &json!({ "id": tablet.record.id, "scope": "write" }),
    )
    .await;
    assert_eq!(reply["result"]["scope"], "write", "{reply}");
    let (_, reply) = http(
        &addr,
        "/v1/op/paired_device_remove",
        &laptop.token,
        &json!({ "id": laptop.record.id }),
    )
    .await;
    assert_eq!(reply["result"]["name"], "work-laptop", "{reply}");
    let (status, _) = http(&addr, "/v1/op/paired_devices", &laptop.token, &json!({})).await;
    assert_eq!(status, 401, "a removed device is signed out at once");
    let (_, reply) = http(
        &addr,
        "/v1/op/paired_device_remove",
        &owner.token,
        &json!({ "id": owner.record.id }),
    )
    .await;
    assert_eq!(reply["result"]["pushes_removed"], 1, "{reply}");
    assert!(pons_core::push::list_devices().unwrap().is_empty());
    let left: Vec<String> = pons_core::remote::list_tokens()
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(left, vec!["tablet".to_owned()]);
}
