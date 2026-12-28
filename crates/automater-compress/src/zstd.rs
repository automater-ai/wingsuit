//! Pure-Rust RFC 8878 Zstandard decoder (`zstd` multi-frame reader & oneshot decode).

use std::io::{self, Read};

use crate::hash::XxHash64;

const ZSTD_MAGIC: u32 = 0xFD2F_B528;
const SKIPPABLE_MAGIC_LOW: u32 = 0x184D_2A50;
const SKIPPABLE_MAGIC_HIGH: u32 = 0x184D_2A5F;
const MAX_WINDOW_SIZE: usize = 128 * 1024 * 1024;
const MAX_BLOCK_SIZE: usize = 128 * 1024;
const DEFAULT_MAX_OUTPUT_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy)]
struct FseEntry {
    symbol: u8,
    num_bits: u8,
    baseline: u16,
}

#[derive(Clone)]
struct FseTable {
    accuracy_log: u8,
    entries: Vec<FseEntry>,
}

impl FseTable {
    fn build(norm: &[i16], accuracy_log: u8) -> io::Result<Self> {
        let table_size = 1usize << accuracy_log;
        let mut entries = vec![
            FseEntry {
                symbol: 0,
                num_bits: 0,
                baseline: 0
            };
            table_size
        ];
        let mut high_threshold = table_size;
        let mut symbol_next = vec![0u16; norm.len()];
        let mut total_check = 0i32;

        for (s, &prob) in norm.iter().enumerate() {
            if prob == -1 {
                high_threshold -= 1;
                entries[high_threshold].symbol = s as u8;
                symbol_next[s] = 1;
                total_check += 1;
            } else if prob > 0 {
                symbol_next[s] = prob as u16;
                total_check += prob as i32;
            }
        }
        if total_check != table_size as i32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "FSE probability sum mismatch",
            ));
        }

        let step = (table_size >> 1) + (table_size >> 3) + 3;
        let mask = table_size - 1;
        let mut pos = 0usize;
        for (s, &prob) in norm.iter().enumerate() {
            if prob <= 0 {
                continue;
            }
            for _ in 0..prob {
                entries[pos].symbol = s as u8;
                pos = (pos + step) & mask;
                while pos >= high_threshold {
                    pos = (pos + step) & mask;
                }
            }
        }
        if pos != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "FSE table spread did not return to 0",
            ));
        }

        for state in 0..table_size {
            let sym = entries[state].symbol as usize;
            let next_state = symbol_next[sym] as usize;
            symbol_next[sym] += 1;
            let num_bits = accuracy_log - (next_state.ilog2() as u8);
            let baseline = ((next_state << num_bits) - table_size) as u16;
            entries[state].num_bits = num_bits;
            entries[state].baseline = baseline;
        }

        Ok(Self {
            accuracy_log,
            entries,
        })
    }

    fn build_rle(symbol: u8) -> Self {
        Self {
            accuracy_log: 0,
            entries: vec![FseEntry {
                symbol,
                num_bits: 0,
                baseline: 0,
            }],
        }
    }
}

/// Sequence FSE decode table with RFC 8878 base values & extra bits.
#[derive(Clone)]
struct SeqFseTable {
    accuracy_log: u8,
    entries: Vec<SeqFseEntry>,
}

#[derive(Clone, Copy)]
struct SeqFseEntry {
    base_value: u32,
    extra_bits: u8,
    num_bits: u8,
    next_baseline: u16,
}

impl SeqFseTable {
    fn from_fse(fse: &FseTable, kind: SeqKind) -> io::Result<Self> {
        let mut entries = Vec::with_capacity(fse.entries.len());
        for e in &fse.entries {
            let (base_value, extra_bits) = kind.code_info(e.symbol)?;
            entries.push(SeqFseEntry {
                base_value,
                extra_bits,
                num_bits: e.num_bits,
                next_baseline: e.baseline,
            });
        }
        Ok(Self {
            accuracy_log: fse.accuracy_log,
            entries,
        })
    }
}

#[derive(Clone, Copy)]
enum SeqKind {
    LitLen,
    Offset,
    MatchLen,
}

impl SeqKind {
    fn max_symbol(self) -> usize {
        match self {
            Self::LitLen => 35,
            Self::Offset => 31,
            Self::MatchLen => 52,
        }
    }

    fn code_info(self, code: u8) -> io::Result<(u32, u8)> {
        match self {
            Self::LitLen => {
                const LL_BASE: [u32; 36] = [
                    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28,
                    32, 40, 48, 64, 128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
                ];
                const LL_BITS: [u8; 36] = [
                    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6,
                    7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
                ];
                let idx = code as usize;
                if idx >= LL_BASE.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid zstd litlen symbol",
                    ));
                }
                Ok((LL_BASE[idx], LL_BITS[idx]))
            }
            Self::Offset => {
                if code > 31 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid zstd offset symbol",
                    ));
                }
                Ok((1u32 << code, code))
            }
            Self::MatchLen => {
                const ML_BASE: [u32; 53] = [
                    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
                    24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67,
                    83, 99, 131, 259, 515, 1027, 2051, 4099, 8195, 16387, 32771, 65539,
                ];
                const ML_BITS: [u8; 53] = [
                    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                    0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14,
                    15, 16,
                ];
                let idx = code as usize;
                if idx >= ML_BASE.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid zstd matchlen symbol",
                    ));
                }
                Ok((ML_BASE[idx], ML_BITS[idx]))
            }
        }
    }
}

fn predefined_ll_table() -> SeqFseTable {
    const DIST: [i16; 36] = [
        4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1,
        1, 1, -1, -1, -1, -1,
    ];
    let fse = FseTable::build(&DIST, 6).unwrap();
    SeqFseTable::from_fse(&fse, SeqKind::LitLen).unwrap()
}

