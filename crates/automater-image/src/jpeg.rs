//! Pure-Rust baseline JPEG encoder and decoder (SOF0/SOF1, 4:4:4/4:2:2/4:2:0/Grayscale).

use std::fmt;
use std::io::{self, Read, Write};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorType {
    Luma,
    Rgb,
    Rgba,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PixelFormat {
    L8,
    RGB24,
    CMYK32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ImageInfo {
    pub width: u16,
    pub height: u16,
    pub pixel_format: PixelFormat,
}

#[derive(Debug)]
pub enum JpegError {
    Io(io::Error),
    InvalidData(&'static str),
    Message(String),
}

impl fmt::Display for JpegError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "JPEG I/O error: {e}"),
            Self::InvalidData(msg) => write!(f, "JPEG error: {msg}"),
            Self::Message(msg) => write!(f, "JPEG error: {msg}"),
        }
    }
}

impl std::error::Error for JpegError {}

impl From<io::Error> for JpegError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27,
    20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58,
    59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

const STD_LUMA_QUANT: [u8; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69,
    56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104,
    113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];

const STD_CHROMA_QUANT: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99,
    99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

// ITU-T T.81 Annex K standard Huffman tables
const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const AC_LUMA_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
    0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
    0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
    0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const AC_CHROMA_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
    0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
    0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
    0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
    0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
    0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
    0xf9, 0xfa,
];

fn build_huff_encode_table(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut table = [(0u16, 0u8); 256];
    let mut code = 0u16;
    let mut idx = 0usize;
    for (len_m1, &count) in bits.iter().enumerate() {
        let len = (len_m1 + 1) as u8;
        for _ in 0..count {
            let sym = vals[idx] as usize;
            table[sym] = (code, len);
            code += 1;
            idx += 1;
        }
        code <<= 1;
    }
    table
}

fn scale_quant(base: &[u8; 64], quality: u8) -> [u8; 64] {
    let q = quality.clamp(1, 100) as i32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };
    let mut out = [0u8; 64];
    for i in 0..64 {
        let v = ((base[i] as i32 * scale + 50) / 100).clamp(1, 255);
        out[i] = v as u8;
    }
    out
}

struct JpegBitWriter<'a, W: Write> {
    w: &'a mut W,
    buf: u32,
    bits: u8,
}

impl<'a, W: Write> JpegBitWriter<'a, W> {
    fn new(w: &'a mut W) -> Self {
        Self { w, buf: 0, bits: 0 }
    }

    fn write_bits(&mut self, val: u16, n: u8) -> io::Result<()> {
        self.buf = (self.buf << n) | ((val as u32) & ((1u32 << n) - 1));
        self.bits += n;
        while self.bits >= 8 {
            let shift = self.bits - 8;
            let b = ((self.buf >> shift) & 0xFF) as u8;
            self.w.write_all(&[b])?;
            if b == 0xFF {
                self.w.write_all(&[0x00])?;
            }
            self.bits -= 8;
            self.buf &= (1u32 << self.bits).wrapping_sub(1);
        }
        Ok(())
    }

    fn flush_pad(&mut self) -> io::Result<()> {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.write_bits((1u16 << pad) - 1, pad)?;
        }
        Ok(())
    }
}

fn fdct_8x8(block: &[f32; 64]) -> [f32; 64] {
    const PI_16: f32 = std::f32::consts::PI / 16.0;
    let mut tmp = [0.0f32; 64];
    let mut out = [0.0f32; 64];
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;

    for row in 0..8 {
        for u in 0..8 {
            let mut sum = 0.0f32;
            for x in 0..8 {
                sum += block[row * 8 + x] * (((2 * x + 1) * u) as f32 * PI_16).cos();
            }
            let cu = if u == 0 { inv_sqrt2 } else { 1.0 };
            tmp[row * 8 + u] = 0.5 * cu * sum;
        }
    }
    for col in 0..8 {
        for v in 0..8 {
            let mut sum = 0.0f32;
            for y in 0..8 {
                sum += tmp[y * 8 + col] * (((2 * y + 1) * v) as f32 * PI_16).cos();
            }
            let cv = if v == 0 { inv_sqrt2 } else { 1.0 };
            out[v * 8 + col] = 0.5 * cv * sum;
        }
    }
    out
}

