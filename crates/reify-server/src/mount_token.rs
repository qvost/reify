//! Stable per-server routing identities with no retained per-key registry.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reify_core::cache::CacheKey;

const PREFIX: &str = "r1.";
const PAYLOAD_BYTES: usize = 64;
const ENCODED_BYTES: usize = 86;
const TOKEN_BYTES: usize = PREFIX.len() + ENCODED_BYTES;

/// Contains no target, generation, credential, or issued-token collection.
pub(crate) struct MountTokens {
    secret: [u8; 32],
}
impl MountTokens {
    pub(crate) fn new() -> Self {
        // Use the same OS-backed UUID v4 source as the former registry. Domain
        // separation also binds this secret to the exact token version.
        let mut secret = blake3::Hasher::new_derive_key("reify:mount-token:v1");
        secret.update(uuid::Uuid::new_v4().as_bytes());
        secret.update(uuid::Uuid::new_v4().as_bytes());
        Self {
            secret: *secret.finalize().as_bytes(),
        }
    }

    pub(crate) fn issue(&self, key: CacheKey) -> String {
        let mut payload = [0; PAYLOAD_BYTES];
        payload[..32].copy_from_slice(key.as_bytes());
        payload[32..].copy_from_slice(blake3::keyed_hash(&self.secret, key.as_bytes()).as_bytes());
        let mut token = String::with_capacity(TOKEN_BYTES);
        token.push_str(PREFIX);
        URL_SAFE_NO_PAD.encode_string(payload, &mut token);
        token
    }

    pub(crate) fn resolve(&self, token: &str) -> Option<CacheKey> {
        // Bound untrusted work before decoding. The engine rejects padding,
        // alternate alphabets, and nonzero unused trailing bits.
        if token.len() != TOKEN_BYTES {
            return None;
        }
        let encoded = token.strip_prefix(PREFIX)?;
        let mut payload = [0; PAYLOAD_BYTES];
        if URL_SAFE_NO_PAD.decode_slice(encoded, &mut payload).ok()? != PAYLOAD_BYTES {
            return None;
        }
        let mut digest = [0; 32];
        digest.copy_from_slice(&payload[..32]);
        let expected = blake3::keyed_hash(&self.secret, &digest);
        // Hash's slice comparison is constant-time for a 32-byte target. Do not
        // compare as_bytes(): ordinary slice equality can exit on a mismatch.
        (expected == payload[32..]).then(|| CacheKey::from_bytes(digest))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reify_core::domain::Target;

    fn key() -> CacheKey {
        CacheKey::from_target(&Target::new("https://example.test", Some("search".into())).unwrap())
    }

    #[test]
    fn deterministic_tokens_round_trip_the_exact_compilation_digest() {
        let tokens = MountTokens { secret: [7; 32] };
        let token = tokens.issue(key());
        assert_eq!(token.len(), TOKEN_BYTES);
        assert_eq!(tokens.resolve(&token), Some(key()));
        assert_eq!(tokens.issue(key()), token);
        assert_eq!(MountTokens { secret: [7; 32] }.issue(key()), token);
        let different = CacheKey::from_document(
            &Target::new("https://example.test/docs", Some("search".into())).unwrap(),
        );
        assert_ne!(tokens.issue(different), token);
        assert_eq!(tokens.resolve(&tokens.issue(different)), Some(different));
    }

    #[test]
    fn independent_servers_have_independent_routing_namespaces() {
        let a = MountTokens::new();
        let b = MountTokens::new();
        let token = a.issue(key());
        assert_ne!(token, b.issue(key()));
        assert_eq!(a.resolve(&token), Some(key()));
        assert_eq!(b.resolve(&token), None);
    }

    #[test]
    fn every_key_and_tag_byte_is_authenticated() {
        let tokens = MountTokens { secret: [7; 32] };
        let token = tokens.issue(key());
        let original = URL_SAFE_NO_PAD.decode(&token[PREFIX.len()..]).unwrap();
        for index in 0..PAYLOAD_BYTES {
            let mut forged = original.clone();
            forged[index] ^= 1;
            let forged = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(forged));
            assert_eq!(tokens.resolve(&forged), None, "byte {index}");
        }
    }

    #[test]
    fn malformed_versions_widths_and_encodings_are_rejected() {
        let tokens = MountTokens { secret: [7; 32] };
        let good = tokens.issue(key());
        for bad in [
            String::new(),
            uuid::Uuid::new_v4().to_string(),
            "x".repeat(1024 * 1024),
            good[..good.len() - 1].into(),
            format!("{good}="),
            good.replacen(PREFIX, "r2.", 1),
            good.replacen(PREFIX, "R1.", 1),
            format!("{PREFIX}{}", "+".repeat(ENCODED_BYTES)),
            format!("{PREFIX}{}", "/".repeat(ENCODED_BYTES)),
            format!("{PREFIX}{}", "=".repeat(ENCODED_BYTES)),
            format!("{PREFIX}{}", "é".repeat(ENCODED_BYTES / 2)),
        ] {
            assert_eq!(tokens.resolve(&bad), None);
        }
        assert_eq!(tokens.resolve(&good), Some(key()));
    }

    #[test]
    fn equivalent_noncanonical_base64_is_rejected() {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let tokens = MountTokens { secret: [7; 32] };
        let mut token = tokens.issue(key());
        let last = token.pop().unwrap();
        let index = ALPHABET
            .iter()
            .position(|byte| *byte == last as u8)
            .unwrap();
        // 64 payload bytes leave four zero unused bits in the last sextet.
        assert_eq!(index % 16, 0);
        token.push(ALPHABET[index + 1] as char);
        assert_eq!(tokens.resolve(&token), None);
    }

    #[test]
    fn identity_state_stays_constant_through_distinct_key_churn() {
        let tokens = MountTokens { secret: [7; 32] };
        assert_eq!(std::mem::size_of_val(&tokens), 32);
        let first = tokens.issue(key());
        for index in 0..10_000u64 {
            let mut bytes = [0; 32];
            bytes[..8].copy_from_slice(&index.to_le_bytes());
            let key = CacheKey::from_bytes(bytes);
            assert_eq!(key.as_bytes(), &bytes);
            assert_eq!(tokens.resolve(&tokens.issue(key)), Some(key));
        }
        assert_eq!(tokens.issue(key()), first);
    }
}
