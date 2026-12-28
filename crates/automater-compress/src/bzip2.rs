//! Pure-Rust bzip2 decoder and encoder (`BZh[1-9]` format).

use std::io::{self, Read, Write};

use crate::hash::BzCrc32;

const BLOCK_MAGIC: u64 = 0x3141_5926_5359;
const EOS_MAGIC: u64 = 0x1772_4538_5090;
const MAX_GROUPS: usize = 6;
const MAX_ALPHA_SIZE: usize = 258;
const MAX_CODE_LEN: usize = 20;
const GROUP_SIZE: usize = 50;

const DEFAULT_MAX_BZIP2_OUTPUT: usize = 256 * 1024 * 1024;

struct MsbBitReader<R> {
    reader: R,
    bit_buf: u64,
    bit_cnt: u8,
}

impl<R: Read> MsbBitReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn ensure(&mut self, n: u8) -> io::Result<()> {
        while self.bit_cnt < n {
            let mut byte = [0u8; 1];
            let got = self.reader.read(&mut byte)?;
            if got == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF in bzip2 stream",
                ));
            }
            self.bit_buf = (self.bit_buf << 8) | (byte[0] as u64);
            self.bit_cnt += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u8) -> io::Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure(n)?;
        let shift = self.bit_cnt - n;
        let val = ((self.bit_buf >> shift) & ((1u64 << n) - 1)) as u32;
        self.bit_cnt -= n;
        self.bit_buf &= (1u64 << self.bit_cnt).wrapping_sub(1);
        Ok(val)
    }

    fn read_u48(&mut self) -> io::Result<u64> {
        let hi = self.read_bits(24)? as u64;
        let lo = self.read_bits(24)? as u64;
        Ok((hi << 24) | lo)
    }

    fn read_u32(&mut self) -> io::Result<u32> {
        let hi = self.read_bits(16)?;
        let lo = self.read_bits(16)?;
        Ok((hi << 16) | lo)
    }
}

#[derive(Clone)]
struct BzHuffman {
    min_len: usize,
    max_len: usize,
    limit: [i32; MAX_CODE_LEN + 2],
    base: [i32; MAX_CODE_LEN + 2],
    perm: [u16; MAX_ALPHA_SIZE],
}

impl BzHuffman {
    fn from_lengths(lengths: &[u8], alpha_size: usize) -> io::Result<Self> {
        let mut min_len = MAX_CODE_LEN;
        let mut max_len = 1usize;
        for &len in &lengths[..alpha_size] {
            let l = len as usize;
            if l == 0 || l > MAX_CODE_LEN {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid bzip2 huffman code length",
                ));
            }
            min_len = min_len.min(l);
            max_len = max_len.max(l);
        }

        let mut perm = [0u16; MAX_ALPHA_SIZE];
        let mut pp = 0usize;
        for i in min_len..=max_len {
            for (j, &len) in lengths[..alpha_size].iter().enumerate() {
                if len as usize == i {
                    perm[pp] = j as u16;
                    pp += 1;
                }
            }
        }

        let mut base = [0i32; MAX_CODE_LEN + 2];
        let mut limit = [0i32; MAX_CODE_LEN + 2];
        for &len in &lengths[..alpha_size] {
            base[len as usize + 1] += 1;
        }
        for i in 1..=(MAX_CODE_LEN + 1) {
            base[i] += base[i - 1];
        }
        let mut vec = 0i32;
        for i in min_len..=max_len {
            vec += base[i + 1] - base[i];
            limit[i] = vec - 1;
            vec <<= 1;
        }
        for i in (min_len + 1)..=max_len {
            base[i] = ((limit[i - 1] + 1) << 1) - base[i];
        }

        Ok(Self {
            min_len,
            max_len,
            limit,
            base,
            perm,
        })
    }

    fn decode<R: Read>(&self, bits: &mut MsbBitReader<R>) -> io::Result<u16> {
        let mut zn = self.min_len;
        let mut zvec = bits.read_bits(zn as u8)? as i32;
        while zvec > self.limit[zn] {
            zn += 1;
            if zn > self.max_len {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bzip2 huffman code out of bounds",
                ));
            }
            zvec = (zvec << 1) | (bits.read_bits(1)? as i32);
        }
        let idx = (zvec - self.base[zn]) as usize;
        if idx >= MAX_ALPHA_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bzip2 huffman symbol index out of bounds",
            ));
        }
        Ok(self.perm[idx])
    }
}

