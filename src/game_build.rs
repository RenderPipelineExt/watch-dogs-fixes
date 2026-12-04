//! Detection of the `Disrupt_b64.dll` build the patches are applied to
//!
//! Two PC builds exist and every patch carries addresses for both. The DLL is packed on disk in
//! both cases, but the PE header stays intact in memory, so the linker timestamp identifies the
//! build reliably
//!
//! | Build         | Packer     | Linker timestamp | `SizeOfImage` |
//! |---------------|------------|------------------|---------------|
//! | `Release2014` | UBX        | `0x543589c5`     | `0x7ee1000`   |
//! | `Rebuild2019` | VMProtect  | `0x5cd13864`     | `0x6595000`   |

use std::fmt;

use windows::Win32::System::{
    Diagnostics::Debug::IMAGE_NT_HEADERS64,
    SystemServices::{IMAGE_DOS_HEADER, IMAGE_DOS_SIGNATURE, IMAGE_NT_SIGNATURE},
};

const TIMESTAMP_RELEASE_2014: u32 = 0x5435_89c5;
const TIMESTAMP_REBUILD_2019: u32 = 0x5cd1_3864;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GameBuild {
    Release2014,
    Rebuild2019,
}

#[derive(Clone, Copy, Debug)]
pub enum DetectError {
    BadDosHeader,
    BadNtHeader,
    UnknownTimestamp(u32),
}

impl GameBuild {
    /// # Safety
    /// `base` must be the base address of the loaded `Disrupt_b64.dll` module
    pub unsafe fn detect(base: *const u8) -> Result<Self, DetectError> {
        let dos = unsafe { &*base.cast::<IMAGE_DOS_HEADER>() };
        if dos.e_magic != IMAGE_DOS_SIGNATURE {
            return Err(DetectError::BadDosHeader);
        }

        let nt = unsafe { &*base.add(dos.e_lfanew as usize).cast::<IMAGE_NT_HEADERS64>() };
        if nt.Signature != IMAGE_NT_SIGNATURE {
            return Err(DetectError::BadNtHeader);
        }

        match nt.FileHeader.TimeDateStamp {
            TIMESTAMP_RELEASE_2014 => Ok(Self::Release2014),
            TIMESTAMP_REBUILD_2019 => Ok(Self::Rebuild2019),
            other => Err(DetectError::UnknownTimestamp(other)),
        }
    }
}

impl fmt::Display for GameBuild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Release2014 => f.write_str("2014 release"),
            Self::Rebuild2019 => f.write_str("2019 rebuild"),
        }
    }
}

impl fmt::Display for DetectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadDosHeader => f.write_str("Disrupt_b64.dll has no valid DOS header"),
            Self::BadNtHeader => f.write_str("Disrupt_b64.dll has no valid NT header"),
            Self::UnknownTimestamp(ts) => {
                write!(
                    f,
                    "unsupported Disrupt_b64.dll build (timestamp {ts:#010x})"
                )
            }
        }
    }
}
