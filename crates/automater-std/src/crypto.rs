//! Centralized cryptography primitives backed by `ring` (AES-256-GCM, HKDF,
//! HMAC-SHA256, Ed25519, ECDSA P-256, ephemeral X25519), a clean-room
//! constant-time RFC 7748 X25519 implementation (static X25519 for WireGuard
//! key-export compatibility), and audited OS/system FIPS 3DES-ECB (`BCrypt` /
//! `CommonCrypto` / OpenSSL `libcrypto`) for legacy VNCAuth wire compatibility.
//! Phones have no OS backend and use `des`.

use std::fmt;

use ring::{aead, agreement, digest, hkdf, hmac, rand as ring_rand, signature};

use crate::zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[cfg(any(test, target_os = "android", target_os = "ios"))]
mod des;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CryptoError(&'static str);

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for CryptoError {}

/// AES-256-GCM AEAD (96-bit nonce, 128-bit tag) backed by `ring::aead::AES_256_GCM`.
pub struct Aes256Gcm {
    key: aead::LessSafeKey,
}

impl Aes256Gcm {
    pub fn new(key_bytes: &[u8; 32]) -> Result<Self, CryptoError> {
        let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, key_bytes)
            .map_err(|_| CryptoError("invalid AES-256-GCM key"))?;
        Ok(Self {
            key: aead::LessSafeKey::new(unbound),
        })
    }

    pub fn encrypt(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let mut buf = plaintext.to_vec();
        self.key
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(*nonce),
                aead::Aad::from(aad),
                &mut buf,
            )
            .map_err(|_| CryptoError("AES-256-GCM encryption failed"))?;
        Ok(buf)
    }

    pub fn decrypt(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        ciphertext_and_tag: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let mut buf = ciphertext_and_tag.to_vec();
        let plain = self
            .key
            .open_in_place(
                aead::Nonce::assume_unique_for_key(*nonce),
                aead::Aad::from(aad),
                &mut buf,
            )
            .map_err(|_| CryptoError("AES-256-GCM authentication failed"))?;
        let len = plain.len();
        buf.truncate(len);
        Ok(buf)
    }

    pub fn encrypt_in_place_detached(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        buffer: &mut [u8],
    ) -> Result<[u8; 16], CryptoError> {
        let tag = self
            .key
            .seal_in_place_separate_tag(
                aead::Nonce::assume_unique_for_key(*nonce),
                aead::Aad::from(aad),
                buffer,
            )
            .map_err(|_| CryptoError("AES-256-GCM detached encryption failed"))?;
        let mut out = [0u8; 16];
        out.copy_from_slice(tag.as_ref());
        Ok(out)
    }

    pub fn decrypt_in_place_detached(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        buffer: &mut [u8],
        tag: &[u8; 16],
    ) -> Result<(), CryptoError> {
        let mut combined = Vec::with_capacity(buffer.len() + 16);
        combined.extend_from_slice(buffer);
        combined.extend_from_slice(tag);
        let plain = self
            .key
            .open_in_place(
                aead::Nonce::assume_unique_for_key(*nonce),
                aead::Aad::from(aad),
                &mut combined,
            )
            .map_err(|_| CryptoError("AES-256-GCM detached verification failed"))?;
        buffer.copy_from_slice(plain);
        Ok(())
    }
}

/// Hash a large file without buffering its contents in the caller's process.
pub fn sha256_reader(mut input: impl std::io::Read) -> std::io::Result<[u8; 32]> {
    let mut context = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => context.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(context.finish().as_ref());
    Ok(out)
}

/// HMAC-SHA256 backed by `ring::hmac`.
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&k, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

pub fn verify_hmac_sha256(key: &[u8], data: &[u8], tag: &[u8]) -> bool {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::verify(&k, data, tag).is_ok()
}

/// Compatibility HMAC-SHA256 surface backed by `ring::hmac`.
pub mod hmac_compat {
    use super::{ring_rand, CryptoError};
    use ring::hmac as ring_hmac;
    use ring::rand::SecureRandom;

    #[derive(Clone, Copy, Debug)]
    pub struct Algorithm;

    pub const HMAC_SHA256: Algorithm = Algorithm;

    pub struct Key(ring_hmac::Key);

    impl Key {
        pub fn new(_alg: Algorithm, key_value: &[u8]) -> Self {
            Self(ring_hmac::Key::new(ring_hmac::HMAC_SHA256, key_value))
        }

        pub fn generate(_alg: Algorithm) -> Result<Self, CryptoError> {
            let rng = ring_rand::SystemRandom::new();
            let mut key_bytes = [0u8; 32];
            rng.fill(&mut key_bytes)
                .map_err(|_| CryptoError("HMAC keygen failed"))?;
            Ok(Self(ring_hmac::Key::new(ring_hmac::HMAC_SHA256, &key_bytes)))
        }
    }

    pub fn sign(key: &Key, data: &[u8]) -> [u8; 32] {
        let tag = ring_hmac::sign(&key.0, data);
        let mut out = [0u8; 32];
        out.copy_from_slice(tag.as_ref());
        out
    }

    pub fn verify(key: &Key, data: &[u8], tag: &[u8]) -> Result<(), CryptoError> {
        ring_hmac::verify(&key.0, data, tag).map_err(|_| CryptoError("HMAC verification failed"))
    }
}

/// HKDF-SHA256 Extract + Expand backed by `ring::hkdf`.
pub fn hkdf_sha256(salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) -> Result<(), CryptoError> {
    struct SliceLen(usize);
    impl hkdf::KeyType for SliceLen {
        fn len(&self) -> usize {
            self.0
        }
    }
    let s = hkdf::Salt::new(hkdf::HKDF_SHA256, salt);
    let prk = s.extract(ikm);
    let infos = [info];
    let okm = prk
        .expand(&infos, SliceLen(out.len()))
        .map_err(|_| CryptoError("HKDF expand failed"))?;
    okm.fill(out)
        .map_err(|_| CryptoError("HKDF fill failed"))
}

