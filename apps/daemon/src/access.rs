//! Cloudflare Access assertions (`Cf-Access-Jwt-Assertion`): RS256 JWTs
//! signed by the team's keys, published as a JWKS at
//! `https://<team>/cdn-cgi/access/certs`.
//!
//! ponsd checks the claims (audience, issuer, expiry, not-before) and the
//! signature against those keys. Keys are cached for an hour and refetched
//! early when a token names a key we don't have (Access rotates keys), at
//! most every 10 seconds so forged kids can't make ponsd hammer Cloudflare.
//! It fails closed: no keys, an unknown kid, a non-RS256 header or a bad
//! signature is a 401. If a refresh fails, keys fetched in the last 24 hours
//! are still used.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use pons_core::remote::CfAccess;
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents};
use serde::Deserialize;
use serde_json::Value;

use crate::log;

/// Refetch the keys after this long even if every kid is known.
const TTL: Duration = Duration::from_secs(60 * 60);
/// Don't refetch for an unknown kid more often than this.
const MIN_REFETCH: Duration = Duration::from_secs(10);
/// Keep using cached keys this long when refreshing fails.
const MAX_STALE: Duration = Duration::from_secs(24 * 60 * 60);
/// Accept `nbf` this far in the future (clock skew).
const LEEWAY: u64 = 60;

/// Who Access says is calling.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identity {
    /// Lowercased email of a signed-in person; None for service tokens.
    pub email: Option<String>,
}

#[derive(Clone)]
struct Key {
    n: Vec<u8>,
    e: Vec<u8>,
}

#[derive(Default)]
struct Cache {
    keys: HashMap<String, Key>,
    fetched: Option<Instant>,
    last_attempt: Option<Instant>,
}

pub struct Verifier {
    cf: CfAccess,
    certs_url: String,
    agent: ureq::Agent,
    cache: Mutex<Cache>,
    ttl: Duration,
    min_refetch: Duration,
}

impl Verifier {
    pub fn new(cf: CfAccess) -> Result<Verifier, String> {
        let certs_url = cf.certs_url();
        check_certs_url(&certs_url)?;
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(10)))
            .http_status_as_error(true)
            .build()
            .into();
        Ok(Verifier {
            cf,
            certs_url,
            agent,
            cache: Mutex::new(Cache::default()),
            ttl: TTL,
            min_refetch: MIN_REFETCH,
        })
    }

    pub fn certs_url(&self) -> &str {
        &self.certs_url
    }

    /// Verify an assertion: claims first (no network for junk), then the
    /// signature with the key its header names.
    pub async fn verify(&self, assertion: &str, now: u64) -> Result<Identity, String> {
        let bad = |why: &str| format!("Cloudflare Access assertion rejected: {why}");
        let jwt = Jwt::parse(assertion).map_err(|e| bad(&e))?;
        if jwt.alg != "RS256" {
            return Err(bad("not RS256"));
        }
        let kid = jwt.kid.clone().ok_or_else(|| bad("no key id"))?;
        check_claims(&jwt.claims, &self.cf, now).map_err(|e| bad(&e))?;
        let key = self.key(&kid).await.map_err(|e| bad(&e))?;
        // ring wants the modulus without leading zeros.
        let n = trim_zeros(&key.n);
        RsaPublicKeyComponents { n, e: &key.e[..] }
            .verify(
                &RSA_PKCS1_2048_8192_SHA256,
                jwt.signing_input.as_bytes(),
                &jwt.signature,
            )
            .map_err(|_| bad("bad signature"))?;
        let email = jwt.claims["email"]
            .as_str()
            .map(|e| e.trim().to_lowercase())
            .filter(|e| !e.is_empty());
        Ok(Identity { email })
    }

    async fn key(&self, kid: &str) -> Result<Key, String> {
        let fetch = {
            let mut cache = self.cache.lock().expect("jwks cache poisoned");
            let now = Instant::now();
            let fresh = cache
                .fetched
                .is_some_and(|t| now.duration_since(t) < self.ttl);
            if fresh && let Some(key) = cache.keys.get(kid) {
                return Ok(key.clone());
            }
            let may_retry = cache
                .last_attempt
                .is_none_or(|t| now.duration_since(t) >= self.min_refetch);
            if may_retry {
                cache.last_attempt = Some(now);
            }
            may_retry
        };
        if fetch {
            let agent = self.agent.clone();
            let url = self.certs_url.clone();
            let fetched = tokio::task::spawn_blocking(move || fetch_jwks(&agent, &url))
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);
            match fetched {
                Ok(keys) => {
                    let mut cache = self.cache.lock().expect("jwks cache poisoned");
                    cache.keys = keys;
                    cache.fetched = Some(Instant::now());
                }
                Err(e) => log(&format!(
                    "remote: fetching Access keys from {}: {e}",
                    self.certs_url
                )),
            }
        }
        let cache = self.cache.lock().expect("jwks cache poisoned");
        let usable = cache
            .fetched
            .is_some_and(|t| t.elapsed() < MAX_STALE.max(self.ttl));
        match cache.keys.get(kid) {
            Some(key) if usable => Ok(key.clone()),
            _ if cache.fetched.is_none() => Err("signing keys unavailable".to_owned()),
            _ => Err("unknown signing key".to_owned()),
        }
    }
}

