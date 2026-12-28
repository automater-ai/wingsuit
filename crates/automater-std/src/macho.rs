//! Pure-Rust Mach-O header, load-command, and `LC_CODE_SIGNATURE` slice parser replacing `object`.

use std::fmt;

pub const MH_MAGIC: u32 = 0xFEED_FACE;
pub const MH_CIGAM: u32 = 0xCEFA_EDFE;
pub const MH_MAGIC_64: u32 = 0xFEED_FACF;
pub const MH_CIGAM_64: u32 = 0xCFFA_EDFE;
pub const FAT_MAGIC: u32 = 0xCAFE_BABE;
pub const FAT_CIGAM: u32 = 0xBEBA_FECA;

pub const CPU_TYPE_X86: u32 = 7;
pub const CPU_TYPE_X86_64: u32 = 0x0100_0007;
pub const CPU_TYPE_ARM: u32 = 12;
pub const CPU_TYPE_ARM64: u32 = 0x0100_000C;

pub const MH_EXECUTE: u32 = 2;
pub const MH_DYLIB: u32 = 6;

pub const LC_REQ_DYLD: u32 = 0x8000_0000;
pub const LC_SEGMENT: u32 = 0x1;
pub const LC_SYMTAB: u32 = 0x2;
pub const LC_DYSYMTAB: u32 = 0xB;
pub const LC_LOAD_DYLIB: u32 = 0xC;
pub const LC_SEGMENT_64: u32 = 0x19;
pub const LC_UUID: u32 = 0x1B;
pub const LC_CODE_SIGNATURE: u32 = 0x1D;
pub const LC_VERSION_MIN_MACOSX: u32 = 0x24;
pub const LC_VERSION_MIN_IPHONEOS: u32 = 0x25;
pub const LC_DYLD_INFO_ONLY: u32 = 0x22 | LC_REQ_DYLD;
pub const LC_MAIN: u32 = 0x28 | LC_REQ_DYLD;
pub const LC_BUILD_VERSION: u32 = 0x32;

pub const PLATFORM_MACOS: u32 = 1;
pub const PLATFORM_IOS: u32 = 2;
pub const PLATFORM_IOSSIMULATOR: u32 = 7;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MachOError(&'static str);

impl fmt::Display for MachOError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for MachOError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MachHeader64 {
    pub magic: u32,
    pub cputype: u32,
    pub cpusubtype: u32,
    pub filetype: u32,
    pub ncmds: u32,
    pub sizeofcmds: u32,
    pub flags: u32,
    pub reserved: u32,
    pub little_endian: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LinkeditDataCommand {
    pub cmd: u32,
    pub cmdsize: u32,
    pub dataoff: u32,
    pub datasize: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuildVersionCommand {
    pub cmd: u32,
    pub cmdsize: u32,
    pub platform: u32,
    pub minos: u32,
    pub sdk: u32,
    pub ntools: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoadCommand<'a> {
    pub cmd: u32,
    pub cmdsize: u32,
    pub data: &'a [u8],
    pub little_endian: bool,
}

impl<'a> LoadCommand<'a> {
    pub fn linkedit_data(&self) -> Result<LinkeditDataCommand, MachOError> {
        if self.data.len() < 16 {
            return Err(MachOError("truncated LinkeditDataCommand"));
        }
        Ok(LinkeditDataCommand {
            cmd: self.cmd,
            cmdsize: self.cmdsize,
            dataoff: read_u32(self.data, 8, self.little_endian)?,
            datasize: read_u32(self.data, 12, self.little_endian)?,
        })
    }

    pub fn build_version(&self) -> Result<BuildVersionCommand, MachOError> {
        if self.data.len() < 24 {
            return Err(MachOError("truncated BuildVersionCommand"));
        }
        Ok(BuildVersionCommand {
            cmd: self.cmd,
            cmdsize: self.cmdsize,
            platform: read_u32(self.data, 8, self.little_endian)?,
            minos: read_u32(self.data, 12, self.little_endian)?,
            sdk: read_u32(self.data, 16, self.little_endian)?,
            ntools: read_u32(self.data, 20, self.little_endian)?,
        })
    }

    pub fn uuid(&self) -> Result<[u8; 16], MachOError> {
        if self.data.len() < 24 {
            return Err(MachOError("truncated LC_UUID command"));
        }
        self.data[8..24]
            .try_into()
            .map_err(|_| MachOError("invalid LC_UUID length"))
    }
}

pub struct LoadCommands<'a> {
    bytes: &'a [u8],
    pos: usize,
    remaining: u32,
    little_endian: bool,
}

impl<'a> Iterator for LoadCommands<'a> {
    type Item = Result<LoadCommand<'a>, MachOError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        if self.pos + 8 > self.bytes.len() {
            self.remaining = 0;
            return Some(Err(MachOError("truncated Mach-O load command header")));
        }
        let cmd = match read_u32(self.bytes, self.pos, self.little_endian) {
            Ok(v) => v,
            Err(e) => {
                self.remaining = 0;
                return Some(Err(e));
            }
        };
        let cmdsize = match read_u32(self.bytes, self.pos + 4, self.little_endian) {
            Ok(v) => v,
            Err(e) => {
                self.remaining = 0;
                return Some(Err(e));
            }
        };
        let sz = cmdsize as usize;
        if sz < 8 || self.pos + sz > self.bytes.len() {
            self.remaining = 0;
            return Some(Err(MachOError("invalid Mach-O load command size")));
        }
        let data = &self.bytes[self.pos..self.pos + sz];
        self.pos += sz;
        self.remaining -= 1;
        Some(Ok(LoadCommand {
            cmd,
            cmdsize,
            data,
            little_endian: self.little_endian,
        }))
    }
}