/// Ed25519 signing and verification backed by `ring::signature`.
pub struct Ed25519KeyPair {
    inner: signature::Ed25519KeyPair,
}

impl Ed25519KeyPair {
    pub fn generate_pkcs8() -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let rng = ring_rand::SystemRandom::new();
        let doc = signature::Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| CryptoError("Ed25519 keygen failed"))?;
        Ok(Zeroizing::new(doc.as_ref().to_vec()))
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, CryptoError> {
        let inner = signature::Ed25519KeyPair::from_pkcs8(pkcs8)
            .map_err(|_| CryptoError("invalid Ed25519 PKCS#8"))?;
        Ok(Self { inner })
    }

    pub fn from_seed_unchecked(seed: &[u8; 32]) -> Result<Self, CryptoError> {
        let inner = signature::Ed25519KeyPair::from_seed_unchecked(seed)
            .map_err(|_| CryptoError("invalid Ed25519 seed"))?;
        Ok(Self { inner })
    }

    pub fn public_key_bytes(&self) -> &[u8] {
        use signature::KeyPair;
        self.inner.public_key().as_ref()
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        let sig = self.inner.sign(message);
        let mut out = [0u8; 64];
        out.copy_from_slice(sig.as_ref());
        out
    }
}

pub fn ed25519_verify(public_key: &[u8], message: &[u8], sig: &[u8]) -> bool {
    signature::UnparsedPublicKey::new(&signature::ED25519, public_key)
        .verify(message, sig)
        .is_ok()
}

pub fn ecdsa_p256_sha256_asn1_verify(public_key_uncompressed: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, public_key_uncompressed)
        .verify(msg, sig)
        .is_ok()
}

pub fn ecdsa_p256_sha256_fixed_verify(public_key_uncompressed: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, public_key_uncompressed)
        .verify(msg, sig)
        .is_ok()
}

/// ECDSA P-256 SHA-256 fixed-width (R||S 64-byte) signer backed by `ring::signature`.
pub struct EcdsaP256KeyPair {
    inner: signature::EcdsaKeyPair,
}

impl EcdsaP256KeyPair {
    pub fn generate_fixed_pkcs8() -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let rng = ring_rand::SystemRandom::new();
        let doc = signature::EcdsaKeyPair::generate_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &rng,
        )
        .map_err(|_| CryptoError("ECDSA P-256 keygen failed"))?;
        Ok(Zeroizing::new(doc.as_ref().to_vec()))
    }

    pub fn from_fixed_pkcs8(pkcs8: &[u8]) -> Result<Self, CryptoError> {
        let rng = ring_rand::SystemRandom::new();
        let inner = signature::EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            pkcs8,
            &rng,
        )
        .map_err(|_| CryptoError("invalid ECDSA P-256 PKCS#8"))?;
        Ok(Self { inner })
    }

    pub fn public_key_bytes(&self) -> &[u8] {
        use signature::KeyPair;
        self.inner.public_key().as_ref()
    }

    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let rng = ring_rand::SystemRandom::new();
        let sig = self
            .inner
            .sign(&rng, message)
            .map_err(|_| CryptoError("ECDSA P-256 sign failed"))?;
        Ok(sig.as_ref().to_vec())
    }
}

pub fn sha1_legacy(data: &[u8]) -> [u8; 20] {
    let d = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, data);
    let mut out = [0u8; 20];
    out.copy_from_slice(d.as_ref());
    out
}

/// Ephemeral X25519 key agreement backed directly by `ring::agreement::X25519`.
pub fn x25519_ephemeral_generate() -> Result<(agreement::EphemeralPrivateKey, [u8; 32]), CryptoError> {
    let rng = ring_rand::SystemRandom::new();
    let priv_key = agreement::EphemeralPrivateKey::generate(&agreement::X25519, &rng)
        .map_err(|_| CryptoError("X25519 ephemeral keygen failed"))?;
    let pub_key = priv_key
        .compute_public_key()
        .map_err(|_| CryptoError("X25519 compute_public_key failed"))?;
    let mut pub_bytes = [0u8; 32];
    pub_bytes.copy_from_slice(pub_key.as_ref());
    Ok((priv_key, pub_bytes))
}

pub fn x25519_ephemeral_agree(
    priv_key: agreement::EphemeralPrivateKey,
    peer_public: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let peer = agreement::UnparsedPublicKey::new(&agreement::X25519, peer_public);
    agreement::agree_ephemeral(priv_key, &peer, |shared| {
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(shared);
        out
    })
    .map_err(|_| CryptoError("X25519 agreement failed"))
}

/// Clean-room, constant-time RFC 7748 X25519 Montgomery ladder over
/// $\mathbb{F}_{2^{255}-19}$ using 5×51-bit limbs for static WireGuard
/// `PrivateKey` export and deterministic seed derivation
/// (`ring::agreement::EphemeralPrivateKey` does not expose private scalar bytes).
pub mod x25519 {
    use super::*;

    const MASK51: u64 = (1u64 << 51) - 1;
    const MASK51_128: u128 = (1u128 << 51) - 1;
    const A24: u128 = 121_665;
    /// Bias `4 * (2^255 - 19)` in 5×51-bit limbs to keep subtraction non-negative.
    const P4_0: u64 = 4 * ((1u64 << 51) - 19);
    const P4_I: u64 = 4 * ((1u64 << 51) - 1);
    const BASEPOINT: [u8; 32] = {
        let mut bp = [0u8; 32];
        bp[0] = 9;
        bp
    };

    #[derive(Clone, Copy)]
    struct Fe([u64; 5]);

