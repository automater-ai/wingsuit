//! Checksum and hash primitives for DEFLATE/zlib, PNG, bzip2, and RFC 8878 Zstandard.

/// Standard IEEE 802.3 CRC-32 (reflected polynomial 0xEDB88320).
#[derive(Clone, Copy, Debug)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    pub fn update(&mut self, data: &[u8]) {
        let mut c = self.state;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                let mask = (c & 1).wrapping_neg();
                c = (c >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        self.state = c;
    }

    pub const fn finalize(self) -> u32 {
        !self.state
    }
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut h = Crc32::new();
    h.update(data);
    h.finalize()
}

/// Forward (non-reflected) CRC-32 used by bzip2 (polynomial 0x04C11DB7).
#[derive(Clone, Copy, Debug)]
pub struct BzCrc32 {
    state: u32,
}

impl Default for BzCrc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl BzCrc32 {
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    pub fn update_byte(&mut self, b: u8) {
        let mut c = self.state ^ ((b as u32) << 24);
        for _ in 0..8 {
            if (c & 0x8000_0000) != 0 {
                c = (c << 1) ^ 0x04C1_1DB7;
            } else {
                c <<= 1;
            }
        }
        self.state = c;
    }

    pub fn update(&mut self, data: &[u8]) {
        for &b in data {
            self.update_byte(b);
        }
    }

    pub const fn finalize(self) -> u32 {
        !self.state
    }
}

/// Adler-32 checksum used by RFC 1950 zlib streams.
#[derive(Clone, Copy, Debug)]
pub struct Adler32 {
    a: u32,
    b: u32,
}

impl Default for Adler32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Adler32 {
    const MOD: u32 = 65_521;

    pub const fn new() -> Self {
        Self { a: 1, b: 0 }
    }

    pub fn update(&mut self, data: &[u8]) {
        let mut a = self.a;
        let mut b = self.b;
        for chunk in data.chunks(5552) {
            for &byte in chunk {
                a += byte as u32;
                b += a;
            }
            a %= Self::MOD;
            b %= Self::MOD;
        }
        self.a = a;
        self.b = b;
    }

    pub const fn finalize(self) -> u32 {
        (self.b << 16) | self.a
    }
}

pub fn adler32(data: &[u8]) -> u32 {
    let mut h = Adler32::new();
    h.update(data);
    h.finalize()
}

/// xxHash64 (seed = 0) used by RFC 8878 Zstandard content checksums.
#[derive(Clone, Debug)]
pub struct XxHash64 {
    seed: u64,
    total_len: u64,
    v1: u64,
    v2: u64,
    v3: u64,
    v4: u64,
    mem: [u8; 32],
    mem_len: usize,
}

impl Default for XxHash64 {
    fn default() -> Self {
        Self::new(0)
    }
}

impl XxHash64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    const P4: u64 = 0x85EB_CA77_C2B2_AE63;
    const P5: u64 = 0x27D4_EB2F_1656_67C5;

    pub fn new(seed: u64) -> Self {
        Self {
            seed,
            total_len: 0,
            v1: seed.wrapping_add(Self::P1).wrapping_add(Self::P2),
            v2: seed.wrapping_add(Self::P2),
            v3: seed,
            v4: seed.wrapping_sub(Self::P1),
            mem: [0u8; 32],
            mem_len: 0,
        }
    }

    #[inline]
    fn round(acc: u64, input: u64) -> u64 {
        acc.wrapping_add(input.wrapping_mul(Self::P2))
            .rotate_left(31)
            .wrapping_mul(Self::P1)
    }

    #[inline]
    fn merge_round(mut acc: u64, val: u64) -> u64 {
        let v = Self::round(0, val);
        acc ^= v;
        acc.wrapping_mul(Self::P1).wrapping_add(Self::P4)
    }

    #[inline]
    fn read_u64(b: &[u8]) -> u64 {
        u64::from_le_bytes(b[..8].try_into().unwrap())
    }

    #[inline]
    fn read_u32(b: &[u8]) -> u64 {
        u32::from_le_bytes(b[..4].try_into().unwrap()) as u64
    }

    fn process_stripe(&mut self, stripe: &[u8]) {
        self.v1 = Self::round(self.v1, Self::read_u64(&stripe[0..8]));
        self.v2 = Self::round(self.v2, Self::read_u64(&stripe[8..16]));
        self.v3 = Self::round(self.v3, Self::read_u64(&stripe[16..24]));
        self.v4 = Self::round(self.v4, Self::read_u64(&stripe[24..32]));
    }

    pub fn update(&mut self, mut input: &[u8]) {
        self.total_len = self.total_len.wrapping_add(input.len() as u64);
        if self.mem_len + input.len() < 32 {
            self.mem[self.mem_len..self.mem_len + input.len()].copy_from_slice(input);
            self.mem_len += input.len();
            return;
        }
        if self.mem_len > 0 {
            let fill = 32 - self.mem_len;
            self.mem[self.mem_len..32].copy_from_slice(&input[..fill]);
            let stripe = self.mem;
            self.process_stripe(&stripe);
            input = &input[fill..];
            self.mem_len = 0;
        }
        while input.len() >= 32 {
            self.process_stripe(&input[..32]);
            input = &input[32..];
        }
        if !input.is_empty() {
            self.mem[..input.len()].copy_from_slice(input);
            self.mem_len = input.len();
        }
    }

    pub fn finalize(&self) -> u64 {
        let mut h = if self.total_len >= 32 {
            let mut acc = self
                .v1
                .rotate_left(1)
                .wrapping_add(self.v2.rotate_left(7))
                .wrapping_add(self.v3.rotate_left(12))
                .wrapping_add(self.v4.rotate_left(18));
            acc = Self::merge_round(acc, self.v1);
            acc = Self::merge_round(acc, self.v2);
            acc = Self::merge_round(acc, self.v3);
            acc = Self::merge_round(acc, self.v4);
            acc
        } else {
            self.seed.wrapping_add(Self::P5)
        };
        h = h.wrapping_add(self.total_len);

        let mut rest = &self.mem[..self.mem_len];
        while rest.len() >= 8 {
            let k1 = Self::round(0, Self::read_u64(rest));
            h ^= k1;
            h = h.rotate_left(27).wrapping_mul(Self::P1).wrapping_add(Self::P4);
            rest = &rest[8..];
        }
        if rest.len() >= 4 {
            h ^= Self::read_u32(rest).wrapping_mul(Self::P1);
            h = h.rotate_left(23).wrapping_mul(Self::P2).wrapping_add(Self::P3);
            rest = &rest[4..];
        }
        for &b in rest {
            h ^= (b as u64).wrapping_mul(Self::P5);
            h = h.rotate_left(11).wrapping_mul(Self::P1);
        }

        h ^= h >> 33;
        h = h.wrapping_mul(Self::P2);
        h ^= h >> 29;
        h = h.wrapping_mul(Self::P3);
        h ^= h >> 32;
        h
    }
}