/// `https://` anywhere, or `http://` only to this machine (tests).
fn check_certs_url(url: &str) -> Result<(), String> {
    if url.starts_with("https://") {
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let host = rest.split('/').next().unwrap_or("");
        let host = host
            .rsplit_once(':')
            .filter(|(h, port)| !h.is_empty() && port.chars().all(|c| c.is_ascii_digit()))
            .map_or(host, |(h, _)| h);
        if matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
            return Ok(());
        }
    }
    Err(format!(
        "cf_access.certs_url {url:?} must be https:// (or http:// on localhost, for tests)"
    ))
}

#[derive(Deserialize)]
struct JwkSet {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kid: Option<String>,
    kty: String,
    n: Option<String>,
    e: Option<String>,
    #[serde(default)]
    alg: Option<String>,
}

fn fetch_jwks(agent: &ureq::Agent, url: &str) -> Result<HashMap<String, Key>, String> {
    let text = agent
        .get(url)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    parse_jwks(&text)
}

fn parse_jwks(text: &str) -> Result<HashMap<String, Key>, String> {
    let set: JwkSet = serde_json::from_str(text).map_err(|e| format!("bad JWKS: {e}"))?;
    let mut keys = HashMap::new();
    for jwk in set.keys {
        if jwk.kty != "RSA" || jwk.alg.as_deref().is_some_and(|a| a != "RS256") {
            continue;
        }
        let (Some(kid), Some(n), Some(e)) = (jwk.kid, jwk.n, jwk.e) else {
            continue;
        };
        let (Some(n), Some(e)) = (base64url_decode(&n), base64url_decode(&e)) else {
            continue;
        };
        keys.insert(kid, Key { n, e });
    }
    if keys.is_empty() {
        return Err("JWKS has no RSA keys".to_owned());
    }
    Ok(keys)
}

fn trim_zeros(b: &[u8]) -> &[u8] {
    let start = b.iter().position(|&x| x != 0).unwrap_or(b.len());
    &b[start..]
}

struct Jwt {
    alg: String,
    kid: Option<String>,
    claims: Value,
    signing_input: String,
    signature: Vec<u8>,
}

impl Jwt {
    fn parse(token: &str) -> Result<Jwt, String> {
        let mut parts = token.split('.');
        let (Some(header), Some(payload), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err("not a JWT".to_owned());
        };
        let json = |part: &str, what: &str| -> Result<Value, String> {
            let bytes = base64url_decode(part).ok_or_else(|| format!("{what} isn't base64url"))?;
            serde_json::from_slice(&bytes).map_err(|_| format!("{what} isn't JSON"))
        };
        let head = json(header, "header")?;
        let claims = json(payload, "payload")?;
        Ok(Jwt {
            alg: head["alg"].as_str().unwrap_or("").to_owned(),
            kid: head["kid"].as_str().map(str::to_owned),
            claims,
            signing_input: format!("{header}.{payload}"),
            signature: base64url_decode(signature)
                .ok_or_else(|| "signature isn't base64url".to_owned())?,
        })
    }
}