    impl Fe {
        const ZERO: Self = Self([0, 0, 0, 0, 0]);
        const ONE: Self = Self([1, 0, 0, 0, 0]);

        #[inline]
        fn from_bytes(bytes: &[u8; 32]) -> Self {
            let load64 = |offset: usize| -> u64 {
                u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
            };
            // RFC 7748 §5: clear bit 255 (MSB of byte 31). Masking `>> 12` with MASK51
            // extracts bits [204..255), discarding bit 255 automatically.
            Self([
                load64(0) & MASK51,
                (load64(6) >> 3) & MASK51,
                (load64(12) >> 6) & MASK51,
                (load64(19) >> 1) & MASK51,
                (load64(24) >> 12) & MASK51,
            ])
        }

        #[inline]
        fn reduce_u128(mut t: [u128; 5]) -> Self {
            t[1] += t[0] >> 51;
            t[0] &= MASK51_128;
            t[2] += t[1] >> 51;
            t[1] &= MASK51_128;
            t[3] += t[2] >> 51;
            t[2] &= MASK51_128;
            t[4] += t[3] >> 51;
            t[3] &= MASK51_128;
            t[0] += (t[4] >> 51) * 19;
            t[4] &= MASK51_128;
            t[1] += t[0] >> 51;
            t[0] &= MASK51_128;
            Self([
                t[0] as u64,
                t[1] as u64,
                t[2] as u64,
                t[3] as u64,
                t[4] as u64,
            ])
        }

        #[inline]
        fn add(self, rhs: Self) -> Self {
            Self([
                self.0[0] + rhs.0[0],
                self.0[1] + rhs.0[1],
                self.0[2] + rhs.0[2],
                self.0[3] + rhs.0[3],
                self.0[4] + rhs.0[4],
            ])
        }

        #[inline]
        fn sub(self, rhs: Self) -> Self {
            let mut c = [
                (self.0[0] + P4_0) - rhs.0[0],
                (self.0[1] + P4_I) - rhs.0[1],
                (self.0[2] + P4_I) - rhs.0[2],
                (self.0[3] + P4_I) - rhs.0[3],
                (self.0[4] + P4_I) - rhs.0[4],
            ];
            c[1] += c[0] >> 51;
            c[0] &= MASK51;
            c[2] += c[1] >> 51;
            c[1] &= MASK51;
            c[3] += c[2] >> 51;
            c[2] &= MASK51;
            c[4] += c[3] >> 51;
            c[3] &= MASK51;
            c[0] += (c[4] >> 51) * 19;
            c[4] &= MASK51;
            c[1] += c[0] >> 51;
            c[0] &= MASK51;
            Self(c)
        }

        #[inline]
        fn mul(self, rhs: Self) -> Self {
            let a0 = u128::from(self.0[0]);
            let a1 = u128::from(self.0[1]);
            let a2 = u128::from(self.0[2]);
            let a3 = u128::from(self.0[3]);
            let a4 = u128::from(self.0[4]);

            let b0 = u128::from(rhs.0[0]);
            let b1 = u128::from(rhs.0[1]);
            let b2 = u128::from(rhs.0[2]);
            let b3 = u128::from(rhs.0[3]);
            let b4 = u128::from(rhs.0[4]);

            let t0 = a0 * b0 + 19 * (a1 * b4 + a2 * b3 + a3 * b2 + a4 * b1);
            let t1 = a0 * b1 + a1 * b0 + 19 * (a2 * b4 + a3 * b3 + a4 * b2);
            let t2 = a0 * b2 + a1 * b1 + a2 * b0 + 19 * (a3 * b4 + a4 * b3);
            let t3 = a0 * b3 + a1 * b2 + a2 * b1 + a3 * b0 + 19 * (a4 * b4);
            let t4 = a0 * b4 + a1 * b3 + a2 * b2 + a3 * b1 + a4 * b0;

            Self::reduce_u128([t0, t1, t2, t3, t4])
        }

        #[inline]
        fn square(self) -> Self {
            let a0 = u128::from(self.0[0]);
            let a1 = u128::from(self.0[1]);
            let a2 = u128::from(self.0[2]);
            let a3 = u128::from(self.0[3]);
            let a4 = u128::from(self.0[4]);

            let t0 = a0 * a0 + 38 * (a1 * a4 + a2 * a3);
            let t1 = 2 * a0 * a1 + 38 * a2 * a4 + 19 * a3 * a3;
            let t2 = 2 * a0 * a2 + a1 * a1 + 38 * a3 * a4;
            let t3 = 2 * a0 * a3 + 2 * a1 * a2 + 19 * a4 * a4;
            let t4 = 2 * a0 * a4 + 2 * a1 * a3 + a2 * a2;

            Self::reduce_u128([t0, t1, t2, t3, t4])
        }

        #[inline]
        fn mul_a24(self) -> Self {
            Self::reduce_u128([
                u128::from(self.0[0]) * A24,
                u128::from(self.0[1]) * A24,
                u128::from(self.0[2]) * A24,
                u128::from(self.0[3]) * A24,
                u128::from(self.0[4]) * A24,
            ])
        }

        #[inline]
        fn sq_n(mut self, n: usize) -> Self {
            for _ in 0..n {
                self = self.square();
            }
            self
        }

        /// Constant-time inversion $z^{p-2} = z^{2^{255}-21}$ via the fixed addition chain
        /// of 254 squarings and 11 multiplications. Maps `0 -> 0`.
        fn invert(self) -> Self {
            let z2 = self.square();
            let z4 = z2.square();
            let z8 = z4.square();
            let z9 = z8.mul(self);
            let z11 = z9.mul(z2);
            let z22 = z11.square();
            let t0 = z22.mul(z9); // 2^5 - 1
            let t1 = t0.sq_n(5).mul(t0); // 2^10 - 1
            let t2 = t1.sq_n(10).mul(t1); // 2^20 - 1
            let t3 = t2.sq_n(20).mul(t2); // 2^40 - 1
            let t4 = t3.sq_n(10).mul(t1); // 2^50 - 1
            let t5 = t4.sq_n(50).mul(t4); // 2^100 - 1
            let t6 = t5.sq_n(100).mul(t5); // 2^200 - 1
            let t7 = t6.sq_n(50).mul(t4); // 2^250 - 1
            t7.sq_n(5).mul(z11) // 2^255 - 21
        }