fn predefined_of_table() -> SeqFseTable {
    const DIST: [i16; 29] = [
        1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
    ];
    let fse = FseTable::build(&DIST, 5).unwrap();
    SeqFseTable::from_fse(&fse, SeqKind::Offset).unwrap()
}

fn predefined_ml_table() -> SeqFseTable {
    const DIST: [i16; 53] = [
        1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
        1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
    ];
    let fse = FseTable::build(&DIST, 6).unwrap();
    SeqFseTable::from_fse(&fse, SeqKind::MatchLen).unwrap()
}

/// Forward LSB bit reader (used for FSE distribution headers).
struct FwdBitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_pos: u8,
}

impl<'a> FwdBitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_pos: 0,
        }
    }

    fn peek_u32(&self) -> u32 {
        let mut val = 0u32;
        for i in 0..4 {
            if let Some(&b) = self.data.get(self.byte_pos + i) {
                val |= (b as u32) << (i * 8);
            }
        }
        val >> self.bit_pos
    }

    fn consume(&mut self, bits: u8) -> io::Result<()> {
        let total = self.bit_pos as usize + bits as usize;
        let next_byte = self.byte_pos + (total / 8);
        let next_bit = (total % 8) as u8;
        if next_byte > self.data.len() || (next_byte == self.data.len() && next_bit > 0) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF in FSE table header",
            ));
        }
        self.byte_pos = next_byte;
        self.bit_pos = next_bit;
        Ok(())
    }

    fn bytes_consumed(&self) -> usize {
        self.byte_pos + usize::from(self.bit_pos > 0)
    }
}

fn read_fse_table(data: &[u8], max_sym: usize, max_log: u8) -> io::Result<(FseTable, usize)> {
    if data.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "empty FSE header",
        ));
    }
    let mut br = FwdBitReader::new(data);
    let accuracy_log = (br.peek_u32() & 0x0F) as u8 + 5;
    br.consume(4)?;
    if accuracy_log > max_log {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "FSE accuracy log too large",
        ));
    }
    let mut remaining = (1i32 << accuracy_log) + 1;
    let mut norm = vec![0i16; max_sym + 1];
    let mut sym = 0usize;
    let mut threshold = 1i32 << accuracy_log;
    let mut nb_bits = accuracy_log + 1;

    while remaining > 1 && sym <= max_sym {
        if nb_bits == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "corrupt FSE bit count",
            ));
        }
        let max_val = (2 * threshold - 1) - remaining;
        let low_mask = (1u32 << (nb_bits - 1)) - 1;
        let val = br.peek_u32();
        let small = (val & low_mask) as i32;
        let mut count_raw = if small < max_val {
            br.consume(nb_bits - 1)?;
            small
        } else {
            let full = (val & ((1u32 << nb_bits) - 1)) as i32;
            br.consume(nb_bits)?;
            if full >= threshold {
                full - max_val
            } else {
                full
            }
        };
        count_raw -= 1;
        let prob = count_raw as i16;
        remaining -= prob.abs() as i32;
        norm[sym] = prob;
        sym += 1;

        if prob == 0 {
            loop {
                let repeat = (br.peek_u32() & 0b11) as usize;
                br.consume(2)?;
                let Some(next_sym) = sym.checked_add(repeat) else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "FSE symbol count overflow",
                    ));
                };
                if next_sym > norm.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "FSE symbol count exceeds max_sym",
                    ));
                }
                sym = next_sym;
                if repeat < 3 {
                    break;
                }
            }
        }
        while remaining < threshold && threshold > 1 {
            threshold >>= 1;
            nb_bits -= 1;
        }
    }

    if remaining != 1 || sym > norm.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "corrupt FSE probability distribution",
        ));
    }
    let table = FseTable::build(&norm[..sym], accuracy_log)?;
    Ok((table, br.bytes_consumed()))
}

/// Backward bitstream reader (RFC 8878 §4.2.1 / §4.1.1.3).
struct BwdBitReader<'a> {
    data: &'a [u8],
    bit_container: u64,
    bits_consumed: u32,
    current_byte: usize,
}

impl<'a> BwdBitReader<'a> {
    fn init_checked(data: &'a [u8]) -> io::Result<Self> {
        if data.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty zstd backward bitstream",
            ));
        }
        let last = *data.last().unwrap();
        if last == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing zstd sentinel bit",
            ));
        }
        let high_bit = 7 - last.leading_zeros(); // 0..=7
        let pad_in_last = 8 - high_bit;
        if data.len() >= 8 {
            let start = data.len() - 8;
            Ok(Self {
                data,
                bit_container: u64::from_le_bytes(data[start..start + 8].try_into().unwrap()),
                bits_consumed: pad_in_last,
                current_byte: data.len(),
            })
        } else {
            let mut tmp = [0u8; 8];
            tmp[..data.len()].copy_from_slice(data);
            let pad = (8 - data.len()) as u32 * 8 + pad_in_last;
            Ok(Self {
                data,
                bit_container: u64::from_le_bytes(tmp),
                bits_consumed: pad,
                current_byte: data.len(),
            })
        }
    }

    #[inline]
    fn bits_remaining(&self) -> u32 {
        (self.current_byte.saturating_sub(8) * 8) as u32
            + 64u32.saturating_sub(self.bits_consumed)
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> io::Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        if self.bits_consumed + (n as u32) > 64 {
            self.refill()?;
        }
        let avail_from_top = 64u32.saturating_sub(self.bits_consumed);
        if (n as u32) > avail_from_top {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "zstd bitstream underrun",
            ));
        }
        let shift = 64 - self.bits_consumed - (n as u32);
        let mask = if n == 32 {
            u32::MAX as u64
        } else {
            (1u64 << n) - 1
        };
        let val = ((self.bit_container >> shift) & mask) as u32;
        self.bits_consumed += n as u32;
        Ok(val)
    }

    fn refill(&mut self) -> io::Result<()> {
        if self.current_byte <= 8 {
            // Cannot move window further left; bits remaining are what's in bit_container.
            return Ok(());
        }
        let byte_step = (self.bits_consumed / 8) as usize;
        if byte_step == 0 {
            return Ok(());
        }
        let avail_left = self.current_byte - 8;
        let step = byte_step.min(avail_left);
        self.current_byte -= step;
        self.bits_consumed -= (step * 8) as u32;
        let start = self.current_byte - 8;
        self.bit_container = u64::from_le_bytes(self.data[start..start + 8].try_into().unwrap());
        Ok(())
    }
}

