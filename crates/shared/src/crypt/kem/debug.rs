// BSD 3-Clause License
// Copyright (c) 2026, Virtual Cable S.L.
// All rights reserved.
// Authors: Adolfo Gómez, dkmaster at dkmon dot com

//! Deterministic ML-KEM-1024 debug keypair for tests (test-utils only).
//!
//! Generated once from libcrux's `generate_key_pair([7u8; 64])`; the same
//! keypair is mirrored in the client test fixtures. Never compiled into
//! release binaries (module gated behind `test-utils` / `cfg(test)`).

use super::*;

use base64::{Engine as _, engine::general_purpose};

pub const PRIVATE_KEY_1024_TESTING: &str = "\
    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";

pub const PUBLIC_KEY_1024_TESTING: &str = "\
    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\
    wPdmUrvJwSWDjGL+aouoeOndeuCbqDwfvzQ1NH4=";

pub fn get_debug_kem_keypair_1024() -> ([u8; PRIVATE_KEY_SIZE], [u8; PUBLIC_KEY_SIZE]) {
    let kem_private_key = general_purpose::STANDARD
        .decode(PRIVATE_KEY_1024_TESTING)
        .expect("Failed to decode base64 KEM private key")
        .try_into()
        .expect("Invalid KEM private key size");

    let kem_public_key = general_purpose::STANDARD
        .decode(PUBLIC_KEY_1024_TESTING)
        .expect("Failed to decode base64 KEM public key")
        .try_into()
        .expect("Invalid KEM public key size");

    (kem_private_key, kem_public_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The embedded fixture must be the exact keypair libcrux derives from
    /// the fixed seed: catches accidental regeneration with another seed.
    #[test]
    fn debug_keypair_matches_fixed_seed() {
        let kp = generate_key_pair([7u8; KEY_GENERATION_SEED_SIZE]);
        let (private_key, public_key) = get_debug_kem_keypair_1024();
        assert_eq!(private_key.as_slice(), kp.private_key().as_slice());
        assert_eq!(public_key.as_slice(), kp.public_key().as_slice());
    }
}
