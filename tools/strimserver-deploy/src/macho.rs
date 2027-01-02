use std::fs;
use std::path::Path;

pub const MACH_MAGIC_64: u32 = 0xfeed_facf;
pub const CPU_TYPE_ARM64: u32 = 0x0100_000c;
pub const FILETYPE_EXECUTE: u32 = 2;
pub const FILETYPE_BUNDLE: u32 = 8;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_MAGIC_64: u32 = 0xcafe_babf;
const FAT_CIGAM: u32 = 0xbeba_feca;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MachOInfo {
    pub cpu_type: u32,
    pub file_type: u32,
    pub has_code_signature: bool,
}

pub fn inspect(path: &Path) -> Result<MachOInfo, String> {
    let data = fs::read(path).map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    parse(&data).map_err(|error| format!("{}: {error}", path.display()))
}

pub fn parse(data: &[u8]) -> Result<MachOInfo, String> {
    if data.len() < 32 {
        return Err("truncated Mach-O header".to_owned());
    }
    let magic = read_u32(data, 0)?;
    if magic == FAT_MAGIC || magic == FAT_MAGIC_64 || magic == FAT_CIGAM {
        return Err("universal (fat) Mach-O binary is not supported; arm64-only build required".to_owned());
    }
    if magic != MACH_MAGIC_64 {
        return Err(format!("unsupported Mach-O magic {magic:#x}; expected 64-bit little-endian Mach-O"));
    }
    let cpu_type = read_u32(data, 4)?;
    let file_type = read_u32(data, 12)?;
    let command_count = read_u32(data, 16)?;
    let command_bytes = read_u32(data, 20)? as usize;
    if 32 + command_bytes > data.len() {
        return Err("load commands extend beyond the Mach-O file".to_owned());
    }
    let mut offset = 32usize;
    let mut has_code_signature = false;
    for _ in 0..command_count {
        if offset + 8 > 32 + command_bytes {
            return Err("truncated Mach-O load command".to_owned());
        }
        let command = read_u32(data, offset)?;
        let command_size = read_u32(data, offset + 4)? as usize;
        if command_size < 8 || offset + command_size > 32 + command_bytes {
            return Err("invalid Mach-O load command size".to_owned());
        }
        if command == LC_CODE_SIGNATURE {
            if command_size < 16 {
                return Err("truncated LC_CODE_SIGNATURE load command".to_owned());
            }
            has_code_signature = true;
        }
        offset += command_size;
    }
    Ok(MachOInfo {
        cpu_type,
        file_type,
        has_code_signature,
    })
}

pub fn verify_arm64(path: &Path, expected_file_type: u32, label: &str) -> Result<MachOInfo, String> {
    let info = inspect(path)?;
    if info.cpu_type != CPU_TYPE_ARM64 {
        return Err(format!(
            "{label} {} is not arm64 (CPU type {:#x}); arm64-only install is required",
            path.display(),
            info.cpu_type
        ));
    }
    if info.file_type != expected_file_type {
        return Err(format!(
            "{label} {} has Mach-O file type {}, expected {}",
            path.display(),
            info.file_type,
            expected_file_type
        ));
    }
    if !info.has_code_signature {
        return Err(format!(
            "{label} {} is missing an ad-hoc code signature",
            path.display()
        ));
    }
    Ok(info)
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32, String> {
    let bytes: [u8; 4] = data
        .get(offset..offset + 4)
        .ok_or_else(|| "truncated Mach-O data".to_owned())?
        .try_into()
        .map_err(|_| "truncated Mach-O data".to_owned())?;
    Ok(u32::from_le_bytes(bytes))
}