#[derive(Clone)]
struct ZstdHuffman {
    max_bits: u8,
    symbols: Vec<u8>,
    num_bits: Vec<u8>,
}

impl ZstdHuffman {
    fn from_weights(weights: &[u8]) -> io::Result<Self> {
        if weights.is_empty() || weights.len() > 255 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid zstd huffman weight count",
            ));
        }
        let mut sum = 0u32;
        for &w in weights {
            if w > 11 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "zstd huffman weight exceeds 11",
                ));
            }
            if w > 0 {
                sum = sum
                    .checked_add(1u32 << (w - 1))
                    .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "zstd huffman weight sum overflow"))?;
            }
        }
        if sum == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty zstd huffman weight table",
            ));
        }
        let max_bits = (32 - sum.leading_zeros()) as u8;
        if max_bits == 0 || max_bits > 11 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zstd huffman max_bits exceeds 11",
            ));
        }
        let total = 1u32 << max_bits;
        let rem = total - sum;
        if rem == 0 || !rem.is_power_of_two() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid zstd huffman weight sum",
            ));
        }
        let last_weight = (rem.trailing_zeros() + 1) as u8;
        if last_weight > max_bits {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid zstd huffman last weight",
            ));
        }

        let mut all_weights = weights.to_vec();
        all_weights.push(last_weight);

        let mut bit_lengths = vec![0u8; all_weights.len()];
        let mut rank_count = [0u32; 16];
        for (i, &w) in all_weights.iter().enumerate() {
            if w > 0 {
                let nb = max_bits + 1 - w;
                if nb == 0 || nb > 15 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "zstd huffman code bit length out of range",
                    ));
                }
                bit_lengths[i] = nb;
                rank_count[nb as usize] += 1;
            }
        }

        let table_size = 1usize << max_bits;
        let mut symbols = vec![0u8; table_size];
        let mut num_bits = vec![0u8; table_size];

        // Fill table from longest code to shortest per RFC 8878 §4.2.1.3
        let mut idx = 0usize;
        for nb in (1..=max_bits).rev() {
            let span = 1usize << (max_bits - nb);
            for (sym, &len) in bit_lengths.iter().enumerate() {
                if len == nb {
                    if idx + span > table_size {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "zstd huffman table overflow",
                        ));
                    }
                    for _ in 0..span {
                        symbols[idx] = sym as u8;
                        num_bits[idx] = nb;
                        idx += 1;
                    }
                }
            }
        }
        if idx != table_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incomplete zstd huffman table",
            ));
        }

        Ok(Self {
            max_bits,
            symbols,
            num_bits,
        })
    }

    fn decode_stream(&self, src: &[u8], expected_len: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(expected_len.min(MAX_BLOCK_SIZE));
        let mask = (1u32 << self.max_bits) - 1;
        let mut br2 = BwdBitReader::init_checked(src)?;
        while out.len() < expected_len {
            let total_avail = br2.bits_remaining();
            if total_avail == 0 {
                break;
            }
            if br2.bits_consumed + (self.max_bits as u32) > 64 {
                br2.refill()?;
            }
            let avail_now = (64 - br2.bits_consumed).min(total_avail);
            let idx = if avail_now >= self.max_bits as u32 {
                let shift = 64 - br2.bits_consumed - (self.max_bits as u32);
                ((br2.bit_container >> shift) & (mask as u64)) as usize
            } else {
                let shift = 64 - br2.bits_consumed - avail_now;
                let raw = (br2.bit_container >> shift) & ((1u64 << avail_now) - 1);
                (raw << (self.max_bits as u32 - avail_now)) as usize
            };
            let sym = self.symbols[idx];
            let nb = self.num_bits[idx];
            if nb == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid zero-length zstd huffman code",
                ));
            }
            if (nb as u32) > avail_now {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated zstd huffman stream",
                ));
            }
            br2.bits_consumed += nb as u32;
            out.push(sym);
        }
        if out.len() != expected_len {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zstd huffman stream length mismatch",
            ));
        }
        Ok(out)
    }
}

