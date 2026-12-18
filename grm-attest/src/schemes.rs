//! Signature backends. The record structure does not depend on any of them.
//!
//! - [`Ed25519Signer`] and [`Ed25519Verifier`]: small and fast, but not
//!   post-quantum.
//! - [`MlDsaSigner`] and [`MlDsaVerifier`]: ML-DSA-65 (FIPS 204), post-quantum.
//!   The `ml-dsa` crate has not been independently audited.
//! - [`HybridSigner`] and [`HybridVerifier`]: sign with two schemes and require
//!   both to verify, so a record stays sound while either scheme is unbroken.
//!   Ed25519 with ML-DSA-65 is the recommended pairing for long-lived records.

use crate::{KeyId, Scheme, Signer, Verifier, hybrid_key_id, key_id};
use ml_dsa::{Keypair as _, MlDsa65, SignatureEncoding as _};

// ---------- Ed25519 ----------

/// An Ed25519 signing key.
pub struct Ed25519Signer(pub ed25519_dalek::SigningKey);

/// An Ed25519 public key.
pub struct Ed25519Verifier(pub ed25519_dalek::VerifyingKey);

impl Signer for Ed25519Signer {
    fn key_id(&self) -> KeyId {
        key_id(Scheme::Ed25519, self.0.verifying_key().as_bytes())
    }

    fn sign(&self, msg: &[u8]) -> Vec<u8> {
        use ed25519_dalek::Signer as _;
        self.0.sign(msg).to_bytes().to_vec()
    }
}

impl Verifier for Ed25519Verifier {
    fn key_id(&self) -> KeyId {
        key_id(Scheme::Ed25519, self.0.as_bytes())
    }

    fn verify(&self, msg: &[u8], sig: &[u8]) -> bool {
        let Ok(bytes): Result<[u8; 64], _> = sig.try_into() else {
            return false;
        };
        let signature = ed25519_dalek::Signature::from_bytes(&bytes);
        // verify_strict rejects non-canonical encodings and small-order keys,
        // so independent verifiers cannot disagree about whether a signature
        // is valid.
        self.0.verify_strict(msg, &signature).is_ok()
    }
}

// ---------- ML-DSA-65 ----------

/// An ML-DSA-65 signing key. Signs with the deterministic variant of FIPS 204
/// and an empty context string.
pub struct MlDsaSigner(pub ml_dsa::SigningKey<MlDsa65>);

/// An ML-DSA-65 public key.
pub struct MlDsaVerifier(pub ml_dsa::VerifyingKey<MlDsa65>);

impl MlDsaSigner {
    /// Derives the key pair from a 32-byte seed (FIPS 204 `KeyGen_internal`).
    pub fn from_seed(seed: [u8; 32]) -> Self {
        MlDsaSigner(ml_dsa::SigningKey::from_seed(&seed.into()))
    }

    pub fn verifier(&self) -> MlDsaVerifier {
        MlDsaVerifier(self.0.verifying_key())
    }
}

impl Signer for MlDsaSigner {
    fn key_id(&self) -> KeyId {
        self.verifier().key_id()
    }

    fn sign(&self, msg: &[u8]) -> Vec<u8> {
        use ml_dsa::Signer as _;
        self.0.sign(msg).to_bytes().to_vec()
    }
}

impl Verifier for MlDsaVerifier {
    fn key_id(&self) -> KeyId {
        key_id(Scheme::MlDsa65, self.0.encode().as_slice())
    }

    fn verify(&self, msg: &[u8], sig: &[u8]) -> bool {
        use ml_dsa::Verifier as _;
        let Ok(parsed) = ml_dsa::Signature::<MlDsa65>::try_from(sig) else {
            return false;
        };
        self.0.verify(msg, &parsed).is_ok()
    }
}

// ---------- Hybrid ----------

/// Signs with two schemes. The signature is the first signature's length as a
/// big-endian `u32`, then the first signature, then the second.
pub struct HybridSigner<A, B>(pub A, pub B);

/// Requires both component signatures to verify.
pub struct HybridVerifier<A, B>(pub A, pub B);

impl<A: Signer, B: Signer> Signer for HybridSigner<A, B> {
    fn key_id(&self) -> KeyId {
        hybrid_key_id(&self.0.key_id(), &self.1.key_id())
    }

    fn sign(&self, msg: &[u8]) -> Vec<u8> {
        let a = self.0.sign(msg);
        let b = self.1.sign(msg);
        let len = u32::try_from(a.len()).expect("signature longer than 4 GiB");
        let mut out = len.to_be_bytes().to_vec();
        out.extend_from_slice(&a);
        out.extend_from_slice(&b);
        out
    }
}

impl<A: Verifier, B: Verifier> Verifier for HybridVerifier<A, B> {
    fn key_id(&self) -> KeyId {
        hybrid_key_id(&self.0.key_id(), &self.1.key_id())
    }

    fn verify(&self, msg: &[u8], sig: &[u8]) -> bool {
        let Some((len, rest)) = sig.split_first_chunk::<4>() else {
            return false;
        };
        let n = u32::from_be_bytes(*len) as usize;
        if rest.len() < n {
            return false;
        }
        let (a, b) = rest.split_at(n);
        // Both must accept. Evaluate both so that neither failure is treated
        // as less fatal than the other.
        let ok_a = self.0.verify(msg, a);
        let ok_b = self.1.verify(msg, b);
        ok_a && ok_b
    }
}