fn idct_8x8(coeffs: &[f32; 64]) -> [u8; 64] {
    const PI_16: f32 = std::f32::consts::PI / 16.0;
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
    let mut tmp = [0.0f32; 64];
    let mut out = [0u8; 64];

    for row in 0..8 {
        for x in 0..8 {
            let mut sum = 0.0f32;
            for u in 0..8 {
                let cu = if u == 0 { inv_sqrt2 } else { 1.0 };
                sum += cu * coeffs[row * 8 + u] * (((2 * x + 1) * u) as f32 * PI_16).cos();
            }
            tmp[row * 8 + x] = 0.5 * sum;
        }
    }
    for col in 0..8 {
        for y in 0..8 {
            let mut sum = 0.0f32;
            for v in 0..8 {
                let cv = if v == 0 { inv_sqrt2 } else { 1.0 };
                sum += cv * tmp[v * 8 + col] * (((2 * y + 1) * v) as f32 * PI_16).cos();
            }
            let val = (0.5 * sum + 128.0).round().clamp(0.0, 255.0) as u8;
            out[y * 8 + col] = val;
        }
    }
    out
}

fn bit_size_and_code(val: i32) -> (u8, u16) {
    if val == 0 {
        return (0, 0);
    }
    let abs = val.unsigned_abs();
    let bits = (32 - abs.leading_zeros()) as u8;
    let code = if val > 0 {
        val as u16
    } else {
        ((val - 1) & ((1 << bits) - 1)) as u16
    };
    (bits, code)
}

fn encode_block<W: Write>(
    bw: &mut JpegBitWriter<'_, W>,
    block: &[f32; 64],
    quant: &[u8; 64],
    prev_dc: &mut i32,
    dc_huff: &[(u16, u8); 256],
    ac_huff: &[(u16, u8); 256],
) -> io::Result<()> {
    let dct = fdct_8x8(block);
    let mut zz = [0i32; 64];
    for i in 0..64 {
        let q = quant[ZIGZAG[i]] as f32;
        zz[i] = (dct[ZIGZAG[i]] / q).round() as i32;
    }

    let dc_diff = zz[0] - *prev_dc;
    *prev_dc = zz[0];
    let (dc_cat, dc_bits) = bit_size_and_code(dc_diff);
    let (hcode, hlen) = dc_huff[dc_cat as usize];
    bw.write_bits(hcode, hlen)?;
    if dc_cat > 0 {
        bw.write_bits(dc_bits, dc_cat)?;
    }

    let mut last_nz = 0usize;
    for i in (1..64).rev() {
        if zz[i] != 0 {
            last_nz = i;
            break;
        }
    }

    let mut zeros = 0usize;
    for i in 1..=last_nz {
        if zz[i] == 0 {
            zeros += 1;
            if zeros == 16 {
                let (c, l) = ac_huff[0xF0]; // ZRL
                bw.write_bits(c, l)?;
                zeros = 0;
            }
        } else {
            let (cat, bits) = bit_size_and_code(zz[i]);
            let sym = ((zeros as u8) << 4) | cat;
            let (c, l) = ac_huff[sym as usize];
            bw.write_bits(c, l)?;
            bw.write_bits(bits, cat)?;
            zeros = 0;
        }
    }
    if last_nz < 63 {
        let (c, l) = ac_huff[0x00]; // EOB
        bw.write_bits(c, l)?;
    }
    Ok(())
}

pub struct Encoder<W: Write> {
    writer: W,
    quality: u8,
}

impl<W: Write> Encoder<W> {
    pub fn new(writer: W, quality: u8) -> Self {
        Self {
            writer,
            quality: quality.clamp(1, 100),
        }
    }