        /// Constant-time canonical reduction mod $2^{255}-19$ and 32-byte little-endian encoding.
        fn to_bytes(self) -> [u8; 32] {
            let [mut h0, mut h1, mut h2, mut h3, mut h4] = self.0;

            for _ in 0..2 {
                h1 += h0 >> 51;
                h0 &= MASK51;
                h2 += h1 >> 51;
                h1 &= MASK51;
                h3 += h2 >> 51;
                h2 &= MASK51;
                h4 += h3 >> 51;
                h3 &= MASK51;
                h0 += (h4 >> 51) * 19;
                h4 &= MASK51;
            }

            // Determine whether H >= 2^255 - 19  <=>  H + 19 >= 2^255.
            let mut q = (h0 + 19) >> 51;
            q = (h1 + q) >> 51;
            q = (h2 + q) >> 51;
            q = (h3 + q) >> 51;
            q = (h4 + q) >> 51;

            // Conditionally subtract q * (2^255 - 19) without branches.
            h0 += 19 * q;
            h1 += h0 >> 51;
            h0 &= MASK51;
            h2 += h1 >> 51;
            h1 &= MASK51;
            h3 += h2 >> 51;
            h2 &= MASK51;
            h4 += h3 >> 51;
            h3 &= MASK51;
            h4 &= MASK51;

            let w0 = h0 | (h1 << 51);
            let w1 = (h1 >> 13) | (h2 << 38);
            let w2 = (h2 >> 26) | (h3 << 25);
            let w3 = (h3 >> 39) | (h4 << 12);

            let mut out = [0u8; 32];
            out[0..8].copy_from_slice(&w0.to_le_bytes());
            out[8..16].copy_from_slice(&w1.to_le_bytes());
            out[16..24].copy_from_slice(&w2.to_le_bytes());
            out[24..32].copy_from_slice(&w3.to_le_bytes());
            out
        }
    }

    #[inline]
    fn cswap(swap: u64, a: &mut Fe, b: &mut Fe) {
        let mask = core::hint::black_box(0u64.wrapping_sub(swap & 1));
        for i in 0..5 {
            let diff = mask & (a.0[i] ^ b.0[i]);
            a.0[i] ^= diff;
            b.0[i] ^= diff;
        }
    }

    #[inline]
    fn clamp_scalar(mut bytes: [u8; 32]) -> [u8; 32] {
        bytes[0] &= 248;
        bytes[31] &= 127;
        bytes[31] |= 64;
        bytes
    }

    /// RFC 7748 §5 constant-time Montgomery ladder scalar multiplication.
    fn x25519_scalar_mult(scalar: &[u8; 32], u_bytes: &[u8; 32]) -> [u8; 32] {
        let k = Zeroizing::new(clamp_scalar(*scalar));
        let x_1 = Fe::from_bytes(u_bytes);
        let mut x_2 = Fe::ONE;
        let mut z_2 = Fe::ZERO;
        let mut x_3 = x_1;
        let mut z_3 = Fe::ONE;
        let mut swap = 0u64;

        for t in (0..255).rev() {
            let k_t = u64::from((k[t >> 3] >> (t & 7)) & 1);
            swap ^= k_t;
            cswap(swap, &mut x_2, &mut x_3);
            cswap(swap, &mut z_2, &mut z_3);
            swap = k_t;

            let a = x_2.add(z_2);
            let aa = a.square();
            let b = x_2.sub(z_2);
            let bb = b.square();
            let e = aa.sub(bb);
            let c = x_3.add(z_3);
            let d = x_3.sub(z_3);
            let da = d.mul(a);
            let cb = c.mul(b);

            x_3 = da.add(cb).square();
            z_3 = x_1.mul(da.sub(cb).square());
            x_2 = aa.mul(bb);
            z_2 = e.mul(aa.add(e.mul_a24()));
        }

        cswap(swap, &mut x_2, &mut x_3);
        cswap(swap, &mut z_2, &mut z_3);

        let result = x_2.mul(z_2.invert()).to_bytes();
        x_2.0.zeroize();
        z_2.0.zeroize();
        x_3.0.zeroize();
        z_3.0.zeroize();
        result
    }

    #[derive(Clone)]
    pub struct StaticSecret {
        scalar: [u8; 32],
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct PublicKey([u8; 32]);

    #[derive(Clone)]
    pub struct SharedSecret([u8; 32]);

    impl StaticSecret {
        pub fn random() -> Result<Self, CryptoError> {
            let mut seed = Zeroizing::new([0u8; 32]);
            crate::rand::fill_bytes(seed.as_mut())
                .map_err(|_| CryptoError("CSPRNG unavailable"))?;
            Ok(Self::from(*seed))
        }

        pub fn to_bytes(&self) -> [u8; 32] {
            self.scalar
        }

        pub fn public_key(&self) -> PublicKey {
            PublicKey(x25519_scalar_mult(&self.scalar, &BASEPOINT))
        }

        pub fn diffie_hellman(&self, their_public: &PublicKey) -> SharedSecret {
            SharedSecret(x25519_scalar_mult(&self.scalar, &their_public.0))
        }
    }

    impl From<[u8; 32]> for StaticSecret {
        fn from(mut bytes: [u8; 32]) -> Self {
            let scalar = clamp_scalar(bytes);
            bytes.zeroize();
            Self { scalar }
        }
    }

