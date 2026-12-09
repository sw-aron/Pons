//! Talking to another machine's ponsd: requests and replies. Connecting,
//! and whether to, is `super::outbound`'s.

use std::time::Duration;

use pons_core::peers::PeerToken;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

use super::outbound::{self, Destination, Reply, Request};

/// Marks a request as Pons's own. A web page can't send it without asking
/// first, which ponsd never grants.
pub const PEER_HEADER: &str = "x-pons-peer";

/// `/v1/events` says something at least every 15 seconds.
const EVENTS_IDLE: Duration = Duration::from_secs(45);
const MAX_HEAD: u64 = 64 * 1024;
const MAX_BODY: u64 = 128 << 20;
const MAX_EVENT: usize = 16 << 20;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum HttpError {
    /// Nothing there: the request wasn't sent.
    Unreachable(String),
    /// It isn't the machine that's meant, or not one to deal with, or that
    /// can't be told. A request wasn't sent; following events stopped.
    Refused(String),
    /// It stopped answering after the request was sent.
    Failed(String),
}

impl HttpError {
    pub fn message(&self) -> &str {
        match self {
            HttpError::Unreachable(m) | HttpError::Refused(m) | HttpError::Failed(m) => m,
        }
    }
}

pub(super) fn failed(e: impl std::fmt::Display) -> HttpError {
    HttpError::Failed(e.to_string())
}

struct Head {
    status: u16,
    chunked: bool,
    length: Option<u64>,
}

async fn read_head(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Head, String> {
    let mut reader = reader.take(MAX_HEAD);
    let mut line = String::new();
    let mut next = async |line: &mut String| -> Result<(), String> {
        line.clear();
        let n = reader.read_line(line).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("it hung up".into());
        }
        Ok(())
    };
    next(&mut line).await?;
    let status = line
        .strip_prefix("HTTP/1.")
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|s| s.trim().parse().ok())
        .ok_or("it isn't a Pons machine")?;
    let mut head = Head {
        status,
        chunked: false,
        length: None,
    };
    loop {
        next(&mut line).await?;
        let Some((name, value)) = line.trim_end().split_once(':') else {
            return Ok(head);
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("content-length") {
            head.length = Some(value.parse().map_err(|_| "a malformed reply")?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            head.chunked = value.eq_ignore_ascii_case("chunked");
        }
    }
}

/// The next piece of a chunked body; None at its end.
async fn read_chunk(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Option<Vec<u8>>, String> {
    let mut line = String::new();
    (&mut *reader)
        .take(64)
        .read_line(&mut line)
        .await
        .map_err(|e| e.to_string())?;
    let size = line.trim().split(';').next().unwrap_or("");
    let size = u64::from_str_radix(size, 16).map_err(|_| "a malformed reply")?;
    if size > MAX_BODY {
        return Err("the reply is too big".into());
    }
    let mut chunk = vec![0; size as usize];
    reader
        .read_exact(&mut chunk)
        .await
        .map_err(|e| e.to_string())?;
    let mut end = [0; 2];
    reader
        .read_exact(&mut end)
        .await
        .map_err(|e| e.to_string())?;
    Ok((size > 0).then_some(chunk))
}

async fn read_body(
    head: &Head,
    reader: &mut (impl AsyncBufRead + Unpin),
) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    if head.chunked {
        while let Some(chunk) = read_chunk(reader).await? {
            body.extend(chunk);
            if body.len() as u64 > MAX_BODY {
                return Err("the reply is too big".into());
            }
        }
        return Ok(body);
    }
    let limit = head.length.unwrap_or(MAX_BODY);
    if limit > MAX_BODY {
        return Err("the reply is too big".into());
    }
    reader
        .take(limit)
        .read_to_end(&mut body)
        .await
        .map_err(|e| e.to_string())?;
    if head.length.is_some_and(|l| l != body.len() as u64) {
        return Err("it hung up".into());
    }
    Ok(body)
}

/// A whole reply: the status and what came back.
async fn read_reply(mut reply: Reply) -> Result<(u16, Value), HttpError> {
    let reader = reply.reader();
    let head = read_head(reader).await.map_err(failed)?;
    let bytes = read_body(&head, reader).await.map_err(failed)?;
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok((head.status, value)),
        Err(_) if head.status != 200 => Ok((head.status, Value::Null)),
        Err(_) => Err(failed("it isn't a Pons machine")),
    }
}

async fn within<T>(
    timeout: Duration,
    work: impl Future<Output = Result<T, HttpError>>,
) -> Result<T, HttpError> {
    tokio::time::timeout(timeout, work)
        .await
        .map_err(|_| failed("it took too long to answer"))?
}

