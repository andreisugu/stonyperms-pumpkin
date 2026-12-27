//! Zero-Knowledge E2E-Encrypted Ephemeral Paste Protocol (`SP1E`).
//!
//! Implements section 11 of `spec/SPEC.md` so standalone Pumpkin servers can
//! exchange short clickable StonyPermsWeb links (`#p={id}.{key}`) and short
//! `/sp applyedits p1_{id}.{key}` codes through an untrusted ephemeral paste
//! relay without exposing plaintext permissions or allowing tampering.
//!
//! Wire layout (`SP1E`):
//! - Bytes `0..4`: ASCII magic `"SP1E"`
//! - Byte  `4`:    Version `0x01`
//! - Byte  `5`:    Purpose (`0x01`..=`0x04`)
//! - Bytes `6..18`: 96-bit AES-GCM nonce
//! - Bytes `18..`:  `AES-256-GCM(key, nonce, gzip(utf8_json), aad=header[0..6])` + 128-bit tag

use std::io::{Read, Write};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

use crate::local::editor::DEFAULT_PUBLIC_WEB_URL;
use crate::{Error, Result};

/// Default public ephemeral paste relay origin.
pub const DEFAULT_PUBLIC_PASTE_URL: &str = "https://stonyperms-paste.192015145.xyz";

/// Command prefix for encrypted ephemeral apply codes (`p1_{id}.{key}`).
pub const APPLY_CODE_PREFIX: &str = "p1_";

/// Binary envelope magic bytes (`"SP1E"`).
pub const SP1E_MAGIC: &[u8; 4] = b"SP1E";

/// Current `SP1E` protocol version byte.
pub const SP1E_VERSION: u8 = 0x01;

/// Purpose byte for an editor session snapshot (`/editor`).
pub const PURPOSE_EDITOR_SESSION: u8 = 0x01;

/// Purpose byte for an editor apply payload (`/sp applyedits p1_...`).
pub const PURPOSE_EDITOR_APPLY: u8 = 0x02;

/// Purpose byte for a permission-tree viewer session (`/tree`).
pub const PURPOSE_TREE_SESSION: u8 = 0x03;

/// Purpose byte for a verbose viewer session (`/verbose`).
pub const PURPOSE_VERBOSE_SESSION: u8 = 0x04;

/// Header length (`magic[4] || version[1] || purpose[1]`).
pub const SP1E_HEADER_LEN: usize = 6;

/// AES-256-GCM nonce length in bytes (96 bits).
pub const SP1E_NONCE_LEN: usize = 12;

/// AES-256-GCM key length in bytes (256 bits).
pub const SP1E_KEY_LEN: usize = 32;

/// Length of an unpadded base64url-encoded 256-bit key.
pub const SP1E_KEY_B64_LEN: usize = 43;

/// AES-256-GCM authentication tag length in bytes (128 bits).
pub const SP1E_TAG_LEN: usize = 16;

/// Minimum legal wire envelope size in bytes per `spec/SPEC.md` §11.1.
pub const MIN_PASTE_ENVELOPE_BYTES: usize = 35;

/// Maximum encrypted wire envelope size in bytes (1 MiB).
pub const MAX_PASTE_CIPHERTEXT_BYTES: usize = 1 << 20;

/// Maximum decompressed UTF-8 JSON size for session views (`0x01`, `0x03`, `0x04`) (4 MiB).
pub const MAX_PASTE_SESSION_JSON_BYTES: usize = 4 << 20;

/// Maximum decompressed UTF-8 JSON size for `editor-apply` (`0x02`) (1 MiB).
pub const MAX_PASTE_APPLY_JSON_BYTES: usize = 1 << 20;

/// Returns `true` when `purpose` is one of the canonical `SP1E` purpose bytes (`0x01..=0x04`).
#[must_use]
pub const fn is_valid_purpose(purpose: u8) -> bool {
    matches!(
        purpose,
        PURPOSE_EDITOR_SESSION
            | PURPOSE_EDITOR_APPLY
            | PURPOSE_TREE_SESSION
            | PURPOSE_VERBOSE_SESSION
    )
}

/// Returns the maximum decompressed JSON byte cap for `purpose`.
#[must_use]
pub const fn max_json_bytes_for_purpose(purpose: u8) -> usize {
    if purpose == PURPOSE_EDITOR_APPLY {
        MAX_PASTE_APPLY_JSON_BYTES
    } else {
        MAX_PASTE_SESSION_JSON_BYTES
    }
}

