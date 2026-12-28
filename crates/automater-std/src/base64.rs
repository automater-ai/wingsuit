//! Standard and URL-safe Base64 encoding/decoding using only `std`.

use std::fmt;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Base64Error {
    InvalidLength(usize),
    InvalidByte(usize, u8),
    InvalidPadding,
}

impl fmt::Display for Base64Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength(len) => write!(f, "Invalid base64 input length {len}"),
            Self::InvalidByte(idx, byte) => {
                write!(f, "Invalid base64 byte {byte:#04x} at index {idx}")
            }
            Self::InvalidPadding => f.write_str("Invalid base64 padding"),
        }
    }
}

impl std::error::Error for Base64Error {}

const STANDARD_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn encode_standard(input: impl AsRef<[u8]>) -> String {
    encode_with(input.as_ref(), STANDARD_ALPHABET, true)
}

pub fn encode_standard_into(input: impl AsRef<[u8]>, out: &mut String) {
    encode_into_with(input.as_ref(), STANDARD_ALPHABET, true, out);
}

pub fn encode_standard_slice(input: &[u8], out: &mut [u8]) -> Result<usize, Base64Error> {
    let needed = input.len().div_ceil(3) * 4;
    if out.len() < needed {
        return Err(Base64Error::InvalidLength(out.len()));
    }
    let encoded = encode_standard(input);
    let bytes = encoded.as_bytes();
    out[..bytes.len()].copy_from_slice(bytes);
    Ok(bytes.len())
}

pub fn encode_standard_no_pad(input: impl AsRef<[u8]>) -> String {
    encode_with(input.as_ref(), STANDARD_ALPHABET, false)
}

pub fn encode_url_safe(input: impl AsRef<[u8]>) -> String {
    encode_with(input.as_ref(), URL_SAFE_ALPHABET, true)
}

pub fn encode_url_safe_no_pad(input: impl AsRef<[u8]>) -> String {
    encode_with(input.as_ref(), URL_SAFE_ALPHABET, false)
}

pub fn decode_standard(input: impl AsRef<[u8]>) -> Result<Vec<u8>, Base64Error> {
    decode_with(input.as_ref(), false, PaddingMode::RequireCanonical, false)
}

pub fn decode_standard_no_pad(input: impl AsRef<[u8]>) -> Result<Vec<u8>, Base64Error> {
    decode_with(input.as_ref(), false, PaddingMode::RequireNone, false)
}

pub fn decode_standard_no_pad_allow_trailing_bits(
    input: impl AsRef<[u8]>,
) -> Result<Vec<u8>, Base64Error> {
    decode_with(input.as_ref(), false, PaddingMode::RequireNone, true)
}

pub fn decode_standard_allow_trailing_bits(
    input: impl AsRef<[u8]>,
) -> Result<Vec<u8>, Base64Error> {
    decode_with(input.as_ref(), false, PaddingMode::Indifferent, true)
}

pub fn decode_url_safe(input: impl AsRef<[u8]>) -> Result<Vec<u8>, Base64Error> {
    decode_with(input.as_ref(), true, PaddingMode::Indifferent, false)
}

pub fn decode_url_safe_no_pad(input: impl AsRef<[u8]>) -> Result<Vec<u8>, Base64Error> {
    decode_with(input.as_ref(), true, PaddingMode::RequireNone, false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaddingMode {
    RequireCanonical,
    RequireNone,
    Indifferent,
}

fn encode_with(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    encode_into_with(bytes, alphabet, pad, &mut out);
    out
}

fn encode_into_with(bytes: &[u8], alphabet: &[u8; 64], pad: bool, out: &mut String) {
    let mut chunks = bytes.chunks_exact(3);
    for chunk in &mut chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(alphabet[((n >> 18) & 0x3f) as usize] as char);
        out.push(alphabet[((n >> 12) & 0x3f) as usize] as char);
        out.push(alphabet[((n >> 6) & 0x3f) as usize] as char);
        out.push(alphabet[(n & 0x3f) as usize] as char);
    }
    let rem = chunks.remainder();
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(alphabet[((n >> 18) & 0x3f) as usize] as char);
            out.push(alphabet[((n >> 12) & 0x3f) as usize] as char);
            if pad {
                out.push('=');
                out.push('=');
            }
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(alphabet[((n >> 18) & 0x3f) as usize] as char);
            out.push(alphabet[((n >> 12) & 0x3f) as usize] as char);
            out.push(alphabet[((n >> 6) & 0x3f) as usize] as char);
            if pad {
                out.push('=');
            }
        }
        _ => {}
    }
}

fn decode_val(b: u8, url_safe: bool) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' if !url_safe => Some(62),
        b'/' if !url_safe => Some(63),
        b'-' if url_safe => Some(62),
        b'_' if url_safe => Some(63),
        _ => None,
    }
}