fn parse_huffman_table(data: &[u8]) -> io::Result<(ZstdHuffman, usize)> {
    if data.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "empty zstd huffman header",
        ));
    }
    let header_byte = data[0];
    let mut weights = Vec::new();
    let consumed;
    if header_byte < 128 {
        let comp_len = header_byte as usize;
        if data.len() < 1 + comp_len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated FSE-compressed huffman weights",
            ));
        }
        let comp = &data[1..1 + comp_len];
        let (fse, hdr_len) = read_fse_table(comp, 12, 6)?;
        let mut br = BwdBitReader::init_checked(&comp[hdr_len..])?;
        let mut s1 = br.read_bits(fse.accuracy_log)? as usize;
        let mut s2 = br.read_bits(fse.accuracy_log)? as usize;
        loop {
            if weights.len() >= 255 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "too many FSE-compressed huffman weights",
                ));
            }
            let e1 = fse.entries[s1];
            weights.push(e1.symbol);
            let avail1 = br.bits_remaining();
            if avail1 < e1.num_bits as u32 {
                if weights.len() >= 255 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "too many FSE-compressed huffman weights",
                    ));
                }
                weights.push(fse.entries[s2].symbol);
                break;
            }
            let bits1 = br.read_bits(e1.num_bits)? as u16;
            s1 = (e1.baseline + bits1) as usize;
            if s1 >= fse.entries.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FSE weight state out of bounds",
                ));
            }

            if weights.len() >= 255 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "too many FSE-compressed huffman weights",
                ));
            }
            let e2 = fse.entries[s2];
            weights.push(e2.symbol);
            let avail2 = br.bits_remaining();
            if avail2 < e2.num_bits as u32 {
                if weights.len() >= 255 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "too many FSE-compressed huffman weights",
                    ));
                }
                weights.push(fse.entries[s1].symbol);
                break;
            }
            let bits2 = br.read_bits(e2.num_bits)? as u16;
            s2 = (e2.baseline + bits2) as usize;
            if s2 >= fse.entries.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "FSE weight state out of bounds",
                ));
            }
        }
        consumed = 1 + comp_len;
    } else {
        let num_syms = (header_byte - 127) as usize;
        let num_bytes = (num_syms + 1) / 2;
        if data.len() < 1 + num_bytes {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated direct huffman weights",
            ));
        }
        for i in 0..num_syms {
            let b = data[1 + i / 2];
            let w = if i % 2 == 0 { b >> 4 } else { b & 0x0F };
            weights.push(w);
        }
        consumed = 1 + num_bytes;
    }
    Ok((ZstdHuffman::from_weights(&weights)?, consumed))
}

struct FrameState {
    huffman: Option<ZstdHuffman>,
    ll_table: Option<SeqFseTable>,
    of_table: Option<SeqFseTable>,
    ml_table: Option<SeqFseTable>,
    rep_offsets: [usize; 3],
    window: Vec<u8>,
    window_size: usize,
}

impl FrameState {
    fn new(window_size: usize) -> Self {
        Self {
            huffman: None,
            ll_table: None,
            of_table: None,
            ml_table: None,
            rep_offsets: [1, 4, 8],
            window: Vec::new(),
            window_size,
        }
    }

    fn push_output(&mut self, bytes: &[u8]) {
        self.window.extend_from_slice(bytes);
        if self.window.len() > self.window_size * 2 {
            let excess = self.window.len() - self.window_size;
            self.window.drain(..excess);
        }
    }
}

fn decode_literals(data: &[u8], state: &mut FrameState) -> io::Result<(Vec<u8>, usize)> {
    if data.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "missing literals header",
        ));
    }
    let lit_type = data[0] & 0b11;
    let size_format = (data[0] >> 2) & 0b11;
    match lit_type {
        0 | 1 => {
            // Raw or RLE
            let (regen_size, hdr_len) = match size_format {
                0 | 2 => ((data[0] >> 3) as usize, 1usize),
                1 => {
                    if data.len() < 2 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "truncated raw/rle literals header",
                        ));
                    }
                    let sz = ((data[0] as usize) >> 4) | ((data[1] as usize) << 4);
                    (sz, 2)
                }
                3 => {
                    if data.len() < 3 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "truncated raw/rle literals header",
                        ));
                    }
                    let sz = ((data[0] as usize) >> 4)
                        | ((data[1] as usize) << 4)
                        | ((data[2] as usize) << 12);
                    (sz, 3)
                }
                _ => unreachable!(),
            };
            if lit_type == 0 {
                if data.len() < hdr_len + regen_size {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated raw literals",
                    ));
                }
                Ok((
                    data[hdr_len..hdr_len + regen_size].to_vec(),
                    hdr_len + regen_size,
                ))
            } else {
                if data.len() < hdr_len + 1 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated RLE literals",
                    ));
                }
                Ok((vec![data[hdr_len]; regen_size], hdr_len + 1))
            }
        }
        2 | 3 => {
            // Compressed or Treeless
            let (streams, regen_size, comp_size, hdr_len) = match size_format {
                0 | 1 => {
                    if data.len() < 3 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "truncated compressed literals header",
                        ));
                    }
                    let v = (data[0] as usize)
                        | ((data[1] as usize) << 8)
                        | ((data[2] as usize) << 16);
                    let regen = (v >> 4) & 0x3FF;
                    let comp = (v >> 14) & 0x3FF;
                    (if size_format == 0 { 1 } else { 4 }, regen, comp, 3)
                }
                2 => {
                    if data.len() < 4 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "truncated compressed literals header",
                        ));
                    }
                    let v = (data[0] as usize)
                        | ((data[1] as usize) << 8)
                        | ((data[2] as usize) << 16)
                        | ((data[3] as usize) << 24);
                    let regen = (v >> 4) & 0x3FFF;
                    let comp = (v >> 18) & 0x3FFF;
                    (4, regen, comp, 4)
                }
                3 => {
                    if data.len() < 5 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "truncated compressed literals header",
                        ));
                    }
                    let v = (data[0] as u64)
                        | ((data[1] as u64) << 8)
                        | ((data[2] as u64) << 16)
                        | ((data[3] as u64) << 24)
                        | ((data[4] as u64) << 32);
                    let regen = ((v >> 4) & 0x3_FFFF) as usize;
                    let comp = ((v >> 22) & 0x3_FFFF) as usize;
                    (4, regen, comp, 5)
                }
                _ => unreachable!(),
            };
            if data.len() < hdr_len + comp_size {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated compressed literals payload",
                ));
            }
            let payload = &data[hdr_len..hdr_len + comp_size];
            let mut off = 0usize;
            if lit_type == 2 {
                let (huff, used) = parse_huffman_table(payload)?;
                state.huffman = Some(huff);
                off = used;
            }
            let huff = state.huffman.as_ref().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "treeless literals without previous huffman table",
                )
            })?;
            let streams_data = &payload[off..];
            let lits = if streams == 1 {
                if regen_size > MAX_BLOCK_SIZE {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "zstd literals exceed max block size",
                    ));
                }
                huff.decode_stream(streams_data, regen_size)?
            } else {
                if regen_size < 6 || regen_size > MAX_BLOCK_SIZE {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid 4-stream zstd literals size",
                    ));
                }
                if streams_data.len() < 6 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated 4-stream jump table",
                    ));
                }
                let s1_len = u16::from_le_bytes([streams_data[0], streams_data[1]]) as usize;
                let s2_len = u16::from_le_bytes([streams_data[2], streams_data[3]]) as usize;
                let s3_len = u16::from_le_bytes([streams_data[4], streams_data[5]]) as usize;
                let rest = &streams_data[6..];
                if s1_len + s2_len + s3_len > rest.len() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid 4-stream jump table lengths",
                    ));
                }
                let s1 = &rest[..s1_len];
                let s2 = &rest[s1_len..s1_len + s2_len];
                let s3 = &rest[s1_len + s2_len..s1_len + s2_len + s3_len];
                let s4 = &rest[s1_len + s2_len + s3_len..];
                let q = (regen_size + 3) / 4;
                let Some(l4) = regen_size.checked_sub(3 * q) else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid 4-stream regenerated literals size",
                    ));
                };
                let mut out = Vec::with_capacity(regen_size);
                out.extend_from_slice(&huff.decode_stream(s1, q)?);
                out.extend_from_slice(&huff.decode_stream(s2, q)?);
                out.extend_from_slice(&huff.decode_stream(s3, q)?);
                out.extend_from_slice(&huff.decode_stream(s4, l4)?);
                out
            };
            Ok((lits, hdr_len + comp_size))
        }
        _ => unreachable!(),
    }
}