/// Returns `true` when `id` matches `^[A-Za-z0-9_-]{8,32}$`.
#[must_use]
pub fn is_valid_paste_id(id: &str) -> bool {
    (8..=32).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Seals UTF-8 JSON into an `SP1E` envelope using a fresh CSPRNG key and nonce.
///
/// Returns `(envelope_bytes, unpadded_base64url_key)`.
pub fn seal_envelope(purpose: u8, plaintext_json: &[u8]) -> Result<(Vec<u8>, String)> {
    let mut key = [0_u8; SP1E_KEY_LEN];
    let mut nonce = [0_u8; SP1E_NONCE_LEN];
    getrandom::fill(&mut key)
        .map_err(|error| Error::Storage(format!("failed to generate paste key: {error}")))?;
    getrandom::fill(&mut nonce)
        .map_err(|error| Error::Storage(format!("failed to generate paste nonce: {error}")))?;
    let envelope = seal_envelope_with(purpose, &key, &nonce, plaintext_json)?;
    Ok((envelope, base64url_encode_nopad(&key)))
}

/// Seals UTF-8 JSON into an `SP1E` envelope with caller-supplied key and nonce.
///
/// Production callers should use [`seal_envelope`]; this deterministic entry point
/// exists for conformance vector verification and unit tests.
pub fn seal_envelope_with(
    purpose: u8,
    key: &[u8; SP1E_KEY_LEN],
    nonce: &[u8; SP1E_NONCE_LEN],
    plaintext_json: &[u8],
) -> Result<Vec<u8>> {
    if !is_valid_purpose(purpose) {
        return Err(Error::api(
            400,
            "invalid_paste_purpose",
            format!("unsupported SP1E purpose 0x{purpose:02x}"),
        ));
    }
    let max_json = max_json_bytes_for_purpose(purpose);
    if plaintext_json.len() > max_json {
        return Err(Error::api(
            400,
            "payload_too_large",
            format!("paste JSON exceeds {max_json} bytes"),
        ));
    }
    std::str::from_utf8(plaintext_json).map_err(|error| {
        Error::api(
            400,
            "invalid_paste_payload",
            format!("paste payload is not valid UTF-8: {error}"),
        )
    })?;

    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    encoder
        .write_all(plaintext_json)
        .map_err(|error| Error::Storage(format!("failed to compress paste payload: {error}")))?;
    let compressed = encoder
        .finish()
        .map_err(|error| Error::Storage(format!("failed to compress paste payload: {error}")))?;

    let header: [u8; SP1E_HEADER_LEN] = [
        SP1E_MAGIC[0],
        SP1E_MAGIC[1],
        SP1E_MAGIC[2],
        SP1E_MAGIC[3],
        SP1E_VERSION,
        purpose,
    ];

    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|error| Error::Storage(format!("failed to initialize AES-256-GCM: {error}")))?;
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: &compressed,
                aad: &header,
            },
        )
        .map_err(|error| Error::Storage(format!("failed to encrypt paste envelope: {error}")))?;

    let total_len = SP1E_HEADER_LEN + SP1E_NONCE_LEN + ciphertext.len();
    if !(MIN_PASTE_ENVELOPE_BYTES..=MAX_PASTE_CIPHERTEXT_BYTES).contains(&total_len) {
        return Err(Error::api(
            400,
            "payload_too_large",
            format!(
                "encrypted paste envelope size {total_len} outside [{MIN_PASTE_ENVELOPE_BYTES}, {MAX_PASTE_CIPHERTEXT_BYTES}]"
            ),
        ));
    }

    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&header);
    out.extend_from_slice(nonce);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Verifies, decrypts, and decompresses an `SP1E` envelope into UTF-8 JSON bytes.