/// Audience, issuer (the team domain), expiry and not-before.
fn check_claims(claims: &Value, cf: &CfAccess, now: u64) -> Result<(), String> {
    let aud_ok = match &claims["aud"] {
        Value::String(a) => a == &cf.aud,
        Value::Array(list) => list.iter().any(|a| a.as_str() == Some(&cf.aud)),
        _ => false,
    };
    if !aud_ok {
        return Err("wrong audience".to_owned());
    }
    if claims["iss"].as_str() != Some(cf.issuer().as_str()) {
        return Err("wrong issuer".to_owned());
    }
    if let Some(nbf) = claims["nbf"].as_u64()
        && nbf > now + LEEWAY
    {
        return Err("not valid yet".to_owned());
    }
    match claims["exp"].as_u64() {
        Some(exp) if exp > now => Ok(()),
        _ => Err("expired".to_owned()),
    }
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0;
    for c in input.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
#[path = "../tests/support/access.rs"]
mod support;

#[cfg(test)]
mod tests {
    use super::support::{JwksServer, KEY_A, KEY_B, b64, jwks, key, sign};
    use super::*;
    use serde_json::json;

    const TEAM: &str = "team.cloudflareaccess.com";

    fn verifier(url: &str) -> Verifier {
        let mut cf = CfAccess::new(TEAM, "aud1");
        cf.certs_url = Some(url.to_owned());
        Verifier::new(cf).unwrap()
    }

    fn claims(exp: u64) -> Value {
        json!({ "aud": ["aud1"], "iss": format!("https://{TEAM}"), "exp": exp, "iat": 50, "email": "Alice@Example.com" })
    }

    #[test]
    fn base64url_round_trips() {
        for s in ["", "a", "ab", "abc", "{\"aud\":[\"x\"]}"] {
            assert_eq!(base64url_decode(&b64(s.as_bytes())).unwrap(), s.as_bytes());
        }
        assert!(base64url_decode("a*b").is_none());
    }

    #[test]
    fn claims_are_checked() {
        let cf = CfAccess::new(TEAM, "aud1");
        let good =
            json!({ "aud": ["aud1"], "iss": "https://team.cloudflareaccess.com", "exp": 200 });
        assert!(check_claims(&good, &cf, 100).is_ok());
        assert!(
            check_claims(&good, &cf, 300)
                .unwrap_err()
                .contains("expired")
        );
        let wrong_aud =
            json!({ "aud": "other", "iss": "https://team.cloudflareaccess.com", "exp": 200 });
        assert!(check_claims(&wrong_aud, &cf, 100).is_err());
        let wrong_iss = json!({ "aud": "aud1", "iss": "https://evil.example", "exp": 200 });
        assert!(check_claims(&wrong_iss, &cf, 100).is_err());
        let early = json!({ "aud": "aud1", "iss": "https://team.cloudflareaccess.com", "exp": 900, "nbf": 500 });
        assert!(check_claims(&early, &cf, 100).is_err());
        assert!(Jwt::parse("nope").is_err());
    }

    #[test]
    fn certs_urls() {
        assert!(check_certs_url("https://team.cloudflareaccess.com/cdn-cgi/access/certs").is_ok());
        assert!(check_certs_url("http://127.0.0.1:9/certs").is_ok());
        assert!(check_certs_url("http://localhost/certs").is_ok());
        assert!(check_certs_url("http://evil.example/certs").is_err());
        assert!(check_certs_url("http://127.0.0.1.evil.example/certs").is_err());
        assert_eq!(
            CfAccess::new("https://team.cloudflareaccess.com/", "a").certs_url(),
            "https://team.cloudflareaccess.com/cdn-cgi/access/certs"
        );
    }

    #[tokio::test]
    async fn signatures_are_verified() {
        let (a, b) = (key(KEY_A), key(KEY_B));
        let server = JwksServer::start(jwks(&[("ka", &a)]));
        let v = verifier(&server.url);

        // A valid token, and the email comes back lowercased.
        let id = v.verify(&sign(&a, "ka", &claims(200)), 100).await.unwrap();
        assert_eq!(id.email.as_deref(), Some("alice@example.com"));
        assert_eq!(server.hits(), 1);
        // Cached: no refetch.
        v.verify(&sign(&a, "ka", &claims(200)), 100).await.unwrap();
        assert_eq!(server.hits(), 1);

        // Signed by another key under a known kid.
        let err = v
            .verify(&sign(&b, "ka", &claims(200)), 100)
            .await
            .unwrap_err();
        assert!(err.contains("bad signature"), "{err}");
        // Tampered payload.
        let good = sign(&a, "ka", &claims(200));
        let mut parts: Vec<&str> = good.split('.').collect();
        let forged = b64(json!({ "aud": "aud1", "iss": format!("https://{TEAM}"), "exp": 200, "email": "mallory@example.com" }).to_string().as_bytes());
        parts[1] = &forged;
        let err = v.verify(&parts.join("."), 100).await.unwrap_err();
        assert!(err.contains("bad signature"), "{err}");
        // Wrong audience, expired: refused before any key lookup.
        let mut wrong_aud = claims(200);
        wrong_aud["aud"] = json!("other");
        assert!(
            v.verify(&sign(&a, "ka", &wrong_aud), 100)
                .await
                .unwrap_err()
                .contains("audience")
        );
        assert!(
            v.verify(&sign(&a, "ka", &claims(200)), 300)
                .await
                .unwrap_err()
                .contains("expired")
        );
        // alg none / HS256 are refused.
        let none = format!(
            "{}.{}.",
            b64(br#"{"alg":"none","kid":"ka"}"#),
            b64(claims(200).to_string().as_bytes())
        );
        assert!(v.verify(&none, 100).await.unwrap_err().contains("RS256"));

        // An unknown kid triggers one refetch; still unknown: refused, and
        // the refetch is throttled. (Pretend the first fetch was long ago.)
        v.cache.lock().unwrap().last_attempt = None;
        let hits = server.hits();
        let err = v
            .verify(&sign(&b, "kb", &claims(200)), 100)
            .await
            .unwrap_err();
        assert!(err.contains("unknown signing key"), "{err}");
        assert_eq!(server.hits(), hits + 1);
        v.verify(&sign(&b, "kb", &claims(200)), 100)
            .await
            .unwrap_err();
        assert_eq!(server.hits(), hits + 1, "refetch not throttled");
    }

    #[tokio::test]
    async fn rotated_keys_are_picked_up() {
        let (a, b) = (key(KEY_A), key(KEY_B));
        let server = JwksServer::start(jwks(&[("ka", &a)]));
        let mut v = verifier(&server.url);
        v.min_refetch = Duration::ZERO;
        v.verify(&sign(&a, "ka", &claims(200)), 100).await.unwrap();
        // Access rotates: a new kid appears, ponsd refetches on seeing it.
        server.set(jwks(&[("kb", &b)]));
        v.verify(&sign(&b, "kb", &claims(200)), 100).await.unwrap();
        // And after the TTL, a removed key is gone too.
        v.ttl = Duration::ZERO;
        let err = v
            .verify(&sign(&a, "ka", &claims(200)), 100)
            .await
            .unwrap_err();
        assert!(err.contains("unknown signing key"), "{err}");
    }

    #[tokio::test]
    async fn no_keys_fails_closed() {
        let a = key(KEY_A);
        // Nothing listens on this port.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let v = verifier(&format!("http://127.0.0.1:{port}/certs"));
        let err = v
            .verify(&sign(&a, "ka", &claims(200)), 100)
            .await
            .unwrap_err();
        assert!(err.contains("unavailable"), "{err}");
        // A JWKS that isn't one.
        let server = JwksServer::start("{\"keys\":[]}".to_owned());
        let v = verifier(&server.url);
        assert!(v.verify(&sign(&a, "ka", &claims(200)), 100).await.is_err());
    }
}