const RAND_NUMS: [u16; 512] = [
    619, 720, 127, 481, 931, 816, 813, 233, 566, 247, 935, 233, 221, 477, 833, 250,
    741, 242, 949, 214, 733, 859, 335, 708, 621, 574, 73, 654, 730, 472, 419, 436,
    278, 496, 867, 210, 399, 680, 480, 51, 878, 465, 811, 169, 869, 675, 611, 697,
    867, 561, 862, 687, 507, 283, 482, 129, 807, 591, 733, 623, 150, 238, 59, 379,
    684, 877, 625, 169, 643, 105, 170, 607, 520, 932, 727, 476, 693, 425, 174, 647,
    73, 122, 335, 530, 442, 853, 695, 249, 445, 515, 909, 545, 703, 919, 874, 474,
    882, 500, 594, 612, 641, 801, 220, 162, 819, 984, 589, 513, 495, 799, 161, 604,
    958, 533, 221, 400, 386, 867, 600, 782, 382, 596, 414, 171, 516, 375, 682, 485,
    911, 276, 98, 553, 163, 354, 666, 933, 424, 341, 533, 870, 227, 730, 475, 186,
    263, 647, 537, 686, 600, 224, 469, 68, 770, 919, 190, 373, 294, 822, 808, 206,
    184, 943, 795, 384, 383, 461, 404, 758, 839, 887, 715, 67, 618, 276, 204, 918,
    873, 777, 604, 560, 951, 160, 578, 722, 79, 804, 96, 409, 713, 940, 652, 934,
    970, 447, 318, 353, 859, 672, 112, 785, 645, 863, 803, 350, 139, 93, 354, 99,
    820, 908, 609, 772, 154, 274, 580, 184, 79, 626, 630, 742, 653, 282, 762, 623,
    680, 81, 927, 626, 789, 125, 411, 521, 938, 300, 821, 78, 343, 175, 128, 250,
    170, 774, 972, 275, 999, 639, 495, 78, 352, 126, 857, 956, 358, 619, 580, 124,
    737, 594, 701, 612, 669, 112, 134, 694, 363, 992, 809, 743, 168, 974, 944, 375,
    748, 52, 600, 747, 642, 182, 862, 81, 344, 805, 988, 739, 511, 655, 814, 334,
    249, 515, 897, 955, 664, 981, 649, 113, 974, 459, 893, 228, 433, 837, 553, 268,
    926, 240, 102, 654, 459, 51, 686, 754, 807, 635, 742, 620, 165, 590, 713, 133,
    8, 702, 219, 877, 490, 173, 565, 656, 610, 209, 492, 493, 268, 730, 466, 392,
    307, 796, 855, 452, 284, 693, 872, 750, 764, 772, 578, 66, 747, 976, 465, 227,
    433, 757, 166, 185, 973, 134, 375, 689, 700, 422, 886, 226, 164, 457, 500, 684,
    709, 729, 494, 857, 194, 579, 25, 929, 881, 198, 697, 916, 552, 809, 971, 411,
    643, 282, 400, 619, 416, 713, 257, 286, 577, 684, 491, 741, 128, 86, 247, 609,
    820, 107, 330, 158, 311, 354, 654, 255, 371, 638, 29, 104, 171, 465, 449, 263,
    414, 669, 334, 577, 490, 763, 923, 574, 118, 173, 523, 412, 94, 580, 219, 179,
    817, 612, 290, 176, 218, 740, 112, 373, 864, 874, 174, 851, 473, 201, 518, 687,
    647, 480, 414, 300, 349, 672, 673, 544, 228, 428, 805, 755, 338, 650, 252, 342,
    483, 689, 859, 815, 211, 405, 951, 343, 430, 162, 164, 900, 712, 158, 49, 465,
    442, 429, 164, 312, 704, 495, 780, 478, 232, 477, 652, 565, 88, 861, 199, 552,
    90, 957, 370, 204, 440, 439, 770, 763, 224, 754, 194, 702, 465, 882, 770, 201,
];

