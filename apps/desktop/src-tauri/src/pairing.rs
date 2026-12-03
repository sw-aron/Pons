//! "Pair a phone" (#26): create a device token for the Pons phone app and
//! hand it over as a QR code of `pons://pair?url=...&token=...`.
//!
//! The token is made by `pons_core::remote::create_token_with` (purpose
//! `phone`, so Paired devices labels it), the same as
//! `pons remote token create` (host-only: never over the remote transport).
//! The secret goes into the QR code and the reply, once; only its hash is
//! stored. Nothing here is kept by the app.

use pons_core::remote::Scope;
use qrcodegen::{QrCode, QrCodeEcc};
use serde::Serialize;

#[derive(Serialize)]
pub struct Pairing {
    /// The token record (id, name, scope; no secret).
    pub record: pons_core::remote::TokenRecord,
    /// `pons://pair?...`, with the secret: show once.
    pub pair_url: String,
    /// The QR code of `pair_url`, as an SVG document.
    pub qr_svg: String,
}

/// Percent-encode a query value (RFC 3986 unreserved characters stay).
pub fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The link the phone app opens. `cf` is an optional Cloudflare Access
/// service token (client id, secret) for phones that can't sign in.
pub fn pair_url(url: &str, token: &str, name: &str, cf: Option<(&str, &str)>) -> String {
    let mut link = format!(
        "pons://pair?url={}&token={}&name={}",
        encode(url.trim().trim_end_matches('/')),
        encode(token),
        encode(name)
    );
    if let Some((id, secret)) = cf {
        link.push_str(&format!(
            "&cf_id={}&cf_secret={}",
            encode(id),
            encode(secret)
        ));
    }
    link
}

/// An SVG of the QR code for `text`, black on white with a quiet zone.
pub fn qr_svg(text: &str) -> Result<String, String> {
    let qr = QrCode::encode_text(text, QrCodeEcc::Medium).map_err(|e| format!("{e:?}"))?;
    let border = 4;
    let size = qr.size() + border * 2;
    let mut path = String::new();
    for y in 0..qr.size() {
        for x in 0..qr.size() {
            if qr.get_module(x, y) {
                path.push_str(&format!("M{},{}h1v1h-1z", x + border, y + border));
            }
        }
    }
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {size} {size}\" shape-rendering=\"crispEdges\"><rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/><path d=\"{path}\" fill=\"#000000\"/></svg>"
    ))
}

pub fn validate_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or("the address must start with https:// (or http:// on your own network)")?;
    if rest.is_empty() || rest.starts_with('/') {
        return Err("the address needs a host name".into());
    }
    Ok(())
}

#[tauri::command]
pub fn pair_phone(
    name: String,
    scope: String,
    url: String,
    cf_id: Option<String>,
    cf_secret: Option<String>,
) -> Result<Pairing, String> {
    validate_url(&url)?;
    let scope: Scope = scope.parse().map_err(|e: pons_core::ParseError| e.0)?;
    let cf = match (
        cf_id.as_deref().map(str::trim),
        cf_secret.as_deref().map(str::trim),
    ) {
        (Some(id), Some(secret)) if !id.is_empty() && !secret.is_empty() => Some((id, secret)),
        _ => None,
    };
    // Labelled as a phone so Settings › Paired devices can say so (#146).
    let created = pons_core::remote::create_token_with(
        name.trim(),
        scope,
        Some(pons_core::remote::PURPOSE_PHONE),
    )
    .map_err(|e| e.to_string())?;
    let link = pair_url(&url, &created.token, &created.record.name, cf);
    let qr_svg = qr_svg(&link)?;
    Ok(Pairing {
        record: created.record,
        pair_url: link,
        qr_svg,
    })
}

/// Revoke a token made here (the "Cancel" on an unused pairing).
#[tauri::command]
pub fn pair_revoke(id: String) -> Result<(), String> {
    pons_core::remote::revoke_token(&id)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Settings › Paired devices (#146): every device token, with kind, last
/// seen and pushes (`pons_api::paired_devices`, shared with the CLI, MCP
/// and the phone). No secrets or hashes.
#[tauri::command]
pub fn paired_devices() -> Result<Vec<pons_api::paired_devices::PairedDevice>, String> {
    pons_api::paired_devices::list(false, None)
}

#[tauri::command]
pub fn paired_device_rename(
    id: String,
    name: String,
) -> Result<pons_api::paired_devices::PairedDevice, String> {
    pons_api::paired_devices::rename(&id, &name, false)
}

#[tauri::command]
pub fn paired_device_scope(
    id: String,
    scope: String,
) -> Result<pons_api::paired_devices::PairedDevice, String> {
    let scope: Scope = scope.parse().map_err(|e: pons_core::ParseError| e.0)?;
    pons_api::paired_devices::set_scope(&id, scope, false)
}

/// Remove a device: revoke its token and forget its pushes. The app asks
/// first (confirmDialog).
#[tauri::command]
pub fn paired_device_remove(id: String) -> Result<pons_api::paired_devices::Removed, String> {
    pons_api::paired_devices::remove(&id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_links_encode_everything() {
        let link = pair_url(
            "https://pons.example.com/",
            "pons_abc",
            "my phone",
            Some(("id.access", "s/cr+t")),
        );
        assert_eq!(
            link,
            "pons://pair?url=https%3A%2F%2Fpons.example.com&token=pons_abc&name=my%20phone&cf_id=id.access&cf_secret=s%2Fcr%2Bt"
        );
        assert!(validate_url("https://pons.example.com").is_ok());
        assert!(validate_url("pons.example.com").is_err());
        assert!(validate_url("https://").is_err());
        let svg = qr_svg(&link).unwrap();
        assert!(svg.starts_with("<svg") && svg.contains("<path d=\"M"));
    }
}