///
/// Enforces magic `"SP1E"`, version `0x01`, exact `expected_purpose`, `AAD = envelope[0..6]`,
/// wire envelope bounds `[35, 1 MiB]`, and a bounded gzip read cap of `max_json_bytes`.
pub fn open_envelope(
    envelope: &[u8],
    key: &[u8; SP1E_KEY_LEN],
    expected_purpose: u8,
    max_json_bytes: usize,
) -> Result<Vec<u8>> {
    if !is_valid_purpose(expected_purpose) {
        return Err(Error::api(
            400,
            "invalid_paste_purpose",
            format!("unsupported expected SP1E purpose 0x{expected_purpose:02x}"),
        ));
    }
    if envelope.len() < MIN_PASTE_ENVELOPE_BYTES {
        return Err(Error::api(
            400,
            "invalid_paste_envelope",
            format!(
                "SP1E envelope too short ({} bytes, minimum {MIN_PASTE_ENVELOPE_BYTES})",
                envelope.len()
            ),
        ));
    }
    if envelope.len() > MAX_PASTE_CIPHERTEXT_BYTES {
        return Err(Error::api(
            400,
            "payload_too_large",
            format!(
                "SP1E envelope exceeds {MAX_PASTE_CIPHERTEXT_BYTES} bytes ({})",
                envelope.len()
            ),
        ));
    }

    let header = &envelope[..SP1E_HEADER_LEN];
    if &header[..4] != SP1E_MAGIC {
        return Err(Error::api(
            400,
            "invalid_paste_envelope",
            "SP1E magic header mismatch",
        ));
    }
    if header[4] != SP1E_VERSION {
        return Err(Error::api(
            400,
            "invalid_paste_envelope",
            format!("unsupported SP1E version 0x{:02x}", header[4]),
        ));
    }
    if header[5] != expected_purpose {
        return Err(Error::api(
            400,
            "invalid_paste_purpose",
            format!(
                "SP1E purpose mismatch: got 0x{:02x}, expected 0x{expected_purpose:02x}",
                header[5]
            ),
        ));
    }

    let nonce = &envelope[SP1E_HEADER_LEN..SP1E_HEADER_LEN + SP1E_NONCE_LEN];
    let ciphertext = &envelope[SP1E_HEADER_LEN + SP1E_NONCE_LEN..];

    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|error| Error::Storage(format!("failed to initialize AES-256-GCM: {error}")))?;
    let compressed = cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: header,
            },
        )
        .map_err(|_| {
            Error::api(
                400,
                "paste_decrypt_failed",
                "failed to authenticate or decrypt SP1E envelope",
            )
        })?;

    let mut decoder = GzDecoder::new(compressed.as_slice());
    let mut decompressed = Vec::new();
    let cap = (max_json_bytes as u64).saturating_add(1);
    let mut limited = (&mut decoder).take(cap);
    limited.read_to_end(&mut decompressed).map_err(|error| {
        Error::api(
            400,
            "invalid_paste_payload",
            format!("invalid gzip paste payload: {error}"),
        )
    })?;
    if decompressed.len() > max_json_bytes {
        return Err(Error::api(
            400,
            "payload_too_large",
            format!("decompressed paste JSON exceeds {max_json_bytes} bytes"),
        ));
    }
    std::str::from_utf8(&decompressed).map_err(|error| {
        Error::api(
            400,
            "invalid_paste_payload",
            format!("decompressed paste JSON is not valid UTF-8: {error}"),
        )
    })?;

    Ok(decompressed)
}

/// Strictly parses a `p1_{id}.{key}` apply code per `spec/SPEC.md` §11.2.
///
/// Matches `^p1_([A-Za-z0-9_-]{8,32})\.([A-Za-z0-9_-]{43})$` and decodes an
/// exact canonical 32-byte unpadded base64url key.
#[must_use]
pub fn parse_apply_code(code: &str) -> Option<(String, [u8; SP1E_KEY_LEN])> {
    let trimmed = code.trim();
    let rest = trimmed.strip_prefix(APPLY_CODE_PREFIX)?;
    let (id, key_b64) = rest.split_once('.')?;
    if !is_valid_paste_id(id) {
        return None;
    }
    let key = decode_base64url_key(key_b64)?;
    Some((id.to_owned(), key))
}

/// Decodes a canonical unpadded 43-character base64url string into an exact 32-byte key.
#[must_use]
pub fn decode_base64url_key(key_b64: &str) -> Option<[u8; SP1E_KEY_LEN]> {
    if key_b64.len() != SP1E_KEY_B64_LEN {
        return None;
    }
    if !key_b64
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return None;
    }
    let decoded = base64url_decode_nopad(key_b64)?;
    let key: [u8; SP1E_KEY_LEN] = decoded.try_into().ok()?;
    // Enforce canonical trailing zero bits so mutated unused bits do not alias the same key.
    if base64url_encode_nopad(&key) != key_b64 {
        return None;
    }
    Some(key)
}

