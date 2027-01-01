//! PKCE (RFC 7636): S256 only, `plain` is refused.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

/// RFC 7636 unreserved characters (ALPHA / DIGIT / "-" / "." / "_" / "~").
fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

/// Validates a code verifier: 43-128 unreserved characters (RFC 7636 §4.1).
pub fn valid_verifier(verifier: &str) -> bool {
    (43..=128).contains(&verifier.len()) && verifier.bytes().all(is_unreserved)
}

/// Computes the S256 code challenge: base64url-no-pad(SHA-256(verifier)).
pub fn s256_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Constant-time equality for equal-length strings.
fn constant_time_eq(left: &str, right: &str) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.bytes().zip(right.bytes()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Verifies a PKCE S256 pair against a stored challenge. Any method other
/// than `S256` (notably `plain`) is refused.
pub fn verify_s256(verifier: &str, challenge: &str, method: &str) -> bool {
    method == "S256"
        && valid_verifier(verifier)
        && constant_time_eq(&s256_challenge(verifier), challenge)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7636 Appendix B test vector.
    const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

    #[test]
    fn s256_accepts_rfc7636_vector() {
        assert_eq!(s256_challenge(VERIFIER), CHALLENGE);
        assert!(verify_s256(VERIFIER, CHALLENGE, "S256"));
    }

    #[test]
    fn plain_is_refused() {
        assert!(!verify_s256(VERIFIER, VERIFIER, "plain"));
    }

    #[test]
    fn tampered_verifier_is_refused() {
        // Same length, unreserved chars, but a different challenge.
        assert!(!verify_s256(
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXl",
            CHALLENGE,
            "S256"
        ));
        // Invalid character makes the verifier syntactically invalid.
        assert!(!verify_s256(
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk!",
            CHALLENGE,
            "S256"
        ));
    }

    #[test]
    fn verifier_syntax_is_enforced() {
        assert!(valid_verifier(VERIFIER));
        assert!(valid_verifier(&"a".repeat(128)));
        assert!(!valid_verifier(&"a".repeat(42)));
        assert!(!valid_verifier(&"a".repeat(129)));
        assert!(!valid_verifier(&format!("{}!", "a".repeat(42))));
    }
}