fn select_seq_table(
    mode: u8,
    data: &[u8],
    pos: &mut usize,
    kind: SeqKind,
    prev: &mut Option<SeqFseTable>,
    predefined: fn() -> SeqFseTable,
    max_log: u8,
) -> io::Result<SeqFseTable> {
    match mode {
        0 => {
            let t = predefined();
            *prev = Some(t.clone());
            Ok(t)
        }
        1 => {
            if *pos >= data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated RLE sequence symbol",
                ));
            }
            let sym = data[*pos];
            *pos += 1;
            let fse = FseTable::build_rle(sym);
            let t = SeqFseTable::from_fse(&fse, kind)?;
            *prev = Some(t.clone());
            Ok(t)
        }
        2 => {
            let (fse, used) = read_fse_table(&data[*pos..], kind.max_symbol(), max_log)?;
            *pos += used;
            let t = SeqFseTable::from_fse(&fse, kind)?;
            *prev = Some(t.clone());
            Ok(t)
        }
        3 => prev.clone().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "repeat sequence mode without previous table",
            )
        }),
        _ => unreachable!(),
    }
}

fn decode_compressed_block(block_data: &[u8], state: &mut FrameState) -> io::Result<Vec<u8>> {
    let (literals, lit_used) = decode_literals(block_data, state)?;
    let seq_data = &block_data[lit_used..];
    if seq_data.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "missing sequences section",
        ));
    }
    let mut pos = 0usize;
    let first = seq_data[pos] as usize;
    pos += 1;
    let num_sequences = if first == 0 {
        0
    } else if first < 128 {
        first
    } else if first < 255 {
        if pos >= seq_data.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated sequence count",
            ));
        }
        let v = ((first - 128) << 8) + seq_data[pos] as usize;
        pos += 1;
        v
    } else {
        if pos + 2 > seq_data.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated sequence count",
            ));
        }
        let v = u16::from_le_bytes([seq_data[pos], seq_data[pos + 1]]) as usize + 0x7F00;
        pos += 2;
        v
    };

    if num_sequences == 0 {
        state.push_output(&literals);
        return Ok(literals);
    }
    if pos >= seq_data.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "missing sequence compression modes",
        ));
    }
    let modes = seq_data[pos];
    pos += 1;
    let ll_mode = (modes >> 6) & 0b11;
    let of_mode = (modes >> 4) & 0b11;
    let ml_mode = (modes >> 2) & 0b11;
    if (modes & 0b11) != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "reserved bits set in sequence modes",
        ));
    }

    let ll_table = select_seq_table(
        ll_mode,
        seq_data,
        &mut pos,
        SeqKind::LitLen,
        &mut state.ll_table,
        predefined_ll_table,
        9,
    )?;
    let of_table = select_seq_table(
        of_mode,
        seq_data,
        &mut pos,
        SeqKind::Offset,
        &mut state.of_table,
        predefined_of_table,
        8,
    )?;
    let ml_table = select_seq_table(
        ml_mode,
        seq_data,
        &mut pos,
        SeqKind::MatchLen,
        &mut state.ml_table,
        predefined_ml_table,
        9,
    )?;

    let mut br = BwdBitReader::init_checked(&seq_data[pos..])?;
    let mut ll_state = br.read_bits(ll_table.accuracy_log)? as usize;
    let mut of_state = br.read_bits(of_table.accuracy_log)? as usize;
    let mut ml_state = br.read_bits(ml_table.accuracy_log)? as usize;

    let mut block_out = Vec::with_capacity(literals.len());
    let mut lit_cursor = 0usize;

    for seq_idx in 0..num_sequences {
        let ll_e = ll_table.entries[ll_state];
        let of_e = of_table.entries[of_state];
        let ml_e = ml_table.entries[ml_state];

        let of_raw = of_e.base_value as usize + br.read_bits(of_e.extra_bits)? as usize;
        let ml = ml_e.base_value as usize + br.read_bits(ml_e.extra_bits)? as usize;
        let ll = ll_e.base_value as usize + br.read_bits(ll_e.extra_bits)? as usize;

        if lit_cursor + ll > literals.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zstd literal length exceeds available literals",
            ));
        }
        if block_out.len().saturating_add(ll) > MAX_BLOCK_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zstd decompressed block > 128 KiB",
            ));
        }
        let lit_slice = &literals[lit_cursor..lit_cursor + ll];
        lit_cursor += ll;
        block_out.extend_from_slice(lit_slice);
        state.push_output(lit_slice);

        // Offset update (RFC 8878 §3.1.1.5)
        let offset = if of_raw > 3 {
            let off = of_raw - 3;
            state.rep_offsets[2] = state.rep_offsets[1];
            state.rep_offsets[1] = state.rep_offsets[0];
            state.rep_offsets[0] = off;
            off
        } else {
            let idx = if ll == 0 { of_raw } else { of_raw - 1 };
            let off = if idx < 3 {
                state.rep_offsets[idx]
            } else {
                state.rep_offsets[0] - 1
            };
            if idx == 1 {
                state.rep_offsets.swap(0, 1);
            } else if idx == 2 {
                let tmp = state.rep_offsets[2];
                state.rep_offsets[2] = state.rep_offsets[1];
                state.rep_offsets[1] = state.rep_offsets[0];
                state.rep_offsets[0] = tmp;
            } else if idx == 3 {
                state.rep_offsets[2] = state.rep_offsets[1];
                state.rep_offsets[1] = state.rep_offsets[0];
                state.rep_offsets[0] = off;
            }
            off
        };

        if offset == 0 || offset > state.window.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zstd match offset exceeds history window",
            ));
        }
        if block_out.len().saturating_add(ml) > MAX_BLOCK_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zstd decompressed block > 128 KiB",
            ));
        }
        for _ in 0..ml {
            let b = state.window[state.window.len() - offset];
            block_out.push(b);
            state.push_output(&[b]);
        }

        if seq_idx + 1 < num_sequences {
            ll_state = ll_e.next_baseline as usize + br.read_bits(ll_e.num_bits)? as usize;
            ml_state = ml_e.next_baseline as usize + br.read_bits(ml_e.num_bits)? as usize;
            of_state = of_e.next_baseline as usize + br.read_bits(of_e.num_bits)? as usize;
        }
    }

    if lit_cursor < literals.len() {
        let tail = &literals[lit_cursor..];
        if block_out.len().saturating_add(tail.len()) > MAX_BLOCK_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "zstd decompressed block > 128 KiB",
            ));
        }
        block_out.extend_from_slice(tail);
        state.push_output(tail);
    }

    if block_out.len() > MAX_BLOCK_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "zstd decompressed block > 128 KiB",
        ));
    }

    Ok(block_out)
}

