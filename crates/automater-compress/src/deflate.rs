//! Pure-Rust RFC 1951 (DEFLATE), RFC 1950 (zlib), and RFC 1952 (GZIP) encoder & decoder,
//! including persistent multi-chunk zlib stream decompression for RFB/VNC and multi-member GZIP.

use std::io::{self, Read, Write};

use crate::hash::{crc32, Adler32};

const MAX_BITS: usize = 15;
const WINDOW_SIZE: usize = 32_768;

#[derive(Clone)]
struct HuffmanTable {
    counts: [u16; MAX_BITS + 1],
    symbols: Vec<u16>,
}

impl HuffmanTable {
    fn from_lengths(lengths: &[u8]) -> io::Result<Self> {
        let mut counts = [0u16; MAX_BITS + 1];
        for &len in lengths {
            if len as usize > MAX_BITS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "deflate huffman code length > 15",
                ));
            }
            if len > 0 {
                counts[len as usize] += 1;
            }
        }

        let mut offsets = [0u16; MAX_BITS + 1];
        let mut left = 1i32;
        for bits in 1..=MAX_BITS {
            left <<= 1;
            left -= counts[bits] as i32;
            if left < 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "oversubscribed deflate huffman tree",
                ));
            }
            offsets[bits] = offsets[bits - 1] + counts[bits - 1];
        }
        // offsets[bits] currently shifted by 1; recompute exact offsets:
        let mut total = 0u16;
        for bits in 1..=MAX_BITS {
            offsets[bits] = total;
            total += counts[bits];
        }

        let mut symbols = vec![0u16; total as usize];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[len as usize] as usize;
                offsets[len as usize] += 1;
                symbols[idx] = sym as u16;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn fixed_litlen() -> Self {
        let mut lengths = [0u8; 288];
        lengths[0..=143].fill(8);
        lengths[144..=255].fill(9);
        lengths[256..=279].fill(7);
        lengths[280..=287].fill(8);
        Self::from_lengths(&lengths).unwrap()
    }

    fn fixed_dist() -> Self {
        let lengths = [5u8; 32];
        Self::from_lengths(&lengths).unwrap()
    }

    fn decode<R: BitSource>(&self, bits: &mut R) -> io::Result<u16> {
        let mut code = 0i32;
        let mut first = 0i32;
        let mut index = 0i32;
        for len in 1..=MAX_BITS {
            code |= bits.read_bits(1)? as i32;
            let count = self.counts[len] as i32;
            if code - count < first {
                let pos = (index + (code - first)) as usize;
                return self.symbols.get(pos).copied().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid deflate symbol")
                });
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid deflate huffman code",
        ))
    }
}

trait BitSource {
    fn read_bits(&mut self, n: u8) -> io::Result<u32>;
    fn align_byte(&mut self);
    fn read_aligned_bytes(&mut self, out: &mut [u8]) -> io::Result<()>;
}

struct SliceBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bit_cnt: u8,
}

impl<'a> SliceBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn ensure(&mut self, n: u8) -> io::Result<()> {
        while self.bit_cnt < n {
            if self.pos >= self.data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF in deflate stream",
                ));
            }
            self.bit_buf |= (self.data[self.pos] as u64) << self.bit_cnt;
            self.pos += 1;
            self.bit_cnt += 8;
        }
        Ok(())
    }
}