    pub fn encode(
        mut self,
        data: &[u8],
        width: u16,
        height: u16,
        color: ColorType,
    ) -> Result<(), JpegError> {
        if width == 0 || height == 0 {
            return Err(JpegError::InvalidData("zero JPEG dimension"));
        }
        let w = width as usize;
        let h = height as usize;
        let expected_bpp = match color {
            ColorType::Luma => 1,
            ColorType::Rgb => 3,
            ColorType::Rgba => 4,
        };
        if data.len() != w * h * expected_bpp {
            return Err(JpegError::InvalidData("JPEG input pixel buffer length mismatch"));
        }

        let luma_q = scale_quant(&STD_LUMA_QUANT, self.quality);
        let chroma_q = scale_quant(&STD_CHROMA_QUANT, self.quality);
        let dc_luma_h = build_huff_encode_table(&DC_LUMA_BITS, &DC_LUMA_VALS);
        let dc_chroma_h = build_huff_encode_table(&DC_CHROMA_BITS, &DC_CHROMA_VALS);
        let ac_luma_h = build_huff_encode_table(&AC_LUMA_BITS, &AC_LUMA_VALS);
        let ac_chroma_h = build_huff_encode_table(&AC_CHROMA_BITS, &AC_CHROMA_VALS);

        // SOI + APP0
        self.writer.write_all(&[0xFF, 0xD8])?;
        self.writer.write_all(&[
            0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
            0x00, 0x01, 0x00, 0x00,
        ])?;

        // DQT (table 0 = luma, table 1 = chroma)
        write_dqt(&mut self.writer, 0, &luma_q)?;
        let is_gray = color == ColorType::Luma;
        if !is_gray {
            write_dqt(&mut self.writer, 1, &chroma_q)?;
        }

        // SOF0 (4:4:4 sampling for crisp text/UI clarity in screenshots)
        let n_comp = if is_gray { 1u8 } else { 3u8 };
        let sof_len = 8 + 3 * (n_comp as u16);
        self.writer.write_all(&[0xFF, 0xC0])?;
        self.writer.write_all(&sof_len.to_be_bytes())?;
        self.writer.write_all(&[8])?;
        self.writer.write_all(&height.to_be_bytes())?;
        self.writer.write_all(&width.to_be_bytes())?;
        self.writer.write_all(&[n_comp])?;
        if is_gray {
            self.writer.write_all(&[1, 0x11, 0])?;
        } else {
            self.writer.write_all(&[1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1])?;
        }

        // DHT
        write_dht(&mut self.writer, 0x00, &DC_LUMA_BITS, &DC_LUMA_VALS)?;
        write_dht(&mut self.writer, 0x10, &AC_LUMA_BITS, &AC_LUMA_VALS)?;
        if !is_gray {
            write_dht(&mut self.writer, 0x01, &DC_CHROMA_BITS, &DC_CHROMA_VALS)?;
            write_dht(&mut self.writer, 0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS)?;
        }

        // SOS
        let sos_len = 6 + 2 * (n_comp as u16);
        self.writer.write_all(&[0xFF, 0xDA])?;
        self.writer.write_all(&sos_len.to_be_bytes())?;
        self.writer.write_all(&[n_comp])?;
        if is_gray {
            self.writer.write_all(&[1, 0x00])?;
        } else {
            self.writer.write_all(&[1, 0x00, 2, 0x11, 3, 0x11])?;
        }
        self.writer.write_all(&[0, 63, 0])?;

        let mut bw = JpegBitWriter::new(&mut self.writer);
        let mut prev_y = 0i32;
        let mut prev_cb = 0i32;
        let mut prev_cr = 0i32;

        for by in (0..h).step_by(8) {
            for bx in (0..w).step_by(8) {
                let mut yb = [0.0f32; 64];
                let mut cbb = [0.0f32; 64];
                let mut crb = [0.0f32; 64];
                for dy in 0..8 {
                    let sy = (by + dy).min(h - 1);
                    for dx in 0..8 {
                        let sx = (bx + dx).min(w - 1);
                        let p = (sy * w + sx) * expected_bpp;
                        if is_gray {
                            yb[dy * 8 + dx] = data[p] as f32 - 128.0;
                        } else {
                            let r = data[p] as f32;
                            let g = data[p + 1] as f32;
                            let b = data[p + 2] as f32;
                            yb[dy * 8 + dx] = (0.299 * r + 0.587 * g + 0.114 * b) - 128.0;
                            cbb[dy * 8 + dx] = -0.168736 * r - 0.331264 * g + 0.5 * b;
                            crb[dy * 8 + dx] = 0.5 * r - 0.418688 * g - 0.081312 * b;
                        }
                    }
                }
                encode_block(&mut bw, &yb, &luma_q, &mut prev_y, &dc_luma_h, &ac_luma_h)?;
                if !is_gray {
                    encode_block(
                        &mut bw,
                        &cbb,
                        &chroma_q,
                        &mut prev_cb,
                        &dc_chroma_h,
                        &ac_chroma_h,
                    )?;
                    encode_block(
                        &mut bw,
                        &crb,
                        &chroma_q,
                        &mut prev_cr,
                        &dc_chroma_h,
                        &ac_chroma_h,
                    )?;
                }
            }
        }
        bw.flush_pad()?;
        self.writer.write_all(&[0xFF, 0xD9])?;
        Ok(())
    }
}

