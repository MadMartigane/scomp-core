//! PKCE (RFC 7636): S256 only, `plain` is refused.

/// Validates a code verifier: 43-128 unreserved characters (RFC 7636 §4.1).
pub fn valid_verifier(verifier: &str) -> bool {
    scomp_storage::valid_code_verifier(verifier)
}

/// Computes the S256 code challenge: base64url-no-pad(SHA-256(verifier)).
pub fn s256_challenge(verifier: &str) -> String {
    scomp_storage::s256_challenge(verifier)
}

/// Verifies a PKCE S256 pair against a stored challenge. Any method other
/// than `S256` (notably `plain`) is refused.
pub fn verify_s256(verifier: &str, challenge: &str, method: &str) -> bool {
    scomp_storage::verify_pkce_s256(method, challenge, verifier)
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

    #[test]
    fn storage_delegates_share_the_rfc7636_contract() {
        let invalid_verifier = format!("{}!", "a".repeat(42));
        let tampered_challenge = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cN";

        assert_eq!(
            valid_verifier(VERIFIER),
            scomp_storage::valid_code_verifier(VERIFIER)
        );
        assert_eq!(
            valid_verifier(invalid_verifier.as_str()),
            scomp_storage::valid_code_verifier(invalid_verifier.as_str())
        );
        assert_eq!(
            s256_challenge(VERIFIER),
            scomp_storage::s256_challenge(VERIFIER)
        );

        for (verifier, challenge, method) in [
            (VERIFIER, CHALLENGE, "S256"),
            (VERIFIER, VERIFIER, "plain"),
            (invalid_verifier.as_str(), CHALLENGE, "S256"),
            (VERIFIER, tampered_challenge, "S256"),
        ] {
            assert_eq!(
                verify_s256(verifier, challenge, method),
                scomp_storage::verify_pkce_s256(method, challenge, verifier)
            );
        }

        assert!(verify_s256(VERIFIER, CHALLENGE, "S256"));
        assert!(!verify_s256(VERIFIER, VERIFIER, "plain"));
        assert!(!verify_s256(invalid_verifier.as_str(), CHALLENGE, "S256"));
        assert!(!verify_s256(VERIFIER, tampered_challenge, "S256"));
    }
}