impl BitSource for SliceBitReader<'_> {
    fn read_bits(&mut self, n: u8) -> io::Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure(n)?;
        let val = (self.bit_buf & ((1u64 << n) - 1)) as u32;
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let drop_bits = self.bit_cnt % 8;
        self.bit_buf >>= drop_bits;
        self.bit_cnt -= drop_bits;
    }

    fn read_aligned_bytes(&mut self, out: &mut [u8]) -> io::Result<()> {
        self.align_byte();
        let mut idx = 0;
        while idx < out.len() && self.bit_cnt >= 8 {
            out[idx] = (self.bit_buf & 0xFF) as u8;
            self.bit_buf >>= 8;
            self.bit_cnt -= 8;
            idx += 1;
        }
        let rem = out.len() - idx;
        if rem > 0 {
            if self.pos + rem > self.data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF in stored deflate block",
                ));
            }
            out[idx..].copy_from_slice(&self.data[self.pos..self.pos + rem]);
            self.pos += rem;
        }
        Ok(())
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
    131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CL_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn read_dynamic_tables<R: BitSource>(bits: &mut R) -> io::Result<(HuffmanTable, HuffmanTable)> {
    let hlit = bits.read_bits(5)? as usize + 257;
    let hdist = bits.read_bits(5)? as usize + 1;
    let hclen = bits.read_bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid dynamic deflate table header",
        ));
    }
    let mut cl_lengths = [0u8; 19];
    for i in 0..hclen {
        cl_lengths[CL_ORDER[i]] = bits.read_bits(3)? as u8;
    }
    let cl_table = HuffmanTable::from_lengths(&cl_lengths)?;
    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = cl_table.decode(bits)?;
        match sym {
            0..=15 => lengths.push(sym as u8),
            16 => {
                let prev = *lengths.last().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "repeat code 16 at start")
                })?;
                let repeat = bits.read_bits(2)? as usize + 3;
                for _ in 0..repeat {
                    lengths.push(prev);
                }
            }
            17 => {
                let repeat = bits.read_bits(3)? as usize + 3;
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = bits.read_bits(7)? as usize + 11;
                lengths.resize(lengths.len() + repeat, 0);
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid code-length symbol",
                ));
            }
        }
    }
    if lengths.len() != total {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "dynamic deflate code lengths overflow",
        ));
    }
    if lengths.get(256).copied().unwrap_or(0) == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "dynamic deflate table missing end-of-block symbol 256",
        ));
    }
    let litlen = HuffmanTable::from_lengths(&lengths[..hlit])?;
    let dist = HuffmanTable::from_lengths(&lengths[hlit..])?;
    Ok((litlen, dist))
}

const DEFAULT_MAX_DEFLATE_OUTPUT: usize = 256 * 1024 * 1024;

fn decode_block_stream(
    bits: &mut SliceBitReader<'_>,
    out: &mut Vec<u8>,
    window: Option<&mut Vec<u8>>,
    max_output_bytes: usize,
) -> io::Result<bool> {
    let bfinal = bits.read_bits(1)? != 0;
    let btype = bits.read_bits(2)?;
    match btype {
        0 => {
            let mut hdr = [0u8; 4];
            bits.read_aligned_bytes(&mut hdr)?;
            let len = u16::from_le_bytes([hdr[0], hdr[1]]);
            let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
            if len != !nlen {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "deflate stored block length complement mismatch",
                ));
            }
            let start = out.len();
            if start.saturating_add(len as usize) > max_output_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "deflate decoded output exceeds configured limit",
                ));
            }
            out.resize(start + len as usize, 0);
            bits.read_aligned_bytes(&mut out[start..])?;
            if let Some(w) = window {
                push_window(w, &out[start..]);
            }
        }
        1 | 2 => {
            let (litlen, dist) = if btype == 1 {
                (HuffmanTable::fixed_litlen(), HuffmanTable::fixed_dist())
            } else {
                read_dynamic_tables(bits)?
            };
            let mut win = window;
            loop {
                let sym = litlen.decode(bits)?;
                if sym < 256 {
                    if out.len() >= max_output_bytes {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "deflate decoded output exceeds configured limit",
                        ));
                    }
                    let b = sym as u8;
                    out.push(b);
                    if let Some(w) = win.as_deref_mut() {
                        push_window(w, &[b]);
                    }
                } else if sym == 256 {
                    break;
                } else {
                    let l_idx = (sym - 257) as usize;
                    if l_idx >= LEN_BASE.len() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid deflate length symbol",
                        ));
                    }
                    let length =
                        LEN_BASE[l_idx] as usize + bits.read_bits(LEN_EXTRA[l_idx])? as usize;
                    let d_sym = dist.decode(bits)? as usize;
                    if d_sym >= DIST_BASE.len() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid deflate distance symbol",
                        ));
                    }
                    let distance =
                        DIST_BASE[d_sym] as usize + bits.read_bits(DIST_EXTRA[d_sym])? as usize;
                    if out.len().saturating_add(length) > max_output_bytes {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "deflate decoded output exceeds configured limit",
                        ));
                    }
                    if let Some(w) = win.as_deref_mut() {
                        if distance == 0 || distance > w.len() {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "deflate back-reference beyond window",
                            ));
                        }
                        for _ in 0..length {
                            let b = w[w.len() - distance];
                            out.push(b);
                            push_window(w, &[b]);
                        }
                    } else {
                        if distance == 0 || distance > out.len() {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "deflate back-reference before output start",
                            ));
                        }
                        for _ in 0..length {
                            let b = out[out.len() - distance];
                            out.push(b);
                        }
                    }
                }
            }
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "reserved deflate block type 3",
            ));
        }
    }
    Ok(bfinal)
}