fn decode_with(
    input: &[u8],
    url_safe: bool,
    padding_mode: PaddingMode,
    allow_trailing_bits: bool,
) -> Result<Vec<u8>, Base64Error> {
    if input.is_empty() {
        return Ok(Vec::new());
    }

    let pad_start = input.iter().position(|&b| b == b'=');
    let (data, pad_len) = match pad_start {
        Some(idx) => {
            let tail = &input[idx..];
            if padding_mode == PaddingMode::RequireNone {
                return Err(Base64Error::InvalidPadding);
            }
            for (offset, &b) in tail.iter().enumerate() {
                if b != b'=' {
                    return Err(Base64Error::InvalidByte(idx + offset, b));
                }
            }
            if tail.len() > 2 || input.len() % 4 != 0 {
                return Err(Base64Error::InvalidPadding);
            }
            (&input[..idx], tail.len())
        }
        None => {
            if padding_mode == PaddingMode::RequireCanonical && input.len() % 4 != 0 {
                return Err(Base64Error::InvalidLength(input.len()));
            }
            (input, 0)
        }
    };

    let rem = data.len() % 4;
    if rem == 1 {
        return Err(Base64Error::InvalidLength(input.len()));
    }
    if pad_len == 1 && rem != 3 {
        return Err(Base64Error::InvalidPadding);
    }
    if pad_len == 2 && rem != 2 {
        return Err(Base64Error::InvalidPadding);
    }

    let mut out = Vec::with_capacity((data.len() / 4) * 3 + rem.saturating_sub(1));
    let mut chunks = data.chunks_exact(4);
    for (chunk_idx, chunk) in chunks.by_ref().enumerate() {
        let base = chunk_idx * 4;
        let a = decode_val(chunk[0], url_safe).ok_or(Base64Error::InvalidByte(base, chunk[0]))?;
        let b =
            decode_val(chunk[1], url_safe).ok_or(Base64Error::InvalidByte(base + 1, chunk[1]))?;
        let c =
            decode_val(chunk[2], url_safe).ok_or(Base64Error::InvalidByte(base + 2, chunk[2]))?;
        let d =
            decode_val(chunk[3], url_safe).ok_or(Base64Error::InvalidByte(base + 3, chunk[3]))?;
        let n = ((a as u32) << 18) | ((b as u32) << 12) | ((c as u32) << 6) | (d as u32);
        out.push((n >> 16) as u8);
        out.push((n >> 8) as u8);
        out.push(n as u8);
    }

    let tail = chunks.remainder();
    let base = data.len() - tail.len();
    match tail.len() {
        2 => {
            let a =
                decode_val(tail[0], url_safe).ok_or(Base64Error::InvalidByte(base, tail[0]))?;
            let b =
                decode_val(tail[1], url_safe).ok_or(Base64Error::InvalidByte(base + 1, tail[1]))?;
            if !allow_trailing_bits && (b & 0x0f) != 0 {
                return Err(Base64Error::InvalidPadding);
            }
            out.push((a << 2) | (b >> 4));
        }
        3 => {
            let a =
                decode_val(tail[0], url_safe).ok_or(Base64Error::InvalidByte(base, tail[0]))?;
            let b =
                decode_val(tail[1], url_safe).ok_or(Base64Error::InvalidByte(base + 1, tail[1]))?;
            let c =
                decode_val(tail[2], url_safe).ok_or(Base64Error::InvalidByte(base + 2, tail[2]))?;
            if !allow_trailing_bits && (c & 0x03) != 0 {
                return Err(Base64Error::InvalidPadding);
            }
            let n = ((a as u32) << 18) | ((b as u32) << 12) | ((c as u32) << 6);
            out.push((n >> 16) as u8);
            out.push((n >> 8) as u8);
        }
        _ => {}
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_vectors() {
        let cases: &[(&[u8], &str)] = &[
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ];
        for &(raw, expected) in cases {
            assert_eq!(encode_standard(raw), expected);
            assert_eq!(decode_standard(expected).unwrap(), raw);
        }
    }

    #[test]
    fn url_safe_roundtrips_and_padding_checks() {
        let raw = b"\xfb\xff\xbf\x01\x02";
        let padded = encode_url_safe(raw);
        let unpadded = encode_url_safe_no_pad(raw);
        assert_eq!(padded, "-_-_AQI=");
        assert_eq!(unpadded, "-_-_AQI");
        assert_eq!(decode_url_safe(&padded).unwrap(), raw);
        assert_eq!(decode_url_safe(&unpadded).unwrap(), raw);
        assert_eq!(decode_url_safe_no_pad(&unpadded).unwrap(), raw);
        assert_eq!(
            decode_url_safe_no_pad(&padded),
            Err(Base64Error::InvalidPadding)
        );
    }

    #[test]
    fn rejects_invalid_inputs_and_supports_trailing_bits_mode() {
        assert_eq!(decode_standard("Zg"), Err(Base64Error::InvalidLength(2)));
        assert_eq!(
            decode_standard("Zm!v"),
            Err(Base64Error::InvalidByte(2, b'!'))
        );
        assert_eq!(decode_standard("Zh=="), Err(Base64Error::InvalidPadding));
        assert_eq!(
            decode_standard_allow_trailing_bits("Zh==").unwrap(),
            vec![b'f']
        );
        assert_eq!(decode_standard_no_pad("Zg").unwrap(), vec![b'f']);
        assert_eq!(
            decode_standard_no_pad("Zg=="),
            Err(Base64Error::InvalidPadding)
        );
        assert_eq!(
            decode_standard_no_pad_allow_trailing_bits("Zh").unwrap(),
            vec![b'f']
        );
    }
}
