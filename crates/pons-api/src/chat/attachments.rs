//! Files sent with a chat message (#104).
//!
//! - **Input:** each attachment is a file on disk (`path`) or its bytes in
//!   base64 (`data`, e.g. a pasted image), with a name and a MIME type
//!   (guessed from the name when not given). At most [`MAX_FILES`] per
//!   message and [`MAX_BYTES`] per file.
//! - **Storage:** copied into the chat's directory as
//!   `attachments/<message seq>/<name>`, so the transcript keeps working
//!   after the original moves; the `user` entry and the queued message list
//!   them ([`ChatAttachment`]).
//! - **To Claude Code:** in live turns images (PNG, JPEG, GIF, WebP) go in
//!   the stream-json user message as base64 `image` content blocks; per-turn
//!   runs (and lane agent follow-ups) only get paths. Either way the prompt
//!   lists every attachment by its reference token and path (#156):
//!   `- [Image #1] /…/shot.png (image/png, 1234 bytes)`, matching the tokens
//!   the composers put in the message text.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The largest attachment, in bytes.
pub const MAX_BYTES: u64 = 10 * 1024 * 1024;
/// The most attachments one message takes.
pub const MAX_FILES: usize = 10;

/// An attachment as stored with a message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatAttachment {
    pub name: String,
    pub mime: String,
    /// Where Pons stored it (absolute).
    pub path: String,
    pub size: u64,
}

/// An attachment to send: a file on disk or its base64 bytes.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AttachmentInput {
    /// The file name to keep; defaults to the path's file name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Guessed from the name when missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The bytes, base64 (standard alphabet; a `data:` URL prefix is fine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

/// An attachment read and checked, waiting to be stored.
pub(crate) struct Loaded {
    name: String,
    mime: String,
    bytes: Vec<u8>,
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

/// Read and check the inputs (before taking the chat's lock).
pub(crate) fn load(inputs: &[AttachmentInput]) -> Result<Vec<Loaded>, String> {
    if inputs.len() > MAX_FILES {
        return Err(format!(
            "too many attachments ({}); a message takes at most {MAX_FILES}",
            inputs.len()
        ));
    }
    let mut out = Vec::new();
    for input in inputs {
        let from_path = input.path.as_deref().filter(|p| !p.is_empty());
        let name = input
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .or_else(|| {
                from_path.and_then(|p| {
                    Path::new(p)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                })
            })
            .unwrap_or_else(|| "attachment".to_owned());
        let name = safe_name(&name);
        let bytes = match (from_path, input.data.as_deref()) {
            (Some(path), _) => {
                let meta =
                    std::fs::metadata(path).map_err(|e| format!("can't attach {path}: {e}"))?;
                if !meta.is_file() {
                    return Err(format!("can't attach {path}: it isn't a file"));
                }
                if meta.len() > MAX_BYTES {
                    return Err(too_big(&name, meta.len()));
                }
                std::fs::read(path).map_err(|e| format!("can't attach {path}: {e}"))?
            }
            (None, Some(data)) => {
                let data = data.split_once(";base64,").map_or(data, |(_, d)| d);
                if data.len() as u64 > MAX_BYTES / 3 * 4 + 8 {
                    return Err(too_big(&name, data.len() as u64 / 4 * 3));
                }
                base64_decode(data).ok_or_else(|| format!("{name}: the data isn't base64"))?
            }
            (None, None) => return Err(format!("{name}: an attachment needs a path or data")),
        };
        if bytes.len() as u64 > MAX_BYTES {
            return Err(too_big(&name, bytes.len() as u64));
        }
        let mime = input
            .mime
            .clone()
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| mime_for(&name).to_owned());
        out.push(Loaded { name, mime, bytes });
    }
    Ok(out)
}

fn too_big(name: &str, size: u64) -> String {
    format!(
        "{name} is {}; attachments can be at most {}",
        mb(size),
        mb(MAX_BYTES)
    )
}