fn push_window(win: &mut Vec<u8>, bytes: &[u8]) {
    win.extend_from_slice(bytes);
    if win.len() > WINDOW_SIZE * 2 {
        let drop = win.len() - WINDOW_SIZE;
        win.drain(..drop);
    }
}

pub fn deflate_decompress(input: &[u8]) -> io::Result<Vec<u8>> {
    deflate_decompress_with_limit(input, DEFAULT_MAX_DEFLATE_OUTPUT)
}

pub fn deflate_decompress_with_limit(input: &[u8], max_output_bytes: usize) -> io::Result<Vec<u8>> {
    let mut bits = SliceBitReader::new(input);
    let mut out = Vec::new();
    loop {
        if decode_block_stream(&mut bits, &mut out, None, max_output_bytes)? {
            break;
        }
    }
    Ok(out)
}

pub fn zlib_decompress(input: &[u8]) -> io::Result<Vec<u8>> {
    zlib_decompress_with_limit(input, DEFAULT_MAX_DEFLATE_OUTPUT)
}

pub fn zlib_decompress_with_limit(input: &[u8], max_output_bytes: usize) -> io::Result<Vec<u8>> {
    if input.len() < 6 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "zlib stream too short",
        ));
    }
    let cmf = input[0];
    let flg = input[1];
    if (cmf & 0x0F) != 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported zlib compression method",
        ));
    }
    if (cmf >> 4) > 7 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid zlib window size (CINFO > 7)",
        ));
    }
    if ((cmf as u16) * 256 + (flg as u16)) % 31 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid zlib header FCHECK",
        ));
    }
    if (flg & 0x20) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "zlib preset dictionary (FDICT) is not supported",
        ));
    }
    let offset = 2usize;
    let mut bits = SliceBitReader::new(&input[offset..]);
    let mut out = Vec::new();
    loop {
        if decode_block_stream(&mut bits, &mut out, None, max_output_bytes)? {
            break;
        }
    }
    bits.align_byte();
    let mut csum_bytes = [0u8; 4];
    bits.read_aligned_bytes(&mut csum_bytes)?;
    let expected = u32::from_be_bytes(csum_bytes);
    let actual = crate::hash::adler32(&out);
    if actual != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("zlib adler32 mismatch: expected {expected:#010x}, got {actual:#010x}"),
        ));
    }
    Ok(out)
}

/// Persistent RFC 1950 zlib stream decoder across Z_SYNC_FLUSH boundaries (used by RFB/VNC).
pub struct ZlibStreamDecoder {
    header_parsed: bool,
    window: Vec<u8>,
    finished: bool,
    adler: Adler32,
    max_chunk_output_bytes: usize,
}

impl Default for ZlibStreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ZlibStreamDecoder {
    pub fn new() -> Self {
        Self::with_max_chunk_output(64 * 1024 * 1024)
    }

    pub fn with_max_chunk_output(max_chunk_output_bytes: usize) -> Self {
        Self {
            header_parsed: false,
            window: Vec::with_capacity(WINDOW_SIZE),
            finished: false,
            adler: Adler32::new(),
            max_chunk_output_bytes,
        }
    }

    /// Reset decoder state for reuse on a new RFC 1950 zlib stream without reallocating window capacity.
    pub fn reset(&mut self) {
        self.header_parsed = false;
        self.window.clear();
        self.finished = false;
        self.adler = Adler32::new();
    }

    /// Decompress a Z_SYNC_FLUSH-terminated zlib chunk (or full zlib stream) using persistent window.
    pub fn decompress_chunk(&mut self, chunk: &[u8]) -> io::Result<Vec<u8>> {
        self.decompress_chunk_with_limit(chunk, self.max_chunk_output_bytes)
    }