/// Decode one or more concatenated RFC 8878 Zstandard frames (including skippable frames).
pub fn decode_all(input: &[u8]) -> io::Result<Vec<u8>> {
    decode_all_with_limit(input, MAX_WINDOW_SIZE, DEFAULT_MAX_OUTPUT_BYTES)
}

pub fn decode_all_with_max_window(input: &[u8], max_window_bytes: usize) -> io::Result<Vec<u8>> {
    decode_all_with_limit(input, max_window_bytes, DEFAULT_MAX_OUTPUT_BYTES)
}

pub fn decode_all_with_limit(
    input: &[u8],
    max_window_bytes: usize,
    max_output_bytes: usize,
) -> io::Result<Vec<u8>> {
    let mut dec = Decoder::new_with_limits(io::Cursor::new(input), max_window_bytes, max_output_bytes)?;
    let mut out = Vec::new();
    dec.read_to_end(&mut out)?;
    Ok(out)
}

struct ActiveFrame {
    state: FrameState,
    hasher: XxHash64,
    frame_bytes: u64,
    frame_content_size: Option<u64>,
    checksum_flag: bool,
}

/// Incremental streaming reader compatible with `zstd::stream::read::Decoder`
/// (supports concatenated frames and never materializes full output upfront).
pub struct Decoder<R: Read> {
    reader: R,
    max_window_bytes: usize,
    max_output_bytes: usize,
    total_output_bytes: usize,
    frame: Option<ActiveFrame>,
    block_buf: Vec<u8>,
    block_pos: usize,
    eof: bool,
}

impl<R: Read> Decoder<R> {
    pub fn new(reader: R) -> io::Result<Self> {
        Self::new_with_limits(reader, MAX_WINDOW_SIZE, DEFAULT_MAX_OUTPUT_BYTES)
    }

    pub fn with_buffer(reader: R) -> io::Result<Self> {
        Self::new(reader)
    }

    pub fn new_with_limits(
        reader: R,
        max_window_bytes: usize,
        max_output_bytes: usize,
    ) -> io::Result<Self> {
        Ok(Self {
            reader,
            max_window_bytes: max_window_bytes.min(MAX_WINDOW_SIZE),
            max_output_bytes,
            total_output_bytes: 0,
            frame: None,
            block_buf: Vec::new(),
            block_pos: 0,
            eof: false,
        })
    }

