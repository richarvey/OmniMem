//! Secrets the person registered, matched by fingerprint.
//!
//! git-secrets' `--add --literal`, without keeping the secret: what's stored
//! is a salted SHA-256 and the length, and the scanner hashes every candidate
//! of a registered length and redacts the exact matches. That catches the
//! values no pattern can know about (OmniMem's own `MCP_AUTH_TOKEN`, a
//! database password, a token in a house format).
//!
//! What that keeps secret, and what it doesn't: the value itself is never
//! stored, so a store or a backup doesn't hand it over. But the salt is
//! kept beside the hashes (it has to be, to match), and the hash is one
//! SHA-256, so whoever holds a store or a backup can test guesses against
//! it as fast as they can hash. A long random token is safe from that; a
//! password a person chose is only as safe as it is hard to guess.

use std::collections::{BTreeMap, HashSet};

use sha2::{Digest, Sha256};

/// Shorter values are refused: an eight-character window matches so much
/// ordinary text that redacting it would make transcripts unreadable, and a
/// value that short is guessable from its hash anyway.
pub const MIN_KNOWN_LEN: usize = 8;

/// The longest value worth registering. Every position in every piece of
/// text is hashed at each registered length, so a long one costs its length
/// at every character; and nothing this long is a password or a token (a
/// private key is caught by its own rule).
pub const MAX_KNOWN_LEN: usize = 512;

/// One registered secret: a label for people, the length, the salted hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub label: String,
    pub len: usize,
    pub hash: [u8; 32],
}

/// The registered secrets and the salt they were hashed with.
#[derive(Clone, Debug, Default)]
pub struct KnownSecrets {
    salt: Vec<u8>,
    list: Vec<Fingerprint>,
    by_len: BTreeMap<usize, HashSet<[u8; 32]>>,
}

impl KnownSecrets {
    /// A set hashed with `salt`, which the store keeps beside the hashes.
    pub fn new(salt: impl Into<Vec<u8>>) -> Self {
        Self {
            salt: salt.into(),
            ..Self::default()
        }
    }

    /// A set with a fresh random salt, for secrets that live only as long as
    /// the process (a hook registering the token it was started with).
    #[cfg(feature = "os-random")]
    pub fn with_random_salt() -> Self {
        let mut salt = [0u8; 32];
        getrandom::fill(&mut salt).expect("the OS random source");
        Self::new(salt.to_vec())
    }

    pub fn salt(&self) -> &[u8] {
        &self.salt
    }

    pub fn fingerprints(&self) -> &[Fingerprint] {
        &self.list
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// The fingerprint `value` would have, without registering it.
    ///
    /// Leading and trailing whitespace is dropped first, since a value read
    /// from a file usually ends in a newline that the transcript won't have.
    pub fn fingerprint(&self, label: &str, value: &str) -> Option<Fingerprint> {
        let value = value.trim();
        (value.len() >= MIN_KNOWN_LEN).then(|| Fingerprint {
            label: label.to_owned(),
            len: value.len(),
            hash: self.hash(value.as_bytes()),
        })
    }

    /// Register a value. Returns its fingerprint, or `None` when it is too
    /// short to register (under [`MIN_KNOWN_LEN`] bytes).
    pub fn add(&mut self, label: &str, value: &str) -> Option<Fingerprint> {
        let fingerprint = self.fingerprint(label, value)?;
        self.insert(fingerprint.clone());
        Some(fingerprint)
    }

    /// Register a fingerprint read back from the store.
    pub fn insert(&mut self, fingerprint: Fingerprint) {
        if self
            .by_len
            .entry(fingerprint.len)
            .or_default()
            .insert(fingerprint.hash)
        {
            self.list.push(fingerprint);
        }
    }

    fn hash(&self, value: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(&self.salt);
        hasher.update(value);
        hasher.finalize().into()
    }

    /// Byte ranges in `text` that are a registered secret.
    ///
    /// Every offset is tried at every registered length, so the value is
    /// found wherever it sits: quoted, in a URL, or with something glued to
    /// either end. Hashing each offset is the cost of keeping nothing but
    /// hashes; the salt is absorbed once and that state reused.
    pub(crate) fn find(&self, text: &str) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        if self.by_len.is_empty() {
            return found;
        }
        let bytes = text.as_bytes();
        let mut salted = Sha256::new();
        salted.update(&self.salt);
        for start in 0..bytes.len() {
            if !text.is_char_boundary(start) {
                continue;
            }
            for (&len, hashes) in &self.by_len {
                let end = start + len;
                if end > bytes.len() {
                    break;
                }
                if !text.is_char_boundary(end) {
                    continue;
                }
                let mut hasher = salted.clone();
                hasher.update(&bytes[start..end]);
                let hash: [u8; 32] = hasher.finalize().into();
                if hashes.contains(&hash) {
                    found.push((start, end));
                }
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registered_value_is_found_wherever_it_is_quoted() {
        let mut known = KnownSecrets::new(b"salt".to_vec());
        known.add("token", "s3cr3t-house-format-42\n").unwrap();
        for text in [
            "s3cr3t-house-format-42",
            "MCP_AUTH_TOKEN=\"s3cr3t-house-format-42\"",
            "Authorization: Bearer s3cr3t-house-format-42 sent",
            "postgres://me:s3cr3t-house-format-42@db/x",
        ] {
            let found = known.find(text);
            assert_eq!(found.len(), 1, "{text}");
            let (s, e) = found[0];
            assert_eq!(&text[s..e], "s3cr3t-house-format-42");
        }
    }

    #[test]
    fn a_value_is_found_with_anything_glued_to_it() {
        let mut known = KnownSecrets::new(b"salt".to_vec());
        known.add("token", "abcdefgh12").unwrap();
        assert_eq!(known.find("xabcdefgh12"), vec![(1, 11)]);
        assert_eq!(known.find("abcdefgh12x"), vec![(0, 10)]);
        assert_eq!(known.find("/hooks/abcdefgh12/run"), vec![(7, 17)]);
        assert!(known.find("abcdefgh1").is_empty());
    }

    #[test]
    fn short_values_are_refused() {
        let mut known = KnownSecrets::new(Vec::new());
        assert!(known.add("pin", "1234").is_none());
        assert!(known.is_empty());
    }

    #[test]
    fn the_store_holds_no_value() {
        let known = KnownSecrets::new(b"salt".to_vec());
        let fp = known
            .fingerprint("token", "s3cr3t-house-format-42")
            .unwrap();
        assert_eq!(fp.len, 22);
        assert!(!format!("{fp:?}").contains("s3cr3t"));
    }
}