/// `/v1/health`: whether there's a ponsd.
pub(super) async fn health(to: &Destination, timeout: Duration) -> Result<(u16, Value), HttpError> {
    within(timeout, async {
        read_reply(outbound::probe(to).await?).await
    })
    .await
}

/// One JSON request.
pub(super) async fn call(
    to: &Destination,
    request: Request<'_>,
    timeout: Duration,
) -> Result<(u16, Value), HttpError> {
    // Asking Tailscale here isn't the other machine taking long. `send`
    // does what matters.
    outbound::check(to).await?;
    within(timeout, async {
        read_reply(outbound::send(to, request).await?).await
    })
    .await
}

/// Follow `/v1/events` until it ends, or the machine isn't one to listen to
/// any more. Returns the status if it wasn't 200.
pub(super) async fn events(
    to: &Destination,
    token: &PeerToken,
    on_open: impl FnMut(),
    on_event: impl FnMut(Value),
) -> Result<u16, HttpError> {
    tokio::select! {
        biased;
        why = outbound::until_refused(to) => Err(why),
        ended = read_events(to, token, on_open, on_event) => ended,
    }
}

async fn read_events(
    to: &Destination,
    token: &PeerToken,
    mut on_open: impl FnMut(),
    mut on_event: impl FnMut(Value),
) -> Result<u16, HttpError> {
    let idle = || failed("it stopped answering");
    let request = Request {
        method: "GET",
        path: "/v1/events",
        token: Some(token),
        body: None,
    };
    let opening = async {
        let mut reply = outbound::send(to, request).await?;
        let head = read_head(reply.reader()).await.map_err(failed)?;
        Ok((head, reply))
    };
    let (head, mut reply) = tokio::time::timeout(EVENTS_IDLE, opening)
        .await
        .map_err(|_| idle())??;
    if head.status != 200 {
        return Ok(head.status);
    }
    if !head.chunked {
        return Err(failed("a malformed reply"));
    }
    on_open();
    let mut text: Vec<u8> = Vec::new();
    loop {
        let chunk = tokio::time::timeout(EVENTS_IDLE, read_chunk(reply.reader()))
            .await
            .map_err(|_| idle())?
            .map_err(failed)?;
        let Some(chunk) = chunk else {
            return Ok(200);
        };
        text.extend(chunk);
        let events = take_events(&mut text);
        if !events.is_empty() {
            // Not from a machine that stopped being one of the owner's.
            outbound::check(to).await?;
        }
        events.into_iter().for_each(&mut on_event);
        if text.len() > MAX_EVENT {
            return Err(failed("the reply is too big"));
        }
    }
}

/// The whole `data:` lines in `text`, leaving an unfinished one.
fn take_events(text: &mut Vec<u8>) -> Vec<Value> {
    let mut events = Vec::new();
    while let Some(end) = text.iter().position(|b| *b == b'\n') {
        let line: Vec<u8> = text.drain(..=end).collect();
        if let Some(data) = line.strip_prefix(b"data:")
            && let Ok(event) = serde_json::from_slice(data)
        {
            events.push(event);
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::BufReader;

    async fn reply(raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
        let mut reader = BufReader::new(raw);
        let head = read_head(&mut reader).await?;
        let body = read_body(&head, &mut reader).await?;
        Ok((head.status, body))
    }

    #[tokio::test]
    async fn replies() {
        assert_eq!(
            reply(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nX: a:b\r\n\r\n{}extra").await,
            Ok((200, b"{}".to_vec()))
        );
        assert_eq!(
            reply(b"HTTP/1.1 403 Forbidden\r\ntransfer-encoding: chunked\r\n\r\n3\r\nabc\r\n1;x=y\r\nd\r\n0\r\n\r\n").await,
            Ok((403, b"abcd".to_vec()))
        );
        for bad in [
            &b""[..],
            b"SSH-2.0-OpenSSH\r\n",
            b"HTTP/1.1 200 OK\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort",
            b"HTTP/1.1 200 OK\r\nContent-Length: 99999999999\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nfffffffff\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
        ] {
            assert!(
                reply(bad).await.is_err(),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn event_lines_may_come_in_pieces() {
        let mut got = Vec::new();
        let mut text = Vec::new();
        for piece in [
            &b": keep-alive\n\nda"[..],
            b"ta: {\"a\":",
            b"1}\n\ndata: nope\n\ndata: {\"b\":2}\n",
        ] {
            text.extend_from_slice(piece);
            got.extend(take_events(&mut text));
        }
        assert_eq!(got, [json!({"a": 1}), json!({"b": 2})]);
        assert!(text.is_empty());
    }
}
