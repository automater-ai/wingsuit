//! OS-backed CSPRNG replacing `getrandom`.
//!
//! - Windows: `BCryptGenRandom` (`BCRYPT_USE_SYSTEM_PREFERRED_RNG`)
//! - Apple (`macOS`/`iOS`): `arc4random_buf`
//! - Linux/Unix: `getrandom(2)` syscall with `EINTR` retry and `/dev/urandom` `ENOSYS` fallback

use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Error {
    code: i32,
}

impl Error {
    pub const fn from_raw(code: i32) -> Self {
        Self { code }
    }

    pub const fn code(self) -> i32 {
        self.code
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CSPRNG failure (OS error {})", self.code)
    }
}

impl std::error::Error for Error {}

/// Fill `dest` with cryptographically secure random bytes from the OS CSPRNG.
pub fn fill_bytes(dest: &mut [u8]) -> Result<(), Error> {
    if dest.is_empty() {
        return Ok(());
    }
    platform::fill(dest)
}

/// Drop-in compatibility alias matching `getrandom::getrandom(dest)`.
pub fn getrandom(dest: &mut [u8]) -> Result<(), Error> {
    fill_bytes(dest)
}

pub fn random_u32() -> Result<u32, Error> {
    let mut b = [0u8; 4];
    fill_bytes(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

pub fn random_u64() -> Result<u64, Error> {
    let mut b = [0u8; 8];
    fill_bytes(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

pub fn random_array<const N: usize>() -> Result<[u8; N], Error> {
    let mut b = [0u8; N];
    fill_bytes(&mut b)?;
    Ok(b)
}

#[cfg(windows)]
mod platform {
    use super::Error;
    use windows_sys::Win32::Security::Cryptography::{
        BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    };

    pub(super) fn fill(dest: &mut [u8]) -> Result<(), Error> {
        for chunk in dest.chunks_mut(u32::MAX as usize) {
            let status = unsafe {
                BCryptGenRandom(
                    std::ptr::null_mut(),
                    chunk.as_mut_ptr(),
                    chunk.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status != 0 {
                return Err(Error::from_raw(status));
            }
        }
        Ok(())
    }
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod platform {
    use super::Error;

    extern "C" {
        fn arc4random_buf(buf: *mut core::ffi::c_void, nbytes: usize);
    }

    pub(super) fn fill(dest: &mut [u8]) -> Result<(), Error> {
        unsafe { arc4random_buf(dest.as_mut_ptr().cast(), dest.len()) };
        Ok(())
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios"))))]
mod platform {
    use super::Error;
    use std::fs::File;
    use std::io::Read;

    pub(super) fn fill(dest: &mut [u8]) -> Result<(), Error> {
        let mut offset = 0usize;
        while offset < dest.len() {
            let rc = unsafe {
                libc::getrandom(
                    dest[offset..].as_mut_ptr().cast(),
                    dest.len() - offset,
                    0,
                )
            };
            if rc > 0 {
                offset += rc as usize;
                continue;
            }
            if rc == 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            let raw = err.raw_os_error().unwrap_or(-1);
            if raw == libc::EINTR {
                continue;
            }
            if raw == libc::ENOSYS {
                let mut f = File::open("/dev/urandom").map_err(|e| {
                    Error::from_raw(e.raw_os_error().unwrap_or(-1))
                })?;
                f.read_exact(&mut dest[offset..]).map_err(|e| {
                    Error::from_raw(e.raw_os_error().unwrap_or(-1))
                })?;
                return Ok(());
            }
            return Err(Error::from_raw(raw));
        }
        if offset < dest.len() {
            return Err(Error::from_raw(-1));
        }
        Ok(())
    }
}

#[cfg(not(any(windows, unix)))]
mod platform {
    use super::Error;

    pub(super) fn fill(_dest: &mut [u8]) -> Result<(), Error> {
        Err(Error::from_raw(-1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_non_trivial_random_bytes() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        fill_bytes(&mut a).unwrap();
        getrandom(&mut b).unwrap();
        assert_ne!(a, [0u8; 32]);
        assert_ne!(b, [0u8; 32]);
        assert_ne!(a, b);
    }
}
