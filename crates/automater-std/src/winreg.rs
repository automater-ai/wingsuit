//! Windows Registry wrapper over `windows-sys::Win32::System::Registry` replacing `winreg`.

use std::io;
use std::path::Path;

pub type HKEY = isize;

pub mod enums {
    use super::HKEY;

    pub const HKEY_CLASSES_ROOT: HKEY = 0x8000_0000u32 as i32 as isize;
    pub const HKEY_CURRENT_USER: HKEY = 0x8000_0001u32 as i32 as isize;
    pub const HKEY_LOCAL_MACHINE: HKEY = 0x8000_0002u32 as i32 as isize;
    pub const HKEY_USERS: HKEY = 0x8000_0003u32 as i32 as isize;
    pub const HKEY_CURRENT_CONFIG: HKEY = 0x8000_0005u32 as i32 as isize;

    pub const KEY_QUERY_VALUE: u32 = 0x0001;
    pub const KEY_SET_VALUE: u32 = 0x0002;
    pub const KEY_CREATE_SUB_KEY: u32 = 0x0004;
    pub const KEY_ENUMERATE_SUB_KEYS: u32 = 0x0008;
    pub const KEY_NOTIFY: u32 = 0x0010;
    pub const KEY_READ: u32 = 0x0002_0019;
    pub const KEY_WRITE: u32 = 0x0002_0006;
    pub const KEY_ALL_ACCESS: u32 = 0x000F_003F;
    pub const KEY_WOW64_64KEY: u32 = 0x0100;
    pub const KEY_WOW64_32KEY: u32 = 0x0200;

    #[allow(non_camel_case_types)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum RegType {
        REG_NONE = 0,
        REG_SZ = 1,
        REG_EXPAND_SZ = 2,
        REG_BINARY = 3,
        REG_DWORD = 4,
        REG_MULTI_SZ = 7,
        REG_QWORD = 11,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegValue {
    pub bytes: Vec<u8>,
    pub vtype: enums::RegType,
}

pub trait FromRegValue: Sized {
    fn from_reg_value(val: &RegValue) -> io::Result<Self>;
}

pub trait ToRegValue {
    fn to_reg_value(&self) -> RegValue;
}

impl FromRegValue for String {
    fn from_reg_value(val: &RegValue) -> io::Result<Self> {
        match val.vtype {
            enums::RegType::REG_SZ | enums::RegType::REG_EXPAND_SZ => {
                let words: Vec<u16> = val
                    .bytes
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                let end = words.iter().position(|&w| w == 0).unwrap_or(words.len());
                String::from_utf16(&words[..end])
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "registry value is not REG_SZ",
            )),
        }
    }
}

impl FromRegValue for u32 {
    fn from_reg_value(val: &RegValue) -> io::Result<Self> {
        if val.vtype != enums::RegType::REG_DWORD || val.bytes.len() < 4 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "registry value is not REG_DWORD",
            ));
        }
        Ok(u32::from_le_bytes(val.bytes[..4].try_into().unwrap()))
    }
}

impl FromRegValue for u64 {
    fn from_reg_value(val: &RegValue) -> io::Result<Self> {
        if val.vtype != enums::RegType::REG_QWORD || val.bytes.len() < 8 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "registry value is not REG_QWORD",
            ));
        }
        Ok(u64::from_le_bytes(val.bytes[..8].try_into().unwrap()))
    }
}

impl FromRegValue for Vec<u8> {
    fn from_reg_value(val: &RegValue) -> io::Result<Self> {
        Ok(val.bytes.clone())
    }
}

impl ToRegValue for str {
    fn to_reg_value(&self) -> RegValue {
        let mut bytes = Vec::with_capacity((self.len() + 1) * 2);
        for w in self.encode_utf16().chain(std::iter::once(0)) {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        RegValue {
            bytes,
            vtype: enums::RegType::REG_SZ,
        }
    }
}

impl ToRegValue for String {
    fn to_reg_value(&self) -> RegValue {
        self.as_str().to_reg_value()
    }
}

impl ToRegValue for &str {
    fn to_reg_value(&self) -> RegValue {
        (*self).to_reg_value()
    }
}

impl ToRegValue for u32 {
    fn to_reg_value(&self) -> RegValue {
        RegValue {
            bytes: self.to_le_bytes().to_vec(),
            vtype: enums::RegType::REG_DWORD,
        }
    }
}

impl ToRegValue for u64 {
    fn to_reg_value(&self) -> RegValue {
        RegValue {
            bytes: self.to_le_bytes().to_vec(),
            vtype: enums::RegType::REG_QWORD,
        }
    }
}

impl ToRegValue for [u8] {
    fn to_reg_value(&self) -> RegValue {
        RegValue {
            bytes: self.to_vec(),
            vtype: enums::RegType::REG_BINARY,
        }
    }
}

#[derive(Debug)]
pub struct RegKey {
    handle: HKEY,
    #[allow(dead_code)]
    owned: bool,
}

impl RegKey {
    pub fn predef(hkey: HKEY) -> Self {
        Self {
            handle: hkey,
            owned: false,
        }
    }