    pub fn max_output_bytes(&mut self, max_bytes: usize) {
        self.max_output_bytes = max_bytes;
    }

    pub fn window_log_max(&mut self, max_log: u32) -> io::Result<()> {
        if max_log > 30 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "zstd window_log_max exceeds 30",
            ));
        }
        self.max_window_bytes = (1usize << max_log).min(MAX_WINDOW_SIZE);
        Ok(())
    }

    fn read_exact_or_eof_first_byte(&mut self, buf: &mut [u8]) -> io::Result<bool> {
        let mut read = 0usize;
        while read < buf.len() {
            let n = self.reader.read(&mut buf[read..])?;
            if n == 0 {
                if read == 0 {
                    return Ok(false);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated zstd magic number",
                ));
            }
            read += n;
        }
        Ok(true)
    }

    fn open_next_frame(&mut self) -> io::Result<bool> {
        loop {
            let mut magic_buf = [0u8; 4];
            if !self.read_exact_or_eof_first_byte(&mut magic_buf)? {
                self.eof = true;
                return Ok(false);
            }
            let magic = u32::from_le_bytes(magic_buf);
            if (SKIPPABLE_MAGIC_LOW..=SKIPPABLE_MAGIC_HIGH).contains(&magic) {
                let mut len_buf = [0u8; 4];
                self.reader.read_exact(&mut len_buf)?;
                let skip_len = u32::from_le_bytes(len_buf) as u64;
                let skipped = io::copy(&mut self.reader.by_ref().take(skip_len), &mut io::sink())?;
                if skipped != skip_len {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated skippable frame body",
                    ));
                }
                continue;
            }
            if magic != ZSTD_MAGIC {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid zstd frame magic",
                ));
            }
            let mut fhd_buf = [0u8; 1];
            self.reader.read_exact(&mut fhd_buf)?;
            let fhd = fhd_buf[0];
            let fcs_flag = (fhd >> 6) & 0b11;
            let single_segment = ((fhd >> 5) & 1) != 0;
            let checksum_flag = ((fhd >> 2) & 1) != 0;
            let dict_id_flag = fhd & 0b11;
            if ((fhd >> 3) & 1) != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "zstd reserved FHD bit set",
                ));
            }

            let mut window_size = if !single_segment {
                let mut wd_buf = [0u8; 1];
                self.reader.read_exact(&mut wd_buf)?;
                let wd = wd_buf[0];
                let exp = wd >> 3;
                let mant = wd & 0x07;
                let base = 1u64 << (10 + exp);
                (base + (base >> 3) * mant as u64) as usize
            } else {
                0
            };

            let dict_bytes = match dict_id_flag {
                0 => 0,
                1 => 1,
                2 => 2,
                3 => 4,
                _ => unreachable!(),
            };
            if dict_bytes > 0 {
                let mut dict_buf = [0u8; 4];
                self.reader.read_exact(&mut dict_buf[..dict_bytes])?;
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "zstd external dictionary frames not supported",
                ));
            }

            let fcs_bytes = match (fcs_flag, single_segment) {
                (0, false) => 0,
                (0, true) => 1,
                (1, _) => 2,
                (2, _) => 4,
                (3, _) => 8,
                _ => unreachable!(),
            };
            let mut fcs_buf = [0u8; 8];
            if fcs_bytes > 0 {
                self.reader.read_exact(&mut fcs_buf[..fcs_bytes])?;
            }
            let frame_content_size = match fcs_bytes {
                0 => None,
                1 => Some(fcs_buf[0] as u64),
                2 => Some(u16::from_le_bytes(fcs_buf[..2].try_into().unwrap()) as u64 + 256),
                4 => Some(u32::from_le_bytes(fcs_buf[..4].try_into().unwrap()) as u64),
                8 => Some(u64::from_le_bytes(fcs_buf)),
                _ => unreachable!(),
            };

            let cap = self.max_window_bytes;
            if single_segment {
                let fcs = frame_content_size.unwrap_or(0);
                if fcs > cap as u64 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "zstd window size exceeds max limit",
                    ));
                }
                window_size = fcs as usize;
            } else if window_size > cap {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "zstd window size exceeds max limit",
                ));
            }
            window_size = window_size.clamp(1024, cap);

            self.frame = Some(ActiveFrame {
                state: FrameState::new(window_size),
                hasher: XxHash64::new(0),
                frame_bytes: 0,
                frame_content_size,
                checksum_flag,
            });
            return Ok(true);
        }
    }

    fn fill_next_block(&mut self) -> io::Result<bool> {
        loop {
            if self.frame.is_none() {
                if !self.open_next_frame()? {
                    return Ok(false);
                }
            }
            let mut bh_buf = [0u8; 3];
            self.reader.read_exact(&mut bh_buf)?;
            let bh = (bh_buf[0] as u32) | ((bh_buf[1] as u32) << 8) | ((bh_buf[2] as u32) << 16);
            let last_block = (bh & 1) != 0;
            let block_type = (bh >> 1) & 0b11;
            let block_size = (bh >> 3) as usize;

            let block_out = {
                let frame = self.frame.as_mut().unwrap();
                match block_type {
                    0 => {
                        if block_size > MAX_BLOCK_SIZE {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "invalid zstd raw block size",
                            ));
                        }
                        if self.total_output_bytes.saturating_add(block_size) > self.max_output_bytes {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "zstd decoded output exceeds configured limit",
                            ));
                        }
                        let mut raw = vec![0u8; block_size];
                        self.reader.read_exact(&mut raw)?;
                        frame.state.push_output(&raw);
                        raw
                    }
                    1 => {
                        let mut b_buf = [0u8; 1];
                        self.reader.read_exact(&mut b_buf)?;
                        if block_size > MAX_BLOCK_SIZE {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "zstd RLE block > 128 KiB",
                            ));
                        }
                        if self.total_output_bytes.saturating_add(block_size) > self.max_output_bytes {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "zstd decoded output exceeds configured limit",
                            ));
                        }
                        let buf = vec![b_buf[0]; block_size];
                        frame.state.push_output(&buf);
                        buf
                    }
                    2 => {
                        if block_size > MAX_BLOCK_SIZE {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "invalid zstd compressed block size",
                            ));
                        }
                        let mut comp = vec![0u8; block_size];
                        self.reader.read_exact(&mut comp)?;
                        let decoded_block = decode_compressed_block(&comp, &mut frame.state)?;
                        if self.total_output_bytes.saturating_add(decoded_block.len()) > self.max_output_bytes {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "zstd decoded output exceeds configured limit",
                            ));
                        }
                        decoded_block
                    }
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "reserved zstd block type 3",
                        ));
                    }
                }
            };

            self.total_output_bytes += block_out.len();
            {
                let frame = self.frame.as_mut().unwrap();
                frame.frame_bytes += block_out.len() as u64;
                if frame.checksum_flag {
                    frame.hasher.update(&block_out);
                }
            }

            if last_block {
                let frame = self.frame.take().unwrap();
                if let Some(expected_len) = frame.frame_content_size {
                    if frame.frame_bytes != expected_len {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "zstd frame content size mismatch",
                        ));
                    }
                }
                if frame.checksum_flag {
                    let mut sum_buf = [0u8; 4];
                    self.reader.read_exact(&mut sum_buf)?;
                    let expected_sum = u32::from_le_bytes(sum_buf);
                    let actual_sum = (frame.hasher.finalize() & 0xFFFF_FFFF) as u32;
                    if actual_sum != expected_sum {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "zstd content checksum mismatch: expected {expected_sum:#010x}, got {actual_sum:#010x}"
                            ),
                        ));
                    }
                }
            }

            if !block_out.is_empty() {
                self.block_buf = block_out;
                self.block_pos = 0;
                return Ok(true);
            }
        }
    }
}

