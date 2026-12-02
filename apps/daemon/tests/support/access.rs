//! Test helpers for Cloudflare Access: sign JWTs with fixture RSA keys and
//! serve a JWKS from a local HTTP server. Shared by ponsd's unit tests
//! (`src/access.rs`) and the integration tests.
//!
//! The keys in `tests/fixtures/` are throwaway 2048-bit test keys made with
//! `openssl genpkey -algorithm RSA -outform DER` (ring can verify and sign
//! RSA but not generate keys). Nothing trusts them.

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair, RsaPublicKeyComponents};
use serde_json::{Value, json};

pub const KEY_A: &[u8] = include_bytes!("../fixtures/access-test-key-a.pk8");
pub const KEY_B: &[u8] = include_bytes!("../fixtures/access-test-key-b.pk8");

pub fn key(der: &[u8]) -> RsaKeyPair {
    RsaKeyPair::from_pkcs8(der).expect("fixture key parses")
}

pub fn b64(data: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().fold(0u32, |acc, b| (acc << 8) | *b as u32) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// A JWKS document with each key under its kid, like Cloudflare's
/// `/cdn-cgi/access/certs`.
pub fn jwks(keys: &[(&str, &RsaKeyPair)]) -> String {
    let keys: Vec<Value> = keys
        .iter()
        .map(|(kid, k)| {
            let c = RsaPublicKeyComponents::<Vec<u8>>::from(k.public());
            json!({ "kid": kid, "kty": "RSA", "alg": "RS256", "use": "sig", "n": b64(&c.n), "e": b64(&c.e) })
        })
        .collect();
    json!({ "keys": keys, "public_cert": {}, "public_certs": [] }).to_string()
}

/// An RS256 JWT over `claims`, signed by `key` and labelled `kid`.
pub fn sign(key: &RsaKeyPair, kid: &str, claims: &Value) -> String {
    let header = json!({ "alg": "RS256", "kid": kid, "typ": "JWT" });
    let input = format!(
        "{}.{}",
        b64(header.to_string().as_bytes()),
        b64(claims.to_string().as_bytes())
    );
    let mut sig = vec![0; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &ring::rand::SystemRandom::new(),
        input.as_bytes(),
        &mut sig,
    )
    .expect("sign");
    format!("{input}.{}", b64(&sig))
}

/// Serves `body` (changeable) as JSON to every request on 127.0.0.1.
pub struct JwksServer {
    pub url: String,
    pub body: Arc<Mutex<String>>,
    pub hits: Arc<AtomicUsize>,
}

impl JwksServer {
    pub fn start(body: String) -> JwksServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/cdn-cgi/access/certs",
            listener.local_addr().unwrap()
        );
        let body = Arc::new(Mutex::new(body));
        let hits = Arc::new(AtomicUsize::new(0));
        let (b, h) = (body.clone(), hits.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 4096];
                let mut req = Vec::new();
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => req.extend_from_slice(&buf[..n]),
                    }
                }
                h.fetch_add(1, Ordering::SeqCst);
                let body = b.lock().unwrap().clone();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        JwksServer { url, body, hits }
    }

    pub fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    pub fn set(&self, body: String) {
        *self.body.lock().unwrap() = body;
    }
}