pub fn decompress(input: &[u8]) -> io::Result<Vec<u8>> {
    decompress_with_limit(input, DEFAULT_MAX_BZIP2_OUTPUT)
}

pub fn decompress_with_limit(input: &[u8], max_output_bytes: usize) -> io::Result<Vec<u8>> {
    let mut dec = BzDecoder::with_max_output(io::Cursor::new(input), max_output_bytes);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)?;
    Ok(out)
}

fn decode_bzip2_block<R: Read>(
    bits: &mut MsbBitReader<R>,
    block_size: usize,
) -> io::Result<(Vec<u8>, u32)> {
    let block_crc = bits.read_u32()?;
    let randomized = bits.read_bits(1)? != 0;
    let orig_ptr = bits.read_bits(24)? as usize;

    // Bitmap of used byte values
    let in_use_16 = bits.read_bits(16)? as u16;
    let mut seq_to_unseq = Vec::new();
    for i in 0..16 {
        if (in_use_16 & (1 << (15 - i))) != 0 {
            let sub = bits.read_bits(16)? as u16;
            for j in 0..16 {
                if (sub & (1 << (15 - j))) != 0 {
                    seq_to_unseq.push((i * 16 + j) as u8);
                }
            }
        }
    }
    if seq_to_unseq.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "empty bzip2 symbol map",
        ));
    }
    let alpha_size = seq_to_unseq.len() + 2;
    let eob = (alpha_size - 1) as u16;

    let n_groups = bits.read_bits(3)? as usize;
    if !(2..=MAX_GROUPS).contains(&n_groups) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid bzip2 huffman group count",
        ));
    }
    let n_selectors = bits.read_bits(15)? as usize;
    if n_selectors == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "empty bzip2 selectors",
        ));
    }
    let mut selectors_mtf = vec![0u8; n_selectors];
    for sel in &mut selectors_mtf {
        let mut j = 0u8;
        while bits.read_bits(1)? != 0 {
            j += 1;
            if j as usize >= n_groups {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid bzip2 selector MTF",
                ));
            }
        }
        *sel = j;
    }
    let mut pos_mtf: Vec<u8> = (0..n_groups as u8).collect();
    let mut selectors = vec![0u8; n_selectors];
    for (i, &sel) in selectors_mtf.iter().enumerate() {
        let v = pos_mtf[sel as usize];
        pos_mtf.copy_within(0..sel as usize, 1);
        pos_mtf[0] = v;
        selectors[i] = v;
    }

    let mut tables = Vec::with_capacity(n_groups);
    let mut lengths = [0u8; MAX_ALPHA_SIZE];
    for _ in 0..n_groups {
        let mut curr = bits.read_bits(5)? as i32;
        for l in &mut lengths[..alpha_size] {
            loop {
                if !(1..=MAX_CODE_LEN as i32).contains(&curr) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "bzip2 code length out of range",
                    ));
                }
                if bits.read_bits(1)? == 0 {
                    break;
                }
                if bits.read_bits(1)? == 0 {
                    curr += 1;
                } else {
                    curr -= 1;
                }
            }
            *l = curr as u8;
        }
        tables.push(BzHuffman::from_lengths(&lengths, alpha_size)?);
    }

    // Decode MTF + RLE2 stream
    let mut yy: [u8; 256] = core::array::from_fn(|i| i as u8);
    let mut tt = Vec::with_capacity(block_size.min(65536));
    let mut unzftab = [0usize; 256];
    let mut group_no = 0usize;
    let mut group_pos = GROUP_SIZE;
    let mut cur_table_idx = *selectors.first().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing bzip2 selector")
    })? as usize;

    let next_sym = |bits: &mut MsbBitReader<R>,
                    group_no: &mut usize,
                    group_pos: &mut usize,
                    cur_table_idx: &mut usize|
     -> io::Result<u16> {
        if *group_pos == 0 {
            *group_no += 1;
            *group_pos = GROUP_SIZE;
            let sel_idx = *group_no;
            if sel_idx >= selectors.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bzip2 selector index overflow",
                ));
            }
            *cur_table_idx = selectors[sel_idx] as usize;
        }
        *group_pos -= 1;
        tables[*cur_table_idx].decode(bits)
    };

    let mut sym = tables[cur_table_idx].decode(bits)?;
    group_pos -= 1;

    while sym != eob {
        if sym == 0 || sym == 1 {
            let mut es: u64 = 0;
            let mut n: u64 = 1;
            while sym == 0 || sym == 1 {
                let term = if sym == 0 { n } else { n.saturating_mul(2) };
                es = es.checked_add(term).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "bzip2 RLE run overflow")
                })?;
                if es > (block_size - tt.len()) as u64 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "bzip2 block overflow",
                    ));
                }
                n = n.saturating_mul(2);
                sym = next_sym(bits, &mut group_no, &mut group_pos, &mut cur_table_idx)?;
            }
            let uc = seq_to_unseq[yy[0] as usize];
            let count = es as usize;
            if tt.len() + count > block_size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bzip2 block overflow",
                ));
            }
            unzftab[uc as usize] += count;
            tt.resize(tt.len() + count, uc as u32);
        } else {
            if tt.len() >= block_size {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bzip2 block overflow",
                ));
            }
            let nn = (sym - 1) as usize;
            if nn >= seq_to_unseq.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bzip2 MTF index out of bounds",
                ));
            }
            let tmp = yy[nn];
            yy.copy_within(0..nn, 1);
            yy[0] = tmp;
            let uc = seq_to_unseq[tmp as usize];
            unzftab[uc as usize] += 1;
            tt.push(uc as u32);
            sym = next_sym(bits, &mut group_no, &mut group_pos, &mut cur_table_idx)?;
        }
    }

    if orig_ptr >= tt.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid bzip2 orig_ptr",
        ));
    }

    // Inverse BWT
    let mut cftab = [0usize; 257];
    for i in 1..=256 {
        cftab[i] = cftab[i - 1] + unzftab[i - 1];
    }
    for i in 0..tt.len() {
        let uc = (tt[i] & 0xFF) as usize;
        tt[cftab[uc]] |= (i as u32) << 8;
        cftab[uc] += 1;
    }

    let mut t_pos = tt[orig_ptr] >> 8;
    let mut rle_prev = None::<u8>;
    let mut rle_run = 0usize;
    let mut crc = BzCrc32::new();
    let mut r_n_to_go = 0usize;
    let mut r_t_pos = 0usize;
    let mut block_out = Vec::with_capacity(tt.len());

    let emit_byte = |b: u8, out: &mut Vec<u8>, crc: &mut BzCrc32| {
        crc.update_byte(b);
        out.push(b);
    };

    for _ in 0..tt.len() {
        let entry = tt[t_pos as usize];
        let mut k = (entry & 0xFF) as u8;
        t_pos = entry >> 8;
        if randomized {
            if r_n_to_go == 0 {
                r_n_to_go = RAND_NUMS[r_t_pos] as usize;
                r_t_pos = (r_t_pos + 1) & 511;
            }
            r_n_to_go -= 1;
            if r_n_to_go == 1 {
                k ^= 1;
            }
        }
        if rle_run == 4 {
            for _ in 0..k {
                emit_byte(rle_prev.unwrap(), &mut block_out, &mut crc);
            }
            rle_prev = None;
            rle_run = 0;
        } else {
            if Some(k) == rle_prev {
                rle_run += 1;
            } else {
                rle_prev = Some(k);
                rle_run = 1;
            }
            emit_byte(k, &mut block_out, &mut crc);
        }
    }

    let computed_crc = crc.finalize();
    if computed_crc != block_crc {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bzip2 block CRC mismatch: expected {block_crc:#010x}, got {computed_crc:#010x}"),
        ));
    }
    Ok((block_out, computed_crc))
}