    pub fn raw_handle(&self) -> HKEY {
        self.handle
    }

    pub fn open_subkey<P: AsRef<Path>>(&self, path: P) -> io::Result<Self> {
        self.open_subkey_with_flags(path, enums::KEY_READ)
    }

    pub fn open_subkey_with_flags<P: AsRef<Path>>(
        &self,
        path: P,
        sam_desired: u32,
    ) -> io::Result<Self> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Registry::{RegOpenKeyExW, HKEY as WIN_HKEY};
            let wide = to_wide(path.as_ref());
            let mut out: WIN_HKEY = std::ptr::null_mut();
            let rc = unsafe {
                RegOpenKeyExW(
                    self.handle as WIN_HKEY,
                    wide.as_ptr(),
                    0,
                    sam_desired,
                    &mut out,
                )
            };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            Ok(Self {
                handle: out as HKEY,
                owned: true,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (path, sam_desired);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows Registry is only supported on Windows",
            ))
        }
    }

    pub fn create_subkey<P: AsRef<Path>>(&self, path: P) -> io::Result<(Self, u32)> {
        self.create_subkey_with_flags(path, enums::KEY_ALL_ACCESS)
    }

    pub fn create_subkey_with_flags<P: AsRef<Path>>(
        &self,
        path: P,
        sam_desired: u32,
    ) -> io::Result<(Self, u32)> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Registry::{RegCreateKeyExW, HKEY as WIN_HKEY};
            let wide = to_wide(path.as_ref());
            let mut out: WIN_HKEY = std::ptr::null_mut();
            let mut disp: u32 = 0;
            let rc = unsafe {
                RegCreateKeyExW(
                    self.handle as WIN_HKEY,
                    wide.as_ptr(),
                    0,
                    std::ptr::null(),
                    0,
                    sam_desired,
                    std::ptr::null(),
                    &mut out,
                    &mut disp,
                )
            };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            Ok((
                Self {
                    handle: out as HKEY,
                    owned: true,
                },
                disp,
            ))
        }
        #[cfg(not(windows))]
        {
            let _ = (path, sam_desired);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows Registry is only supported on Windows",
            ))
        }
    }

    pub fn get_raw_value<N: AsRef<std::ffi::OsStr>>(&self, name: N) -> io::Result<RegValue> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Registry::{RegQueryValueExW, HKEY as WIN_HKEY};
            let wide = to_wide_os(name.as_ref());
            let mut vtype: u32 = 0;
            let mut size: u32 = 0;
            let rc = unsafe {
                RegQueryValueExW(
                    self.handle as WIN_HKEY,
                    wide.as_ptr(),
                    std::ptr::null_mut(),
                    &mut vtype,
                    std::ptr::null_mut(),
                    &mut size,
                )
            };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            let mut buf = vec![0u8; size as usize];
            let rc = unsafe {
                RegQueryValueExW(
                    self.handle as WIN_HKEY,
                    wide.as_ptr(),
                    std::ptr::null_mut(),
                    &mut vtype,
                    buf.as_mut_ptr(),
                    &mut size,
                )
            };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            buf.truncate(size as usize);
            let reg_type = match vtype {
                1 => enums::RegType::REG_SZ,
                2 => enums::RegType::REG_EXPAND_SZ,
                3 => enums::RegType::REG_BINARY,
                4 => enums::RegType::REG_DWORD,
                7 => enums::RegType::REG_MULTI_SZ,
                11 => enums::RegType::REG_QWORD,
                _ => enums::RegType::REG_NONE,
            };
            Ok(RegValue {
                bytes: buf,
                vtype: reg_type,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows Registry is only supported on Windows",
            ))
        }
    }

    pub fn get_value<T: FromRegValue, N: AsRef<std::ffi::OsStr>>(&self, name: N) -> io::Result<T> {
        let raw = self.get_raw_value(name)?;
        T::from_reg_value(&raw)
    }

    pub fn enum_keys(&self) -> EnumKeys<'_> {
        EnumKeys {
            key: self,
            index: 0,
        }
    }

    pub fn set_raw_value<N: AsRef<std::ffi::OsStr>>(&self, name: N, value: &RegValue) -> io::Result<()> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Registry::{RegSetValueExW, HKEY as WIN_HKEY};
            let wide = to_wide_os(name.as_ref());
            let rc = unsafe {
                RegSetValueExW(
                    self.handle as WIN_HKEY,
                    wide.as_ptr(),
                    0,
                    value.vtype as u32,
                    value.bytes.as_ptr(),
                    value.bytes.len() as u32,
                )
            };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (name, value);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows Registry is only supported on Windows",
            ))
        }
    }

    pub fn set_value<T: ToRegValue + ?Sized, N: AsRef<std::ffi::OsStr>>(
        &self,
        name: N,
        value: &T,
    ) -> io::Result<()> {
        self.set_raw_value(name, &value.to_reg_value())
    }

    pub fn delete_value<N: AsRef<std::ffi::OsStr>>(&self, name: N) -> io::Result<()> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Registry::{RegDeleteValueW, HKEY as WIN_HKEY};
            let wide = to_wide_os(name.as_ref());
            let rc = unsafe { RegDeleteValueW(self.handle as WIN_HKEY, wide.as_ptr()) };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = name;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows Registry is only supported on Windows",
            ))
        }
    }

    pub fn delete_subkey<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Registry::{RegDeleteKeyW, HKEY as WIN_HKEY};
            let wide = to_wide(path.as_ref());
            let rc = unsafe { RegDeleteKeyW(self.handle as WIN_HKEY, wide.as_ptr()) };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows Registry is only supported on Windows",
            ))
        }
    }

    pub fn delete_subkey_all<P: AsRef<Path>>(&self, path: P) -> io::Result<()> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Registry::{RegDeleteTreeW, HKEY as WIN_HKEY};
            let wide = to_wide(path.as_ref());
            let rc = unsafe { RegDeleteTreeW(self.handle as WIN_HKEY, wide.as_ptr()) };
            if rc != 0 {
                return Err(io::Error::from_raw_os_error(rc as i32));
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows Registry is only supported on Windows",
            ))
        }
    }
}

