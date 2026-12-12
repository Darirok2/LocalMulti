use std::fs;
use std::path::{Path, PathBuf};

fn read_u16(buf: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(off..off.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64(buf: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = buf.get(off..off.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn read_idx(buf: &[u8], off: usize, size: usize) -> Option<usize> {
    match size {
        2 => read_u16(buf, off).map(|v| v as usize),
        4 => read_u32(buf, off).map(|v| v as usize),
        _ => None,
    }
}

fn read_cstr(buf: &[u8], off: usize, max_len: usize) -> Option<&str> {
    let slice = buf.get(off..)?;
    let limit = slice.len().min(max_len);
    let end = slice[..limit].iter().position(|&b| b == 0)?;
    std::str::from_utf8(&slice[..end]).ok()
}

struct PeSection {
    va: usize,
    vsize: usize,
    raw_off: usize,
    raw_size: usize,
    name: [u8; 8],
}

fn parse_sections(pe: &[u8]) -> Option<(Vec<PeSection>, usize)> {
    if read_u16(pe, 0)? != 0x5A4D {
        return None;
    }
    let e_lfanew = read_u32(pe, 0x3C)? as usize;
    if read_u32(pe, e_lfanew)? != 0x0000_4550 {
        return None;
    }
    let num_sections = read_u16(pe, e_lfanew.checked_add(6)?)? as usize;
    let opt_size = read_u16(pe, e_lfanew.checked_add(20)?)? as usize;
    let opt = e_lfanew.checked_add(24)?;
    let sec_table = opt.checked_add(opt_size)?;

    let mut sections = Vec::with_capacity(num_sections.min(64));
    for i in 0..num_sections.min(64) {
        let off = sec_table.checked_add(i * 40)?;
        let mut name = [0u8; 8];
        name.copy_from_slice(pe.get(off..off + 8)?);
        let vsize = read_u32(pe, off + 8)? as usize;
        let va = read_u32(pe, off + 12)? as usize;
        let raw_size = read_u32(pe, off + 16)? as usize;
        let raw_off = read_u32(pe, off + 20)? as usize;
        sections.push(PeSection {
            va,
            vsize,
            raw_off,
            raw_size,
            name,
        });
    }
    Some((sections, opt))
}

fn rva_to_offset(sections: &[PeSection], rva: usize) -> Option<usize> {
    for s in sections {
        let span = s.vsize.max(s.raw_size);
        if rva >= s.va && rva < s.va.saturating_add(span) {
            let delta = rva - s.va;
            if delta < s.raw_size {
                return s.raw_off.checked_add(delta);
            }
        }
    }
    None
}

fn coded_idx_size(rows: &[u32; 64], tag_bits: u32, tables: &[usize]) -> usize {
    let threshold = 1u32 << (16 - tag_bits);
    let max_rows = tables
        .iter()
        .filter_map(|&tid| rows.get(tid).copied())
        .max()
        .unwrap_or(0);
    if max_rows < threshold {
        2
    } else {
        4
    }
}

fn table_idx_size(rows: &[u32; 64], tid: usize) -> usize {
    if rows.get(tid).copied().unwrap_or(0) < 65536 {
        2
    } else {
        4
    }
}

/// Parses ECMA-335 PE/CLI metadata in memory and resolves the `FieldDef` metadata token
/// (`0x0400_0000 | rid`) matching `field_name`.
pub fn find_cli_field_token(pe: &[u8], field_name: &str) -> Option<u32> {
    let (sections, opt) = parse_sections(pe)?;
    let magic = read_u16(pe, opt)?;
    let dir_base = match magic {
        0x010B => opt.checked_add(96)?,
        0x020B => opt.checked_add(112)?,
        _ => return None,
    };
    let num_dirs = read_u32(pe, dir_base.checked_sub(4)?)? as usize;
    if num_dirs <= 14 {
        return None;
    }
    let cli_rva = read_u32(pe, dir_base + 14 * 8)? as usize;
    let cli_size = read_u32(pe, dir_base + 14 * 8 + 4)? as usize;
    if cli_rva == 0 || cli_size < 16 {
        return None;
    }
    let cli_off = rva_to_offset(&sections, cli_rva)?;
    let meta_rva = read_u32(pe, cli_off.checked_add(8)?)? as usize;
    if meta_rva == 0 {
        return None;
    }
    let meta_off = rva_to_offset(&sections, meta_rva)?;
    if read_u32(pe, meta_off)? != 0x424A_5342 {
        return None;
    }

    let ver_len = read_u32(pe, meta_off + 12)? as usize;
    let ver_padded = (ver_len.checked_add(3)?) & !3;
    let flags_off = meta_off.checked_add(16)?.checked_add(ver_padded)?;
    let stream_count = read_u16(pe, flags_off + 2)? as usize;

    let mut cur = flags_off + 4;
    let mut tilde_off = None;
    let mut strings_off = None;
    for _ in 0..stream_count.min(16) {
        let rel_off = read_u32(pe, cur)? as usize;
        let _size = read_u32(pe, cur + 4)? as usize;
        let name_start = cur + 8;
        let name = read_cstr(pe, name_start, 32)?;
        let raw_name_bytes = name.len() + 1;
        let padded_name_bytes = (raw_name_bytes + 3) & !3;
        cur = name_start + padded_name_bytes;

        if name == "#~" || name == "#-" {
            tilde_off = meta_off.checked_add(rel_off);
        } else if name == "#Strings" {
            strings_off = meta_off.checked_add(rel_off);
        }
    }

    let tilde_off = tilde_off?;
    let strings_off = strings_off?;

    let heap_sizes = *pe.get(tilde_off + 6)?;
    let str_idx = if (heap_sizes & 0x01) != 0 { 4 } else { 2 };
    let guid_idx = if (heap_sizes & 0x02) != 0 { 4 } else { 2 };
    let blob_idx = if (heap_sizes & 0x04) != 0 { 4 } else { 2 };
    let valid_mask = read_u64(pe, tilde_off + 8)?;

    let mut rows = [0u32; 64];
    let mut counts_pos = tilde_off + 24;
    for (tid, slot) in rows.iter_mut().enumerate() {
        if (valid_mask >> tid) & 1 != 0 {
            *slot = read_u32(pe, counts_pos)?;
            counts_pos += 4;
        }
    }

    let mut table_off = counts_pos;

    // Table 0: Module
    if (valid_mask & (1 << 0)) != 0 {
        let row_sz = 2 + str_idx + 3 * guid_idx;
        table_off = table_off.checked_add(rows[0] as usize * row_sz)?;
    }
    // Table 1: TypeRef
    if (valid_mask & (1 << 1)) != 0 {
        let res_scope = coded_idx_size(&rows, 2, &[0x00, 0x1A, 0x23, 0x01]);
        let row_sz = res_scope + 2 * str_idx;
        table_off = table_off.checked_add(rows[1] as usize * row_sz)?;
    }
    // Table 2: TypeDef
    if (valid_mask & (1 << 2)) != 0 {
        let td_or_ref = coded_idx_size(&rows, 2, &[0x02, 0x01, 0x1B]);
        let row_sz =
            4 + 2 * str_idx + td_or_ref + table_idx_size(&rows, 4) + table_idx_size(&rows, 6);
        table_off = table_off.checked_add(rows[2] as usize * row_sz)?;
    }
    // Table 3: FieldPtr
    if (valid_mask & (1 << 3)) != 0 {
        let row_sz = table_idx_size(&rows, 4);
        table_off = table_off.checked_add(rows[3] as usize * row_sz)?;
    }

    // Table 4: Field
    if (valid_mask & (1 << 4)) == 0 {
        return None;
    }
    let field_row_sz = 2 + str_idx + blob_idx;
    for i in 0..rows[4] as usize {
        let row_off = table_off.checked_add(i * field_row_sz)?;
        let str_rel = read_idx(pe, row_off + 2, str_idx)?;
        if let Some(name) = read_cstr(pe, strings_off.checked_add(str_rel)?, 256) {
            if name == field_name {
                return Some(0x0400_0000u32 | ((i + 1) as u32));
            }
        }
    }

    None
}

fn bytes_contains_ascii(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Applies an exact-length IL bytecode patch inside a copy of `Assembly-CSharp.dll`, replacing
/// `call LoveLocksSettings.get_Instance(); ldfld IsLocalSave` with `pop; ldc.i4.1; nop; nop; nop`.
pub fn patch_unity_is_local_save_in_memory(pe_bytes: &mut [u8]) -> Result<usize, String> {
    if !bytes_contains_ascii(pe_bytes, b"LoveLocksSettings")
        || !bytes_contains_ascii(pe_bytes, b"IsLocalSave")
    {
        return Ok(0);
    }

    let Some(token) = find_cli_field_token(pe_bytes, "IsLocalSave") else {
        return Ok(0);
    };
    let tok_le = token.to_le_bytes();
    let pat = [0x7Bu8, tok_le[0], tok_le[1], tok_le[2], tok_le[3]];

    let (scan_start, scan_end) = if let Some((sections, _)) = parse_sections(pe_bytes) {
        if let Some(text) = sections.iter().find(|s| s.name.starts_with(b".text")) {
            let start = text.raw_off;
            let end = text
                .raw_off
                .saturating_add(text.raw_size)
                .min(pe_bytes.len());
            (start, end)
        } else {
            (0, pe_bytes.len())
        }
    } else {
        (0, pe_bytes.len())
    };

    if scan_end <= scan_start + 10 {
        return Ok(0);
    }

    let mut offsets = Vec::new();
    let mut pos = scan_start.max(5);
    while pos + pat.len() <= scan_end {
        if pe_bytes[pos..pos + 5] == pat && pe_bytes[pos - 5] == 0x28 {
            offsets.push(pos);
            pos += 5;
        } else {
            pos += 1;
        }
    }

    for off in &offsets {
        pe_bytes[*off..*off + 5].copy_from_slice(&[0x26, 0x17, 0x00, 0x00, 0x00]);
    }

    Ok(offsets.len())
}

fn sanitize_slug(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "game".to_string()
    } else {
        cleaned
    }
}

fn locate_assembly_csharp_read_only(game_dir: &Path) -> Option<PathBuf> {
    let direct = game_dir.join("Managed").join("Assembly-CSharp.dll");
    if direct.is_file() {
        return Some(direct);
    }
    let entries = fs::read_dir(game_dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("_Data"))
        {
            let nested = p.join("Managed").join("Assembly-CSharp.dll");
            if nested.is_file() {
                return Some(nested);
            }
        }
    }
    None
}

/// Reads the game's `Assembly-CSharp.dll` read-only and writes an isolated offline-cloud-patched
/// copy into `<data_root>/runtime/<game_id>/Assembly-CSharp.dll` if applicable.
/// Never modifies any file inside `game_dir`.
pub fn prepare_offline_cloud_patch(
    data_root: &Path,
    game_id: &str,
    game_dir: &Path,
) -> Result<Option<(String, PathBuf, usize)>, String> {
    let Some(src_asm) = locate_assembly_csharp_read_only(game_dir) else {
        return Ok(None);
    };
    let meta = fs::symlink_metadata(&src_asm)
        .map_err(|e| format!("Ошибка чтения метаданных {}: {e}", src_asm.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(None);
    }

    let mut bytes = fs::read(&src_asm)
        .map_err(|e| format!("Не удалось прочитать {}: {e}", src_asm.display()))?;
    let patch_count = patch_unity_is_local_save_in_memory(&mut bytes)?;
    if patch_count == 0 {
        return Ok(None);
    }

    let runtime_dir = data_root.join("runtime").join(sanitize_slug(game_id));
    fs::create_dir_all(&runtime_dir)
        .map_err(|e| format!("Не удалось создать runtime-папку для патча: {e}"))?;
    let dst_asm = runtime_dir.join("Assembly-CSharp.dll");
    fs::write(&dst_asm, &bytes)
        .map_err(|e| format!("Не удалось сохранить изолированный патч Assembly-CSharp.dll: {e}"))?;

    Ok(Some((
        "Assembly-CSharp.dll".to_string(),
        dst_asm,
        patch_count,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_non_matching_pe_buffers() {
        assert!(find_cli_field_token(&[], "IsLocalSave").is_none());
        let mut junk = b"MZ_NOT_A_CLI_BINARY".to_vec();
        assert_eq!(patch_unity_is_local_save_in_memory(&mut junk).unwrap(), 0);
    }

    #[test]
    fn patches_love_locks_assembly_in_memory_read_only_if_present() {
        let love_locks_asm = Path::new(
            r"C:\Program Files (x86)\Steam\steamapps\common\Love Locks\Managed\Assembly-CSharp.dll",
        );
        if !love_locks_asm.is_file() {
            return;
        }
        let orig = fs::read(love_locks_asm).unwrap();
        let token = find_cli_field_token(&orig, "IsLocalSave").expect("IsLocalSave token");
        assert_eq!(token, 0x0400_037F);

        let mut patched = orig.clone();
        let count = patch_unity_is_local_save_in_memory(&mut patched).unwrap();
        assert_eq!(count, 5);
        assert_eq!(patched.len(), orig.len());
    }
}