    impl Zeroize for StaticSecret {
        fn zeroize(&mut self) {
            self.scalar.zeroize();
        }
    }

    impl ZeroizeOnDrop for StaticSecret {}

    impl Drop for StaticSecret {
        fn drop(&mut self) {
            self.zeroize();
        }
    }

    impl PublicKey {
        pub const fn as_bytes(&self) -> &[u8; 32] {
            &self.0
        }

        pub const fn to_bytes(self) -> [u8; 32] {
            self.0
        }
    }

    impl From<[u8; 32]> for PublicKey {
        fn from(bytes: [u8; 32]) -> Self {
            Self(bytes)
        }
    }

    impl From<&StaticSecret> for PublicKey {
        fn from(secret: &StaticSecret) -> Self {
            secret.public_key()
        }
    }

    impl SharedSecret {
        pub const fn as_bytes(&self) -> &[u8; 32] {
            &self.0
        }

        /// Constant-time check that the shared secret is not the all-zero low-order output.
        pub fn was_contributory(&self) -> bool {
            let mut acc = 0u8;
            for &b in &self.0 {
                acc |= b;
            }
            core::hint::black_box(acc) != 0
        }
    }

    impl Drop for SharedSecret {
        fn drop(&mut self) {
            self.0.zeroize();
        }
    }
}

/// Phones: software DES, because no OS backend is loadable by an app.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub fn des_ecb_encrypt_block(key8: &[u8; 8], block: &[u8; 8]) -> Result<[u8; 8], String> {
    Ok(des::encrypt_block(key8, block))
}

/// Single-block 8-byte DES-ECB encryption via audited OS/system FIPS 3DES-ECB
/// (`k || k || k`), which is mathematically identical to DES-ECB(`k`).
/// Used solely for legacy RFC 6143 §7.2.2 VNCAuth wire compatibility.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn des_ecb_encrypt_block(key8: &[u8; 8], block: &[u8; 8]) -> Result<[u8; 8], String> {
    let mut key24 = Zeroizing::new([0u8; 24]);
    key24[0..8].copy_from_slice(key8);
    key24[8..16].copy_from_slice(key8);
    key24[16..24].copy_from_slice(key8);
    os_3des_ecb_encrypt_block(&key24, block)
}

#[cfg(windows)]
fn os_3des_ecb_encrypt_block(key24: &[u8; 24], block: &[u8; 8]) -> Result<[u8; 8], String> {
    use windows_sys::Win32::Security::Cryptography::{
        BCryptCloseAlgorithmProvider, BCryptDestroyKey, BCryptEncrypt, BCryptGenerateSymmetricKey,
        BCryptOpenAlgorithmProvider, BCryptSetProperty, BCRYPT_3DES_ALGORITHM, BCRYPT_ALG_HANDLE,
        BCRYPT_CHAINING_MODE, BCRYPT_CHAIN_MODE_ECB, BCRYPT_KEY_HANDLE,
    };

    let mut alg: BCRYPT_ALG_HANDLE = std::ptr::null_mut();
    let status = unsafe {
        BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_3DES_ALGORITHM, std::ptr::null(), 0)
    };
    if status < 0 {
        return Err(format!("BCryptOpenAlgorithmProvider(3DES) failed: {status:#x}"));
    }

    struct AlgGuard(BCRYPT_ALG_HANDLE);
    impl Drop for AlgGuard {
        fn drop(&mut self) {
            unsafe {
                BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
    let _alg_guard = AlgGuard(alg);

    // "ChainingModeECB\0" is 16 UTF-16 code units = 32 bytes.
    let status = unsafe {
        BCryptSetProperty(
            alg as _,
            BCRYPT_CHAINING_MODE,
            BCRYPT_CHAIN_MODE_ECB.cast::<u8>(),
            32,
            0,
        )
    };
    if status < 0 {
        return Err(format!("BCryptSetProperty(ChainingModeECB) failed: {status:#x}"));
    }

    let mut hkey: BCRYPT_KEY_HANDLE = std::ptr::null_mut();
    let status = unsafe {
        BCryptGenerateSymmetricKey(
            alg,
            &mut hkey,
            std::ptr::null_mut(),
            0,
            key24.as_ptr(),
            key24.len() as u32,
            0,
        )
    };
    if status < 0 {
        return Err(format!("BCryptGenerateSymmetricKey(3DES) failed: {status:#x}"));
    }

    struct KeyGuard(BCRYPT_KEY_HANDLE);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            unsafe {
                BCryptDestroyKey(self.0);
            }
        }
    }
    let _key_guard = KeyGuard(hkey);

    let mut out = [0u8; 8];
    let mut written = 0u32;
    let status = unsafe {
        BCryptEncrypt(
            hkey,
            block.as_ptr(),
            block.len() as u32,
            std::ptr::null(),
            std::ptr::null_mut(),
            0,
            out.as_mut_ptr(),
            out.len() as u32,
            &mut written,
            0,
        )
    };
    if status < 0 || written != 8 {
        return Err(format!("BCryptEncrypt(3DES-ECB) failed: {status:#x} (written={written})"));
    }
    Ok(out)
}