pub struct BzDecoder<R: Read> {
    bits: MsbBitReader<R>,
    header_parsed: bool,
    block_size: usize,
    combined_crc: u32,
    block_buf: Vec<u8>,
    pos: usize,
    total_output_bytes: usize,
    max_output_bytes: usize,
    eof: bool,
}

impl<R: Read> BzDecoder<R> {
    pub fn new(reader: R) -> Self {
        Self::with_max_output(reader, DEFAULT_MAX_BZIP2_OUTPUT)
    }

    pub fn with_max_output(reader: R, max_output_bytes: usize) -> Self {
        Self {
            bits: MsbBitReader::new(reader),
            header_parsed: false,
            block_size: 0,
            combined_crc: 0,
            block_buf: Vec::new(),
            pos: 0,
            total_output_bytes: 0,
            max_output_bytes,
            eof: false,
        }
    }

    pub fn max_output_bytes(&mut self, max_bytes: usize) {
        self.max_output_bytes = max_bytes;
    }

    fn ensure_header(&mut self) -> io::Result<()> {
        if self.header_parsed {
            return Ok(());
        }
        let mut hdr = [0u8; 4];
        self.bits.reader.read_exact(&mut hdr).map_err(|e| {
            if e.kind() == io::ErrorKind::UnexpectedEof {
                io::Error::new(io::ErrorKind::InvalidData, "bzip2 stream too short")
            } else {
                e
            }
        })?;
        if &hdr[0..3] != b"BZh" || !(b'1'..=b'9').contains(&hdr[3]) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid bzip2 header",
            ));
        }
        self.block_size = ((hdr[3] - b'0') as usize) * 100_000;
        self.header_parsed = true;
        Ok(())
    }

    fn fill_next_block(&mut self) -> io::Result<bool> {
        self.ensure_header()?;
        loop {
            let magic = self.bits.read_u48()?;
            if magic == EOS_MAGIC {
                let stored_combined_crc = self.bits.read_u32()?;
                if stored_combined_crc != self.combined_crc {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "bzip2 combined CRC mismatch",
                    ));
                }
                self.eof = true;
                return Ok(false);
            }
            if magic != BLOCK_MAGIC {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid bzip2 block magic",
                ));
            }
            let (block_out, block_crc) = decode_bzip2_block(&mut self.bits, self.block_size)?;
            self.combined_crc = self.combined_crc.rotate_left(1) ^ block_crc;
            if self.total_output_bytes.saturating_add(block_out.len()) > self.max_output_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bzip2 decoded output exceeds configured limit",
                ));
            }
            self.total_output_bytes += block_out.len();
            if !block_out.is_empty() {
                self.block_buf = block_out;
                self.pos = 0;
                return Ok(true);
            }
        }
    }
}

