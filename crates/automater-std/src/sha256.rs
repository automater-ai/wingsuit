//! Pure-Rust FIPS 180-4 SHA-256 implementation using only `std`.

use std::io;

/// Initial hash values for SHA-256 (FIPS 180-4 §5.3.3).
pub const SHA256_IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// SHA-256 round constants (FIPS 180-4 §4.2.2).
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Compress a single 64-byte block into the SHA-256 chaining state.
pub fn compress_block(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, chunk) in block.chunks_exact(4).enumerate() {
        w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

/// Streaming FIPS 180-4 SHA-256 hasher.
#[derive(Clone, Debug)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Self {
            state: SHA256_IV,
            buffer: [0u8; 64],
            buffer_len: 0,
            total_len: 0,
        }
    }

    /// Construct a hasher from a previously checkpointed raw chaining state,
    /// total byte count, and pending tail bytes (must satisfy `pending.len() == (total_len % 64) as usize`).
    pub fn from_raw_state(state: [u32; 8], total_len: u64, pending: &[u8]) -> Option<Self> {
        if pending.len() >= 64 || pending.len() != (total_len % 64) as usize {
            return None;
        }
        let mut buffer = [0u8; 64];
        buffer[..pending.len()].copy_from_slice(pending);
        Some(Self {
            state,
            buffer,
            buffer_len: pending.len(),
            total_len,
        })
    }

    /// Return the internal chaining state, total bytes fed so far, and pending tail bytes.
    pub fn raw_state(&self) -> ([u32; 8], u64, &[u8]) {
        (self.state, self.total_len, &self.buffer[..self.buffer_len])
    }

    /// One-shot convenience matching `sha2::Sha256::digest`.
    pub fn digest(data: impl AsRef<[u8]>) -> [u8; 32] {
        sha256(data.as_ref())
    }

    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        let mut input = data.as_ref();
        self.total_len = self.total_len.wrapping_add(input.len() as u64);

        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(input.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&input[..take]);
            self.buffer_len += take;
            input = &input[take..];

            if self.buffer_len == 64 {
                let block = self.buffer;
                compress_block(&mut self.state, &block);
                self.buffer_len = 0;
            }
        }

        let mut chunks = input.chunks_exact(64);
        for chunk in &mut chunks {
            let block: &[u8; 64] = chunk.try_into().expect("64-byte chunk");
            compress_block(&mut self.state, block);
        }

        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.buffer[..rem.len()].copy_from_slice(rem);
            self.buffer_len = rem.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..64].fill(0);
            let block = self.buffer;
            compress_block(&mut self.state, &block);
            self.buffer.fill(0);
        } else {
            self.buffer[self.buffer_len..56].fill(0);
        }

        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        compress_block(&mut self.state, &block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn finalize_reset(&mut self) -> [u8; 32] {
        let out = self.clone().finalize();
        *self = Self::new();
        out
    }

    pub fn finalize_hex(self) -> String {
        crate::hex::encode(self.finalize())
    }
}

impl io::Write for Sha256 {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Compute the SHA-256 digest of `data`.
pub fn sha256(data: impl AsRef<[u8]>) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data.as_ref());
    hasher.finalize()
}

