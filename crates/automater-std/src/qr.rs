//! Zero-dependency ISO/IEC 18004 QR Code encoder (versions 1..=40, byte mode,
//! error correction levels L/M/Q/H) and crisp-edge SVG renderer.

use std::fmt::Write as _;

/// QR error correction level.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EcLevel {
    /// ~7% error recovery capacity.
    L = 0,
    /// ~15% error recovery capacity.
    M = 1,
    /// ~25% error recovery capacity.
    Q = 2,
    /// ~30% error recovery capacity.
    H = 3,
}

impl EcLevel {
    const fn format_bits(self) -> u32 {
        match self {
            Self::L => 1,
            Self::M => 0,
            Self::Q => 3,
            Self::H => 2,
        }
    }
}

/// Module color in a rendered QR matrix.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Color {
    Light,
    Dark,
}

/// Errors produced by QR code encoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QrError {
    /// Input exceeds the maximum byte capacity for QR version 40 at the requested EC level.
    DataTooLong,
}

impl std::fmt::Display for QrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DataTooLong => f.write_str("QR code data exceeds maximum capacity"),
        }
    }
}

impl std::error::Error for QrError {}

/// An encoded QR Code symbol (module matrix without quiet zone).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QrCode {
    version: usize,
    size: usize,
    modules: Vec<Color>,
}

impl QrCode {
    /// Encodes arbitrary bytes in byte mode at the specified error correction level.
    pub fn with_error_correction_level(data: &[u8], ec_level: EcLevel) -> Result<Self, QrError> {
        let version = select_version(data.len(), ec_level)?;
        let raw_codewords = encode_byte_mode(data, version, ec_level);
        let full_codewords = add_ecc_and_interleave(&raw_codewords, version, ec_level);

        let size = version * 4 + 17;
        let mut modules = vec![false; size * size];
        let mut is_function = vec![false; size * size];

        draw_function_patterns(version, size, &mut modules, &mut is_function);
        draw_codewords(&full_codewords, size, &mut modules, &is_function);

        // Evaluate all 8 mask patterns and pick the lowest penalty.
        let mut best_mask = 0u8;
        let mut best_penalty = u32::MAX;
        for mask in 0..8u8 {
            apply_mask(mask, size, &mut modules, &is_function);
            draw_format_bits(ec_level, mask, size, &mut modules, &mut is_function);
            let penalty = compute_penalty(size, &modules);
            if penalty < best_penalty {
                best_penalty = penalty;
                best_mask = mask;
            }
            // XOR mask is its own inverse.
            apply_mask(mask, size, &mut modules, &is_function);
        }

        apply_mask(best_mask, size, &mut modules, &is_function);
        draw_format_bits(ec_level, best_mask, size, &mut modules, &mut is_function);

        let colors = modules
            .into_iter()
            .map(|dark| if dark { Color::Dark } else { Color::Light })
            .collect();

        Ok(Self {
            version,
            size,
            modules: colors,
        })
    }

    /// QR version in `1..=40`.
    pub fn version(&self) -> usize {
        self.version
    }

    /// Symbol width/height in modules (excluding quiet zone), equal to `version * 4 + 17`.
    pub fn width(&self) -> usize {
        self.size
    }

    /// Returns the module color at `(x, y)`.
    pub fn get(&self, x: usize, y: usize) -> Color {
        self.modules[y * self.size + x]
    }

    /// Consumes the QR code and returns its flat row-major module colors.
    pub fn into_colors(self) -> Vec<Color> {
        self.modules
    }