impl<R: Read> Read for BzDecoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.eof {
            return Ok(0);
        }
        if self.pos >= self.block_buf.len() {
            if !self.fill_next_block()? {
                return Ok(0);
            }
        }
        let avail = self.block_buf.len() - self.pos;
        let n = avail.min(buf.len());
        buf[..n].copy_from_slice(&self.block_buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct MsbBitWriter {
    buf: Vec<u8>,
    bit_buf: u64,
    bit_cnt: u8,
}

impl MsbBitWriter {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn write_bits(&mut self, val: u64, n: u8) {
        if n == 0 {
            return;
        }
        self.bit_buf = (self.bit_buf << n) | (val & ((1u64 << n) - 1));
        self.bit_cnt += n;
        while self.bit_cnt >= 8 {
            let shift = self.bit_cnt - 8;
            self.buf.push(((self.bit_buf >> shift) & 0xFF) as u8);
            self.bit_cnt -= 8;
            self.bit_buf &= (1u64 << self.bit_cnt).wrapping_sub(1);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bit_cnt > 0 {
            let pad = 8 - self.bit_cnt;
            self.buf.push(((self.bit_buf << pad) & 0xFF) as u8);
        }
        self.buf
    }
}

/// Pure-Rust bzip2 encoder (RLE1 + BWT + MTF + RLE2 + canonical Huffman) for tests & `voice.rs`.
pub fn compress(input: &[u8]) -> Vec<u8> {
    let mut bw = MsbBitWriter::new();
    bw.buf.extend_from_slice(b"BZh9");

    const MAX_BZIP2_BLOCK_SIZE: usize = 900_000;
    let mut combined_crc = 0u32;
    let mut i = 0usize;
    while i < input.len() {
        let block_start = i;
        let mut rle1 = Vec::new();
        while i < input.len() {
            let b = input[i];
            let mut run = 1usize;
            while i + run < input.len() && input[i + run] == b && run < 255 {
                run += 1;
            }
            let emit_len = if run >= 4 { 5 } else { run };
            if !rle1.is_empty() && rle1.len() + emit_len > MAX_BZIP2_BLOCK_SIZE {
                break;
            }
            if run >= 4 {
                rle1.extend_from_slice(&[b, b, b, b, (run - 4) as u8]);
            } else {
                for _ in 0..run {
                    rle1.push(b);
                }
            }
            i += run;
        }
        let chunk = &input[block_start..i];
        let mut crc = BzCrc32::new();
        crc.update(chunk);
        let block_crc = crc.finalize();
        combined_crc = combined_crc.rotate_left(1) ^ block_crc;
        if rle1.is_empty() {
            continue;
        }

        // BWT via O(n log n) prefix-doubling cyclic rotation sort
        let n = rle1.len();
        let mut sa: Vec<usize> = (0..n).collect();
        let mut rk: Vec<usize> = rle1.iter().map(|&b| b as usize).collect();
        let mut tmp_sa = vec![0usize; n];
        let mut tmp_rk = vec![0usize; n];
        let mut cnt = vec![0usize; n.max(256)];

        let mut step = 1usize;
        let mut alpha = 256usize;
        if n > 1 {
            cnt[..alpha].fill(0);
            for &r in &rk {
                cnt[r] += 1;
            }
            for i in 1..alpha {
                cnt[i] += cnt[i - 1];
            }
            for i in (0..n).rev() {
                let r = rk[i];
                cnt[r] -= 1;
                sa[cnt[r]] = i;
            }

            while step < n {
                for (p, &s) in sa.iter().enumerate() {
                    let prev = if s >= step % n {
                        s - (step % n)
                    } else {
                        s + n - (step % n)
                    };
                    tmp_sa[p] = prev;
                }
                cnt[..alpha].fill(0);
                for &idx in &tmp_sa {
                    cnt[rk[idx]] += 1;
                }
                for i in 1..alpha {
                    cnt[i] += cnt[i - 1];
                }
                for i in (0..n).rev() {
                    let idx = tmp_sa[i];
                    let r = rk[idx];
                    cnt[r] -= 1;
                    sa[cnt[r]] = idx;
                }
                tmp_rk[sa[0]] = 0;
                let mut classes = 1usize;
                for i in 1..n {
                    let a = sa[i - 1];
                    let b = sa[i];
                    let same_pair =
                        rk[a] == rk[b] && rk[(a + step) % n] == rk[(b + step) % n];
                    if !same_pair {
                        classes += 1;
                    }
                    tmp_rk[b] = classes - 1;
                }
                rk.copy_from_slice(&tmp_rk);
                alpha = classes;
                if alpha == n {
                    break;
                }
                step <<= 1;
            }
        }
        let orig_ptr = sa.iter().position(|&idx| idx == 0).unwrap() as u32;
        let bwt: Vec<u8> = sa.iter().map(|&idx| rle1[(idx + n - 1) % n]).collect();

        // Symbol presence map
        let mut in_use = [false; 256];
        for &b in &bwt {
            in_use[b as usize] = true;
        }
        let mut unseq_to_seq = [0u8; 256];
        let mut n_in_use = 0u8;
        for b in 0..256 {
            if in_use[b] {
                unseq_to_seq[b] = n_in_use;
                n_in_use += 1;
            }
        }
        let alpha_size = n_in_use as usize + 2;
        let eob = (alpha_size - 1) as u16;

        // MTF + RLE2
        let mut yy: Vec<u8> = (0..n_in_use).collect();
        let mut mtf_syms: Vec<u16> = Vec::with_capacity(bwt.len());
        let mut zero_run = 0usize;
        let flush_zeros = |zr: &mut usize, syms: &mut Vec<u16>| {
            if *zr > 0 {
                let mut v = *zr;
                while v > 0 {
                    if (v & 1) == 1 {
                        syms.push(0); // RUNA
                        v -= 1;
                    } else {
                        syms.push(1); // RUNB
                        v -= 2;
                    }
                    v >>= 1;
                }
                *zr = 0;
            }
        };
        for &b in &bwt {
            let s = unseq_to_seq[b as usize];
            let pos = yy.iter().position(|&x| x == s).unwrap();
            if pos == 0 {
                zero_run += 1;
            } else {
                flush_zeros(&mut zero_run, &mut mtf_syms);
                yy.copy_within(0..pos, 1);
                yy[0] = s;
                mtf_syms.push((pos + 1) as u16);
            }
        }
        flush_zeros(&mut zero_run, &mut mtf_syms);
        mtf_syms.push(eob);

        // Fixed uniform-ish code length (9 bits if alpha <= 258, fits in <= 9 bits since 2^9=512 > 258)
        let bit_len = (usize::BITS - (alpha_size - 1).leading_zeros()).max(1) as u8;
        let code_len = bit_len.max(2);
        let lengths = vec![code_len; alpha_size];
        // Build canonical codes for encoder
        let mut codes = vec![0u32; alpha_size];
        let mut next_code = 0u32;
        for l in 1..=MAX_CODE_LEN {
            for s in 0..alpha_size {
                if lengths[s] as usize == l {
                    codes[s] = next_code;
                    next_code += 1;
                }
            }
            next_code <<= 1;
        }

        // Write block header
        bw.write_bits(BLOCK_MAGIC, 48);
        bw.write_bits(block_crc as u64, 32);
        bw.write_bits(0, 1); // not randomized
        bw.write_bits(orig_ptr as u64, 24);

        // Write bitmap
        let mut in_use_16 = 0u16;
        for i in 0..16 {
            if (0..16).any(|j| in_use[i * 16 + j]) {
                in_use_16 |= 1 << (15 - i);
            }
        }
        bw.write_bits(in_use_16 as u64, 16);
        for i in 0..16 {
            if (in_use_16 & (1 << (15 - i))) != 0 {
                let mut sub = 0u16;
                for j in 0..16 {
                    if in_use[i * 16 + j] {
                        sub |= 1 << (15 - j);
                    }
                }
                bw.write_bits(sub as u64, 16);
            }
        }

        // 2 identical tables, selector always 0
        let n_groups = 2usize;
        let n_selectors = (mtf_syms.len() + GROUP_SIZE - 1) / GROUP_SIZE;
        bw.write_bits(n_groups as u64, 3);
        bw.write_bits(n_selectors as u64, 15);
        for _ in 0..n_selectors {
            bw.write_bits(0, 1); // unary MTF 0
        }
        for _ in 0..n_groups {
            bw.write_bits(code_len as u64, 5);
            for _ in 0..alpha_size {
                bw.write_bits(0, 1); // delta = 0
            }
        }
        for &sym in &mtf_syms {
            bw.write_bits(codes[sym as usize] as u64, code_len);
        }
    }

    bw.write_bits(EOS_MAGIC, 48);
    bw.write_bits(combined_crc as u64, 32);
    bw.finish()
}

pub struct BzEncoder<W: Write> {
    writer: W,
    buf: Vec<u8>,
    finished: bool,
}

impl<W: Write> BzEncoder<W> {
    pub fn new(writer: W) -> Self {
        Self {
            writer,
            buf: Vec::new(),
            finished: false,
        }
    }

    pub fn finish(mut self) -> io::Result<W> {
        if !self.finished {
            let compressed = compress(&self.buf);
            self.writer.write_all(&compressed)?;
            self.finished = true;
        }
        Ok(self.writer)
    }
}

impl<W: Write> Write for BzEncoder<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}