/// Validates and normalizes `standalone.web_paste_url`.
///
/// Empty, `"disabled"`, `"none"`, or `"off"` (case-insensitive) normalize to `""`
/// (disabling external relay requests). Non-empty values must be `https://` — or
/// loopback `http://127.0.0.1`, `http://localhost`, `http://[::1]` — with no
/// credentials (userinfo), query, fragment, whitespace, or control characters.
/// Trailing `/` characters are stripped.
pub fn normalize_paste_url(raw: &str) -> Result<String> {
    if raw.bytes().any(|byte| byte <= 0x1f || byte == 0x7f) {
        return Err(Error::Config(
            "standalone.web_paste_url must not contain control characters".to_owned(),
        ));
    }
    if raw.chars().any(|ch| ch.is_whitespace() && ch != ' ') {
        return Err(Error::Config(
            "standalone.web_paste_url must not contain whitespace or control characters".to_owned(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("disabled")
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("off")
    {
        return Ok(String::new());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(Error::Config(
            "standalone.web_paste_url must not contain whitespace or control characters".to_owned(),
        ));
    }
    if trimmed.contains('\\') {
        return Err(Error::Config(
            "standalone.web_paste_url must not contain backslashes".to_owned(),
        ));
    }
    if trimmed.contains(['?', '#']) {
        return Err(Error::Config(
            "standalone.web_paste_url must not contain a query or fragment".to_owned(),
        ));
    }

    let normalized = trimmed.trim_end_matches('/');
    let (is_http, rest) = if let Some(rest) = strip_scheme_ignore_case(normalized, "https://") {
        (false, rest)
    } else if let Some(rest) = strip_scheme_ignore_case(normalized, "http://") {
        (true, rest)
    } else {
        return Err(Error::Config(
            "standalone.web_paste_url must use https:// (or loopback http://127.0.0.1, localhost, or [::1])".to_owned(),
        ));
    };

    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err(Error::Config(
            "standalone.web_paste_url must include a host".to_owned(),
        ));
    }
    if authority.contains('@') {
        return Err(Error::Config(
            "standalone.web_paste_url must not contain credentials".to_owned(),
        ));
    }

    let (host, is_ipv6_literal, port_opt) = if let Some(after_bracket) = authority.strip_prefix('[')
    {
        let Some((host, tail)) = after_bracket.split_once(']') else {
            return Err(Error::Config(
                "standalone.web_paste_url has unclosed IPv6 bracket".to_owned(),
            ));
        };
        let port = if tail.is_empty() {
            None
        } else if let Some(port) = tail.strip_prefix(':') {
            Some(port)
        } else {
            return Err(Error::Config(
                "standalone.web_paste_url has invalid IPv6 authority".to_owned(),
            ));
        };
        (host, true, port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        (host, false, Some(port))
    } else {
        (authority, false, None)
    };

    if host.is_empty() {
        return Err(Error::Config(
            "standalone.web_paste_url must include a host".to_owned(),
        ));
    }
    if is_ipv6_literal {
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(Error::Config(format!(
                "standalone.web_paste_url has invalid IPv6 host '[{host}]'"
            )));
        }
    } else if host.starts_with(['.', '-'])
        || host.ends_with(['.', '-'])
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
    {
        return Err(Error::Config(format!(
            "standalone.web_paste_url has invalid host '{host}'"
        )));
    }
    if let Some(port_str) = port_opt {
        if port_str.is_empty() || !port_str.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(Error::Config(format!(
                "standalone.web_paste_url has invalid port '{port_str}'"
            )));
        }
        let port: u16 = port_str.parse().map_err(|_| {
            Error::Config(format!(
                "standalone.web_paste_url has invalid port '{port_str}'"
            ))
        })?;
        if port == 0 {
            return Err(Error::Config(
                "standalone.web_paste_url port must be 1..=65535".to_owned(),
            ));
        }
    }

    if is_http {
        let is_loopback =
            host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1";
        if !is_loopback {
            return Err(Error::Config(
                "standalone.web_paste_url must use https:// for non-loopback hosts".to_owned(),
            ));
        }
    }

    // Preserve canonical lowercase scheme prefix while leaving path/host casing intact.
    let scheme = if is_http { "http://" } else { "https://" };
    Ok(format!("{scheme}{rest}"))
}

/// Builds a StonyPermsWeb browser URL with the decryption key strictly inside `#fragment`.
///
/// Format: `{web_base_url}{route}#p={id}.{key_b64}` (with `&relay={percentEncoded}` appended
/// inside `#fragment` only when `paste_url` is non-empty and differs from
/// [`DEFAULT_PUBLIC_PASTE_URL`]).
#[must_use]
pub fn build_browser_url(
    web_base_url: &str,
    route: &str,
    id: &str,
    key_b64: &str,
    paste_url: &str,
) -> String {
    let mut base = web_base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        base = DEFAULT_PUBLIC_WEB_URL;
    }
    let route = route.trim();
    let separator = if route.starts_with('/') { "" } else { "/" };
    let clean_paste = paste_url.trim().trim_end_matches('/');
    if !clean_paste.is_empty() && !clean_paste.eq_ignore_ascii_case(DEFAULT_PUBLIC_PASTE_URL) {
        format!(
            "{base}{separator}{route}#p={id}.{key_b64}&relay={}",
            percent_encode(clean_paste)
        )
    } else {
        format!("{base}{separator}{route}#p={id}.{key_b64}")
    }
}

/// Encodes `bytes` as unpadded URL-safe Base64 (`RFC 4648 §5`).
#[must_use]
pub fn base64url_encode_nopad(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from);
        let b2 = chunk.get(2).copied().map(u32::from);
        out.push(char::from(ALPHABET[(b0 >> 2) as usize]));
        let second = ((b0 & 0x03) << 4) | (b1.unwrap_or(0) >> 4);
        out.push(char::from(ALPHABET[(second & 0x3f) as usize]));
        if let Some(b1) = b1 {
            let third = ((b1 & 0x0f) << 2) | (b2.unwrap_or(0) >> 6);
            out.push(char::from(ALPHABET[(third & 0x3f) as usize]));
        }
        if let Some(b2) = b2 {
            out.push(char::from(ALPHABET[(b2 & 0x3f) as usize]));
        }
    }
    out
}