/// A file name without directories or characters that need quoting.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base
        .chars()
        .map(|c| if c.is_control() || c == ':' { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_owned();
    if cleaned.is_empty() {
        "attachment".to_owned()
    } else {
        cleaned
    }
}

/// Where a message's attachments go.
pub fn dir_for(chat_dir: &Path, id: u64) -> PathBuf {
    chat_dir.join("attachments").join(id.to_string())
}

/// Store loaded attachments as `attachments/<id>/<name>` (names made
/// unique).
pub(crate) fn store(
    chat_dir: &Path,
    id: u64,
    loaded: Vec<Loaded>,
) -> Result<Vec<ChatAttachment>, String> {
    if loaded.is_empty() {
        return Ok(Vec::new());
    }
    let dir = dir_for(chat_dir, id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let mut out: Vec<ChatAttachment> = Vec::new();
    for l in loaded {
        let mut name = l.name.clone();
        let mut n = 1;
        while out.iter().any(|a| a.name == name) {
            n += 1;
            name = match l.name.rsplit_once('.') {
                Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
                _ => format!("{} ({n})", l.name),
            };
        }
        let path = dir.join(&name);
        std::fs::write(&path, &l.bytes).map_err(|e| format!("storing {}: {e}", path.display()))?;
        pons_core::broker::restrict(&path);
        out.push(ChatAttachment {
            name,
            mime: l.mime,
            path: path.to_string_lossy().into_owned(),
            size: l.bytes.len() as u64,
        });
    }
    Ok(out)
}

/// The MIME type for a file name (by extension).
pub fn mime_for(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown",
        "txt" | "log" | "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "toml" | "yaml" | "yml"
        | "sh" | "css" | "html" | "csv" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Whether Claude takes this as an image content block.
pub fn is_image(mime: &str) -> bool {
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

/// The reference token for the attachment at 1-based position `n` (#156):
/// `[Image #1]` for images, `[File #2: name]` for anything else. The
/// composers put the same token in the message text (see
/// `packages/pons-client/src/attachmentRefs.ts`), so the agent can match
/// "look at [Image #1]" to the file.
pub fn token(n: usize, a: &ChatAttachment) -> String {
    if a.mime.starts_with("image/") {
        format!("[Image #{n}]")
    } else {
        let name = a.name.replace('[', "(").replace(']', ")");
        format!("[File #{n}: {name}]")
    }
}

/// The lines that tell the agent which file each reference token in the
/// message means, by path. With `inline_images`, images also go as content
/// blocks (in order) and their lines say so.
pub fn prompt_note(attachments: &[ChatAttachment], inline_images: bool) -> String {
    if attachments.is_empty() {
        return String::new();
    }
    let mut text = String::from(
        "Attached files ([Image #n] and [File #n] in the message refer to these; read them from these paths):",
    );
    let mut image = 0;
    for (i, a) in attachments.iter().enumerate() {
        text.push_str(&format!(
            "\n- {} {} ({}, {} bytes)",
            token(i + 1, a),
            a.path,
            a.mime,
            a.size
        ));
        if inline_images && is_image(&a.mime) {
            image += 1;
            text.push_str(&format!("; also attached above as image {image}"));
        }
    }
    text
}

/// The text with its attachments noted (per-turn prompts).
pub fn with_note(text: &str, attachments: &[ChatAttachment], inline_images: bool) -> String {
    let note = prompt_note(attachments, inline_images);
    match (text.is_empty(), note.is_empty()) {
        (_, true) => text.to_owned(),
        (true, false) => note,
        (false, false) => format!("{text}\n\n{note}"),
    }
}

/// A stream-json user message's `content`: one image block per image
/// attachment (read from where it's stored), then the text, which already
/// lists every attachment by token and path ([`prompt_note`]), so an image
/// that can't be read is still reachable by path.
pub fn content_blocks(text: &str, images: &[ChatAttachment]) -> Value {
    let mut blocks = Vec::new();
    for a in images.iter().filter(|a| is_image(&a.mime)) {
        if let Ok(bytes) = std::fs::read(&a.path) {
            blocks.push(json!({
                "type": "image",
                "source": { "type": "base64", "media_type": a.mime, "data": base64_encode(&bytes) },
            }));
        }
    }
    blocks.push(json!({ "type": "text", "text": text }));
    Value::Array(blocks)
}

/// An image attachment as a `data:` URL, for the transcript's preview
/// (#156). Only files Pons stored as chat attachments (under
/// `~/.pons/chat/*/attachments` or `~/.pons/agents/chats/*/attachments`)
/// are read, so this can't be used to read anything else on disk.
pub fn preview(path: &str) -> Result<String, String> {
    let home = pons_core::registry::pons_home();
    let home = home.canonicalize().unwrap_or(home);
    let real = Path::new(path)
        .canonicalize()
        .map_err(|e| format!("can't read {path}: {e}"))?;
    let chat_roots = [home.join("chat"), home.join("agents").join("chats")];
    let stored = chat_roots.iter().any(|root| {
        real.strip_prefix(root).is_ok_and(|rest| {
            let mut parts = rest.components();
            // <chat key>/attachments/<seq>/<name>
            parts.next().is_some()
                && parts.next().is_some_and(|c| c.as_os_str() == "attachments")
                && parts.count() == 2
        })
    });
    if !stored {
        return Err(format!("{path} isn't a chat attachment"));
    }
    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mime = mime_for(&name);
    if !mime.starts_with("image/") {
        return Err(format!("{name} isn't an image"));
    }
    let meta = std::fs::metadata(&real).map_err(|e| format!("can't read {path}: {e}"))?;
    if meta.len() > MAX_BYTES {
        return Err(too_big(&name, meta.len()));
    }
    let bytes = std::fs::read(&real).map_err(|e| format!("can't read {path}: {e}"))?;
    Ok(format!("data:{mime};base64,{}", base64_encode(&bytes)))
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for s in ["", "f", "fo", "foo", "foob", "fooba", "foobar"] {
            let e = base64_encode(s.as_bytes());
            assert_eq!(base64_decode(&e).unwrap(), s.as_bytes(), "{e}");
        }
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert!(base64_decode("not base64!").is_none());
    }

    #[test]
    fn loads_checks_and_stores() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("notes.txt");
        std::fs::write(&src, "hello").unwrap();
        let loaded = load(&[
            AttachmentInput {
                path: Some(src.to_string_lossy().into()),
                ..Default::default()
            },
            AttachmentInput {
                name: Some("../shot.png".into()),
                data: Some(format!("data:image/png;base64,{}", base64_encode(b"PNG"))),
                ..Default::default()
            },
            AttachmentInput {
                name: Some("notes.txt".into()),
                data: Some(base64_encode(b"again")),
                ..Default::default()
            },
        ])
        .unwrap();
        let stored = store(tmp.path(), 7, loaded).unwrap();
        assert_eq!(stored[0].name, "notes.txt");
        assert_eq!(stored[0].mime, "text/plain");
        assert_eq!(stored[1].name, "shot.png");
        assert_eq!(stored[1].mime, "image/png");
        assert_eq!(stored[2].name, "notes (2).txt");
        assert!(stored[1].path.ends_with("attachments/7/shot.png"));
        assert_eq!(std::fs::read(&stored[1].path).unwrap(), b"PNG");

        let big = tmp.path().join("big.bin");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        let err = load(&[AttachmentInput {
            path: Some(big.to_string_lossy().into()),
            ..Default::default()
        }])
        .err()
        .unwrap();
        assert!(err.contains("at most 10.0 MB"), "{err}");
        assert!(load(&[AttachmentInput::default()]).is_err());
    }
}