    pub fn decompress_chunk_with_limit(
        &mut self,
        chunk: &[u8],
        max_output_bytes: usize,
    ) -> io::Result<Vec<u8>> {
        if chunk.is_empty() || self.finished {
            return Ok(Vec::new());
        }
        let mut offset = 0usize;
        if !self.header_parsed {
            if chunk.len() < 2 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated zlib header",
                ));
            }
            let cmf = chunk[0];
            let flg = chunk[1];
            if (cmf & 0x0F) != 8
                || (cmf >> 4) > 7
                || ((cmf as u16) * 256 + (flg as u16)) % 31 != 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid zlib header",
                ));
            }
            if (flg & 0x20) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "zlib preset dictionary (FDICT) is not supported",
                ));
            }
            offset = 2;
            self.header_parsed = true;
        }
        let mut bits = SliceBitReader::new(&chunk[offset..]);
        let mut out = Vec::new();
        while bits.pos < bits.data.len() || bits.bit_cnt >= 3 {
            let bfinal = decode_block_stream(&mut bits, &mut out, Some(&mut self.window), max_output_bytes)?;
            if bfinal {
                self.finished = true;
                break;
            }
            // In Z_SYNC_FLUSH, a zero-length stored block ends right on the byte boundary at chunk end.
            if bits.pos >= bits.data.len() && bits.bit_cnt < 8 {
                break;
            }
        }
        self.adler.update(&out);
        Ok(out)
    }
}

struct BitWriter {
    buf: Vec<u8>,
    bit_buf: u64,
    bit_cnt: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn write_bits(&mut self, val: u32, n: u8) {
        self.bit_buf |= (val as u64) << self.bit_cnt;
        self.bit_cnt += n;
        while self.bit_cnt >= 8 {
            self.buf.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_cnt -= 8;
        }
    }

    fn write_bits_rev(&mut self, val: u16, n: u8) {
        let mut rev = 0u32;
        for i in 0..n {
            if ((val >> i) & 1) != 0 {
                rev |= 1 << (n - 1 - i);
            }
        }
        self.write_bits(rev, n);
    }

    fn align_byte(&mut self) {
        if self.bit_cnt > 0 {
            self.buf.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf = 0;
            self.bit_cnt = 0;
        }
    }
}

fn encode_fixed_litlen(bw: &mut BitWriter, sym: u16) {
    match sym {
        0..=143 => bw.write_bits_rev(0b0011_0000 + sym, 8),
        144..=255 => bw.write_bits_rev(0b1_1001_0000 + (sym - 144), 9),
        256..=279 => bw.write_bits_rev(sym - 256, 7),
        280..=287 => bw.write_bits_rev(0b1100_0000 + (sym - 280), 8),
        _ => unreachable!(),
    }
}

fn find_len_code(len: usize) -> (u16, u8, u32) {
    for i in 0..LEN_BASE.len() {
        let base = LEN_BASE[i] as usize;
        let max = if i + 1 < LEN_BASE.len() {
            LEN_BASE[i + 1] as usize - 1
        } else {
            258
        };
        if len >= base && len <= max {
            return (257 + i as u16, LEN_EXTRA[i], (len - base) as u32);
        }
    }
    (285, 0, 0)
}

fn find_dist_code(dist: usize) -> (u16, u8, u32) {
    for i in 0..DIST_BASE.len() {
        let base = DIST_BASE[i] as usize;
        let max = if i + 1 < DIST_BASE.len() {
            DIST_BASE[i + 1] as usize - 1
        } else {
            32768
        };
        if dist >= base && dist <= max {
            return (i as u16, DIST_EXTRA[i], (dist - base) as u32);
        }
    }
    unreachable!("distance out of 32KiB window")
}

