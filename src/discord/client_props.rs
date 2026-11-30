//! Client fingerprint sent to discord.
//!
//! The gateway IDENTIFY payload and the `X-Super-Properties` REST header must
//! describe the *same* client, or discord's anti-abuse flags the session as a
//! modified client. Both are built from these constants so they cannot drift.

use serde_json::{Value, json};

/// Chrome major version. The user agent and `browser_version` are both derived
/// from it; a mismatch between the two is what flags a session.
pub const CHROME_MAJOR: u32 = 131;
pub const OS: &str = "Linux";
pub const BROWSER: &str = "Chrome";
pub const CLIENT_BUILD_NUMBER: u64 = 350_000;
pub const LOCALE: &str = "en-US";
const REFERER: &str = "https://discord.com/channels/@me";

pub fn browser_version() -> String {
    format!("{CHROME_MAJOR}.0.0.0")
}

pub fn user_agent() -> String {
    format!(
        "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{} Safari/537.36",
        browser_version()
    )
}

pub fn properties() -> Value {
    json!({
        "os": OS,
        "browser": BROWSER,
        "device": "",
        "system_locale": LOCALE,
        "browser_user_agent": user_agent(),
        "browser_version": browser_version(),
        "os_version": "",
        "referrer": REFERER,
        "referring_domain": "discord.com",
        "referrer_current": "",
        "referring_domain_current": "",
        "release_channel": "stable",
        "client_build_number": CLIENT_BUILD_NUMBER,
        "client_event_source": null,
    })
}

/// Base64 of the compact json form, as expected in `X-Super-Properties`.
pub fn encoded() -> String {
    base64_encode(properties().to_string().as_bytes())
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(triple >> 18) as usize & 63] as char);
        out.push(TABLE[(triple >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(triple >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[triple as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_reference_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn fingerprint_is_self_consistent() {
        let version = browser_version();
        assert!(user_agent().contains(&format!("Chrome/{version}")));
        assert!(!version.is_empty());
        let props = properties();
        assert_eq!(props["browser_version"], Value::String(version));
        assert_eq!(
            props["browser_user_agent"],
            Value::String(user_agent())
        );
    }

    #[test]
    fn encoded_properties_round_trip() {
        let raw = properties().to_string();
        let decoded = String::from_utf8(decode_for_test(&encoded())).expect("valid utf8");
        assert_eq!(decoded, raw);
    }

    fn decode_for_test(input: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buffer: u32 = 0;
        let mut bits = 0;
        for byte in input.bytes() {
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                b'=' => break,
                _ => continue,
            } as u32;
            buffer = (buffer << 6) | value;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((buffer >> bits) as u8);
            }
        }
        out
    }
}