fn write_dqt<W: Write>(w: &mut W, id: u8, table: &[u8; 64]) -> io::Result<()> {
    w.write_all(&[0xFF, 0xDB, 0x00, 67, id])?;
    let mut zz = [0u8; 64];
    for i in 0..64 {
        zz[i] = table[ZIGZAG[i]];
    }
    w.write_all(&zz)
}

fn write_dht<W: Write>(w: &mut W, class_id: u8, bits: &[u8; 16], vals: &[u8]) -> io::Result<()> {
    let len = (2 + 1 + 16 + vals.len()) as u16;
    w.write_all(&[0xFF, 0xC4])?;
    w.write_all(&len.to_be_bytes())?;
    w.write_all(&[class_id])?;
    w.write_all(bits)?;
    w.write_all(vals)
}

#[derive(Clone)]
struct HuffDecode {
    min_code: [i32; 17],
    max_code: [i32; 17],
    val_ptr: [usize; 17],
    vals: Vec<u8>,
}

impl HuffDecode {
    fn from_bits_vals(bits: &[u8; 16], vals: Vec<u8>) -> Self {
        let mut min_code = [0i32; 17];
        let mut max_code = [-1i32; 17];
        let mut val_ptr = [0usize; 17];
        let mut code = 0i32;
        let mut idx = 0usize;
        for l in 1..=16 {
            let count = bits[l - 1] as usize;
            if count > 0 {
                val_ptr[l] = idx;
                min_code[l] = code;
                code += count as i32;
                max_code[l] = code - 1;
                idx += count;
            }
            code <<= 1;
        }
        Self {
            min_code,
            max_code,
            val_ptr,
            vals,
        }
    }
}

struct JpegBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u32,
    bits: u8,
    pending_marker: Option<u8>,
}