/// Pure-Rust DEFLATE compression (LZ77 hash-chain + fixed Huffman, with stored fallback if smaller).
pub fn deflate_compress(input: &[u8]) -> Vec<u8> {
    if input.is_empty() {
        let mut bw = BitWriter::new();
        bw.write_bits(1, 1); // BFINAL
        bw.write_bits(1, 2); // fixed Huffman
        encode_fixed_litlen(&mut bw, 256);
        bw.align_byte();
        return bw.buf;
    }

    let mut bw = BitWriter::new();
    bw.write_bits(1, 1); // BFINAL
    bw.write_bits(1, 2); // BTYPE = fixed Huffman

    const HASH_BITS: usize = 14;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    let mut head = vec![u32::MAX; HASH_SIZE];
    let mut prev = vec![u32::MAX; input.len()];
    let mut i = 0usize;

    while i < input.len() {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        if i + 3 <= input.len() {
            let h = (((input[i] as usize) << 10)
                ^ ((input[i + 1] as usize) << 5)
                ^ (input[i + 2] as usize))
                & (HASH_SIZE - 1);
            let mut cur = head[h];
            head[h] = i as u32;
            let mut chain = 0usize;
            while cur != u32::MAX && chain < 32 {
                let pos = cur as usize;
                let dist = i - pos;
                if dist > WINDOW_SIZE {
                    break;
                }
                let max_m = (input.len() - i).min(258);
                if max_m >= 3 && input[pos] == input[i] && input[pos + 1] == input[i + 1] {
                    let mut m = 2usize;
                    while m < max_m && input[pos + m] == input[i + m] {
                        m += 1;
                    }
                    if m >= 3 && m > best_len {
                        best_len = m;
                        best_dist = dist;
                        if m == 258 {
                            break;
                        }
                    }
                }
                cur = prev[pos];
                chain += 1;
            }
            if prev.len() > i {
                // Keep prev linked for skipped positions? Already linked at insert below.
            }
        }
        if best_len >= 3 {
            let (lcode, lextra, lval) = find_len_code(best_len);
            encode_fixed_litlen(&mut bw, lcode);
            if lextra > 0 {
                bw.write_bits(lval, lextra);
            }
            let (dcode, dextra, dval) = find_dist_code(best_dist);
            bw.write_bits_rev(dcode, 5);
            if dextra > 0 {
                bw.write_bits(dval, dextra);
            }
            // Insert intermediate positions into hash chain
            for k in 1..best_len {
                let p = i + k;
                if p + 3 <= input.len() {
                    let h = (((input[p] as usize) << 10)
                        ^ ((input[p + 1] as usize) << 5)
                        ^ (input[p + 2] as usize))
                        & (HASH_SIZE - 1);
                    prev[p] = head[h];
                    head[h] = p as u32;
                }
            }
            i += best_len;
        } else {
            encode_fixed_litlen(&mut bw, input[i] as u16);
            if i + 3 <= input.len() {
                let h = (((input[i] as usize) << 10)
                    ^ ((input[i + 1] as usize) << 5)
                    ^ (input[i + 2] as usize))
                    & (HASH_SIZE - 1);
                prev[i] = head[h];
                head[h] = i as u32;
            }
            i += 1;
        }
    }
    encode_fixed_litlen(&mut bw, 256);
    bw.align_byte();

    // If compressed output is bigger than stored blocks, emit stored blocks instead.
    let stored_overhead = 5 * ((input.len() + 65534) / 65535).max(1);
    if bw.buf.len() >= input.len() + stored_overhead {
        let mut stored = Vec::with_capacity(input.len() + stored_overhead);
        let chunks: Vec<&[u8]> = input.chunks(65535).collect();
        for (idx, chunk) in chunks.iter().enumerate() {
            let bfinal = if idx + 1 == chunks.len() { 1u8 } else { 0u8 };
            stored.push(bfinal);
            let len = chunk.len() as u16;
            stored.extend_from_slice(&len.to_le_bytes());
            stored.extend_from_slice(&(!len).to_le_bytes());
            stored.extend_from_slice(chunk);
        }
        return stored;
    }

    bw.buf
}

pub fn zlib_compress(input: &[u8]) -> Vec<u8> {
    let deflated = deflate_compress(input);
    let mut out = Vec::with_capacity(2 + deflated.len() + 4);
    out.push(0x78); // CMF: 32K window, DEFLATE
    out.push(0x9C); // FLG: default compression, FCHECK valid (0x789C % 31 == 0)
    out.extend_from_slice(&deflated);
    out.extend_from_slice(&crate::hash::adler32(input).to_be_bytes());
    out
}

