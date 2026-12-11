//! The agent endpoint's shared secret.

/// A fresh token: 64 lowercase hex characters (two random v4 UUIDs, dashes
/// removed: 244 random bits).
pub fn new_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

/// Compare a presented token with the expected one in time that does not depend
/// on where they first differ. An empty expected token never matches, so an
/// endpoint whose token was never set refuses everyone.
pub fn token_eq(expected: &str, presented: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    let (a, b) = (expected.as_bytes(), presented.as_bytes());
    let mut diff = u8::from(a.len() != b.len());
    for (i, x) in a.iter().enumerate() {
        diff |= x ^ b.get(i).copied().unwrap_or(0);
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_token_is_64_hex_and_differs() {
        let a = new_token();
        let b = new_token();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()), "{a}");
        assert_ne!(a, b);
    }

    #[test]
    fn token_eq_rejects_empty_and_mismatch() {
        assert!(token_eq("abc", "abc"));
        assert!(!token_eq("abc", "abd"));
        assert!(!token_eq("abc", "ab"));
        assert!(!token_eq("", ""), "an unset token must never match");
        assert!(!token_eq("", "x"));
    }
}