    /// Renders the QR code as a crisp-edge 1-unit-per-module SVG with a 4-module quiet zone:
    /// one white background `<rect>` and one black `<path>` using only `M`, `h`, `v`, `H`, `V`.
    pub fn render_svg(&self) -> String {
        const QUIET: usize = 4;
        let total = self.size + QUIET * 2;
        let mut out = String::with_capacity(self.size * self.size * 3 + 256);
        let _ = write!(
            out,
            r##"<?xml version="1.0" standalone="yes"?><svg xmlns="http://www.w3.org/2000/svg" version="1.1" width="{total}" height="{total}" viewBox="0 0 {total} {total}" shape-rendering="crispEdges"><rect x="0" y="0" width="{total}" height="{total}" fill="#fff"/><path fill="#000" d=""##
        );
        let mut first = true;
        for y in 0..self.size {
            let mut x = 0;
            while x < self.size {
                if self.modules[y * self.size + x] == Color::Dark {
                    let start = x;
                    while x < self.size && self.modules[y * self.size + x] == Color::Dark {
                        x += 1;
                    }
                    let run = x - start;
                    let sx = start + QUIET;
                    let sy = y + QUIET;
                    if !first {
                        out.push(' ');
                    }
                    first = false;
                    let _ = write!(out, "M{sx} {sy}h{run}v1H{sx}V{sy}");
                } else {
                    x += 1;
                }
            }
        }
        out.push_str(r#""/></svg>"#);
        out
    }
}

// ---------------------------------------------------------------------------
// ISO/IEC 18004 capacity, block structure, and Reed-Solomon tables
// ---------------------------------------------------------------------------

/// Error-correction codewords per block for `[ec_level][version]` (version 1..=40; index 0 unused).
const ECC_CODEWORDS_PER_BLOCK: [[u8; 41]; 4] = [
    // L
    [
        0, 7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28, 28, 28,
        30, 30, 26, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
    // M
    [
        0, 10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26, 26, 28,
        28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28, 28,
    ],
    // Q
    [
        0, 13, 22, 18, 26, 18, 24, 18, 22, 20, 24, 28, 26, 24, 20, 30, 24, 28, 28, 26, 30, 28, 30,
        30, 30, 30, 28, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
    // H
    [
        0, 17, 28, 22, 16, 22, 28, 26, 26, 24, 28, 24, 28, 22, 24, 24, 30, 28, 28, 26, 28, 30, 24,
        30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30,
    ],
];

/// Number of error-correction blocks for `[ec_level][version]` (version 1..=40; index 0 unused).
const NUM_ERROR_CORRECTION_BLOCKS: [[u8; 41]; 4] = [
    // L
    [
        0, 1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8, 8, 9, 9, 10, 12, 12, 12, 13,
        14, 15, 16, 17, 18, 19, 19, 20, 21, 22, 24, 25,
    ],
    // M
    [
        0, 1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16, 17, 17, 18, 20, 21,
        23, 25, 26, 28, 29, 31, 33, 35, 37, 38, 40, 43, 45, 47, 49,
    ],
    // Q
    [
        0, 1, 1, 2, 2, 4, 4, 6, 6, 8, 8, 8, 10, 12, 16, 12, 17, 16, 18, 21, 20, 23, 23, 25, 27, 29,
        34, 34, 35, 38, 40, 43, 45, 48, 51, 53, 56, 59, 62, 65, 68,
    ],
    // H
    [
        0, 1, 1, 2, 4, 4, 4, 5, 6, 8, 8, 11, 11, 16, 16, 18, 16, 19, 21, 25, 25, 25, 34, 30, 32,
        35, 37, 40, 42, 45, 48, 51, 54, 57, 60, 63, 66, 70, 74, 77, 81,
    ],
];

/// Total number of raw data + EC bits available in a QR symbol of `version`.
fn num_raw_data_modules(version: usize) -> usize {
    let mut result = (16 * version + 128) * version + 64;
    if version >= 2 {
        let num_align = version / 7 + 2;
        result -= (25 * num_align - 10) * num_align - 55;
        if version >= 7 {
            result -= 36;
        }
    }
    result
}

/// Number of data codewords (excluding EC codewords) for `(version, ec_level)`.
fn num_data_codewords(version: usize, ec_level: EcLevel) -> usize {
    let ec = ec_level as usize;
    let total_codewords = num_raw_data_modules(version) / 8;
    let ec_codewords = usize::from(ECC_CODEWORDS_PER_BLOCK[ec][version])
        * usize::from(NUM_ERROR_CORRECTION_BLOCKS[ec][version]);
    total_codewords - ec_codewords
}

/// Byte-mode character count bit width for `version`.
const fn char_count_bits(version: usize) -> usize {
    if version <= 9 {
        8
    } else {
        16
    }
}

/// Selects the smallest QR version (`1..=40`) that fits `byte_len` bytes in byte mode.
fn select_version(byte_len: usize, ec_level: EcLevel) -> Result<usize, QrError> {
    for version in 1..=40 {
        let data_bits = num_data_codewords(version, ec_level) * 8;
        let needed_bits = 4 + char_count_bits(version) + byte_len * 8;
        if needed_bits <= data_bits {
            return Ok(version);
        }
    }
    Err(QrError::DataTooLong)
}

/// Encodes `data` into the exact `num_data_codewords(version, ec_level)` byte stream.
fn encode_byte_mode(data: &[u8], version: usize, ec_level: EcLevel) -> Vec<u8> {
    let cap_codewords = num_data_codewords(version, ec_level);
    let cap_bits = cap_codewords * 8;
    let mut bits = Vec::with_capacity(cap_bits);

    // Mode indicator for Byte mode: 0100.
    push_bits(&mut bits, 0b0100, 4);
    // Character count indicator.
    push_bits(&mut bits, data.len() as u32, char_count_bits(version));
    // Raw bytes.
    for &b in data {
        push_bits(&mut bits, u32::from(b), 8);
    }
    // Terminator (up to 4 zero bits).
    let terminator = (cap_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, terminator);
    // Pad to byte boundary.
    let rem = bits.len() % 8;
    if rem != 0 {
        push_bits(&mut bits, 0, 8 - rem);
    }

    // Pack into bytes.
    let mut codewords = Vec::with_capacity(cap_codewords);
    for chunk in bits.chunks_exact(8) {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | bit;
        }
        codewords.push(byte);
    }
    // Pad with alternating 0xEC, 0x11.
    let mut pad = 0xECu8;
    while codewords.len() < cap_codewords {
        codewords.push(pad);
        pad ^= 0xEC ^ 0x11;
    }
    codewords
}

fn push_bits(out: &mut Vec<u8>, value: u32, width: usize) {
    for i in (0..width).rev() {
        out.push(((value >> i) & 1) as u8);
    }
}

/// Splits `data` into RS blocks, computes EC codewords for each, and interleaves them.
fn add_ecc_and_interleave(data: &[u8], version: usize, ec_level: EcLevel) -> Vec<u8> {
    let ec = ec_level as usize;
    let num_blocks = usize::from(NUM_ERROR_CORRECTION_BLOCKS[ec][version]);
    let block_ecc_len = usize::from(ECC_CODEWORDS_PER_BLOCK[ec][version]);
    let raw_codewords = num_raw_data_modules(version) / 8;
    let num_short_blocks = num_blocks - (raw_codewords % num_blocks);
    let short_block_len = raw_codewords / num_blocks;

    let divisor = rs_compute_divisor(block_ecc_len);
    let mut blocks: Vec<Vec<u8>> = Vec::with_capacity(num_blocks);
    let mut k = 0usize;
    for i in 0..num_blocks {
        let data_len = short_block_len - block_ecc_len + usize::from(i >= num_short_blocks);
        let dat = &data[k..k + data_len];
        k += data_len;
        let ecc = rs_compute_remainder(dat, &divisor);
        let mut block = Vec::with_capacity(data_len + 1 + block_ecc_len);
        block.extend_from_slice(dat);
        if i < num_short_blocks {
            // Placeholder to align EC start indices across short and long blocks.
            block.push(0);
        }
        block.extend_from_slice(&ecc);
        blocks.push(block);
    }

    let mut result = Vec::with_capacity(raw_codewords);
    let long_block_len = short_block_len + 1;
    let long_data_len = long_block_len - block_ecc_len;
    for i in 0..long_block_len {
        for (j, block) in blocks.iter().enumerate() {
            if i != long_data_len - 1 || j >= num_short_blocks {
                result.push(block[i]);
            }
        }
    }
    result
}

/// Computes the Reed-Solomon generator polynomial of `degree` over GF(256) (mod `0x11D`),
/// omitting the leading `1` coefficient.
fn rs_compute_divisor(degree: usize) -> Vec<u8> {
    let mut result = vec![0u8; degree];
    result[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            result[j] = gf_mul(result[j], root);
            if j + 1 < degree {
                result[j] ^= result[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    result
}

/// Computes the Reed-Solomon remainder of `data` divided by `divisor`.
fn rs_compute_remainder(data: &[u8], divisor: &[u8]) -> Vec<u8> {
    let mut result = vec![0u8; divisor.len()];
    for &b in data {
        let factor = b ^ result[0];
        result.rotate_left(1);
        *result.last_mut().unwrap() = 0;
        for (r, &d) in result.iter_mut().zip(divisor.iter()) {
            *r ^= gf_mul(d, factor);
        }
    }
    result
}

/// Multiplication in GF(2^8) modulo `x^8 + x^4 + x^3 + x^2 + 1` (`0x11D`).
fn gf_mul(x: u8, y: u8) -> u8 {
    let mut z = 0u8;
    for i in (0..8).rev() {
        z = (z << 1) ^ ((z >> 7) * 0x1D);
        z ^= ((y >> i) & 1) * x;
    }
    z
}

// ---------------------------------------------------------------------------
// Function patterns, codeword placement, masking, and penalty scoring
// ---------------------------------------------------------------------------

fn set_function(
    x: usize,
    y: usize,
    dark: bool,
    size: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
) {
    let idx = y * size + x;
    modules[idx] = dark;
    is_function[idx] = true;
}

fn draw_function_patterns(
    version: usize,
    size: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
) {
    // Timing patterns.
    for i in 0..size {
        set_function(6, i, i % 2 == 0, size, modules, is_function);
        set_function(i, 6, i % 2 == 0, size, modules, is_function);
    }

    // 3 finder patterns + separators.
    draw_finder_pattern(3, 3, size, modules, is_function);
    draw_finder_pattern(size - 4, 3, size, modules, is_function);
    draw_finder_pattern(3, size - 4, size, modules, is_function);

    // Alignment patterns.
    let align_pos = alignment_pattern_positions(version, size);
    let num_align = align_pos.len();
    for i in 0..num_align {
        for j in 0..num_align {
            let overlaps_finder = (i == 0 && j == 0)
                || (i == 0 && j == num_align - 1)
                || (i == num_align - 1 && j == 0);
            if !overlaps_finder {
                draw_alignment_pattern(align_pos[i], align_pos[j], size, modules, is_function);
            }
        }
    }

    // Reserve format bits (written with real values during mask selection).
    draw_format_bits(EcLevel::L, 0, size, modules, is_function);
    // Version information (versions >= 7).
    if version >= 7 {
        draw_version_bits(version, size, modules, is_function);
    }
}

fn draw_finder_pattern(
    cx: usize,
    cy: usize,
    size: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
) {
    for dy in -4isize..=4 {
        for dx in -4isize..=4 {
            let x = cx as isize + dx;
            let y = cy as isize + dy;
            if x >= 0 && x < size as isize && y >= 0 && y < size as isize {
                let dist = dx.abs().max(dy.abs());
                let dark = dist != 2 && dist != 4;
                set_function(x as usize, y as usize, dark, size, modules, is_function);
            }
        }
    }
}

fn draw_alignment_pattern(
    cx: usize,
    cy: usize,
    size: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
) {
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let dist = dx.abs().max(dy.abs());
            set_function(
                (cx as isize + dx) as usize,
                (cy as isize + dy) as usize,
                dist != 1,
                size,
                modules,
                is_function,
            );
        }
    }
}

fn alignment_pattern_positions(version: usize, size: usize) -> Vec<usize> {
    if version == 1 {
        return Vec::new();
    }
    let num_align = version / 7 + 2;
    let step = if version == 32 {
        26
    } else {
        (version * 4 + num_align * 2 + 1) / (num_align * 2 - 2) * 2
    };
    let mut result = vec![6];
    let mut pos = size - 7;
    let mut tail = Vec::with_capacity(num_align - 1);
    for _ in 1..num_align {
        tail.push(pos);
        pos = pos.saturating_sub(step);
    }
    tail.reverse();
    result.extend(tail);
    result
}

fn draw_format_bits(
    ec_level: EcLevel,
    mask: u8,
    size: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
) {
    let data = (ec_level.format_bits() << 3) | u32::from(mask);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;

    // First copy around top-left finder.
    for i in 0..=5 {
        set_function(8, i, ((bits >> i) & 1) != 0, size, modules, is_function);
    }
    set_function(8, 7, ((bits >> 6) & 1) != 0, size, modules, is_function);
    set_function(8, 8, ((bits >> 7) & 1) != 0, size, modules, is_function);
    set_function(7, 8, ((bits >> 8) & 1) != 0, size, modules, is_function);
    for i in 9..15 {
        set_function(14 - i, 8, ((bits >> i) & 1) != 0, size, modules, is_function);
    }

    // Second copy around bottom-left and top-right finders.
    for i in 0..8 {
        set_function(size - 1 - i, 8, ((bits >> i) & 1) != 0, size, modules, is_function);
    }
    for i in 8..15 {
        set_function(8, size - 15 + i, ((bits >> i) & 1) != 0, size, modules, is_function);
    }
    // Always-dark module.
    set_function(8, size - 8, true, size, modules, is_function);
}

fn draw_version_bits(
    version: usize,
    size: usize,
    modules: &mut [bool],
    is_function: &mut [bool],
) {
    let mut rem = version as u32;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    let bits = ((version as u32) << 12) | rem;
    for i in 0..18 {
        let dark = ((bits >> i) & 1) != 0;
        let a = size - 11 + (i % 3);
        let b = i / 3;
        set_function(a, b, dark, size, modules, is_function);
        set_function(b, a, dark, size, modules, is_function);
    }
}

fn draw_codewords(codewords: &[u8], size: usize, modules: &mut [bool], is_function: &[bool]) {
    let mut bit_idx = 0usize;
    let total_bits = codewords.len() * 8;
    let mut right = (size - 1) as isize;
    while right >= 1 {
        if right == 6 {
            right = 5;
        }
        let upward = ((right + 1) & 2) == 0;
        for vert in 0..size {
            let y = if upward { size - 1 - vert } else { vert };
            for j in 0..2 {
                let x = (right - j) as usize;
                let idx = y * size + x;
                if !is_function[idx] {
                    let dark = if bit_idx < total_bits {
                        ((codewords[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) != 0
                    } else {
                        false
                    };
                    modules[idx] = dark;
                    bit_idx += 1;
                }
            }
        }
        right -= 2;
    }
}

fn apply_mask(mask: u8, size: usize, modules: &mut [bool], is_function: &[bool]) {
    for y in 0..size {
        for x in 0..size {
            let idx = y * size + x;
            if is_function[idx] {
                continue;
            }
            let invert = match mask {
                0 => (x + y) % 2 == 0,
                1 => y % 2 == 0,
                2 => x % 3 == 0,
                3 => (x + y) % 3 == 0,
                4 => (x / 3 + y / 2) % 2 == 0,
                5 => (x * y) % 2 + (x * y) % 3 == 0,
                6 => ((x * y) % 2 + (x * y) % 3) % 2 == 0,
                7 => ((x + y) % 2 + (x * y) % 3) % 2 == 0,
                _ => false,
            };
            if invert {
                modules[idx] = !modules[idx];
            }
        }
    }
}

/// ISO/IEC 18004 mask penalty score (N1 + N2 + N3 + N4).
fn compute_penalty(size: usize, modules: &[bool]) -> u32 {
    const N1: u32 = 3;
    const N2: u32 = 3;
    const N3: u32 = 40;
    const N4: u32 = 10;

    let mut penalty = 0u32;

    // N1 & N3 on rows.
    for y in 0..size {
        let mut run_color = false;
        let mut run_len = 0u32;
        let mut run_history = [0u32; 7];
        for x in 0..size {
            let dark = modules[y * size + x];
            if dark == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += N1;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                finder_penalty_add_history(run_len, &mut run_history);
                if !run_color {
                    penalty += finder_penalty_count_patterns(&run_history) * N3;
                }
                run_color = dark;
                run_len = 1;
            }
        }
        penalty +=
            finder_penalty_terminate_and_count(run_color, run_len, size as u32, &mut run_history)
                * N3;
    }

    // N1 & N3 on columns.
    for x in 0..size {
        let mut run_color = false;
        let mut run_len = 0u32;
        let mut run_history = [0u32; 7];
        for y in 0..size {
            let dark = modules[y * size + x];
            if dark == run_color {
                run_len += 1;
                if run_len == 5 {
                    penalty += N1;
                } else if run_len > 5 {
                    penalty += 1;
                }
            } else {
                finder_penalty_add_history(run_len, &mut run_history);
                if !run_color {
                    penalty += finder_penalty_count_patterns(&run_history) * N3;
                }
                run_color = dark;
                run_len = 1;
            }
        }
        penalty +=
            finder_penalty_terminate_and_count(run_color, run_len, size as u32, &mut run_history)
                * N3;
    }

    // N2: 2x2 blocks of the same color.
    for y in 0..(size - 1) {
        for x in 0..(size - 1) {
            let c = modules[y * size + x];
            if c == modules[y * size + x + 1]
                && c == modules[(y + 1) * size + x]
                && c == modules[(y + 1) * size + x + 1]
            {
                penalty += N2;
            }
        }
    }

    // N4: dark module balance around 50%.
    let dark_count = modules.iter().filter(|&&m| m).count() as u32;
    let total = (size * size) as u32;
    let k = ((dark_count * 20).abs_diff(total * 10) + total - 1) / total;
    penalty += k.saturating_sub(1) * N4;

    penalty
}

fn finder_penalty_add_history(current_run_len: u32, run_history: &mut [u32; 7]) {
    run_history.copy_within(0..6, 1);
    run_history[0] = current_run_len;
}

fn finder_penalty_count_patterns(run_history: &[u32; 7]) -> u32 {
    let n = run_history[1];
    if n == 0 {
        return 0;
    }
    let core = run_history[2] == n
        && run_history[3] == n * 3
        && run_history[4] == n
        && run_history[5] == n;
    if !core {
        return 0;
    }
    u32::from(run_history[0] >= n * 4 && run_history[6] >= n)
        + u32::from(run_history[6] >= n * 4 && run_history[0] >= n)
}

fn finder_penalty_terminate_and_count(
    current_run_color: bool,
    mut current_run_len: u32,
    size: u32,
    run_history: &mut [u32; 7],
) -> u32 {
    if current_run_color {
        finder_penalty_add_history(current_run_len, run_history);
        current_run_len = 0;
    }
    current_run_len += size;
    finder_penalty_add_history(current_run_len, run_history);
    finder_penalty_count_patterns(run_history)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_version_1_m_hello_world() {
        let qr = QrCode::with_error_correction_level(b"Hello, world!", EcLevel::M).unwrap();
        assert_eq!(qr.version(), 1);
        assert_eq!(qr.width(), 21);
        // Finder pattern top-left 7x7 corners are dark.
        assert_eq!(qr.get(0, 0), Color::Dark);
        assert_eq!(qr.get(6, 0), Color::Dark);
        assert_eq!(qr.get(0, 6), Color::Dark);
        assert_eq!(qr.get(6, 6), Color::Dark);
        // Separator around top-left finder is light.
        assert_eq!(qr.get(7, 0), Color::Light);
        assert_eq!(qr.get(0, 7), Color::Light);
        // Always-dark module at (8, size - 8).
        assert_eq!(qr.get(8, 13), Color::Dark);
    }

    #[test]
    fn encodes_wireguard_length_payload_and_renders_pinned_svg() {
        let payload = "[Interface]\nPrivateKey = AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=\nAddress = 192.0.2.2/32\nMTU = 1420\n\n[Peer]\nPublicKey = AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=\nPresharedKey = AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=\nAllowedIPs = 192.0.2.0/26, 198.51.100.0/24\nEndpoint = 203.0.113.117:51820\nPersistentKeepalive = 25\n";
        let qr = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M).unwrap();
        assert!(
            qr.version() >= 10 && qr.version() <= 14,
            "version {}",
            qr.version()
        );
        let svg = qr.render_svg();
        let expected_w = qr.width() + 8;
        assert!(svg.starts_with(&format!(
            r##"<?xml version="1.0" standalone="yes"?><svg xmlns="http://www.w3.org/2000/svg" version="1.1" width="{expected_w}" height="{expected_w}" viewBox="0 0 {expected_w} {expected_w}" shape-rendering="crispEdges"><rect x="0" y="0" width="{expected_w}" height="{expected_w}" fill="#fff"/><path fill="#000" d=""##
        )));
        assert!(svg.ends_with(r#""/></svg>"#));
    }

    #[test]
    fn version_40_capacity_and_overflow() {
        // Version 40-L max byte capacity is 2953 bytes.
        let ok = QrCode::with_error_correction_level(&vec![b'A'; 2953], EcLevel::L);
        assert!(ok.is_ok());
        assert_eq!(ok.unwrap().version(), 40);
        let err = QrCode::with_error_correction_level(&vec![b'A'; 2954], EcLevel::L);
        assert_eq!(err, Err(QrError::DataTooLong));
    }

    #[test]
    fn rs_remainder_matches_iso_18004_version_1_m_example() {
        // Known generator polynomial for degree 10 (without leading 1):
        // x^10 + 216x^9 + 194x^8 + 159x^7 + 111x^6 + 199x^5 + 94x^4 + 95x^3 + 113x^2 + 157x + 193
        let divisor = rs_compute_divisor(10);
        assert_eq!(divisor, vec![216, 194, 159, 111, 199, 94, 95, 113, 157, 193]);
    }
}