pub struct DeflateDecoder<R: Read> {
    reader: R,
    decoded: Option<Vec<u8>>,
    pos: usize,
    max_output_bytes: usize,
}

impl<R: Read> DeflateDecoder<R> {
    pub fn new(reader: R) -> Self {
        Self::with_max_output(reader, DEFAULT_MAX_DEFLATE_OUTPUT)
    }

    pub fn with_max_output(reader: R, max_output_bytes: usize) -> Self {
        Self {
            reader,
            decoded: None,
            pos: 0,
            max_output_bytes,
        }
    }

    /// Replace the underlying reader and reset decoder state (`flate2` 1.2.0 parity).
    pub fn reset(&mut self, reader: R) -> R {
        self.decoded = None;
        self.pos = 0;
        std::mem::replace(&mut self.reader, reader)
    }
}

impl<R: Read> Read for DeflateDecoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.decoded.is_none() {
            let mut raw = Vec::new();
            self.reader.read_to_end(&mut raw)?;
            self.decoded = Some(deflate_decompress_with_limit(&raw, self.max_output_bytes)?);
        }
        let data = self.decoded.as_ref().unwrap();
        let avail = data.len().saturating_sub(self.pos);
        let n = avail.min(buf.len());
        buf[..n].copy_from_slice(&data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

/// Pure-Rust RFC 1952 GZIP encoder (single member).
pub fn gzip_compress(input: &[u8]) -> Vec<u8> {
    let deflated = deflate_compress(input);
    let mut out = Vec::with_capacity(10 + deflated.len() + 8);
    // 10-byte RFC 1952 header: ID1=0x1F, ID2=0x8B, CM=8 (deflate), FLG=0, MTIME=0, XFL=0, OS=255
    out.extend_from_slice(&[0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xFF]);
    out.extend_from_slice(&deflated);
    // 8-byte trailer: CRC32 (LE) + ISIZE mod 2^32 (LE)
    out.extend_from_slice(&crc32(input).to_le_bytes());
    out.extend_from_slice(&(input.len() as u32).to_le_bytes());
    out
}

/// Pure-Rust RFC 1952 GZIP decoder supporting all header flags (`FEXTRA`, `FNAME`,
/// `FCOMMENT`, `FHCRC`), strict `CRC32` + `ISIZE` trailer checks, and concatenated multi-member streams.
pub fn gzip_decompress(input: &[u8]) -> io::Result<Vec<u8>> {
    gzip_decompress_with_limit(input, DEFAULT_MAX_DEFLATE_OUTPUT)
}

pub fn gzip_decompress_with_limit(input: &[u8], max_output_bytes: usize) -> io::Result<Vec<u8>> {
    if input.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "empty gzip stream",
        ));
    }

    let mut pos = 0usize;
    let mut out = Vec::new();

    while pos < input.len() {
        let member_header_start = pos;
        if input.len() - pos < 18 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "gzip member too short",
            ));
        }
        if input[pos] != 0x1F || input[pos + 1] != 0x8B {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid gzip magic header",
            ));
        }
        if input[pos + 2] != 8 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported gzip compression method",
            ));
        }
        let flg = input[pos + 3];
        if (flg & 0xE0) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "reserved gzip header flag bits set",
            ));
        }
        pos += 10;

        // FEXTRA (0x04)
        if (flg & 0x04) != 0 {
            if input.len() - pos < 2 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated gzip FEXTRA length",
                ));
            }
            let xlen = u16::from_le_bytes([input[pos], input[pos + 1]]) as usize;
            pos += 2;
            if input.len() - pos < xlen {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated gzip FEXTRA payload",
                ));
            }
            pos += xlen;
        }

        // FNAME (0x08) - NUL-terminated
        if (flg & 0x08) != 0 {
            let Some(nul_rel) = input[pos..].iter().position(|&b| b == 0) else {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unterminated gzip FNAME",
                ));
            };
            pos += nul_rel + 1;
        }

        // FCOMMENT (0x10) - NUL-terminated
        if (flg & 0x10) != 0 {
            let Some(nul_rel) = input[pos..].iter().position(|&b| b == 0) else {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unterminated gzip FCOMMENT",
                ));
            };
            pos += nul_rel + 1;
        }

        // FHCRC (0x02) - 16-bit LE CRC of header bytes up to here
        if (flg & 0x02) != 0 {
            if input.len() - pos < 2 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated gzip FHCRC",
                ));
            }
            let expected_crc16 = u16::from_le_bytes([input[pos], input[pos + 1]]);
            let actual_crc16 = (crc32(&input[member_header_start..pos]) & 0xFFFF) as u16;
            if actual_crc16 != expected_crc16 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "gzip header FHCRC mismatch",
                ));
            }
            pos += 2;
        }

        let member_out_start = out.len();
        let mut bits = SliceBitReader::new(&input[pos..]);
        loop {
            if decode_block_stream(&mut bits, &mut out, None, max_output_bytes)? {
                break;
            }
        }
        bits.align_byte();
        let mut trailer = [0u8; 8];
        bits.read_aligned_bytes(&mut trailer)?;
        let expected_crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
        let expected_isize = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);

        let member_slice = &out[member_out_start..];
        let actual_crc = crc32(member_slice);
        if actual_crc != expected_crc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("gzip crc32 mismatch: expected {expected_crc:#010x}, got {actual_crc:#010x}"),
            ));
        }
        let actual_isize = member_slice.len() as u32;
        if actual_isize != expected_isize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("gzip isize mismatch: expected {expected_isize}, got {actual_isize}"),
            ));
        }

        let consumed = bits.pos - (bits.bit_cnt as usize / 8);
        pos += consumed;
    }

    Ok(out)
}

