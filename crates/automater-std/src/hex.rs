//! Lowercase/uppercase hexadecimal encoding and decoding using only `std`.

use std::fmt;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HexError {
    InvalidHexCharacter { c: char, index: usize },
    OddLength,
}

impl fmt::Display for HexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidHexCharacter { c, index } => {
                write!(f, "Invalid character {c:?} at position {index}")
            }
            Self::OddLength => f.write_str("Odd number of digits"),
        }
    }
}

impl std::error::Error for HexError {}

const LOWER: &[u8; 16] = b"0123456789abcdef";
const UPPER: &[u8; 16] = b"0123456789ABCDEF";

pub fn encode(data: impl AsRef<[u8]>) -> String {
    encode_with_table(data.as_ref(), LOWER)
}

pub fn encode_upper(data: impl AsRef<[u8]>) -> String {
    encode_with_table(data.as_ref(), UPPER)
}

fn encode_with_table(bytes: &[u8], table: &[u8; 16]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(table[(b >> 4) as usize] as char);
        out.push(table[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn decode(data: impl AsRef<[u8]>) -> Result<Vec<u8>, HexError> {
    let bytes = data.as_ref();
    if bytes.len() % 2 != 0 {
        return Err(HexError::OddLength);
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for (pair_idx, pair) in bytes.chunks_exact(2).enumerate() {
        let hi = nibble(pair[0], pair_idx * 2, bytes)?;
        let lo = nibble(pair[1], pair_idx * 2 + 1, bytes)?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn nibble(b: u8, index: usize, all: &[u8]) -> Result<u8, HexError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => {
            let c = std::str::from_utf8(&all[index..])
                .ok()
                .and_then(|s| s.chars().next())
                .unwrap_or(b as char);
            Err(HexError::InvalidHexCharacter { c, index })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_lower_and_upper() {
        let raw = b"\x00\x0f\x10\x9a\xbc\xffhello";
        let lower = encode(raw);
        let upper = encode_upper(raw);
        assert_eq!(lower, "000f109abcff68656c6c6f");
        assert_eq!(upper, "000F109ABCFF68656C6C6F");
        assert_eq!(decode(&lower).unwrap(), raw);
        assert_eq!(decode(&upper).unwrap(), raw);
        assert_eq!(decode("").unwrap(), b"");
    }

    #[test]
    fn rejects_odd_length_and_invalid_chars() {
        assert_eq!(decode("abc"), Err(HexError::OddLength));
        assert_eq!(
            decode("0g"),
            Err(HexError::InvalidHexCharacter { c: 'g', index: 1 })
        );
    }
}