/// Compute the lowercase hex-encoded SHA-256 digest of `data`.
pub fn sha256_hex(data: impl AsRef<[u8]>) -> String {
    crate::hex::encode(sha256(data.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn nist_empty_vector() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn nist_abc_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn nist_two_block_vector() {
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn nist_long_vector_112_bytes() {
        assert_eq!(
            sha256_hex(
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
            ),
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
        );
    }

    #[test]
    fn nist_one_million_a_vector() {
        let mut h = Sha256::new();
        let chunk = [b'a'; 1000];
        for _ in 0..1000 {
            h.update(&chunk);
        }
        assert_eq!(
            h.finalize_hex(),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn streaming_across_block_boundaries_matches_oneshot() {
        let msg: Vec<u8> = (0..257).map(|i| (i * 37 % 251) as u8).collect();
        let expected = sha256(&msg);

        for step in [1, 2, 3, 7, 13, 55, 56, 57, 63, 64, 65, 128] {
            let mut h = Sha256::new();
            for chunk in msg.chunks(step) {
                h.update(chunk);
            }
            assert_eq!(h.finalize(), expected, "failed for chunk size {step}");
        }
    }

    #[cfg(feature = "crypto")]
    #[test]
    fn unaligned_streams_match_ring_sha256() {
        let bytes: Vec<u8> = (0..=1_048_576).map(|i| (i * 37 + 11) as u8).collect();
        for len in [0, 1, 55, 56, 57, 63, 64, 65, 119, 120, 4097, 1_048_576] {
            let input = &bytes[1..1 + len];
            let reference = ring::digest::digest(&ring::digest::SHA256, input);
            let mut h = Sha256::new();
            for chunk in input.chunks(61) {
                h.update(chunk);
                h.update([]);
            }
            assert_eq!(h.finalize_reset().as_slice(), reference.as_ref(), "len={len}");
            assert_eq!(h.finalize(), sha256([]));
        }
    }

    #[test]
    fn io_write_and_raw_state_roundtrip() {
        let part1 = b"hello world, this is part one of a checkpointed stream! ";
        let part2 = b"and this is part two after resuming from raw state.";
        let mut full = Vec::new();
        full.extend_from_slice(part1);
        full.extend_from_slice(part2);

        let mut h1 = Sha256::new();
        h1.write_all(part1).unwrap();
        let (state, total_len, pending) = h1.raw_state();

        let mut h2 = Sha256::from_raw_state(state, total_len, pending).unwrap();
        h2.update(part2);
        assert_eq!(h2.finalize(), sha256(&full));

        // Mismatched pending length vs total_len % 64 must be rejected.
        assert!(Sha256::from_raw_state(SHA256_IV, 64, b"abc").is_none());
        assert!(Sha256::from_raw_state(SHA256_IV, 3, b"ab").is_none());
        assert!(Sha256::from_raw_state(SHA256_IV, 67, b"").is_none());
        assert!(Sha256::from_raw_state(SHA256_IV, 64, &[]).is_some());
    }

    #[test]
    fn padding_boundary_message_lengths_match_reference_vectors() {
        let vectors: &[(usize, &str)] = &[
            (55, "8aa994584139d128848eeebc4e815639ba5ab6e6e39574195a63ac4f14f7c43b"),
            (56, "ad574708f75c044c9b85de64cb568ee7711ff4f36448c6242f053ba8f6cc2b63"),
            (63, "280ed3e8ff1df845b2e7dfe6ac6cee817bef20e783cc65abc41b818b4d2fe076"),
            (64, "c6ab9724ade5b6a7a1edfffb12f3aa9181351355af8fd08c919952ad211339dd"),
            (65, "788367c73c7ddf4c53f65e68cc0d943e6227ab55b0e78ba63ace822b1c6301c0"),
            (119, "3d610547d68216dedf7435a4fb6260353911f6b3fd3f18805ddb8be285d726fe"),
            (120, "1f80156a804cb7862ad113e8200e9d74499723e7c7854d5f48776d3148e09656"),
            (128, "cc548ca2dec1f6fe4f58b2e27aa9c7521607df1130d140b55a4dad0665302356"),
        ];

        for &(len, expected_hex) in vectors {
            let msg: Vec<u8> = (0..len).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
            assert_eq!(
                sha256_hex(&msg),
                expected_hex,
                "oneshot mismatch for length {len}"
            );
            // Also verify incremental streaming with small prime chunk size.
            let mut h = Sha256::new();
            for chunk in msg.chunks(11) {
                h.update(chunk);
            }
            assert_eq!(
                h.finalize_hex(),
                expected_hex,
                "streaming mismatch for length {len}"
            );
        }
    }

    #[test]
    fn bit_length_exceeding_u32_max_bytes_encodes_64bit_length() {
        // Verify 64-bit bit-length encoding when total_len > 4 GiB via checkpointed state.
        let over_4gib: u64 = (1u64 << 32) + 5;
        let h = Sha256::from_raw_state(SHA256_IV, over_4gib, b"hello").unwrap();
        let digest_over = h.finalize();
        // A 5-byte message with the same IV has a different 64-bit length trailer, so digests must differ.
        let digest_5 = sha256(b"hello");
        assert_ne!(digest_over, digest_5);
    }
}
