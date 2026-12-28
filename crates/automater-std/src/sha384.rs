//! Pure-Rust FIPS 180-4 SHA-384 implementation using only `std`.

use std::io;

/// Initial hash values for SHA-384 (FIPS 180-4 §5.3.4).
pub const SHA384_IV: [u64; 8] = [
    0xcbbb9d5dc1059ed8,
    0x629a292a367cd507,
    0x9159015a3070dd17,
    0x152fecd8f70e5939,
    0x67332667ffc00b31,
    0x8eb44a8768581511,
    0xdb0c2e0d64f98fa7,
    0x47b5481dbefa4fa4,
];

/// SHA-512 / SHA-384 round constants (FIPS 180-4 §4.2.3).
const K: [u64; 80] = [
    0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
    0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
    0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
    0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
    0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
    0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
    0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
    0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
    0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
    0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
    0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
    0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
    0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
    0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
];

/// Compress a single 128-byte block into the SHA-384/SHA-512 chaining state.
pub fn compress_block(state: &mut [u64; 8], block: &[u8; 128]) {
    let mut w = [0u64; 80];
    for (i, chunk) in block.chunks_exact(8).enumerate() {
        w[i] = u64::from_be_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
    }
    for i in 16..80 {
        let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
        let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..80 {
        let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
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

/// Streaming FIPS 180-4 SHA-384 hasher.
#[derive(Clone, Debug)]
pub struct Sha384 {
    state: [u64; 8],
    buffer: [u8; 128],
    buffer_len: usize,
    total_len: u128,
}

impl Default for Sha384 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha384 {
    pub fn new() -> Self {
        Self {
            state: SHA384_IV,
            buffer: [0u8; 128],
            buffer_len: 0,
            total_len: 0,
        }
    }

    /// One-shot convenience matching `sha2::Sha384::digest`.
    pub fn digest(data: impl AsRef<[u8]>) -> [u8; 48] {
        sha384(data.as_ref())
    }

    pub fn update(&mut self, data: impl AsRef<[u8]>) {
        let mut input = data.as_ref();
        self.total_len = self.total_len.wrapping_add(input.len() as u128);

        if self.buffer_len > 0 {
            let take = (128 - self.buffer_len).min(input.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&input[..take]);
            self.buffer_len += take;
            input = &input[take..];

            if self.buffer_len == 128 {
                let block = self.buffer;
                compress_block(&mut self.state, &block);
                self.buffer_len = 0;
            }
        }

        let mut chunks = input.chunks_exact(128);
        for chunk in &mut chunks {
            let block: &[u8; 128] = chunk.try_into().expect("128-byte chunk");
            compress_block(&mut self.state, block);
        }

        let rem = chunks.remainder();
        if !rem.is_empty() {
            self.buffer[..rem.len()].copy_from_slice(rem);
            self.buffer_len = rem.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 48] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;

        if self.buffer_len > 112 {
            self.buffer[self.buffer_len..128].fill(0);
            let block = self.buffer;
            compress_block(&mut self.state, &block);
            self.buffer.fill(0);
        } else {
            self.buffer[self.buffer_len..112].fill(0);
        }

        self.buffer[112..128].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        compress_block(&mut self.state, &block);

        let mut out = [0u8; 48];
        for (i, word) in self.state[..6].iter().enumerate() {
            out[8 * i..8 * i + 8].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn finalize_reset(&mut self) -> [u8; 48] {
        let out = self.clone().finalize();
        *self = Self::new();
        out
    }

    pub fn finalize_hex(self) -> String {
        crate::hex::encode(self.finalize())
    }
}

impl io::Write for Sha384 {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Compute the SHA-384 digest of `data`.
pub fn sha384(data: impl AsRef<[u8]>) -> [u8; 48] {
    let mut hasher = Sha384::new();
    hasher.update(data.as_ref());
    hasher.finalize()
}

/// Compute the lowercase hex-encoded SHA-384 digest of `data`.
pub fn sha384_hex(data: impl AsRef<[u8]>) -> String {
    crate::hex::encode(sha384(data.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn nist_empty_vector() {
        assert_eq!(
            sha384_hex(b""),
            "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b"
        );
    }

    #[test]
    fn nist_abc_vector() {
        assert_eq!(
            sha384_hex(b"abc"),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
        );
    }

    #[test]
    fn nist_long_vector_112_bytes() {
        assert_eq!(
            sha384_hex(
                b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
            ),
            "09330c33f71147e83d192fc782cd1b4753111b173b3b05d22fa08086e3b0f712fcc7c71a557e2db966c3e9fa91746039"
        );
    }

    #[test]
    fn nist_one_million_a_vector() {
        let mut h = Sha384::new();
        let chunk = [b'a'; 1000];
        for _ in 0..1000 {
            h.update(&chunk);
        }
        assert_eq!(
            h.finalize_hex(),
            "9d0e1809716474cb086e834e310a4a1ced149e9c00f248527972cec5704c2a5b07b8b3dc38ecc4ebae97ddd87f3d8985"
        );
    }

    #[test]
    fn padding_boundary_message_lengths_match_reference_vectors() {
        let vectors: &[(usize, &str)] = &[
            (111, "5922d169e553267e1846ae2128a026407faf487dab98dfb383e751d3846f82f6edbe70b48b6202327516159d340c56a9"),
            (112, "b42aff1d6d298152801480cb2b5851c32afe5e5fbae583b0a9b52fe955440c3f276fd812c0f4439cf94c3f9e03068a21"),
            (113, "8cb479a9a1e2abe9e271a31f09534a46ea438842744703904558ca5849e7dc5ee7b62594e008962e4dac5da8b746bed6"),
            (127, "e0cc0da38b3a32572851d199e9e485afe1e62f5c24ac1c7f0b6680a1ea9febbe49d02923617d02074dd2ad70b5671389"),
            (128, "95ab88109cbf117548a8ad35909ffefa175d06a9c42614b9d359548cff5d550b30affb36ff638cd32aa5f5409066c68a"),
            (129, "1d0599fa8c2d4e8d626778051da62b78a0ecc76cbfdc5687302048373d1f8a5e772f19aeaf7be25f68e0ccf4f0b7f8a8"),
            (239, "b0e8d8a1df31886ebb4707fbfce9ae5873f3dabcf6e7563f3352c1d837a5923ad7eedfe6b8c6d4a813095a30c352eb30"),
            (240, "62f145f55197394c113cdf35478b33900a179a2d2f7559f0584f914cc77dc49d631746abddd484e489ce7ab478a69d20"),
            (256, "1309811305efc73654ede73c40aaff0f19353c321689dcbb04138ab3fff3a6eabbc5a65af08da09fe44766d9e223826e"),
        ];

        for &(len, expected_hex) in vectors {
            let msg: Vec<u8> = (0..len).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
            assert_eq!(
                sha384_hex(&msg),
                expected_hex,
                "oneshot mismatch for length {len}"
            );
            assert_eq!(
                crate::hex::encode(Sha384::digest(&msg)),
                expected_hex,
                "Sha384::digest mismatch for length {len}"
            );
            let mut h = Sha384::new();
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
    fn streaming_across_block_boundaries_matches_oneshot() {
        let msg: Vec<u8> = (0..515).map(|i| (i * 37 % 251) as u8).collect();
        let expected = sha384(&msg);

        for step in [1, 2, 3, 7, 13, 111, 112, 113, 127, 128, 129, 256] {
            let mut h = Sha384::new();
            for chunk in msg.chunks(step) {
                h.update(chunk);
            }
            assert_eq!(h.finalize(), expected, "failed for chunk size {step}");
        }
    }

    #[cfg(feature = "crypto")]
    #[test]
    fn unaligned_streams_match_ring_sha384() {
        let bytes: Vec<u8> = (0..=1_048_576).map(|i| (i * 37 + 11) as u8).collect();
        for len in [0, 1, 111, 112, 113, 127, 128, 129, 239, 240, 4097, 1_048_576] {
            let input = &bytes[1..1 + len];
            let reference = ring::digest::digest(&ring::digest::SHA384, input);
            let mut h = Sha384::new();
            for chunk in input.chunks(127) {
                h.update(chunk);
                h.update([]);
            }
            assert_eq!(h.finalize_reset().as_slice(), reference.as_ref(), "len={len}");
            assert_eq!(h.finalize(), sha384([]));
        }
    }

    #[test]
    fn io_write_and_finalize_reset_match_oneshot() {
        let msg = b"streaming via std::io::Write into pure-Rust SHA-384 hasher across multiple chunks!";
        let expected = sha384(msg);

        let mut h = Sha384::default();
        for chunk in msg.chunks(9) {
            h.write_all(chunk).unwrap();
        }
        h.flush().unwrap();
        assert_eq!(h.finalize_reset(), expected);

        // After finalize_reset, hasher must behave identically to a fresh instance.
        h.update(b"abc");
        assert_eq!(h.finalize(), Sha384::digest(b"abc"));
    }
}