impl MachHeader64 {
    pub fn parse(bytes: &[u8]) -> Result<Self, MachOError> {
        if bytes.len() < 32 {
            return Err(MachOError("Mach-O 64-bit header shorter than 32 bytes"));
        }
        let raw_magic = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let little_endian = match raw_magic {
            MH_MAGIC_64 => true,
            MH_CIGAM_64 => false,
            _ => return Err(MachOError("invalid 64-bit Mach-O magic")),
        };
        Ok(Self {
            magic: read_u32(bytes, 0, little_endian)?,
            cputype: read_u32(bytes, 4, little_endian)?,
            cpusubtype: read_u32(bytes, 8, little_endian)?,
            filetype: read_u32(bytes, 12, little_endian)?,
            ncmds: read_u32(bytes, 16, little_endian)?,
            sizeofcmds: read_u32(bytes, 20, little_endian)?,
            flags: read_u32(bytes, 24, little_endian)?,
            reserved: read_u32(bytes, 28, little_endian)?,
            little_endian,
        })
    }

    pub fn load_commands<'a>(&self, bytes: &'a [u8]) -> Result<LoadCommands<'a>, MachOError> {
        let end = 32usize
            .checked_add(self.sizeofcmds as usize)
            .ok_or(MachOError("sizeofcmds overflow"))?;
        if end > bytes.len() {
            return Err(MachOError("Mach-O load commands extend past slice"));
        }
        Ok(LoadCommands {
            bytes: &bytes[..end],
            pos: 32,
            remaining: self.ncmds,
            little_endian: self.little_endian,
        })
    }
}

/// Extract the `(offset, size)` of `LC_CODE_SIGNATURE` from a 64-bit Mach-O image slice.
pub fn code_signature_range(image: &[u8]) -> Result<(u64, usize), MachOError> {
    let hdr = MachHeader64::parse(image)?;
    for cmd_res in hdr.load_commands(image)? {
        let cmd = cmd_res?;
        if cmd.cmd == LC_CODE_SIGNATURE {
            let linkedit = cmd.linkedit_data()?;
            return Ok((u64::from(linkedit.dataoff), linkedit.datasize as usize));
        }
    }
    Err(MachOError("LC_CODE_SIGNATURE not found"))
}

fn read_u32(data: &[u8], off: usize, le: bool) -> Result<u32, MachOError> {
    let slice: [u8; 4] = data
        .get(off..off + 4)
        .ok_or(MachOError("unexpected EOF reading u32"))?
        .try_into()
        .map_err(|_| MachOError("unexpected EOF reading u32"))?;
    Ok(if le {
        u32::from_le_bytes(slice)
    } else {
        u32::from_be_bytes(slice)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_arm64_macho_header_uuid_build_version_and_code_signature() {
        let mut buf = Vec::new();
        // MachHeader64 (32 bytes)
        buf.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
        buf.extend_from_slice(&CPU_TYPE_ARM64.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&MH_EXECUTE.to_le_bytes());
        buf.extend_from_slice(&3u32.to_le_bytes()); // ncmds
        buf.extend_from_slice(&(24 + 24 + 16u32).to_le_bytes()); // sizeofcmds
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        // LC_UUID (24 bytes)
        buf.extend_from_slice(&LC_UUID.to_le_bytes());
        buf.extend_from_slice(&24u32.to_le_bytes());
        buf.extend_from_slice(&[0x11u8; 16]);
        // LC_BUILD_VERSION (24 bytes)
        buf.extend_from_slice(&LC_BUILD_VERSION.to_le_bytes());
        buf.extend_from_slice(&24u32.to_le_bytes());
        buf.extend_from_slice(&PLATFORM_IOS.to_le_bytes());
        buf.extend_from_slice(&0x000F_0000u32.to_le_bytes());
        buf.extend_from_slice(&0x0011_0000u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        // LC_CODE_SIGNATURE (16 bytes)
        buf.extend_from_slice(&LC_CODE_SIGNATURE.to_le_bytes());
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&4096u32.to_le_bytes());
        buf.extend_from_slice(&512u32.to_le_bytes());

        let hdr = MachHeader64::parse(&buf).unwrap();
        assert!(hdr.little_endian);
        assert_eq!(hdr.cputype, CPU_TYPE_ARM64);
        assert_eq!(hdr.filetype, MH_EXECUTE);
        assert_eq!(code_signature_range(&buf).unwrap(), (4096, 512));

        let cmds: Vec<_> = hdr.load_commands(&buf).unwrap().map(Result::unwrap).collect();
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[0].uuid().unwrap(), [0x11u8; 16]);
        assert_eq!(cmds[1].build_version().unwrap().platform, PLATFORM_IOS);
    }
}