impl<'a> JpegBitReader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            buf: 0,
            bits: 0,
            pending_marker: None,
        }
    }

    fn next_byte(&mut self) -> Result<u8, JpegError> {
        loop {
            if self.pos >= self.data.len() {
                return Err(JpegError::InvalidData("unexpected EOF in JPEG entropy stream"));
            }
            let b = self.data[self.pos];
            self.pos += 1;
            if b != 0xFF {
                return Ok(b);
            }
            while self.pos < self.data.len() && self.data[self.pos] == 0xFF {
                self.pos += 1;
            }
            if self.pos >= self.data.len() {
                return Err(JpegError::InvalidData("truncated JPEG marker"));
            }
            let m = self.data[self.pos];
            self.pos += 1;
            if m == 0x00 {
                return Ok(0xFF);
            }
            if (0xD0..=0xD7).contains(&m) {
                self.pending_marker = Some(m);
                continue;
            }
            self.pending_marker = Some(m);
            return Ok(0);
        }
    }

    fn ensure(&mut self, n: u8) -> Result<(), JpegError> {
        while self.bits < n {
            let b = self.next_byte()?;
            self.buf = (self.buf << 8) | (b as u32);
            self.bits += 8;
        }
        Ok(())
    }

    fn read_bits(&mut self, n: u8) -> Result<u32, JpegError> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure(n)?;
        let shift = self.bits - n;
        let v = (self.buf >> shift) & ((1u32 << n) - 1);
        self.bits -= n;
        self.buf &= (1u32 << self.bits).wrapping_sub(1);
        Ok(v)
    }

    fn decode_huff(&mut self, h: &HuffDecode) -> Result<u8, JpegError> {
        let mut code = 0i32;
        for l in 1..=16 {
            code = (code << 1) | (self.read_bits(1)? as i32);
            if h.max_code[l] >= 0 && code <= h.max_code[l] {
                let idx = h.val_ptr[l] + (code - h.min_code[l]) as usize;
                return h
                    .vals
                    .get(idx)
                    .copied()
                    .ok_or(JpegError::InvalidData("invalid JPEG Huffman code"));
            }
        }
        Err(JpegError::InvalidData("JPEG Huffman code length > 16"))
    }

    fn read_signed(&mut self, n: u8) -> Result<i32, JpegError> {
        if n == 0 {
            return Ok(0);
        }
        if n > 15 {
            return Err(JpegError::InvalidData(
                "JPEG coefficient bit length exceeds 15",
            ));
        }
        let v = self.read_bits(n)? as i32;
        let half = 1i32 << (n - 1);
        if v < half {
            Ok(v - (1i32 << n) + 1)
        } else {
            Ok(v)
        }
    }

    fn reset_restart(&mut self) {
        self.buf = 0;
        self.bits = 0;
        self.pending_marker = None;
    }
}

#[derive(Clone, Copy)]
struct Component {
    id: u8,
    h_samp: u8,
    v_samp: u8,
    q_id: u8,
    dc_id: u8,
    ac_id: u8,
}

pub struct Decoder<R: Read> {
    reader: R,
    info: Option<ImageInfo>,
}

impl<R: Read> Decoder<R> {
    pub fn new(reader: R) -> Self {
        Self { reader, info: None }
    }

    pub fn info(&self) -> Option<ImageInfo> {
        self.info
    }

    pub fn decode(&mut self) -> Result<Vec<u8>, JpegError> {
        let mut bytes = Vec::new();
        self.reader.read_to_end(&mut bytes)?;
        let (info, pixels) = decode_jpeg_bytes(&bytes)?;
        self.info = Some(info);
        Ok(pixels)
    }
}