/// Strictly decodes unpadded URL-safe Base64 (`RFC 4648 §5`).
#[must_use]
fn base64url_decode_nopad(input: &str) -> Option<Vec<u8>> {
    if input.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut accumulator: u32 = 0;
    let mut bits: u8 = 0;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((accumulator >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn strip_scheme_ignore_case<'a>(value: &'a str, scheme: &str) -> Option<&'a str> {
    let prefix = value.get(..scheme.len())?;
    prefix
        .eq_ignore_ascii_case(scheme)
        .then(|| value.get(scheme.len()..))?
}

fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ConformanceFixture {
        schema_version: u32,
        format: String,
        version: u8,
        vectors: Vec<PositiveVector>,
        negative: Vec<NegativeVector>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PositiveVector {
        name: String,
        purpose: u8,
        paste_id: String,
        key_base64_url: String,
        nonce_hex: String,
        plaintext_json: String,
        gzip_hex: String,
        envelope_base64_url: String,
        envelope_hex: String,
        #[serde(default)]
        apply_code: Option<String>,
        #[serde(default)]
        browser_fragment: Option<String>,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct NegativeVector {
        name: String,
        expected_purpose: u8,
        key_base64_url: String,
        envelope_hex: String,
        reason: String,
    }

    fn decode_hex(hex: &str) -> Option<Vec<u8>> {
        if !hex.len().is_multiple_of(2) {
            return None;
        }
        let mut out = Vec::with_capacity(hex.len() / 2);
        let bytes = hex.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let pair = std::str::from_utf8(&bytes[i..i + 2]).ok()?;
            out.push(u8::from_str_radix(pair, 16).ok()?);
            i += 2;
        }
        Some(out)
    }

    fn encode_hex(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    #[test]
    fn conformance_fixture_all_positive_and_negative_vectors()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../spec/conformance/paste_e2e.json");
        let text = std::fs::read_to_string(&path)?;
        let fixture: ConformanceFixture = serde_json::from_str(&text)?;

        assert_eq!(fixture.schema_version, 1);
        assert_eq!(fixture.format, "SP1E");
        assert_eq!(fixture.version, SP1E_VERSION);
        assert!(!fixture.vectors.is_empty());
        assert!(!fixture.negative.is_empty());

        for vector in &fixture.vectors {
            let key = decode_base64url_key(&vector.key_base64_url)
                .ok_or_else(|| format!("{}: invalid keyBase64Url", vector.name))?;
            let nonce_vec = decode_hex(&vector.nonce_hex)
                .ok_or_else(|| format!("{}: invalid nonceHex", vector.name))?;
            let nonce: [u8; SP1E_NONCE_LEN] = nonce_vec
                .try_into()
                .map_err(|_| format!("{}: nonce must be 12 bytes", vector.name))?;
            let expected_envelope = decode_hex(&vector.envelope_hex)
                .ok_or_else(|| format!("{}: invalid envelopeHex", vector.name))?;
            let expected_gzip = decode_hex(&vector.gzip_hex)
                .ok_or_else(|| format!("{}: invalid gzipHex", vector.name))?;

            // Open the canonical wire envelope.
            let opened = open_envelope(
                &expected_envelope,
                &key,
                vector.purpose,
                max_json_bytes_for_purpose(vector.purpose),
            )?;
            assert_eq!(
                opened,
                vector.plaintext_json.as_bytes(),
                "{}: decrypted JSON mismatch",
                vector.name
            );

            // Verify canonical envelope base64url matches fixture hex byte-for-byte.
            assert_eq!(
                base64url_encode_nopad(&expected_envelope),
                vector.envelope_base64_url,
                "{}: fixture envelope base64url mismatch",
                vector.name
            );

            // Encrypt the fixture's exact gzip bytes and verify bit-for-bit envelope parity
            // (header, AAD, nonce, AES-256-GCM ciphertext + tag).
            let header = [
                SP1E_MAGIC[0],
                SP1E_MAGIC[1],
                SP1E_MAGIC[2],
                SP1E_MAGIC[3],
                SP1E_VERSION,
                vector.purpose,
            ];
            let cipher = Aes256Gcm::new_from_slice(&key)?;
            let ciphertext = cipher
                .encrypt(
                    Nonce::from_slice(&nonce),
                    Payload {
                        msg: &expected_gzip,
                        aad: &header,
                    },
                )
                .map_err(|error| format!("{}: encrypt failed: {error}", vector.name))?;
            let mut exact_envelope =
                Vec::with_capacity(SP1E_HEADER_LEN + SP1E_NONCE_LEN + ciphertext.len());
            exact_envelope.extend_from_slice(&header);
            exact_envelope.extend_from_slice(&nonce);
            exact_envelope.extend_from_slice(&ciphertext);
            assert_eq!(
                encode_hex(&exact_envelope),
                vector.envelope_hex,
                "{}: AES-256-GCM envelope mismatch over fixture gzipHex",
                vector.name
            );

            // Re-seal with flate2 (pure-Rust miniz_oxide may emit different valid deflate bytes
            // than Go's compress/gzip) and verify header/nonce and full round-trip decode.
            let resealed = seal_envelope_with(
                vector.purpose,
                &key,
                &nonce,
                vector.plaintext_json.as_bytes(),
            )?;
            assert_eq!(
                &resealed[..SP1E_HEADER_LEN + SP1E_NONCE_LEN],
                &expected_envelope[..SP1E_HEADER_LEN + SP1E_NONCE_LEN],
                "{}: resealed header/nonce mismatch",
                vector.name
            );
            let reopened = open_envelope(
                &resealed,
                &key,
                vector.purpose,
                max_json_bytes_for_purpose(vector.purpose),
            )?;
            assert_eq!(
                reopened,
                vector.plaintext_json.as_bytes(),
                "{}: resealed envelope failed round-trip open",
                vector.name
            );

            // Verify gzip fixture itself decompresses to exact plaintextJson.
            let mut gzip_out = Vec::new();
            GzDecoder::new(expected_gzip.as_slice()).read_to_end(&mut gzip_out)?;
            assert_eq!(
                gzip_out,
                vector.plaintext_json.as_bytes(),
                "{}: gzipHex mismatch",
                vector.name
            );

            // Verify applyCode / browserFragment helpers match fixture exactly.
            if let Some(ref apply_code) = vector.apply_code {
                let parsed = parse_apply_code(apply_code)
                    .ok_or_else(|| format!("{}: applyCode failed to parse", vector.name))?;
                assert_eq!(parsed.0, vector.paste_id, "{}", vector.name);
                assert_eq!(parsed.1, key, "{}", vector.name);
            }
            if let Some(ref fragment) = vector.browser_fragment {
                let url = build_browser_url(
                    DEFAULT_PUBLIC_WEB_URL,
                    "/editor",
                    &vector.paste_id,
                    &vector.key_base64_url,
                    DEFAULT_PUBLIC_PASTE_URL,
                );
                assert!(
                    url.ends_with(fragment),
                    "{}: expected {url} to end with {fragment}",
                    vector.name
                );
            }
        }

        for neg in &fixture.negative {
            let key = decode_base64url_key(&neg.key_base64_url)
                .ok_or_else(|| format!("{}: invalid keyBase64Url", neg.name))?;
            let envelope = decode_hex(&neg.envelope_hex)
                .ok_or_else(|| format!("{}: invalid envelopeHex", neg.name))?;
            let result = open_envelope(
                &envelope,
                &key,
                neg.expected_purpose,
                max_json_bytes_for_purpose(neg.expected_purpose),
            );
            assert!(
                result.is_err(),
                "{}: expected rejection ({})",
                neg.name,
                neg.reason
            );
        }

        Ok(())
    }

    #[test]
    fn seal_and_open_roundtrip_with_random_key_and_nonce() -> Result<()> {
        let payload = br#"{"groups":[{"name":"default"}],"tracks":[],"users":[]}"#;
        let (env1, key1_b64) = seal_envelope(PURPOSE_EDITOR_SESSION, payload)?;
        let (env2, key2_b64) = seal_envelope(PURPOSE_EDITOR_SESSION, payload)?;
        assert_ne!(
            env1, env2,
            "distinct random nonces must produce distinct envelopes"
        );
        assert_ne!(key1_b64, key2_b64, "distinct random keys must be generated");

        let Some(key1) = decode_base64url_key(&key1_b64) else {
            return Err(Error::Storage("generated key failed to decode".to_owned()));
        };
        let opened = open_envelope(
            &env1,
            &key1,
            PURPOSE_EDITOR_SESSION,
            MAX_PASTE_SESSION_JSON_BYTES,
        )?;
        assert_eq!(opened, payload);
        Ok(())
    }

    #[test]
    fn open_envelope_enforces_decompressed_json_cap() -> Result<()> {
        // Compress a highly repetitive payload > 1 MiB (fits easily under 1 MiB ciphertext cap).
        let oversized = vec![b'a'; MAX_PASTE_APPLY_JSON_BYTES + 128];
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder
            .write_all(&oversized)
            .map_err(|e| Error::Storage(e.to_string()))?;
        let compressed = encoder
            .finish()
            .map_err(|e| Error::Storage(e.to_string()))?;

        let key = [0x42_u8; SP1E_KEY_LEN];
        let nonce = [0x24_u8; SP1E_NONCE_LEN];
        let header = [
            SP1E_MAGIC[0],
            SP1E_MAGIC[1],
            SP1E_MAGIC[2],
            SP1E_MAGIC[3],
            SP1E_VERSION,
            PURPOSE_EDITOR_APPLY,
        ];
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| Error::Storage(e.to_string()))?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &compressed,
                    aad: &header,
                },
            )
            .map_err(|e| Error::Storage(e.to_string()))?;
        let mut envelope = Vec::with_capacity(SP1E_HEADER_LEN + SP1E_NONCE_LEN + ciphertext.len());
        envelope.extend_from_slice(&header);
        envelope.extend_from_slice(&nonce);
        envelope.extend_from_slice(&ciphertext);

        assert!(envelope.len() <= MAX_PASTE_CIPHERTEXT_BYTES);
        assert!(
            open_envelope(
                &envelope,
                &key,
                PURPOSE_EDITOR_APPLY,
                MAX_PASTE_APPLY_JSON_BYTES
            )
            .is_err()
        );
        assert!(
            open_envelope(
                &envelope,
                &key,
                PURPOSE_EDITOR_APPLY,
                MAX_PASTE_SESSION_JSON_BYTES
            )
            .is_ok()
        );
        Ok(())
    }

    #[test]
    fn parse_apply_code_enforces_exact_format_and_canonical_key() {
        let valid_key = "pa6zhImS5-j9xsvcISo_ABUeY3R5QldYrba7jJGa7_A";
        let valid = format!("p1_z4Rm9kLp2Q8v.{valid_key}");
        assert!(parse_apply_code(&valid).is_some());
        assert!(parse_apply_code(&format!("  {valid}  ")).is_some());
        assert!(parse_apply_code(&format!("p1_12345678.{valid_key}")).is_some());
        assert!(parse_apply_code(&format!("p1_{}.{valid_key}", "a".repeat(32))).is_some());

        for bad in [
            "",
            "sp1_abc",
            "sp2_abc",
            &format!("P1_z4Rm9kLp2Q8v.{valid_key}"),
            &format!("p1_short.{valid_key}"),
            &format!("p1_{}.{valid_key}", "a".repeat(33)),
            &format!("p1_bad/char!.{valid_key}"),
            &format!("p1_z4Rm9kLp2Q8v.{valid_key}="),
            &format!("p1_z4Rm9kLp2Q8v.{valid_key}.extra"),
            "p1_z4Rm9kLp2Q8v.shortkey",
            // Same 43-char length, invalid '+' and '/' (std base64 instead of base64url)
            "p1_z4Rm9kLp2Q8v.pa6zhImS5+j9xsvcISo/ABUeY3R5QldYrba7jJGa7/A",
            // Non-canonical trailing bits in 43rd char ('B' instead of 'A')
            "p1_z4Rm9kLp2Q8v.pa6zhImS5-j9xsvcISo_ABUeY3R5QldYrba7jJGa7_B",
        ] {
            assert!(
                parse_apply_code(bad).is_none(),
                "expected parse_apply_code rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn normalize_paste_url_accepts_opt_out_https_and_loopback_only() {
        for off in [
            "", "   ", "disabled", "DISABLED", "none", "None", "off", "OFF",
        ] {
            assert_eq!(normalize_paste_url(off).ok(), Some(String::new()));
        }

        assert_eq!(
            normalize_paste_url("https://stonyperms-paste.192015145.xyz///").ok(),
            Some(DEFAULT_PUBLIC_PASTE_URL.to_owned())
        );
        assert_eq!(
            normalize_paste_url("HTTPS://paste.example.com:8443/relay/").ok(),
            Some("https://paste.example.com:8443/relay".to_owned())
        );
        assert_eq!(
            normalize_paste_url("http://127.0.0.1:8787/").ok(),
            Some("http://127.0.0.1:8787".to_owned())
        );
        assert_eq!(
            normalize_paste_url("http://localhost:8787").ok(),
            Some("http://localhost:8787".to_owned())
        );
        assert_eq!(
            normalize_paste_url("http://[::1]:8787/").ok(),
            Some("http://[::1]:8787".to_owned())
        );
        assert_eq!(
            normalize_paste_url("https://example.com/a@b").ok(),
            Some("https://example.com/a@b".to_owned())
        );
        assert_eq!(
            normalize_paste_url("HTTPS://EXAMPLE.COM/").ok(),
            Some("https://EXAMPLE.COM".to_owned())
        );

        for bad in [
            "http://paste.example.com",
            "http://10.0.0.5:8787",
            "http://127.0.0.2:8787",
            "http://127.0.0.1.",
            "https://user:pass@paste.example.com",
            "https://paste.example.com?foo=bar",
            "https://paste.example.com#frag",
            "https://paste.example.com bad",
            "https://paste.example.com:0",
            "https://paste.example.com:99999",
            "https://example.com:+80",
            "https://",
            "https://!!!",
            "https://.example.com",
            "https://-example.com",
            "https://example.com-",
            "ftp://paste.example.com",
            "javascript:alert(1)",
            "https://[::1",
            "https://[not-ipv6]",
            "https://paste.example.com\\evil",
            "https://paste.example.com/path\\sub",
            "\nhttps://paste.example.com",
            "https://paste.example.com\r",
            "\thttps://paste.example.com",
            "https://paste.example.com\0",
            "https://paste.example.com\x7f",
            "\u{00A0}",
            "\u{00A0}https://paste.example.com",
            "https://paste.example.com\u{00A0}",
            "https://paste.example.com/\u{00A0}relay",
            "\ndisabled",
            "off\r\n",
        ] {
            assert!(
                normalize_paste_url(bad).is_err(),
                "expected normalize_paste_url rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn build_browser_url_keeps_key_in_fragment_and_adds_custom_relay_only() {
        let id = "Ab3xK9mQ2pLw";
        let key = "EBceJSwzOkFIT1ZdZGtyeYCHjpWco6qxuL_GzdTb4uk";

        let default_url = build_browser_url(
            "https://stonyperms.192015145.xyz/",
            "/editor",
            id,
            key,
            DEFAULT_PUBLIC_PASTE_URL,
        );
        assert_eq!(
            default_url,
            format!("https://stonyperms.192015145.xyz/editor#p={id}.{key}")
        );
        assert!(!default_url.contains("relay="));

        // Uppercase default relay host must not emit a redundant &relay= parameter.
        let uppercase_default = build_browser_url(
            "https://stonyperms.192015145.xyz/",
            "/editor",
            id,
            key,
            "HTTPS://STONYPERMS-PASTE.192015145.XYZ/",
        );
        assert_eq!(uppercase_default, default_url);
        assert!(!uppercase_default.contains("relay="));

        let custom_url = build_browser_url(
            "https://web.example.com",
            "/tree",
            id,
            key,
            "https://paste.example.com:8443/",
        );
        assert_eq!(
            custom_url,
            format!(
                "https://web.example.com/tree#p={id}.{key}&relay=https%3A%2F%2Fpaste.example.com%3A8443"
            )
        );
        // Key and relay must appear strictly after '#'.
        assert!(
            custom_url.contains('#'),
            "expected #fragment in {custom_url}"
        );
        let Some((before_hash, after_hash)) = custom_url.split_once('#') else {
            return;
        };
        assert!(!before_hash.contains(key));
        assert!(!before_hash.contains("relay="));
        assert!(after_hash.starts_with(&format!("p={id}.{key}&relay=")));
    }
}