#[cfg(target_os = "macos")]
fn os_3des_ecb_encrypt_block(key24: &[u8; 24], block: &[u8; 8]) -> Result<[u8; 8], String> {
    #[link(name = "System")]
    extern "C" {
        fn CCCrypt(
            op: u32,
            alg: u32,
            options: u32,
            key: *const u8,
            key_length: usize,
            iv: *const u8,
            data_in: *const u8,
            data_in_length: usize,
            data_out: *mut u8,
            data_out_available: usize,
            data_out_moved: *mut usize,
        ) -> i32;
    }

    const K_CC_ENCRYPT: u32 = 0;
    const K_CC_ALGORITHM_3DES: u32 = 2;
    const K_CC_OPTION_ECB_MODE: u32 = 2;
    const K_CC_SUCCESS: i32 = 0;

    let mut out = [0u8; 8];
    let mut moved = 0usize;
    let status = unsafe {
        CCCrypt(
            K_CC_ENCRYPT,
            K_CC_ALGORITHM_3DES,
            K_CC_OPTION_ECB_MODE,
            key24.as_ptr(),
            key24.len(),
            std::ptr::null(),
            block.as_ptr(),
            block.len(),
            out.as_mut_ptr(),
            out.len(),
            &mut moved,
        )
    };
    if status != K_CC_SUCCESS || moved != 8 {
        return Err(format!("CommonCrypto CCCrypt(3DES-ECB) failed: {status} (moved={moved})"));
    }
    Ok(out)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "android", target_os = "ios"))))]
fn os_3des_ecb_encrypt_block(key24: &[u8; 24], block: &[u8; 8]) -> Result<[u8; 8], String> {
    use core::ffi::{c_char, c_int, c_void};
    use std::sync::OnceLock;

    struct LibCrypto {
        ctx_new: unsafe extern "C" fn() -> *mut c_void,
        ctx_free: unsafe extern "C" fn(*mut c_void),
        des_ede3_ecb: unsafe extern "C" fn() -> *const c_void,
        encrypt_init_ex: unsafe extern "C" fn(
            *mut c_void,
            *const c_void,
            *mut c_void,
            *const u8,
            *const u8,
        ) -> c_int,
        ctx_set_padding: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
        encrypt_update:
            unsafe extern "C" fn(*mut c_void, *mut u8, *mut c_int, *const u8, c_int) -> c_int,
    }

    static LIBCRYPTO: OnceLock<Result<LibCrypto, String>> = OnceLock::new();
    let api = LIBCRYPTO
        .get_or_init(|| unsafe {
            let mut handle = std::ptr::null_mut();
            for soname in [
                c"libcrypto.so.3",
                c"libcrypto.so",
                c"libcrypto.so.1.1",
            ] {
                handle = libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return Err("unable to load system OpenSSL libcrypto for 3DES-ECB".to_string());
            }

            unsafe fn sym<T>(handle: *mut c_void, name: &core::ffi::CStr) -> Result<T, String> {
                let ptr = libc::dlsym(handle, name.as_ptr().cast::<c_char>());
                if ptr.is_null() {
                    return Err(format!("missing symbol {} in libcrypto", name.to_string_lossy()));
                }
                Ok(std::mem::transmute_copy(&ptr))
            }

            Ok(LibCrypto {
                ctx_new: sym(handle, c"EVP_CIPHER_CTX_new")?,
                ctx_free: sym(handle, c"EVP_CIPHER_CTX_free")?,
                des_ede3_ecb: sym(handle, c"EVP_des_ede3_ecb")?,
                encrypt_init_ex: sym(handle, c"EVP_EncryptInit_ex")?,
                ctx_set_padding: sym(handle, c"EVP_CIPHER_CTX_set_padding")?,
                encrypt_update: sym(handle, c"EVP_EncryptUpdate")?,
            })
        })
        .as_ref()
        .map_err(|e| e.clone())?;

    struct CtxGuard {
        ctx: *mut c_void,
        free: unsafe extern "C" fn(*mut c_void),
    }
    impl Drop for CtxGuard {
        fn drop(&mut self) {
            unsafe {
                (self.free)(self.ctx);
            }
        }
    }

    let ctx = unsafe { (api.ctx_new)() };
    if ctx.is_null() {
        return Err("EVP_CIPHER_CTX_new returned null".to_string());
    }
    let _guard = CtxGuard {
        ctx,
        free: api.ctx_free,
    };

    let cipher = unsafe { (api.des_ede3_ecb)() };
    if cipher.is_null() {
        return Err("EVP_des_ede3_ecb returned null".to_string());
    }
    if unsafe {
        (api.encrypt_init_ex)(
            ctx,
            cipher,
            std::ptr::null_mut(),
            key24.as_ptr(),
            std::ptr::null(),
        )
    } != 1
    {
        return Err("EVP_EncryptInit_ex(EVP_des_ede3_ecb) failed".to_string());
    }
    if unsafe { (api.ctx_set_padding)(ctx, 0) } != 1 {
        return Err("EVP_CIPHER_CTX_set_padding(0) failed".to_string());
    }

    let mut out = [0u8; 8];
    let mut out_len = 0 as c_int;
    if unsafe { (api.encrypt_update)(ctx, out.as_mut_ptr(), &mut out_len, block.as_ptr(), 8) } != 1
        || out_len != 8
    {
        return Err(format!("EVP_EncryptUpdate(3DES-ECB) failed (out_len={out_len})"));
    }
    Ok(out)
}

