//! A machine's cached address must not authorize sending to a different
//! Tailscale node. Uses only a fake CLI, fake token and loopback listener.
//!
//! An L117 review blocker: outgoing requests used not to check whose the
//! address was. `machines_outbound.rs` has the other ways that can change.
#![cfg(all(unix, debug_assertions))]

#[path = "support/tailnet.rs"]
mod tailnet;

use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn changed_destination_must_not_receive_a_cached_machine_request() {
    // SAFETY: this is the only test in this process.
    unsafe { pons_testkit::isolate_process() };
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let me = tailnet::node("nBook", "book", "100.64.0.2");
    let mut replacement = tailnet::node("nStranger", "stranger", "100.64.0.1");
    replacement["UserID"] = json!(8);
    let ts = tailnet::Tailscale::new(&tmp.path().join("tailscale"), &me, &[replacement]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let routes = tailnet::routes(&[("100.64.0.1", listener.local_addr().unwrap().port())]);
    // SAFETY: no other task is running yet.
    unsafe {
        for var in tailnet::RUN_ENV {
            std::env::remove_var(var);
        }
        std::env::set_var("PONS_HOME", &home);
        std::env::set_var("PONS_TAILSCALE_CLI", ts.cli());
        std::env::set_var("PONS_TEST_TAILNET", routes);
        std::env::set_var(
            "PONS_SECRET_BACKEND",
            format!("file:{}", tmp.path().join("keychain").display()),
        );
    }
    pons_core::peers::store_token(
        "nMini",
        &pons_core::peers::PeerToken("pons_review_fake".into()),
    )
    .unwrap();
    pons_core::peers::write_machines(
        &json!({
            "refreshed_at": pons_core::devices::now(),
            "me": {"id": "nBook", "name": "book", "ips": ["100.64.0.2"]},
            "machines": [{"id": "nMini", "name": "mini", "ip": "100.64.0.1", "port": 7878,
                          "online": true, "state": "connected", "repos": []}]
        })
        .to_string(),
    )
    .unwrap();
    let received = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut length = 0;
        let mut authorization = false;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            if let Some(n) = line.strip_prefix("Content-Length: ") {
                length = n.trim().parse().unwrap();
            }
            authorization |= line.starts_with("Authorization: Bearer ");
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).await.unwrap();
        let response = b"{\"result\":true}";
        reader
            .get_mut()
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                    response.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        reader.get_mut().write_all(response).await.unwrap();
        (
            authorization,
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
        )
    });
    let result = pons_api::machines::rpc(
        "nMini",
        "/project",
        &json!({
            "method": "chat_run", "params": {"command": "echo review-only"}
        }),
    )
    .await;
    let mut received = received;
    let observed = tokio::time::timeout(std::time::Duration::from_secs(1), &mut received).await;
    received.abort();
    let Ok(received) = observed else {
        assert!(result.is_err(), "a changed destination must be refused");
        return;
    };
    let (authorization, body) = received.unwrap();
    assert!(
        !authorization && body["method"] != "chat_run",
        "different owner received credentials={authorization} and method={}, accepted={result:?}",
        body["method"]
    );
    assert!(result.is_err(), "a changed destination must be refused");
}