impl Drop for RegKey {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.owned {
            unsafe {
                windows_sys::Win32::System::Registry::RegCloseKey(
                    self.handle as windows_sys::Win32::System::Registry::HKEY,
                );
            }
        }
    }
}

#[cfg(windows)]
fn to_wide(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn to_wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

pub struct EnumKeys<'a> {
    #[allow(dead_code)]
    key: &'a RegKey,
    index: u32,
}

impl<'a> Iterator for EnumKeys<'a> {
    type Item = io::Result<String>;

    fn next(&mut self) -> Option<Self::Item> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS};
            use windows_sys::Win32::System::Registry::{RegEnumKeyExW, HKEY as WIN_HKEY};
            let mut buf = vec![0u16; 256];
            loop {
                let mut len = buf.len() as u32;
                let rc = unsafe {
                    RegEnumKeyExW(
                        self.key.handle as WIN_HKEY,
                        self.index,
                        buf.as_mut_ptr(),
                        &mut len,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if rc == ERROR_NO_MORE_ITEMS {
                    return None;
                }
                if rc == ERROR_MORE_DATA {
                    if buf.len() >= 32_768 {
                        self.index += 1;
                        return Some(Err(io::Error::from_raw_os_error(rc as i32)));
                    }
                    buf.resize(buf.len() * 2, 0);
                    continue;
                }
                self.index += 1;
                if rc != 0 {
                    return Some(Err(io::Error::from_raw_os_error(rc as i32)));
                }
                return Some(
                    String::from_utf16(&buf[..len as usize])
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
                );
            }
        }
        #[cfg(not(windows))]
        {
            let _ = &mut self.index;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reg_value_roundtrip_conversion() {
        let s = "hello".to_reg_value();
        assert_eq!(String::from_reg_value(&s).unwrap(), "hello");
        let n = 42u32.to_reg_value();
        assert_eq!(u32::from_reg_value(&n).unwrap(), 42);
        let q = 999u64.to_reg_value();
        assert_eq!(u64::from_reg_value(&q).unwrap(), 999);
    }
}