fn decode_jpeg_bytes(bytes: &[u8]) -> Result<(ImageInfo, Vec<u8>), JpegError> {
    if bytes.len() < 4 || bytes[0..2] != [0xFF, 0xD8] {
        return Err(JpegError::InvalidData("missing JPEG SOI marker"));
    }
    let mut pos = 2usize;
    let mut quants: [Option<[u16; 64]>; 4] = [None, None, None, None];
    let mut dc_huffs: [Option<HuffDecode>; 4] = [None, None, None, None];
    let mut ac_huffs: [Option<HuffDecode>; 4] = [None, None, None, None];
    let mut width = 0u16;
    let mut height = 0u16;
    let mut comps: Vec<Component> = Vec::new();
    let mut restart_interval = 0u16;

    while pos + 2 <= bytes.len() {
        while pos < bytes.len() && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;
        if marker == 0xD9 {
            break;
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if pos + 2 > bytes.len() {
            return Err(JpegError::InvalidData("truncated JPEG marker segment"));
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return Err(JpegError::InvalidData("invalid JPEG segment length"));
        }
        let seg = &bytes[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xDB => {
                let mut sp = 0usize;
                while sp < seg.len() {
                    let info = seg[sp];
                    sp += 1;
                    let prec = info >> 4;
                    let id = (info & 0x0F) as usize;
                    if id >= 4 {
                        return Err(JpegError::InvalidData("invalid DQT table id"));
                    }
                    let mut qt = [0u16; 64];
                    if prec == 0 {
                        if sp + 64 > seg.len() {
                            return Err(JpegError::InvalidData("truncated DQT"));
                        }
                        for i in 0..64 {
                            qt[ZIGZAG[i]] = seg[sp + i] as u16;
                        }
                        sp += 64;
                    } else {
                        if sp + 128 > seg.len() {
                            return Err(JpegError::InvalidData("truncated 16-bit DQT"));
                        }
                        for i in 0..64 {
                            qt[ZIGZAG[i]] =
                                u16::from_be_bytes([seg[sp + i * 2], seg[sp + i * 2 + 1]]);
                        }
                        sp += 128;
                    }
                    quants[id] = Some(qt);
                }
            }
            0xC0 | 0xC1 => {
                if seg.len() < 6 {
                    return Err(JpegError::InvalidData("truncated SOF0"));
                }
                if seg[0] != 8 {
                    return Err(JpegError::InvalidData("only 8-bit JPEG precision supported"));
                }
                height = u16::from_be_bytes([seg[1], seg[2]]);
                width = u16::from_be_bytes([seg[3], seg[4]]);
                if width == 0 || height == 0 || (width as u64) * (height as u64) > 64_000_000 {
                    return Err(JpegError::InvalidData("invalid JPEG image dimensions"));
                }
                let n = seg[5] as usize;
                if seg.len() != 6 + n * 3 || !(1..=4).contains(&n) {
                    return Err(JpegError::InvalidData("invalid JPEG component count"));
                }
                comps.clear();
                for i in 0..n {
                    let id = seg[6 + i * 3];
                    let samp = seg[7 + i * 3];
                    let q_id = seg[8 + i * 3];
                    let h_samp = samp >> 4;
                    let v_samp = samp & 0x0F;
                    if h_samp == 0 || v_samp == 0 || h_samp > 4 || v_samp > 4 || q_id >= 4 {
                        return Err(JpegError::InvalidData(
                            "invalid JPEG component sampling or quantization id",
                        ));
                    }
                    comps.push(Component {
                        id,
                        h_samp,
                        v_samp,
                        q_id,
                        dc_id: 0,
                        ac_id: 0,
                    });
                }
            }
            0xC2 => {
                return Err(JpegError::InvalidData(
                    "progressive JPEG (SOF2) not supported in baseline decoder",
                ));
            }
            0xC4 => {
                let mut sp = 0usize;
                while sp < seg.len() {
                    if sp + 17 > seg.len() {
                        return Err(JpegError::InvalidData("truncated DHT"));
                    }
                    let tc_th = seg[sp];
                    sp += 1;
                    let class = tc_th >> 4;
                    let id = (tc_th & 0x0F) as usize;
                    if id >= 4 {
                        return Err(JpegError::InvalidData("invalid DHT table id"));
                    }
                    let bits: [u8; 16] = seg[sp..sp + 16].try_into().unwrap();
                    sp += 16;
                    let count: usize = bits.iter().map(|&b| b as usize).sum();
                    if sp + count > seg.len() {
                        return Err(JpegError::InvalidData("truncated DHT values"));
                    }
                    let vals = seg[sp..sp + count].to_vec();
                    sp += count;
                    let dec = HuffDecode::from_bits_vals(&bits, vals);
                    if class == 0 {
                        dc_huffs[id] = Some(dec);
                    } else {
                        ac_huffs[id] = Some(dec);
                    }
                }
            }
            0xDD => {
                if seg.len() >= 2 {
                    restart_interval = u16::from_be_bytes([seg[0], seg[1]]);
                }
            }
            0xDA => {
                if width == 0 || height == 0 || comps.is_empty() {
                    return Err(JpegError::InvalidData("SOS before SOF"));
                }
                let n = seg[0] as usize;
                if seg.len() < 1 + n * 2 + 3 {
                    return Err(JpegError::InvalidData("invalid SOS header"));
                }
                for i in 0..n {
                    let cid = seg[1 + i * 2];
                    let td_ta = seg[2 + i * 2];
                    let dc_id = td_ta >> 4;
                    let ac_id = td_ta & 0x0F;
                    if dc_id >= 4 || ac_id >= 4 {
                        return Err(JpegError::InvalidData("invalid SOS Huffman table id"));
                    }
                    if let Some(c) = comps.iter_mut().find(|c| c.id == cid) {
                        c.dc_id = dc_id;
                        c.ac_id = ac_id;
                    }
                }

                let max_h = comps.iter().map(|c| c.h_samp as usize).max().unwrap_or(1);
                let max_v = comps.iter().map(|c| c.v_samp as usize).max().unwrap_or(1);
                if max_h == 0 || max_v == 0 {
                    return Err(JpegError::InvalidData("invalid JPEG sampling factor"));
                }
                let mcu_w = max_h * 8;
                let mcu_h = max_v * 8;
                let mcu_cols = (width as usize + mcu_w - 1) / mcu_w;
                let mcu_rows = (height as usize + mcu_h - 1) / mcu_h;

                let mut comp_bufs: Vec<Vec<u8>> = Vec::with_capacity(comps.len());
                for c in &comps {
                    let buf_len = mcu_cols
                        .checked_mul(c.h_samp as usize)
                        .and_then(|v| v.checked_mul(8))
                        .and_then(|v| v.checked_mul(mcu_rows))
                        .and_then(|v| v.checked_mul(c.v_samp as usize))
                        .and_then(|v| v.checked_mul(8))
                        .filter(|&v| v <= 256_000_000)
                        .ok_or(JpegError::InvalidData("JPEG component buffer overflow"))?;
                    comp_bufs.push(vec![0u8; buf_len]);
                }

                let mut br = JpegBitReader::new(bytes, pos);
                let mut prev_dc = vec![0i32; comps.len()];
                let mut mcu_count = 0usize;

                for my in 0..mcu_rows {
                    for mx in 0..mcu_cols {
                        if restart_interval > 0
                            && mcu_count > 0
                            && mcu_count % restart_interval as usize == 0
                        {
                            br.reset_restart();
                            prev_dc.fill(0);
                        }
                        mcu_count += 1;

                        for (ci, comp) in comps.iter().enumerate() {
                            let qt = quants[comp.q_id as usize]
                                .as_ref()
                                .ok_or(JpegError::InvalidData("missing DQT"))?;
                            let dc_h = dc_huffs[comp.dc_id as usize]
                                .as_ref()
                                .ok_or(JpegError::InvalidData("missing DC DHT"))?;
                            let ac_h = ac_huffs[comp.ac_id as usize]
                                .as_ref()
                                .ok_or(JpegError::InvalidData("missing AC DHT"))?;
                            let stride = mcu_cols * (comp.h_samp as usize) * 8;

                            for vy in 0..(comp.v_samp as usize) {
                                for hx in 0..(comp.h_samp as usize) {
                                    let mut coeffs = [0.0f32; 64];
                                    let dc_cat = br.decode_huff(dc_h)?;
                                    let dc_diff = br.read_signed(dc_cat)?;
                                    prev_dc[ci] += dc_diff;
                                    coeffs[0] = (prev_dc[ci] * qt[0] as i32) as f32;

                                    let mut k = 1usize;
                                    while k < 64 {
                                        let rs = br.decode_huff(ac_h)?;
                                        if rs == 0x00 {
                                            break;
                                        }
                                        let run = (rs >> 4) as usize;
                                        let size = rs & 0x0F;
                                        k += run;
                                        if k >= 64 {
                                            break;
                                        }
                                        if size > 0 {
                                            let val = br.read_signed(size)?;
                                            let nat = ZIGZAG[k];
                                            coeffs[nat] = (val * qt[nat] as i32) as f32;
                                        }
                                        k += 1;
                                    }

                                    let block_px = idct_8x8(&coeffs);
                                    let bx = (mx * (comp.h_samp as usize) + hx) * 8;
                                    let by = (my * (comp.v_samp as usize) + vy) * 8;
                                    for py in 0..8 {
                                        let dst = (by + py) * stride + bx;
                                        comp_bufs[ci][dst..dst + 8]
                                            .copy_from_slice(&block_px[py * 8..py * 8 + 8]);
                                    }
                                }
                            }
                        }
                    }
                }

                let w = width as usize;
                let h = height as usize;
                if comps.len() == 1 {
                    let stride = mcu_cols * (comps[0].h_samp as usize) * 8;
                    let mut out = Vec::with_capacity(w * h);
                    for y in 0..h {
                        out.extend_from_slice(&comp_bufs[0][y * stride..y * stride + w]);
                    }
                    return Ok((
                        ImageInfo {
                            width,
                            height,
                            pixel_format: PixelFormat::L8,
                        },
                        out,
                    ));
                }

                if comps.len() >= 3 {
                    let mut out = Vec::with_capacity(w * h * 3);
                    let strides: Vec<usize> = comps
                        .iter()
                        .map(|c| mcu_cols * (c.h_samp as usize) * 8)
                        .collect();
                    for y in 0..h {
                        for x in 0..w {
                            let sample = |ci: usize| -> f32 {
                                let sx = (x * comps[ci].h_samp as usize) / max_h;
                                let sy = (y * comps[ci].v_samp as usize) / max_v;
                                comp_bufs[ci][sy * strides[ci] + sx] as f32
                            };
                            let yy = sample(0);
                            let cb = sample(1) - 128.0;
                            let cr = sample(2) - 128.0;
                            let r = (yy + 1.402 * cr).round().clamp(0.0, 255.0) as u8;
                            let g = (yy - 0.344136 * cb - 0.714136 * cr)
                                .round()
                                .clamp(0.0, 255.0) as u8;
                            let b = (yy + 1.772 * cb).round().clamp(0.0, 255.0) as u8;
                            out.extend_from_slice(&[r, g, b]);
                        }
                    }
                    return Ok((
                        ImageInfo {
                            width,
                            height,
                            pixel_format: PixelFormat::RGB24,
                        },
                        out,
                    ));
                }
            }
            _ => {}
        }
    }

    Err(JpegError::InvalidData("missing JPEG SOS image scan"))
}

pub fn encode_rgb8(
    width: u16,
    height: u16,
    quality: u8,
    rgb: &[u8],
) -> Result<Vec<u8>, JpegError> {
    let mut out = Vec::new();
    Encoder::new(&mut out, quality).encode(rgb, width, height, ColorType::Rgb)?;
    Ok(out)
}

pub fn encode_rgba8(
    width: u16,
    height: u16,
    quality: u8,
    rgba: &[u8],
) -> Result<Vec<u8>, JpegError> {
    let mut out = Vec::new();
    Encoder::new(&mut out, quality).encode(rgba, width, height, ColorType::Rgba)?;
    Ok(out)
}

pub fn decode(bytes: &[u8]) -> Result<(ImageInfo, Vec<u8>), JpegError> {
    let mut dec = Decoder::new(io::Cursor::new(bytes));
    let px = dec.decode()?;
    let info = dec.info().ok_or(JpegError::InvalidData("missing JPEG info"))?;
    Ok((info, px))
}
