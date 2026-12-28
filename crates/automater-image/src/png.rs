//! Pure-Rust PNG encoder and decoder (IHDR/PLTE/tRNS/IDAT/IEND, all 5 scanline filters, Adam7).

use std::fmt;
use std::io::{self, Read, Write};

use automater_compress::deflate::{zlib_compress, zlib_decompress_with_limit};
use automater_compress::hash::crc32;

const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const MAX_PNG_PIXELS: u64 = 64_000_000;

fn validate_png_color_depth(color_type: ColorType, bit_depth: BitDepth) -> Result<(), PngError> {
    let valid = match color_type {
        ColorType::Grayscale => matches!(
            bit_depth,
            BitDepth::One | BitDepth::Two | BitDepth::Four | BitDepth::Eight | BitDepth::Sixteen
        ),
        ColorType::Rgb | ColorType::GrayscaleAlpha | ColorType::Rgba => {
            matches!(bit_depth, BitDepth::Eight | BitDepth::Sixteen)
        }
        ColorType::Indexed => matches!(
            bit_depth,
            BitDepth::One | BitDepth::Two | BitDepth::Four | BitDepth::Eight
        ),
    };
    if valid {
        Ok(())
    } else {
        Err(PngError::InvalidData(
            "invalid PNG color_type and bit_depth combination",
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ColorType {
    Grayscale = 0,
    Rgb = 2,
    Indexed = 3,
    GrayscaleAlpha = 4,
    Rgba = 6,
}

impl ColorType {
    fn from_u8(v: u8) -> Result<Self, PngError> {
        match v {
            0 => Ok(Self::Grayscale),
            2 => Ok(Self::Rgb),
            3 => Ok(Self::Indexed),
            4 => Ok(Self::GrayscaleAlpha),
            6 => Ok(Self::Rgba),
            _ => Err(PngError::InvalidData("invalid PNG color type")),
        }
    }

    pub fn samples(self) -> usize {
        match self {
            Self::Grayscale | Self::Indexed => 1,
            Self::GrayscaleAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BitDepth {
    One = 1,
    Two = 2,
    Four = 4,
    Eight = 8,
    Sixteen = 16,
}

impl BitDepth {
    fn from_u8(v: u8) -> Result<Self, PngError> {
        match v {
            1 => Ok(Self::One),
            2 => Ok(Self::Two),
            4 => Ok(Self::Four),
            8 => Ok(Self::Eight),
            16 => Ok(Self::Sixteen),
            _ => Err(PngError::InvalidData("invalid PNG bit depth")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Transformations(u32);

impl Transformations {
    pub const IDENTITY: Self = Self(0);
    pub const EXPAND: Self = Self(1);
    pub const STRIP_16: Self = Self(2);
    pub const ALPHA: Self = Self(4);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl std::ops::BitOr for Transformations {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

#[derive(Debug)]
pub enum PngError {
    Io(io::Error),
    InvalidData(&'static str),
    Message(String),
}

impl fmt::Display for PngError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "PNG I/O error: {e}"),
            Self::InvalidData(msg) => write!(f, "PNG error: {msg}"),
            Self::Message(msg) => write!(f, "PNG error: {msg}"),
        }
    }
}

impl std::error::Error for PngError {}

impl From<io::Error> for PngError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Clone, Debug)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub color_type: ColorType,
    pub bit_depth: BitDepth,
    pub interlaced: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct OutputInfo {
    pub width: u32,
    pub height: u32,
    pub color_type: ColorType,
    pub bit_depth: BitDepth,
    pub line_size: usize,
}

impl OutputInfo {
    pub fn buffer_size(&self) -> usize {
        self.line_size * self.height as usize
    }
}

pub struct Decoder<R: Read> {
    reader: R,
    transforms: Transformations,
}

impl<R: Read> Decoder<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            transforms: Transformations::IDENTITY,
        }
    }

    pub fn set_transformations(&mut self, transforms: Transformations) {
        self.transforms = transforms;
    }

    pub fn read_info(mut self) -> Result<Reader, PngError> {
        let mut bytes = Vec::new();
        self.reader.read_to_end(&mut bytes)?;
        parse_png(&bytes, self.transforms)
    }
}

pub struct Reader {
    info: Info,
    out_info: OutputInfo,
    pixels: Vec<u8>,
}

impl Reader {
    pub fn info(&self) -> &Info {
        &self.info
    }

    pub fn output_buffer_size(&self) -> usize {
        self.out_info.buffer_size()
    }

    pub fn next_frame(&mut self, buf: &mut [u8]) -> Result<OutputInfo, PngError> {
        let needed = self.pixels.len();
        if buf.len() < needed {
            return Err(PngError::InvalidData("output buffer too small for PNG frame"));
        }
        buf[..needed].copy_from_slice(&self.pixels);
        Ok(self.out_info)
    }
}

fn paeth_predictor(a: u8, b: u8, c: u8) -> u8 {
    let a = a as i32;
    let b = b as i32;
    let c = c as i32;
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

fn unfilter_scanlines(
    raw: &[u8],
    width: usize,
    height: usize,
    bpp: usize,
    bits_per_pixel: usize,
) -> Result<Vec<u8>, PngError> {
    if width == 0 || height == 0 {
        return Ok(Vec::new());
    }
    let row_bytes = (width * bits_per_pixel + 7) / 8;
    let stride = 1 + row_bytes;
    if raw.len() < height * stride {
        return Err(PngError::InvalidData("truncated PNG scanline data"));
    }
    let mut out = vec![0u8; height * row_bytes];
    for y in 0..height {
        let filter = raw[y * stride];
        let src = &raw[y * stride + 1..y * stride + stride];
        let dst_start = y * row_bytes;
        for x in 0..row_bytes {
            let f = src[x];
            let a = if x >= bpp { out[dst_start + x - bpp] } else { 0 };
            let b = if y > 0 { out[(y - 1) * row_bytes + x] } else { 0 };
            let c = if x >= bpp && y > 0 {
                out[(y - 1) * row_bytes + x - bpp]
            } else {
                0
            };
            out[dst_start + x] = match filter {
                0 => f,
                1 => f.wrapping_add(a),
                2 => f.wrapping_add(b),
                3 => f.wrapping_add(((a as u16 + b as u16) / 2) as u8),
                4 => f.wrapping_add(paeth_predictor(a, b, c)),
                _ => return Err(PngError::InvalidData("invalid PNG filter type")),
            };
        }
    }
    Ok(out)
}

fn parse_png(bytes: &[u8], transforms: Transformations) -> Result<Reader, PngError> {
    if bytes.len() < 8 || bytes[..8] != PNG_SIG {
        return Err(PngError::InvalidData("invalid PNG signature"));
    }
    let mut pos = 8usize;
    let mut info: Option<Info> = None;
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut trns: Vec<u8> = Vec::new();
    let mut idat = Vec::new();
    let mut seen_iend = false;

    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        pos += 8;
        if pos + len + 4 > bytes.len() {
            return Err(PngError::InvalidData("truncated PNG chunk"));
        }
        let data = &bytes[pos..pos + len];
        let expected_crc = u32::from_be_bytes(bytes[pos + len..pos + len + 4].try_into().unwrap());
        let mut crc_buf = Vec::with_capacity(4 + len);
        crc_buf.extend_from_slice(kind);
        crc_buf.extend_from_slice(data);
        if crc32(&crc_buf) != expected_crc {
            return Err(PngError::InvalidData("PNG chunk CRC mismatch"));
        }
        pos += len + 4;

        match kind {
            b"IHDR" => {
                if data.len() != 13 || info.is_some() {
                    return Err(PngError::InvalidData("invalid PNG IHDR chunk"));
                }
                let width = u32::from_be_bytes(data[0..4].try_into().unwrap());
                let height = u32::from_be_bytes(data[4..8].try_into().unwrap());
                let bit_depth = BitDepth::from_u8(data[8])?;
                let color_type = ColorType::from_u8(data[9])?;
                if data[10] != 0 || data[11] != 0 || data[12] > 1 {
                    return Err(PngError::InvalidData("unsupported PNG compression/filter/interlace"));
                }
                if width == 0 || height == 0 || width > 32768 || height > 32768 {
                    return Err(PngError::InvalidData("invalid PNG dimensions"));
                }
                if (width as u64) * (height as u64) > MAX_PNG_PIXELS {
                    return Err(PngError::InvalidData("PNG pixel count exceeds safety cap"));
                }
                validate_png_color_depth(color_type, bit_depth)?;
                info = Some(Info {
                    width,
                    height,
                    color_type,
                    bit_depth,
                    interlaced: data[12] == 1,
                });
            }
            b"PLTE" => {
                if data.len() % 3 != 0 || data.len() > 256 * 3 {
                    return Err(PngError::InvalidData("invalid PNG PLTE chunk"));
                }
                for c in data.chunks_exact(3) {
                    palette.push([c[0], c[1], c[2]]);
                }
            }
            b"tRNS" => {
                trns = data.to_vec();
            }
            b"IDAT" => {
                idat.extend_from_slice(data);
            }
            b"IEND" => {
                seen_iend = true;
                break;
            }
            _ => {}
        }
    }

    let info = info.ok_or(PngError::InvalidData("missing PNG IHDR chunk"))?;
    if !seen_iend || idat.is_empty() {
        return Err(PngError::InvalidData("missing PNG IDAT or IEND"));
    }

    let bits_per_pixel = info.color_type.samples() * (info.bit_depth as usize);
    let bpp = (bits_per_pixel + 7) / 8;
    let max_decompressed = {
        let w = info.width as usize;
        let h = info.height as usize;
        let row = (w * bits_per_pixel + 7) / 8;
        h.saturating_mul(1 + row).saturating_add(h.saturating_mul(2) + 16)
    };
    let decompressed = zlib_decompress_with_limit(&idat, max_decompressed)
        .map_err(|e| PngError::Message(format!("zlib error: {e}")))?;

    let mut pixels = if !info.interlaced {
        unfilter_scanlines(
            &decompressed,
            info.width as usize,
            info.height as usize,
            bpp,
            bits_per_pixel,
        )?
    } else {
        // Adam7 deinterlacing
        const X0: [usize; 7] = [0, 4, 0, 2, 0, 1, 0];
        const Y0: [usize; 7] = [0, 0, 4, 0, 2, 0, 1];
        const DX: [usize; 7] = [8, 8, 4, 4, 2, 2, 1];
        const DY: [usize; 7] = [8, 8, 8, 4, 4, 2, 2];
        let full_row_bytes = (info.width as usize * bits_per_pixel + 7) / 8;
        let mut full = vec![0u8; info.height as usize * full_row_bytes];
        let mut offset = 0usize;
        for pass in 0..7 {
            let pw = ((info.width as usize).saturating_sub(X0[pass]) + DX[pass] - 1) / DX[pass];
            let ph = ((info.height as usize).saturating_sub(Y0[pass]) + DY[pass] - 1) / DY[pass];
            if pw == 0 || ph == 0 {
                continue;
            }
            let p_row_bytes = (pw * bits_per_pixel + 7) / 8;
            let p_stride = (1 + p_row_bytes) * ph;
            if offset + p_stride > decompressed.len() {
                return Err(PngError::InvalidData("truncated Adam7 pass"));
            }
            let pass_px = unfilter_scanlines(
                &decompressed[offset..offset + p_stride],
                pw,
                ph,
                bpp,
                bits_per_pixel,
            )?;
            offset += p_stride;
            for py in 0..ph {
                let y = Y0[pass] + py * DY[pass];
                for px in 0..pw {
                    let x = X0[pass] + px * DX[pass];
                    if bits_per_pixel >= 8 {
                        let s = (py * pw + px) * bpp;
                        let d = y * full_row_bytes + x * bpp;
                        full[d..d + bpp].copy_from_slice(&pass_px[s..s + bpp]);
                    } else {
                        let bit_off = px * bits_per_pixel;
                        let s_idx = py * p_row_bytes + bit_off / 8;
                        let d_bit = x * bits_per_pixel;
                        let d_idx = y * full_row_bytes + d_bit / 8;
                        let Some(&byte) = pass_px.get(s_idx) else {
                            return Err(PngError::InvalidData("truncated Adam7 packed scanline"));
                        };
                        let s_rem = 8usize.saturating_sub(bits_per_pixel + (bit_off % 8));
                        let val = (byte >> s_rem) & (((1u16 << bits_per_pixel) - 1) as u8);
                        let d_rem = 8usize.saturating_sub(bits_per_pixel + (d_bit % 8));
                        let dst = full.get_mut(d_idx).ok_or(PngError::InvalidData(
                            "Adam7 packed destination out of bounds",
                        ))?;
                        *dst |= val << d_rem;
                    }
                }
            }
        }
        full
    };

    let mut out_color = info.color_type;
    let mut out_depth = info.bit_depth;

    if transforms.contains(Transformations::EXPAND) {
        let w = info.width as usize;
        let h = info.height as usize;
        if out_color == ColorType::Indexed {
            let mut expanded = Vec::with_capacity(w * h * if trns.is_empty() { 3 } else { 4 });
            let bd = out_depth as usize;
            let row_bytes = (w * bd + 7) / 8;
            for y in 0..h {
                for x in 0..w {
                    let idx = if bd == 8 {
                        pixels[y * row_bytes + x] as usize
                    } else {
                        let bit = x * bd;
                        ((pixels[y * row_bytes + bit / 8] >> (8 - bd - (bit % 8)))
                            & (((1u16 << bd) - 1) as u8)) as usize
                    };
                    let rgb = *palette
                        .get(idx)
                        .ok_or(PngError::InvalidData("palette index out of range"))?;
                    expanded.extend_from_slice(&rgb);
                    if !trns.is_empty() {
                        expanded.push(*trns.get(idx).unwrap_or(&255));
                    }
                }
            }
            pixels = expanded;
            out_color = if trns.is_empty() {
                ColorType::Rgb
            } else {
                ColorType::Rgba
            };
            out_depth = BitDepth::Eight;
        } else if (out_depth as usize) < 8 {
            let bd = out_depth as usize;
            let max_v = ((1u32 << bd) - 1) as f32;
            let row_bytes = (w * bd + 7) / 8;
            let gray_key = if out_color == ColorType::Grayscale && trns.len() >= 2 {
                Some(u16::from_be_bytes([trns[0], trns[1]]))
            } else {
                None
            };
            let mut expanded = Vec::with_capacity(w * h * if gray_key.is_some() { 2 } else { 1 });
            for y in 0..h {
                for x in 0..w {
                    let bit = x * bd;
                    let v = ((pixels[y * row_bytes + bit / 8] >> (8 - bd - (bit % 8)))
                        & (((1u16 << bd) - 1) as u8)) as u16;
                    let scaled = ((v as f32 * 255.0) / max_v).round() as u8;
                    expanded.push(scaled);
                    if let Some(key) = gray_key {
                        expanded.push(if v == key { 0 } else { 255 });
                    }
                }
            }
            pixels = expanded;
            if gray_key.is_some() {
                out_color = ColorType::GrayscaleAlpha;
            }
            out_depth = BitDepth::Eight;
        }
        if !trns.is_empty() && matches!(out_color, ColorType::Grayscale | ColorType::Rgb) {
            match (out_color, out_depth) {
                (ColorType::Grayscale, BitDepth::Eight) if trns.len() >= 2 => {
                    let key = trns[1];
                    let mut out = Vec::with_capacity(pixels.len() * 2);
                    for p in pixels {
                        out.push(p);
                        out.push(if p == key { 0 } else { 255 });
                    }
                    pixels = out;
                    out_color = ColorType::GrayscaleAlpha;
                }
                (ColorType::Grayscale, BitDepth::Sixteen) if trns.len() >= 2 => {
                    let key = u16::from_be_bytes([trns[0], trns[1]]);
                    let mut out = Vec::with_capacity(pixels.len() * 2);
                    for pair in pixels.chunks_exact(2) {
                        let sample = u16::from_be_bytes([pair[0], pair[1]]);
                        out.extend_from_slice(pair);
                        if sample == key {
                            out.extend_from_slice(&[0, 0]);
                        } else {
                            out.extend_from_slice(&[255, 255]);
                        }
                    }
                    pixels = out;
                    out_color = ColorType::GrayscaleAlpha;
                }
                (ColorType::Rgb, BitDepth::Eight) if trns.len() >= 6 => {
                    let (kr, kg, kb) = (trns[1], trns[3], trns[5]);
                    let mut out = Vec::with_capacity((pixels.len() / 3) * 4);
                    for rgb in pixels.chunks_exact(3) {
                        out.extend_from_slice(rgb);
                        out.push(if rgb == [kr, kg, kb] { 0 } else { 255 });
                    }
                    pixels = out;
                    out_color = ColorType::Rgba;
                }
                (ColorType::Rgb, BitDepth::Sixteen) if trns.len() >= 6 => {
                    let kr = u16::from_be_bytes([trns[0], trns[1]]);
                    let kg = u16::from_be_bytes([trns[2], trns[3]]);
                    let kb = u16::from_be_bytes([trns[4], trns[5]]);
                    let mut out = Vec::with_capacity((pixels.len() / 6) * 8);
                    for rgb in pixels.chunks_exact(6) {
                        let sr = u16::from_be_bytes([rgb[0], rgb[1]]);
                        let sg = u16::from_be_bytes([rgb[2], rgb[3]]);
                        let sb = u16::from_be_bytes([rgb[4], rgb[5]]);
                        out.extend_from_slice(rgb);
                        if sr == kr && sg == kg && sb == kb {
                            out.extend_from_slice(&[0, 0]);
                        } else {
                            out.extend_from_slice(&[255, 255]);
                        }
                    }
                    pixels = out;
                    out_color = ColorType::Rgba;
                }
                _ => {}
            }
        }
    }

    if transforms.contains(Transformations::STRIP_16) && out_depth == BitDepth::Sixteen {
        let mut stripped = Vec::with_capacity(pixels.len() / 2);
        for pair in pixels.chunks_exact(2) {
            stripped.push(pair[0]);
        }
        pixels = stripped;
        out_depth = BitDepth::Eight;
    }

    let line_size =
        (info.width as usize * out_color.samples() * (out_depth as usize) + 7) / 8;
    let out_info = OutputInfo {
        width: info.width,
        height: info.height,
        color_type: out_color,
        bit_depth: out_depth,
        line_size,
    };
    Ok(Reader {
        info,
        out_info,
        pixels,
    })
}

pub struct Encoder<W: Write> {
    writer: W,
    width: u32,
    height: u32,
    color_type: ColorType,
    bit_depth: BitDepth,
    palette: Option<Vec<u8>>,
    trns: Option<Vec<u8>>,
}

impl<W: Write> Encoder<W> {
    pub fn new(writer: W, width: u32, height: u32) -> Self {
        Self {
            writer,
            width,
            height,
            color_type: ColorType::Rgba,
            bit_depth: BitDepth::Eight,
            palette: None,
            trns: None,
        }
    }

    pub fn set_color(&mut self, color: ColorType) {
        self.color_type = color;
    }

    pub fn set_depth(&mut self, depth: BitDepth) {
        self.bit_depth = depth;
    }

    pub fn set_palette(&mut self, palette: Vec<u8>) {
        self.palette = Some(palette);
    }

    pub fn set_trns(&mut self, trns: Vec<u8>) {
        self.trns = Some(trns);
    }

    pub fn write_header(mut self) -> Result<PngWriter<W>, PngError> {
        self.writer.write_all(&PNG_SIG)?;
        let mut ihdr = [0u8; 13];
        ihdr[0..4].copy_from_slice(&self.width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&self.height.to_be_bytes());
        ihdr[8] = self.bit_depth as u8;
        ihdr[9] = self.color_type as u8;
        write_chunk(&mut self.writer, b"IHDR", &ihdr)?;
        if let Some(plte) = &self.palette {
            write_chunk(&mut self.writer, b"PLTE", plte)?;
        }
        if let Some(trns) = &self.trns {
            write_chunk(&mut self.writer, b"tRNS", trns)?;
        }
        Ok(PngWriter {
            writer: self.writer,
            width: self.width,
            height: self.height,
            color_type: self.color_type,
            bit_depth: self.bit_depth,
        })
    }
}

pub struct PngWriter<W: Write> {
    writer: W,
    width: u32,
    height: u32,
    color_type: ColorType,
    bit_depth: BitDepth,
}

impl<W: Write> PngWriter<W> {
    pub fn write_image_data(&mut self, data: &[u8]) -> Result<(), PngError> {
        let bpp = (self.color_type.samples() * (self.bit_depth as usize) + 7) / 8;
        let row_bytes = self.width as usize * bpp;
        let expected = row_bytes * self.height as usize;
        if data.len() != expected {
            return Err(PngError::InvalidData("PNG image data length mismatch"));
        }
        // Use Sub filter (1) for better compression on smooth pixels
        let mut raw = Vec::with_capacity(self.height as usize * (1 + row_bytes));
        for y in 0..self.height as usize {
            let row = &data[y * row_bytes..(y + 1) * row_bytes];
            raw.push(1); // Sub filter
            for x in 0..row_bytes {
                let left = if x >= bpp { row[x - bpp] } else { 0 };
                raw.push(row[x].wrapping_sub(left));
            }
        }
        let compressed = zlib_compress(&raw);
        write_chunk(&mut self.writer, b"IDAT", &compressed)?;
        write_chunk(&mut self.writer, b"IEND", &[])?;
        Ok(())
    }

    pub fn finish(self) -> Result<(), PngError> {
        Ok(())
    }
}

fn write_chunk<W: Write>(w: &mut W, kind: &[u8; 4], data: &[u8]) -> io::Result<()> {
    w.write_all(&(data.len() as u32).to_be_bytes())?;
    w.write_all(kind)?;
    w.write_all(data)?;
    let mut crc_buf = Vec::with_capacity(4 + data.len());
    crc_buf.extend_from_slice(kind);
    crc_buf.extend_from_slice(data);
    w.write_all(&crc32(&crc_buf).to_be_bytes())?;
    Ok(())
}

pub fn encode_rgba8(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, PngError> {
    let mut out = Vec::new();
    let mut enc = Encoder::new(&mut out, width, height);
    enc.set_color(ColorType::Rgba);
    enc.set_depth(BitDepth::Eight);
    enc.write_header()?.write_image_data(rgba)?;
    Ok(out)
}

pub fn decode_rgba8(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), PngError> {
    let mut dec = Decoder::new(io::Cursor::new(bytes));
    dec.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = dec.read_info()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let rgba = match info.color_type {
        ColorType::Rgba => buf,
        ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for rgb in buf.chunks_exact(3) {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            out
        }
        ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for ga in buf.chunks_exact(2) {
                out.extend_from_slice(&[ga[0], ga[0], ga[0], ga[1]]);
            }
            out
        }
        ColorType::Grayscale => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for g in buf {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        ColorType::Indexed => unreachable!(),
    };
    Ok((info.width, info.height, rgba))
}