impl<R: Read> Read for Decoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.eof {
            return Ok(0);
        }
        if self.block_pos >= self.block_buf.len() {
            if !self.fill_next_block()? {
                return Ok(0);
            }
        }
        let avail = self.block_buf.len() - self.block_pos;
        let n = avail.min(buf.len());
        buf[..n].copy_from_slice(&self.block_buf[self.block_pos..self.block_pos + n]);
        self.block_pos += n;
        Ok(n)
    }
}

/// Encode `reader` into a valid RFC 8878 Zstandard frame (raw-block + XXH64 content checksum).
pub fn encode_all<R: Read>(mut reader: R, _level: i32) -> io::Result<Vec<u8>> {
    let mut input = Vec::new();
    reader.read_to_end(&mut input)?;
    let mut out = Vec::with_capacity(input.len() + 32);
    out.extend_from_slice(&ZSTD_MAGIC.to_le_bytes());

    let len = input.len();
    if len < 256 {
        // fcs_flag = 0 (1-byte FCS because single_segment = 1), single_segment = 1, checksum = 1
        out.push(0x24);
        out.push(len as u8);
    } else if len <= u32::MAX as usize {
        // fcs_flag = 2 (4-byte FCS), single_segment = 1, checksum = 1
        out.push(0xA4);
        out.extend_from_slice(&(len as u32).to_le_bytes());
    } else {
        // fcs_flag = 3 (8-byte FCS), single_segment = 1, checksum = 1
        out.push(0xE4);
        out.extend_from_slice(&(len as u64).to_le_bytes());
    }

    if input.is_empty() {
        let bh: u32 = 1; // last_block = 1, block_type = 0 (raw), block_size = 0
        out.extend_from_slice(&bh.to_le_bytes()[..3]);
    } else {
        let total_chunks = input.len().div_ceil(MAX_BLOCK_SIZE);
        for (idx, chunk) in input.chunks(MAX_BLOCK_SIZE).enumerate() {
            let last = u32::from(idx + 1 == total_chunks);
            let first = chunk[0];
            if chunk.iter().all(|&b| b == first) {
                // RLE block (block_type = 1)
                let bh: u32 = last | (1 << 1) | ((chunk.len() as u32) << 3);
                out.extend_from_slice(&bh.to_le_bytes()[..3]);
                out.push(first);
            } else {
                let bh: u32 = last | ((chunk.len() as u32) << 3);
                out.extend_from_slice(&bh.to_le_bytes()[..3]);
                out.extend_from_slice(chunk);
            }
        }
    }

    let mut hasher = XxHash64::new(0);
    hasher.update(&input);
    let checksum = (hasher.finalize() & 0xFFFF_FFFF) as u32;
    out.extend_from_slice(&checksum.to_le_bytes());
    Ok(out)
}

pub mod stream {
    pub use super::encode_all;
    pub mod read {
        pub use super::super::Decoder;
    }
}

#[cfg(test)]
mod encode_tests {
    use super::*;

    #[test]
    fn encode_all_roundtrips_empty_small_and_multiblock() {
        for sample in [
            Vec::new(),
            b"hello zstd world".to_vec(),
            vec![0xABu8; 300],
            vec![0x5Au8; MAX_BLOCK_SIZE * 2 + 123],
        ] {
            let encoded = encode_all(sample.as_slice(), 1).expect("encode_all");
            let decoded = decode_all(&encoded).expect("decode_all");
            assert_eq!(decoded, sample);
        }
    }
}