#[cfg(not(any(windows, unix)))]
fn os_3des_ecb_encrypt_block(_key24: &[u8; 24], _block: &[u8; 8]) -> Result<[u8; 8], String> {
    Err("OS 3DES-ECB backend unavailable on this target".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_reader_handles_multiple_chunks_and_propagates_errors() {
        let data = vec![7; 512 * 1024 + 17];
        assert_eq!(sha256_reader(&data[..]).unwrap(), crate::sha256::sha256(&data));
        struct Broken;
        impl std::io::Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("read failed"))
            }
        }
        assert!(sha256_reader(Broken).is_err());
    }

    #[test]
    fn aes_gcm_hkdf_hmac_ed25519_and_x25519_rfc7748_vectors() {
        // AES-256-GCM roundtrip + AAD tampering check
        let key = [0x11u8; 32];
        let nonce = [0x22u8; 12];
        let cipher = Aes256Gcm::new(&key).unwrap();
        let ct = cipher.encrypt(&nonce, b"aad", b"hello automater").unwrap();
        assert_eq!(cipher.decrypt(&nonce, b"aad", &ct).unwrap(), b"hello automater");
        assert!(cipher.decrypt(&nonce, b"bad", &ct).is_err());

        // HMAC & HKDF
        let mac = hmac_sha256(b"key", b"msg");
        assert!(verify_hmac_sha256(b"key", b"msg", &mac));
        assert!(!verify_hmac_sha256(b"key", b"tampered", &mac));
        let mut okm = [0u8; 32];
        hkdf_sha256(b"salt", b"ikm", b"info", &mut okm).unwrap();
        assert_ne!(okm, [0u8; 32]);

        // Ed25519 sign + verify
        let kp = Ed25519KeyPair::from_seed_unchecked(&[0x33u8; 32]).unwrap();
        let sig = kp.sign(b"message");
        assert!(ed25519_verify(kp.public_key_bytes(), b"message", &sig));
        assert!(!ed25519_verify(kp.public_key_bytes(), b"wrong", &sig));

        // RFC 7748 §6.1 X25519 test vector (Alice, Bob, shared secret)
        let alice_priv = [
            0x77, 0x07, 0x6d, 0x0a, 0x73, 0x18, 0xa5, 0x7d, 0x3c, 0x16, 0xc1, 0x72, 0x51, 0xb2,
            0x66, 0x45, 0xdf, 0x4c, 0x2f, 0x87, 0xeb, 0xc0, 0x99, 0x2a, 0xb1, 0x77, 0xfb, 0xa5,
            0x1d, 0xb9, 0x2c, 0x2a,
        ];
        let expected_alice_pub = [
            0x85, 0x20, 0xf0, 0x09, 0x89, 0x30, 0xa7, 0x54, 0x74, 0x8b, 0x7d, 0xdc, 0xb4, 0x3e,
            0xf7, 0x5a, 0x0d, 0xbf, 0x3a, 0x0d, 0x26, 0x38, 0x1a, 0xf4, 0xeb, 0xa4, 0xa9, 0x8e,
            0xaa, 0x9b, 0x4e, 0x6a,
        ];
        let bob_priv = [
            0x5d, 0xab, 0x08, 0x7e, 0x62, 0x4a, 0x8a, 0x4b, 0x79, 0xe1, 0x7f, 0x8b, 0x83, 0x80,
            0x0e, 0xe6, 0x6f, 0x3b, 0xb1, 0x29, 0x26, 0x18, 0xb6, 0xfd, 0x1c, 0x2f, 0x8b, 0x27,
            0xff, 0x88, 0xe0, 0xeb,
        ];
        let expected_bob_pub = [
            0xde, 0x9e, 0xdb, 0x7d, 0x7b, 0x7d, 0xc1, 0xb4, 0xd3, 0x5b, 0x61, 0xc2, 0xec, 0xe4,
            0x35, 0x37, 0x3f, 0x83, 0x43, 0xc8, 0x5b, 0x78, 0x67, 0x4d, 0xad, 0xfc, 0x7e, 0x14,
            0x6f, 0x88, 0x2b, 0x4f,
        ];
        let expected_shared = [
            0x4a, 0x5d, 0x9d, 0x5b, 0xa4, 0xce, 0x2d, 0xe1, 0x72, 0x8e, 0x3b, 0xf4, 0x80, 0x35,
            0x0f, 0x25, 0xe0, 0x7e, 0x21, 0xc9, 0x47, 0xd1, 0x9e, 0x33, 0x76, 0xf0, 0x9b, 0x3c,
            0x1e, 0x16, 0x17, 0x42,
        ];
        let alice = x25519::StaticSecret::from(alice_priv);
        let bob = x25519::StaticSecret::from(bob_priv);
        assert_eq!(alice.public_key().to_bytes(), expected_alice_pub);
        assert_eq!(bob.public_key().to_bytes(), expected_bob_pub);
        assert_eq!(alice.diffie_hellman(&bob.public_key()).as_bytes(), &expected_shared);
        assert_eq!(bob.diffie_hellman(&alice.public_key()).as_bytes(), &expected_shared);

        // Arbitrary u-coordinate with bit 255 set (verified against OpenSSL X25519)
        let scalar2 = [
            0x4b, 0x66, 0xe9, 0xd4, 0xd1, 0xb4, 0x67, 0x3c, 0x5a, 0xd2, 0x26, 0x91, 0x95, 0x7d,
            0x6a, 0xf5, 0xc1, 0x1b, 0x64, 0x21, 0xe5, 0xda, 0xc0, 0x14, 0x24, 0x2c, 0xc7, 0x87,
            0x51, 0xad, 0xb5, 0x20,
        ];
        let u2 = [
            0xe5, 0x21, 0x0f, 0x12, 0x78, 0x68, 0x11, 0xd3, 0xf4, 0xb7, 0x95, 0x9d, 0x05, 0x38,
            0xae, 0x2c, 0x31, 0xdb, 0xe7, 0x10, 0x6f, 0xc0, 0x3c, 0x3e, 0xfc, 0x4c, 0xd5, 0x49,
            0xc7, 0x15, 0xa4, 0x93,
        ];
        let expected_out2 = [
            0x9d, 0x8d, 0x02, 0x47, 0x3c, 0x65, 0x2d, 0xfe, 0x9b, 0xba, 0xb9, 0x77, 0x18, 0x89,
            0x35, 0x5a, 0x2e, 0x0c, 0x6c, 0x8b, 0x0b, 0xbd, 0xcc, 0x57, 0x43, 0x46, 0x08, 0x1c,
            0x8b, 0xe3, 0x67, 0x3f,
        ];
        assert_eq!(
            x25519::StaticSecret::from(scalar2)
                .diffie_hellman(&x25519::PublicKey::from(u2))
                .as_bytes(),
            &expected_out2
        );

        // Cross-check StaticSecret against ring::agreement::X25519!
        let (ring_priv, ring_pub) = x25519_ephemeral_generate().unwrap();
        let shared_static = alice.diffie_hellman(&x25519::PublicKey::from(ring_pub));
        let shared_ring = x25519_ephemeral_agree(ring_priv, alice.public_key().as_bytes()).unwrap();
        assert_eq!(shared_static.as_bytes(), &*shared_ring);

        // OS FIPS 3DES-ECB (k||k||k) single-block KAT matching NIST FIPS 46-3 DES-ECB
        assert_eq!(
            des_ecb_encrypt_block(
                &[0x13, 0x34, 0x57, 0x79, 0x9b, 0xbc, 0xdf, 0xf1],
                &[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef],
            )
            .unwrap(),
            [0x85, 0xe8, 0x13, 0x54, 0x0f, 0x0a, 0xb4, 0x05]
        );
        assert_eq!(
            des_ecb_encrypt_block(&[0x00; 8], &[0x00; 8]).unwrap(),
            [0x8c, 0xa6, 0x4d, 0xe9, 0xc1, 0xb1, 0x23, 0xa7]
        );

        // The phones' software DES must match the OS cipher bit for bit.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..256 {
            let mut next = || {
                seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
                (seed ^ (seed >> 29)).to_be_bytes()
            };
            let (key, block) = (next(), next());
            assert_eq!(des::encrypt_block(&key, &block), des_ecb_encrypt_block(&key, &block).unwrap());
        }
    }

    #[test]
    fn x25519_rfc7748_section_5_2_vectors_iterated_and_clamping() {
        fn hex32(s: &str) -> [u8; 32] {
            crate::hex::decode(s).unwrap().try_into().unwrap()
        }

        // RFC 7748 §5.2 test vector 1
        let k1 = hex32("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4");
        let u1 = hex32("e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c");
        let out1 = hex32("c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552");
        let shared1 = x25519::StaticSecret::from(k1).diffie_hellman(&x25519::PublicKey::from(u1));
        assert_eq!(shared1.as_bytes(), &out1);
        assert!(shared1.was_contributory());

        // RFC 7748 §5.2 test vector 2 (includes bit 255 set in input u-coordinate)
        let k2 = hex32("4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d");
        let u2 = hex32("e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493");
        let out2 = hex32("95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957");
        let shared2 = x25519::StaticSecret::from(k2).diffie_hellman(&x25519::PublicKey::from(u2));
        assert_eq!(shared2.as_bytes(), &out2);
        assert!(shared2.was_contributory());

        // Non-canonical u-coordinate with bit 255 toggled yields the identical output
        let mut u2_cleared = u2;
        u2_cleared[31] &= 0x7f;
        assert_eq!(
            x25519::StaticSecret::from(k2)
                .diffie_hellman(&x25519::PublicKey::from(u2_cleared))
                .as_bytes(),
            &out2
        );

        // RFC 7748 §5.2 iterated test vector (k = 9, u = 9) for 1 and 1,000 iterations
        let mut k = [0u8; 32];
        let mut u = [0u8; 32];
        k[0] = 9;
        u[0] = 9;
        let expected_iter_1 =
            hex32("422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079");
        let expected_iter_1000 =
            hex32("684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51");
        for iter in 1..=1000 {
            let next_k = *x25519::StaticSecret::from(k)
                .diffie_hellman(&x25519::PublicKey::from(u))
                .as_bytes();
            u = k;
            k = next_k;
            if iter == 1 {
                assert_eq!(k, expected_iter_1);
            }
        }
        assert_eq!(k, expected_iter_1000);

        // Low-order Curve25519 points must produce all-zero shared secret (!was_contributory())
        let alice = x25519::StaticSecret::from(hex32(
            "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
        ));
        let low_order_points = [
            [0u8; 32],
            {
                let mut p = [0u8; 32];
                p[0] = 1;
                p
            },
            // Order-8 Curve25519 points and non-canonical p-1, p, p+1 encodings
            hex32("e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800"),
            hex32("5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157"),
            hex32("ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
            hex32("edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
            hex32("eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f"),
            hex32("e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b880"),
        ];
        for pt in low_order_points {
            let ss = alice.diffie_hellman(&x25519::PublicKey::from(pt));
            assert_eq!(ss.as_bytes(), &[0u8; 32]);
            assert!(!ss.was_contributory());
        }

        // StaticSecret::from clamps scalar and to_bytes() exposes the clamped bytes (x25519-dalek compat)
        let mut s_all_ones = x25519::StaticSecret::from([0xffu8; 32]);
        let clamped_ones = s_all_ones.to_bytes();
        assert_eq!(clamped_ones[0], 0xf8);
        assert_eq!(clamped_ones[31], 0x7f);
        assert!(clamped_ones[1..31].iter().all(|&b| b == 0xff));

        let s_all_zeros = x25519::StaticSecret::from([0x00u8; 32]);
        let clamped_zeros = s_all_zeros.to_bytes();
        assert_eq!(clamped_zeros[0], 0x00);
        assert_eq!(clamped_zeros[31], 0x40);
        assert!(clamped_zeros[1..31].iter().all(|&b| b == 0x00));

        // Zeroize wipes secret scalar bytes
        s_all_ones.zeroize();
        assert_eq!(s_all_ones.to_bytes(), [0u8; 32]);

        // Random keypair agreement roundtrip
        let r1 = x25519::StaticSecret::random().unwrap();
        let r2 = x25519::StaticSecret::random().unwrap();
        let ss1 = r1.diffie_hellman(&r2.public_key());
        let ss2 = r2.diffie_hellman(&x25519::PublicKey::from(&r1));
        assert_eq!(ss1.as_bytes(), ss2.as_bytes());
        assert!(ss1.was_contributory());
    }
}
