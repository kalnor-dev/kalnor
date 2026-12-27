//! Canonical cryptographic and encoding primitives (SHA-256 hex, constant-time
//! equality, and OS CSPRNG hex generation).

use std::fmt::Write as _;

use sha2::{Digest, Sha256};

/// Encodes raw bytes as lowercase hexadecimal text.
#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Computes the lowercase hexadecimal SHA-256 digest of `bytes`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    encode_hex(&Sha256::digest(bytes))
}

/// Compares two byte slices in constant time with respect to their contents.
///
/// Iterates up to the maximum length of both slices without short-circuiting so
/// mismatched bytes do not cause early return.
#[must_use]
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let same_len = left.len() == right.len();
    let mut diff = 0_u8;
    let max_len = left.len().max(right.len());
    for idx in 0..max_len {
        let l = left.get(idx).copied().unwrap_or(0);
        let r = right.get(idx).copied().unwrap_or(0);
        diff |= l ^ r;
    }
    same_len && diff == 0
}

/// Generates `num_bytes` cryptographically secure random bytes using the OS
/// CSPRNG (`getrandom`) and returns them as lowercase hexadecimal text.
///
/// # Errors
///
/// Returns an `std::io::Error` if the operating system fails to provide random bytes.
pub fn random_hex(num_bytes: usize) -> std::io::Result<String> {
    let mut buf = vec![0_u8; num_bytes];
    getrandom::fill(&mut buf).map_err(std::io::Error::other)?;
    Ok(encode_hex(&buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hex_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn constant_time_eq_matrix() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"kalnor", b"kalnor"));
        assert!(!constant_time_eq(b"kalnor", b"kalnos"));
        assert!(!constant_time_eq(b"kalnor", b"kalno"));
        assert!(!constant_time_eq(b"kalno", b"kalnor"));
        assert!(!constant_time_eq(b"", b"x"));
    }

    #[test]
    fn random_hex_length_and_uniqueness() {
        assert_eq!(random_hex(0).unwrap(), "");
        let a = random_hex(16).unwrap();
        let b = random_hex(16).unwrap();
        assert_eq!(a.len(), 32);
        assert_eq!(b.len(), 32);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        );
        assert_ne!(a, b);
    }
}