pub struct GzDecoder<R: Read> {
    reader: R,
    decoded: Option<Vec<u8>>,
    pos: usize,
    max_output_bytes: usize,
}

impl<R: Read> GzDecoder<R> {
    pub fn new(reader: R) -> Self {
        Self::with_max_output(reader, DEFAULT_MAX_DEFLATE_OUTPUT)
    }

    pub fn with_max_output(reader: R, max_output_bytes: usize) -> Self {
        Self {
            reader,
            decoded: None,
            pos: 0,
            max_output_bytes,
        }
    }

    pub fn reset(&mut self, reader: R) -> R {
        self.decoded = None;
        self.pos = 0;
        std::mem::replace(&mut self.reader, reader)
    }
}

impl<R: Read> Read for GzDecoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.decoded.is_none() {
            let mut raw = Vec::new();
            self.reader.read_to_end(&mut raw)?;
            self.decoded = Some(gzip_decompress_with_limit(&raw, self.max_output_bytes)?);
        }
        let data = self.decoded.as_ref().unwrap();
        let avail = data.len().saturating_sub(self.pos);
        let n = avail.min(buf.len());
        buf[..n].copy_from_slice(&data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

pub struct GzEncoder<W: Write> {
    writer: W,
    buf: Vec<u8>,
    finished: bool,
}

impl<W: Write> GzEncoder<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            buf: Vec::new(),
            finished: false,
        }
    }

    pub fn reset(&mut self, mut writer: W) -> io::Result<W> {
        if !self.finished {
            let compressed = gzip_compress(&self.buf);
            self.writer.write_all(&compressed)?;
        }
        self.buf.clear();
        self.finished = false;
        std::mem::swap(&mut self.writer, &mut writer);
        Ok(writer)
    }

    pub fn finish(mut self) -> io::Result<W> {
        if !self.finished {
            let compressed = gzip_compress(&self.buf);
            self.writer.write_all(&compressed)?;
            self.finished = true;
        }
        Ok(self.writer)
    }
}

impl<W: Write> Write for GzEncoder<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

pub struct ZlibEncoder<W: Write> {
    writer: W,
    buf: Vec<u8>,
    finished: bool,
}

impl<W: Write> ZlibEncoder<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            buf: Vec::new(),
            finished: false,
        }
    }

    pub fn finish(mut self) -> io::Result<W> {
        if !self.finished {
            let compressed = zlib_compress(&self.buf);
            self.writer.write_all(&compressed)?;
            self.finished = true;
        }
        Ok(self.writer)
    }
}

impl<W: Write> Write for ZlibEncoder<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}
