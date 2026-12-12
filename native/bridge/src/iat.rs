use std::ffi::CStr;

const IMAGE_DOS_SIGNATURE: u16 = 0x5A4D; // MZ
const IMAGE_NT_SIGNATURE: u32 = 0x0000_4550; // PE\0\0
const IMAGE_NT_OPTIONAL_HDR64_MAGIC: u16 = 0x020B;
const IMAGE_DIRECTORY_ENTRY_IMPORT: usize = 1;
const IMAGE_ORDINAL_FLAG64: u64 = 0x8000_0000_0000_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSlotMatch {
    pub dll_name: String,
    pub func_name: String,
    pub iat_entry_rva: usize,
}

fn read_u16_le(buf: &[u8], offset: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64_le(buf: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = buf.get(offset..offset + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn read_cstr(buf: &[u8], offset: usize, max_len: usize) -> Option<String> {
    let slice = buf.get(offset..)?;
    let limit = slice.len().min(max_len);
    let nul_pos = slice[..limit].iter().position(|&b| b == 0)?;
    CStr::from_bytes_with_nul(&slice[..=nul_pos])
        .ok()
        .and_then(|c| c.to_str().ok())
        .map(|s| s.to_string())
}

/// Safely parses a mapped PE32+ image in memory and finds the RVA of the IAT slot
/// matching `target_dll` (case-insensitive DLL name) and exact `target_func`.
pub fn find_iat_slot_rva(
    image: &[u8],
    target_dll: &str,
    target_func: &str,
) -> Option<ImportSlotMatch> {
    find_iat_slot_rva_matching(
        image,
        |dll_name| dll_name.eq_ignore_ascii_case(target_dll),
        target_func,
    )
}

/// Safely parses a mapped PE32+ image in memory and finds the RVA of the IAT slot
/// matching `dll_matcher` and exact `target_func`.
pub fn find_iat_slot_rva_matching<F: Fn(&str) -> bool>(
    image: &[u8],
    dll_matcher: F,
    target_func: &str,
) -> Option<ImportSlotMatch> {
    if read_u16_le(image, 0)? != IMAGE_DOS_SIGNATURE {
        return None;
    }
    let e_lfanew = read_u32_le(image, 0x3C)? as usize;
    if read_u32_le(image, e_lfanew)? != IMAGE_NT_SIGNATURE {
        return None;
    }

    let opt_offset = e_lfanew.checked_add(24)?;
    if read_u16_le(image, opt_offset)? != IMAGE_NT_OPTIONAL_HDR64_MAGIC {
        return None;
    }

    let num_rva_and_sizes = read_u32_le(image, opt_offset.checked_add(108)?)? as usize;
    if num_rva_and_sizes <= IMAGE_DIRECTORY_ENTRY_IMPORT {
        return None;
    }

    let import_dir_offset = opt_offset.checked_add(112 + IMAGE_DIRECTORY_ENTRY_IMPORT * 8)?;
    let import_rva = read_u32_le(image, import_dir_offset)? as usize;
    let import_size = read_u32_le(image, import_dir_offset + 4)? as usize;
    if import_rva == 0 || import_size < 20 {
        return None;
    }

    let mut desc_offset = import_rva;
    for _ in 0..256 {
        let orig_first_thunk = read_u32_le(image, desc_offset)? as usize;
        let name_rva = read_u32_le(image, desc_offset + 12)? as usize;
        let first_thunk = read_u32_le(image, desc_offset + 16)? as usize;
        if name_rva == 0 || first_thunk == 0 {
            break;
        }

        if let Some(dll_name) = read_cstr(image, name_rva, 256) {
            if dll_matcher(&dll_name) {
                let lookup_rva = if orig_first_thunk != 0 {
                    orig_first_thunk
                } else {
                    first_thunk
                };
                for idx in 0..4096 {
                    let thunk_offset = lookup_rva.checked_add(idx * 8)?;
                    let thunk_val = read_u64_le(image, thunk_offset)?;
                    if thunk_val == 0 {
                        break;
                    }
                    if (thunk_val & IMAGE_ORDINAL_FLAG64) != 0 {
                        continue;
                    }
                    let hint_name_rva = (thunk_val & 0x7FFF_FFFF) as usize;
                    let name_offset = hint_name_rva.checked_add(2)?;
                    if let Some(func_name) = read_cstr(image, name_offset, 256) {
                        if func_name == target_func {
                            let iat_entry_rva = first_thunk.checked_add(idx * 8)?;
                            image.get(iat_entry_rva..iat_entry_rva + 8)?;
                            return Some(ImportSlotMatch {
                                dll_name,
                                func_name,
                                iat_entry_rva,
                            });
                        }
                    }
                }
            }
        }

        desc_offset = desc_offset.checked_add(20)?;
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_or_truncated_pe_buffers() {
        assert!(find_iat_slot_rva(&[], "kernel32.dll", "LoadLibraryW").is_none());
        assert!(find_iat_slot_rva(b"NOT_MZ", "kernel32.dll", "LoadLibraryW").is_none());

        let mut tiny = vec![0u8; 64];
        tiny[0] = b'M';
        tiny[1] = b'Z';
        tiny[0x3C] = 0x40;
        assert!(find_iat_slot_rva(&tiny, "kernel32.dll", "LoadLibraryW").is_none());
    }

    #[test]
    fn parses_synthetic_pe64_import_table_safely() {
        let mut img = vec![0u8; 0x600];
        // DOS header
        img[0..2].copy_from_slice(&IMAGE_DOS_SIGNATURE.to_le_bytes());
        img[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        // NT signature
        img[0x80..0x84].copy_from_slice(&IMAGE_NT_SIGNATURE.to_le_bytes());
        // Optional header at 0x80 + 24 = 0x98
        let opt = 0x98;
        img[opt..opt + 2].copy_from_slice(&IMAGE_NT_OPTIONAL_HDR64_MAGIC.to_le_bytes());
        img[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
        // Import directory (entry 1) at opt + 112 + 8 = opt + 120
        img[opt + 120..opt + 124].copy_from_slice(&0x300u32.to_le_bytes());
        img[opt + 124..opt + 128].copy_from_slice(&40u32.to_le_bytes());

        // Import descriptor at 0x300
        img[0x300..0x304].copy_from_slice(&0x380u32.to_le_bytes()); // OriginalFirstThunk
        img[0x30C..0x310].copy_from_slice(&0x400u32.to_le_bytes()); // Name RVA
        img[0x310..0x314].copy_from_slice(&0x420u32.to_le_bytes()); // FirstThunk (IAT)

        // DLL name at 0x400
        img[0x400..0x40D].copy_from_slice(b"KERNEL32.dll\0");
        // ILT entry at 0x380 -> hint/name at 0x460
        img[0x380..0x388].copy_from_slice(&0x460u64.to_le_bytes());
        // Hint/Name at 0x460 (2 bytes hint + "LoadLibraryW\0")
        img[0x462..0x46F].copy_from_slice(b"LoadLibraryW\0");

        let hit = find_iat_slot_rva(&img, "kernel32.dll", "LoadLibraryW").unwrap();
        assert_eq!(hit.iat_entry_rva, 0x420);
        assert_eq!(hit.func_name, "LoadLibraryW");
    }

    #[test]
    fn matches_api_set_and_kernelbase_dlls() {
        let mut img = vec![0u8; 0x600];
        img[0..2].copy_from_slice(&IMAGE_DOS_SIGNATURE.to_le_bytes());
        img[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        img[0x80..0x84].copy_from_slice(&IMAGE_NT_SIGNATURE.to_le_bytes());
        let opt = 0x98;
        img[opt..opt + 2].copy_from_slice(&IMAGE_NT_OPTIONAL_HDR64_MAGIC.to_le_bytes());
        img[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
        img[opt + 120..opt + 124].copy_from_slice(&0x300u32.to_le_bytes());
        img[opt + 124..opt + 128].copy_from_slice(&40u32.to_le_bytes());

        img[0x300..0x304].copy_from_slice(&0x380u32.to_le_bytes());
        img[0x30C..0x310].copy_from_slice(&0x400u32.to_le_bytes());
        img[0x310..0x314].copy_from_slice(&0x420u32.to_le_bytes());

        let api_set = b"api-ms-win-core-libraryloader-l1-2-0.dll\0";
        img[0x400..0x400 + api_set.len()].copy_from_slice(api_set);
        img[0x380..0x388].copy_from_slice(&0x460u64.to_le_bytes());
        img[0x462..0x471].copy_from_slice(b"LoadLibraryExW\0");

        let is_loader = |dll: &str| {
            let lower = dll.to_ascii_lowercase();
            lower == "kernel32.dll"
                || lower == "kernelbase.dll"
                || lower.starts_with("api-ms-win-core-libraryloader-")
        };

        let hit = find_iat_slot_rva_matching(&img, is_loader, "LoadLibraryExW").unwrap();
        assert_eq!(hit.iat_entry_rva, 0x420);
        assert_eq!(hit.dll_name, "api-ms-win-core-libraryloader-l1-2-0.dll");
    }
}
