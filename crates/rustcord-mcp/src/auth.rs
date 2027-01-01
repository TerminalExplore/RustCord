//! Bearer-token generation and constant-time checks for the loopback endpoint.

use rand::RngCore;

/// Shortest token accepted. Generated tokens are 64 hex characters (256 bits).
pub const MIN_TOKEN_LEN: usize = 32;

/// Hex string of `bytes` random bytes from the operating system generator.
pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    let mut out = String::with_capacity(bytes * 2);
    for b in buf {
        use std::fmt::Write;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// A fresh 256-bit bearer token.
pub fn generate_token() -> String {
    random_hex(32)
}

/// Tokens must be printable ASCII without spaces and long enough to resist
/// guessing. The server refuses to start with a shorter environment override.
pub fn valid_token(token: &str) -> bool {
    token.len() >= MIN_TOKEN_LEN && token.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

/// Compare two byte strings without leaking where they first differ.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Extract the token from an `Authorization: Bearer <token>` header value.
pub fn bearer_token(header: &str) -> Option<&str> {
    let (scheme, rest) = header.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = rest.trim();
    (!token.is_empty() && !token.bytes().any(|b| b.is_ascii_whitespace())).then_some(token)
}

/// Does the request carry the expected bearer token?
pub fn authorized(header: Option<&str>, expected: &str) -> bool {
    header
        .and_then(bearer_token)
        .is_some_and(|token| constant_time_eq(token.as_bytes(), expected.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_tokens_are_long_hex_and_differ() {
        let a = generate_token();
        let b = generate_token();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert!(valid_token(&a));
    }

    #[test]
    fn short_or_padded_tokens_are_rejected() {
        assert!(!valid_token("short"));
        assert!(!valid_token(&"a".repeat(MIN_TOKEN_LEN - 1)));
        assert!(valid_token(&"a".repeat(MIN_TOKEN_LEN)));
        assert!(!valid_token(&format!("{} ", "a".repeat(MIN_TOKEN_LEN))));
        assert!(!valid_token(&format!("{}\n", "a".repeat(MIN_TOKEN_LEN))));
    }

    #[test]
    fn constant_time_eq_matches_normal_equality() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }

    #[test]
    fn parses_bearer_header_case_insensitively() {
        assert_eq!(bearer_token("Bearer abc"), Some("abc"));
        assert_eq!(bearer_token("bearer   abc  "), Some("abc"));
        assert_eq!(bearer_token("Basic abc"), None);
        assert_eq!(bearer_token("Bearer "), None);
        assert_eq!(bearer_token("Bearer a b"), None);
        assert_eq!(bearer_token("abc"), None);
    }

    #[test]
    fn authorization_checks_exact_token() {
        let token = "x".repeat(64);
        assert!(authorized(Some(&format!("Bearer {token}")), &token));
        assert!(!authorized(Some("Bearer wrong"), &token));
        assert!(!authorized(None, &token));
        assert!(!authorized(Some(&format!("Bearer {token}x")), &token));
    }
}
