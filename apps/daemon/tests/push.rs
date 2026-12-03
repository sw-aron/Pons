//! Phone pushes (#26) end to end: the real `ponsd` with its HTTP listener,
//! a phone registering its Expo push token with its device token, a test
//! push reaching a mock Expo push API, Expo saying the phone is gone, and
//! revocation stopping pushes.
//!
//! One test per file on purpose: it points `$PONS_HOME` at a temp dir.

use std::process::Stdio;
use std::time::Duration;

use pons_core::remote::Scope;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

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

/// A mock Expo push API: answers each request with the next canned reply
/// and passes the request body on.
async fn mock_expo(replies: Vec<&'static str>) -> (String, mpsc::UnboundedReceiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/--/api/v2/push/send",
        listener.local_addr().unwrap()
    );
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        for reply in replies {
            let (stream, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).await.unwrap();
            let mut stream = reader.into_inner();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            let _ = tx.send(serde_json::from_slice(&body).unwrap());
        }
    });
    (url, rx)
}

const EXPO: &str = "ExponentPushToken[abcdefghijklmnop1234]";

#[tokio::test]
async fn phones_register_get_test_pushes_and_are_forgotten() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: the only test in this binary, and nothing else runs yet.
    unsafe { pons_testkit::isolate_process() };
    // SAFETY: as above.
    unsafe { std::env::set_var("PONS_HOME", &home) };
    let phone = pons_core::remote::create_token("phone", Scope::Read).unwrap();
    let laptop = pons_core::remote::create_token("laptop", Scope::Read).unwrap();

    let (expo_url, mut sent) = mock_expo(vec![
        r#"{"data":[{"status":"ok","id":"t1"}]}"#,
        r#"{"data":[{"status":"error","message":"gone","details":{"error":"DeviceNotRegistered"}}]}"#,
    ])
    .await;

    let socket = tmp.path().join("ponsd.sock");
    let mut child =
        tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")))
            .arg("--socket")
            .arg(&socket)
            .arg("--http")
            .arg("127.0.0.1:0")
            .env("PONS_HOME", &home)
            .env("PONS_EXPO_PUSH_URL", &expo_url)
            .env("PONS_NOTIFY_INTERVAL_MS", "200")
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

    // Not an Expo token: refused.
    let (status, reply) = http(
        &addr,
        "/v1/op/push_register",
        &phone.token,
        &json!({ "expo_token": "pons_not_a_push_token" }),
    )
    .await;
    assert_eq!(status, 200);
    assert!(reply["error"].as_str().unwrap().contains("Expo push token"));

    // Without a device token: 401.
    let (status, _) = http(
        &addr,
        "/v1/op/push_register",
        "pons_wrong",
        &json!({ "expo_token": EXPO }),
    )
    .await;
    assert_eq!(status, 401);

    // A test push before registering says so.
    let (_, reply) = http(&addr, "/v1/op/push_test", &phone.token, &json!({})).await;
    assert!(reply["error"].as_str().unwrap().contains("push_register"));

    let (status, reply) = http(
        &addr,
        "/v1/op/push_register",
        &phone.token,
        &json!({ "expo_token": EXPO, "platform": "ios" }),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    let device = &reply["result"];
    assert_eq!(device["token_name"], "phone");
    assert_eq!(device["platform"], "ios");
    assert!(
        !reply.to_string().contains(EXPO),
        "the push token is never echoed in full"
    );
    let file = std::fs::read_to_string(home.join("push-devices.toml")).unwrap();
    assert!(file.contains(EXPO));

    // Each device token sees only its own phones.
    let (_, mine) = http(&addr, "/v1/op/push_devices", &phone.token, &json!({})).await;
    assert_eq!(mine["result"].as_array().unwrap().len(), 1);
    let (_, theirs) = http(&addr, "/v1/op/push_devices", &laptop.token, &json!({})).await;
    assert!(theirs["result"].as_array().unwrap().is_empty());
    // ...and can't turn off someone else's.
    let (_, reply) = http(
        &addr,
        "/v1/op/push_unregister",
        &laptop.token,
        &json!({ "expo_token": EXPO }),
    )
    .await;
    assert_eq!(reply["result"]["removed"], 0);

    // A test push reaches Expo, addressed to the phone, with no secrets.
    let (_, reply) = http(&addr, "/v1/op/push_test", &phone.token, &json!({})).await;
    assert_eq!(reply["result"]["sent"], 1, "{reply}");
    let body = tokio::time::timeout(Duration::from_secs(5), sent.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(body[0]["to"], EXPO);
    assert_eq!(body[0]["title"], "Pons test push");
    assert!(!body.to_string().contains(&phone.token));

    // Expo says the phone is gone: it's forgotten.
    let (_, reply) = http(&addr, "/v1/op/push_test", &phone.token, &json!({})).await;
    assert!(reply["error"].is_string(), "{reply}");
    tokio::time::timeout(Duration::from_secs(5), sent.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(pons_core::push::list_devices().unwrap().is_empty());

    // Registered again, then the token is revoked: no more pushes.
    let (_, reply) = http(
        &addr,
        "/v1/op/push_register",
        &phone.token,
        &json!({ "expo_token": EXPO }),
    )
    .await;
    assert!(reply["result"].is_object());
    assert_eq!(pons_core::push::active_devices().unwrap().len(), 1);
    pons_core::remote::revoke_token(&phone.record.id).unwrap();
    assert!(pons_core::push::active_devices().unwrap().is_empty());

    // The phone turns pushes off itself.
    let (_, reply) = http(
        &addr,
        "/v1/op/push_register",
        &laptop.token,
        &json!({ "expo_token": EXPO }),
    )
    .await;
    assert_eq!(reply["result"]["token_name"], "laptop");
    let (_, reply) = http(
        &addr,
        "/v1/op/push_unregister",
        &laptop.token,
        &json!({ "expo_token": EXPO }),
    )
    .await;
    assert_eq!(reply["result"]["removed"], 1);

    child.kill().await.ok();
}
