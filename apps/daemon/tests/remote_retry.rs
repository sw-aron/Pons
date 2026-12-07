//! A remote listener that can't bind never takes ponsd down (#107): ponsd
//! keeps serving its socket, reports the listener as retrying or waiting,
//! and binds once it can.

// Drives `sh` scripts (fake agents and `gh`) or Unix files, so not on Windows.
#![cfg(unix)]

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use pons_api::{Client, Request};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn ponsd(
    socket: &Path,
    home: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> tokio::process::Child {
    let mut cmd = tokio::process::Command::from(pons_testkit::command(env!("CARGO_BIN_EXE_ponsd")));
    cmd.arg("--socket")
        .arg(socket)
        .args(args)
        .env("PONS_HOME", home)
        .env("PONS_REMOTE_RETRY_MS", "100")
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.spawn().expect("start ponsd")
}

async fn ping(socket: &Path) -> Option<Value> {
    let mut client = Client::connect(socket).await.ok()?;
    client.call(Path::new("/"), Request::Ping).await.ok()
}

/// Ping until `done` holds, or panic after 15 s with the last reply.
async fn wait_for(socket: &Path, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let mut last = None;
    for _ in 0..300 {
        if let Some(info) = ping(socket).await {
            if done(&info) {
                return info;
            }
            last = Some(info);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}; last ping: {last:?}");
}

async fn health(addr: &str) -> u16 {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!("GET /v1/health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw);
    text.split(' ').nth(1).unwrap().parse().unwrap()
}

#[tokio::test]
async fn a_taken_port_is_retried_while_the_socket_keeps_working() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("ponsd.sock");
    let home = tmp.path().join("home");
    // Hold the port so ponsd's first binds fail.
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = blocker.local_addr().unwrap().to_string();

    let mut child = ponsd(&socket, &home, &["--http", &addr], &[]);
    let info = wait_for(&socket, "the listener to report retrying", |info| {
        info["remote"]["state"] == "retrying"
    })
    .await;
    assert_eq!(info["http"], Value::Null);
    assert_eq!(info["remote"]["mode"], "listen");
    assert!(
        info["remote"]["detail"]
            .as_str()
            .unwrap()
            .contains(&format!("binding {addr}")),
        "{info}"
    );
    // The daemon is alive and serving its socket.
    assert!(child.try_wait().unwrap().is_none(), "ponsd exited");

    drop(blocker);
    let info = wait_for(&socket, "the listener to bind", |info| {
        info["remote"]["state"] == "listening"
    })
    .await;
    assert_eq!(info["http"], addr.as_str());
    assert_eq!(info["remote"]["url"], format!("http://{addr}"));
    assert_eq!(health(&addr).await, 200);
    child.kill().await.unwrap();
}

#[tokio::test]
async fn tailscale_mode_waits_for_tailscale_without_stopping_ponsd() {
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("ponsd.sock");
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("remote.toml"), "tailscale = true\nport = 0\n").unwrap();
    // A Tailscale CLI that says the tailnet is stopped (and keeps saying it).
    let cli = tmp.path().join("tailscale");
    std::fs::write(
        &cli,
        "#!/bin/sh\necho '{\"BackendState\":\"Stopped\",\"Self\":{\"TailscaleIPs\":[\"100.100.100.100\"]}}'\nexit 1\n",
    )
    .unwrap();
    std::process::Command::new("chmod")
        .args(["+x"])
        .arg(&cli)
        .status()
        .unwrap();

    let mut child = ponsd(
        &socket,
        &home,
        &[],
        &[("PONS_TAILSCALE_CLI", cli.to_str().unwrap())],
    );
    let info = wait_for(&socket, "the listener to wait for Tailscale", |info| {
        info["remote"]["state"] == "waiting"
    })
    .await;
    assert_eq!(info["remote"]["mode"], "tailscale");
    assert_eq!(info["http"], Value::Null);
    assert!(
        info["remote"]["detail"]
            .as_str()
            .unwrap()
            .contains("waiting for Tailscale"),
        "{info}"
    );
    // Still retrying a few rounds later, and still serving the socket.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let info = ping(&socket).await.expect("ponsd still answers");
    assert_eq!(info["remote"]["state"], "waiting");
    assert!(child.try_wait().unwrap().is_none(), "ponsd exited");
    child.kill().await.unwrap();
}
