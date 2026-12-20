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

struct ParsedCliMeta {
    sections: Vec<PeSection>,
    strings_off: usize,
    us_off: Option<usize>,
    us_size: usize,
    str_idx: usize,
    guid_idx: usize,
    blob_idx: usize,
    valid_mask: u64,
    rows: [u32; 64],
    tables_start: usize,
}

fn parse_cli_meta(pe: &[u8]) -> Option<ParsedCliMeta> {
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
    let mut us_off = None;
    let mut us_size = 0usize;
    for _ in 0..stream_count.min(16) {
        let rel_off = read_u32(pe, cur)? as usize;
        let size = read_u32(pe, cur + 4)? as usize;
        let name_start = cur + 8;
        let name = read_cstr(pe, name_start, 32)?;
        let raw_name_bytes = name.len() + 1;
        let padded_name_bytes = (raw_name_bytes + 3) & !3;
        cur = name_start + padded_name_bytes;

        if name == "#~" || name == "#-" {
            tilde_off = meta_off.checked_add(rel_off);
        } else if name == "#Strings" {
            strings_off = meta_off.checked_add(rel_off);
        } else if name == "#US" {
            us_off = meta_off.checked_add(rel_off);
            us_size = size;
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

    Some(ParsedCliMeta {
        sections,
        strings_off,
        us_off,
        us_size,
        str_idx,
        guid_idx,
        blob_idx,
        valid_mask,
        rows,
        tables_start: counts_pos,
    })
}

fn table_offsets(meta: &ParsedCliMeta) -> Option<[usize; 12]> {
    let mut offs = [0usize; 12];
    let mut cur = meta.tables_start;
    let r = &meta.rows;
    let m = meta.valid_mask;
    let s = meta.str_idx;
    let g = meta.guid_idx;
    let b = meta.blob_idx;

    let row_sizes = [
        2 + s + 3 * g,                                           // 0: Module
        coded_idx_size(r, 2, &[0x00, 0x1A, 0x23, 0x01]) + 2 * s, // 1: TypeRef
        4 + 2 * s
            + coded_idx_size(r, 2, &[0x02, 0x01, 0x1B])
            + table_idx_size(r, 4)
            + table_idx_size(r, 6), // 2: TypeDef
        table_idx_size(r, 4),                                    // 3: FieldPtr
        2 + s + b,                                               // 4: Field
        table_idx_size(r, 6),                                    // 5: MethodPtr
        4 + 2 + 2 + s + b + table_idx_size(r, 8),                // 6: MethodDef
        table_idx_size(r, 8),                                    // 7: ParamPtr
        2 + 2 + s,                                               // 8: Param
        table_idx_size(r, 2) + coded_idx_size(r, 2, &[0x02, 0x01, 0x1B]), // 9: InterfaceImpl
        coded_idx_size(r, 3, &[0x02, 0x01, 0x1A, 0x06, 0x1B]) + s + b, // 10: MemberRef
    ];

    for (tid, sz) in row_sizes.iter().enumerate() {
        offs[tid] = cur;
        if (m & (1 << tid)) != 0 {
            let bytes = (r[tid] as usize).checked_mul(*sz)?;
            cur = cur.checked_add(bytes)?;
        }
    }
    offs[11] = cur;
    Some(offs)
}

fn valid_table_len(meta: &ParsedCliMeta, pe_len: usize, tid: usize, offs: &[usize; 12]) -> bool {
    if (meta.valid_mask & (1 << tid)) == 0 {
        return false;
    }
    let end = if tid + 1 < 12 { offs[tid + 1] } else { pe_len };
    offs[tid] <= end && end <= pe_len
}

/// Parses ECMA-335 PE/CLI metadata in memory and resolves the `FieldDef` metadata token
/// (`0x0400_0000 | rid`) matching `field_name`.
pub fn find_cli_field_token(pe: &[u8], field_name: &str) -> Option<u32> {
    let meta = parse_cli_meta(pe)?;
    let offs = table_offsets(&meta)?;
    if !valid_table_len(&meta, pe.len(), 4, &offs) {
        return None;
    }
    let field_row_sz = 2 + meta.str_idx + meta.blob_idx;
    for i in 0..meta.rows[4] as usize {
        let row_off = offs[4].checked_add(i * field_row_sz)?;
        let str_rel = read_idx(pe, row_off + 2, meta.str_idx)?;
        if let Some(name) = read_cstr(pe, meta.strings_off.checked_add(str_rel)?, 256) {
            if name == field_name {
                return Some(0x0400_0000u32 | ((i + 1) as u32));
            }
        }
    }
    None
}

fn find_cli_method_token(pe: &[u8], type_name: &str, method_name: &str) -> Option<u32> {
    let meta = parse_cli_meta(pe)?;
    let offs = table_offsets(&meta)?;
    if !valid_table_len(&meta, pe.len(), 2, &offs) || !valid_table_len(&meta, pe.len(), 6, &offs) {
        return None;
    }
    let s = meta.str_idx;
    let b = meta.blob_idx;
    let td_or_ref = coded_idx_size(&meta.rows, 2, &[0x02, 0x01, 0x1B]);
    let fld_idx_sz = table_idx_size(&meta.rows, 4);
    let mth_idx_sz = table_idx_size(&meta.rows, 6);
    let td_row_sz = 4 + 2 * s + td_or_ref + fld_idx_sz + mth_idx_sz;
    let mth_list_off = 4 + 2 * s + td_or_ref + fld_idx_sz;

    let mut range: Option<(usize, usize)> = None;
    for i in 0..meta.rows[2] as usize {
        let row_off = offs[2].checked_add(i * td_row_sz)?;
        let name_rel = read_idx(pe, row_off + 4, s)?;
        if let Some(tname) = read_cstr(pe, meta.strings_off.checked_add(name_rel)?, 128) {
            if tname == type_name {
                let start_rid = read_idx(pe, row_off + mth_list_off, mth_idx_sz).unwrap_or(1);
                let end_rid = if i + 1 < meta.rows[2] as usize {
                    let next_off = offs[2].checked_add((i + 1) * td_row_sz)?;
                    read_idx(pe, next_off + mth_list_off, mth_idx_sz)
                        .unwrap_or(meta.rows[6] as usize + 1)
                } else {
                    meta.rows[6] as usize + 1
                };
                range = Some((start_rid, end_rid));
                break;
            }
        }
    }
    let (m_start, m_end) = range?;
    let param_idx_sz = table_idx_size(&meta.rows, 8);
    let mdef_row_sz = 4 + 2 + 2 + s + b + param_idx_sz;
    for rid in m_start..m_end.min(meta.rows[6] as usize + 1) {
        if rid == 0 {
            continue;
        }
        let row_off = offs[6].checked_add((rid - 1) * mdef_row_sz)?;
        let name_rel = read_idx(pe, row_off + 8, s)?;
        if let Some(mname) = read_cstr(pe, meta.strings_off.checked_add(name_rel)?, 128) {
            if mname == method_name {
                return Some(0x0600_0000u32 | (rid as u32));
            }
        }
    }
    None
}

fn stub_cil_method_body(
    pe: &mut [u8],
    sections: &[PeSection],
    rva: usize,
    stub_bytes: &[u8],
) -> bool {
    let Some(body_off) = rva_to_offset(sections, rva) else {
        return false;
    };
    let Some(&b0) = pe.get(body_off) else {
        return false;
    };
    let (il_start, code_size) = match b0 & 0x03 {
        0x02 => (body_off + 1, (b0 >> 2) as usize),
        0x03 => {
            let Some(hdr_words) = read_u16(pe, body_off) else {
                return false;
            };
            let hdr_bytes = ((hdr_words >> 12) as usize) * 4;
            let Some(csz) = read_u32(pe, body_off + 4) else {
                return false;
            };
            (body_off + hdr_bytes.max(12), csz as usize)
        }
        _ => return false,
    };

    if code_size < stub_bytes.len() || il_start.saturating_add(code_size) > pe.len() {
        return false;
    }
    if (pe[body_off] & 0x03) == 0x03 {
        // Clear CorILMethod_MoreSects (0x08) only after validating code size/bounds.
        pe[body_off] &= !0x08;
    }
    pe[il_start..il_start + stub_bytes.len()].copy_from_slice(stub_bytes);
    for byte in &mut pe[il_start + stub_bytes.len()..il_start + code_size] {
        *byte = 0x00;
    }
    true
}

/// Universally patches `Unity.Services.Authentication.dll` in memory so `AuthenticationServiceInternal`
/// reports signed-in/authorized locally and resolves async sign-in / name-update calls immediately.
pub fn patch_unity_services_auth_in_memory(pe_bytes: &mut [u8]) -> Result<usize, String> {
    if !bytes_contains_ascii(pe_bytes, b"AuthenticationServiceInternal")
        || !bytes_contains_ascii(pe_bytes, b"get_CompletedTask")
    {
        return Ok(0);
    }

    let Some(meta) = parse_cli_meta(pe_bytes) else {
        return Ok(0);
    };
    if (meta.valid_mask & (1 << 2)) == 0
        || (meta.valid_mask & (1 << 6)) == 0
        || (meta.valid_mask & (1 << 10)) == 0
    {
        return Ok(0);
    }
    let Some(offs) = table_offsets(&meta) else {
        return Ok(0);
    };

    let s = meta.str_idx;
    let b = meta.blob_idx;

    if !valid_table_len(&meta, pe_bytes.len(), 2, &offs)
        || !valid_table_len(&meta, pe_bytes.len(), 6, &offs)
        || !valid_table_len(&meta, pe_bytes.len(), 10, &offs)
    {
        return Ok(0);
    }

    // Collect TypeRef names to match `Task.get_CompletedTask` cleanly.
    let res_scope = coded_idx_size(&meta.rows, 2, &[0x00, 0x1A, 0x23, 0x01]);
    let tr_row_sz = res_scope + 2 * s;
    let tr_rows = if valid_table_len(&meta, pe_bytes.len(), 1, &offs) && tr_row_sz > 0 {
        (meta.rows[1] as usize).min((offs[2].saturating_sub(offs[1])) / tr_row_sz)
    } else {
        0
    };
    let mut type_ref_names = Vec::with_capacity(tr_rows);
    for i in 0..tr_rows {
        let row_off = offs[1] + i * tr_row_sz;
        let str_rel = read_idx(pe_bytes, row_off + res_scope, s).unwrap_or(0);
        let name = meta
            .strings_off
            .checked_add(str_rel)
            .and_then(|off| read_cstr(pe_bytes, off, 128))
            .unwrap_or("");
        type_ref_names.push(name.to_string());
    }

    // Find MemberRef token for `Task.get_CompletedTask`.
    let mr_parent_sz = coded_idx_size(&meta.rows, 3, &[0x02, 0x01, 0x1A, 0x06, 0x1B]);
    let mr_row_sz = mr_parent_sz + s + b;
    let mut completed_task_tok: Option<u32> = None;
    let mut fallback_tok: Option<u32> = None;
    for i in 0..meta.rows[10] as usize {
        let row_off = offs[10] + i * mr_row_sz;
        let parent_coded = read_idx(pe_bytes, row_off, mr_parent_sz).unwrap_or(0);
        let name_rel = read_idx(pe_bytes, row_off + mr_parent_sz, s).unwrap_or(0);
        if let Some(mname) = read_cstr(pe_bytes, meta.strings_off + name_rel, 128) {
            if mname == "get_CompletedTask" {
                let tok = 0x0A00_0000u32 | ((i + 1) as u32);
                if fallback_tok.is_none() {
                    fallback_tok = Some(tok);
                }
                let tag = parent_coded & 0x07;
                let tr_rid = parent_coded >> 3;
                if tag == 1 && tr_rid > 0 {
                    if let Some(tname) = type_ref_names.get(tr_rid - 1) {
                        if tname == "Task" {
                            completed_task_tok = Some(tok);
                            break;
                        }
                    }
                }
            }
        }
    }
    let Some(task_tok) = completed_task_tok.or(fallback_tok) else {
        return Ok(0);
    };

    // Find MethodDef range for `AuthenticationServiceInternal`.
    let td_or_ref = coded_idx_size(&meta.rows, 2, &[0x02, 0x01, 0x1B]);
    let fld_idx_sz = table_idx_size(&meta.rows, 4);
    let mth_idx_sz = table_idx_size(&meta.rows, 6);
    let td_row_sz = 4 + 2 * s + td_or_ref + fld_idx_sz + mth_idx_sz;
    let mth_list_off = 4 + 2 * s + td_or_ref + fld_idx_sz;

    let mut method_range: Option<(usize, usize)> = None;
    for i in 0..meta.rows[2] as usize {
        let row_off = offs[2] + i * td_row_sz;
        let name_rel = read_idx(pe_bytes, row_off + 4, s).unwrap_or(0);
        if let Some(tname) = read_cstr(pe_bytes, meta.strings_off + name_rel, 128) {
            if tname == "AuthenticationServiceInternal" {
                let start_rid = read_idx(pe_bytes, row_off + mth_list_off, mth_idx_sz).unwrap_or(1);
                let end_rid = if i + 1 < meta.rows[2] as usize {
                    let next_off = offs[2] + (i + 1) * td_row_sz;
                    read_idx(pe_bytes, next_off + mth_list_off, mth_idx_sz)
                        .unwrap_or(meta.rows[6] as usize + 1)
                } else {
                    meta.rows[6] as usize + 1
                };
                method_range = Some((start_rid, end_rid));
                break;
            }
        }
    }
    let Some((m_start, m_end)) = method_range else {
        return Ok(0);
    };

    let param_idx_sz = table_idx_size(&meta.rows, 8);
    let mdef_row_sz = 4 + 2 + 2 + s + b + param_idx_sz;
    let tk = task_tok.to_le_bytes();
    let completed_task_stub = [0x28u8, tk[0], tk[1], tk[2], tk[3], 0x2A];
    let return_true_stub = [0x17u8, 0x2A];

    let mut plan = Vec::new();
    for rid in m_start..m_end.min(meta.rows[6] as usize + 1) {
        if rid == 0 {
            continue;
        }
        let row_off = offs[6] + (rid - 1) * mdef_row_sz;
        let rva = read_u32(pe_bytes, row_off).unwrap_or(0) as usize;
        let name_rel = read_idx(pe_bytes, row_off + 8, s).unwrap_or(0);
        if rva == 0 {
            continue;
        }
        if let Some(mname) = read_cstr(pe_bytes, meta.strings_off + name_rel, 128) {
            match mname {
                "get_IsSignedIn" | "get_IsAuthorized" => {
                    plan.push((rva, return_true_stub.to_vec()));
                }
                // Only stub non-generic `Task`-returning methods with `Task.get_CompletedTask`.
                // `UpdatePlayerNameAsync` returns `Task<string>`, so stubbing it with non-generic `Task`
                // causes CLR type/memory corruption on await.
                "HandleSignInRequestAsync" | "SignInAnonymouslyAsync" => {
                    plan.push((rva, completed_task_stub.to_vec()));
                }
                _ => {}
            }
        }
    }

    let sections = meta.sections;
    let mut patched = 0usize;
    for (rva, stub) in plan {
        if stub_cil_method_body(pe_bytes, &sections, rva, &stub) {
            patched += 1;
        }
    }
    Ok(patched)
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
    let get_instance_token = find_cli_method_token(pe_bytes, "LoveLocksSettings", "get_Instance");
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
            let call_tok = u32::from_le_bytes([
                pe_bytes[pos - 4],
                pe_bytes[pos - 3],
                pe_bytes[pos - 2],
                pe_bytes[pos - 1],
            ]);
            if get_instance_token.is_none_or(|expected| expected == call_tok) {
                offsets.push(pos);
                pos += 5;
                continue;
            }
        }
        pos += 1;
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

fn locate_managed_dir_read_only(game_dir: &Path) -> Option<PathBuf> {
    let direct = game_dir.join("Managed");
    if direct.is_dir() {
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
            let nested = p.join("Managed");
            if nested.is_dir() {
                return Some(nested);
            }
        }
    }
    None
}

fn try_prepare_dll_patch(
    src_dll: &Path,
    dst_dir: &Path,
    file_name: &str,
    patcher: fn(&mut [u8]) -> Result<usize, String>,
) -> Result<Option<(String, PathBuf, usize)>, String> {
    if !src_dll.is_file() {
        return Ok(None);
    }
    let meta = fs::symlink_metadata(src_dll)
        .map_err(|e| format!("Ошибка чтения метаданных {}: {e}", src_dll.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(None);
    }

    let mut bytes = fs::read(src_dll)
        .map_err(|e| format!("Не удалось прочитать {}: {e}", src_dll.display()))?;
    let patch_count = patcher(&mut bytes)?;
    if patch_count == 0 {
        return Ok(None);
    }

    fs::create_dir_all(dst_dir)
        .map_err(|e| format!("Не удалось создать runtime-папку для патча: {e}"))?;
    let dst = dst_dir.join(file_name);
    fs::write(&dst, &bytes)
        .map_err(|e| format!("Не удалось сохранить изолированный патч {file_name}: {e}"))?;

    Ok(Some((file_name.to_string(), dst, patch_count)))
}

fn decode_compressed_uint(buf: &[u8], pos: usize) -> Option<(usize, usize)> {
    let b0 = *buf.get(pos)?;
    if (b0 & 0x80) == 0 {
        Some((b0 as usize, 1))
    } else if (b0 & 0xC0) == 0x80 {
        let b1 = *buf.get(pos + 1)?;
        Some((((b0 & 0x3F) as usize) << 8 | (b1 as usize), 2))
    } else if (b0 & 0xE0) == 0xC0 {
        let b1 = *buf.get(pos + 1)?;
        let b2 = *buf.get(pos + 2)?;
        let b3 = *buf.get(pos + 3)?;
        let val = (((b0 & 0x1F) as usize) << 24)
            | ((b1 as usize) << 16)
            | ((b2 as usize) << 8)
            | (b3 as usize);
        Some((val, 4))
    } else {
        None
    }
}

fn patch_us_ascii_strings_in_memory(
    pe_bytes: &mut [u8],
    targets: &[&str],
    replacement: &str,
) -> Result<usize, String> {
    let Some(meta) = parse_cli_meta(pe_bytes) else {
        return Ok(0);
    };
    let Some(us_off) = meta.us_off else {
        return Ok(0);
    };
    let us_end = us_off.saturating_add(meta.us_size).min(pe_bytes.len());
    if us_end <= us_off + 1 {
        return Ok(0);
    }

    let mut pos = us_off + 1;
    let mut patched = 0usize;
    while pos < us_end {
        let Some((blob_len, len_bytes)) = decode_compressed_uint(pe_bytes, pos) else {
            break;
        };
        if blob_len == 0 {
            pos += len_bytes;
            continue;
        }
        let payload_start = pos + len_bytes;
        let payload_end = payload_start.saturating_add(blob_len);
        if payload_end > us_end {
            break;
        }

        if len_bytes == 1 && blob_len >= 2 {
            let utf16_bytes = blob_len - (blob_len % 2);
            let mut decoded = String::with_capacity(utf16_bytes / 2);
            let mut valid_ascii = true;
            for ch_bytes in pe_bytes[payload_start..payload_start + utf16_bytes]
                .as_chunks::<2>()
                .0
            {
                let code = u16::from_le_bytes([ch_bytes[0], ch_bytes[1]]);
                if code > 127 {
                    valid_ascii = false;
                    break;
                }
                decoded.push(code as u8 as char);
            }

            if valid_ascii && targets.contains(&decoded.as_str()) {
                let needed_blob = replacement.len() * 2 + 1;
                if needed_blob <= blob_len && needed_blob <= 127 {
                    pe_bytes[pos] = needed_blob as u8;
                    let mut w = payload_start;
                    for b in replacement.as_bytes() {
                        pe_bytes[w] = *b;
                        pe_bytes[w + 1] = 0;
                        w += 2;
                    }
                    pe_bytes[w] = 0;
                    for z in &mut pe_bytes[w + 1..payload_end] {
                        *z = 0;
                    }
                    patched += 1;
                }
            }
        }

        pos = payload_end;
    }

    Ok(patched)
}

/// Universally rewrites `Unity.Services.CloudSave.dll` `#US` endpoint URLs in memory
/// to point at LocalMulti's loopback `LocalCloudSaveServer`, preserving exact PE layout.
pub fn patch_unity_cloud_save_in_memory(
    pe_bytes: &mut [u8],
    local_base_url: &str,
) -> Result<usize, String> {
    if local_base_url.is_empty() || !local_base_url.is_ascii() {
        return Err("Локальный URL CloudSave должен быть непустым ASCII".to_string());
    }
    patch_us_ascii_strings_in_memory(
        pe_bytes,
        &[
            "https://cloud-save.services.api.unity.com",
            "https://cloud-save-stg.services.api.unity.com",
        ],
        local_base_url,
    )
}

/// Zero-Overwrite rewrites Photon NameServer host strings inside `PhotonRealtime.dll` `#US` stream
/// to redirect PUN2 / PhotonVoice clients cleanly to the local Photon server or Porthole host.
pub fn patch_photon_realtime_in_memory(
    pe_bytes: &mut [u8],
    local_host: &str,
) -> Result<usize, String> {
    let host = local_host.trim();
    if host.is_empty() || !host.is_ascii() || host.len() > 16 {
        return Err(
            "Адрес локального Photon-сервера должен быть ASCII длиной до 16 символов".to_string(),
        );
    }
    patch_us_ascii_strings_in_memory(
        pe_bytes,
        &[
            "ns.photonengine.io",
            "ns.exitgames.com",
            "ns.photonengine.cn",
        ],
        host,
    )
}

fn prepare_us_patched_dll<F>(
    managed_dir: &Path,
    runtime_dir: &Path,
    file_name: &str,
    patch_fn: F,
) -> Result<Option<(String, PathBuf, usize)>, String>
where
    F: FnOnce(&mut [u8]) -> Result<usize, String>,
{
    let src = managed_dir.join(file_name);
    if !src.is_file() {
        return Ok(None);
    }
    let meta = fs::symlink_metadata(&src)
        .map_err(|e| format!("Ошибка чтения метаданных {}: {e}", src.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(None);
    }

    let mut bytes =
        fs::read(&src).map_err(|e| format!("Не удалось прочитать {}: {e}", src.display()))?;
    let count = patch_fn(&mut bytes)?;
    if count == 0 {
        return Ok(None);
    }

    fs::create_dir_all(runtime_dir)
        .map_err(|e| format!("Не удалось создать runtime-папку для {file_name}: {e}"))?;
    let dst = runtime_dir.join(file_name);
    fs::write(&dst, &bytes)
        .map_err(|e| format!("Не удалось сохранить изолированный патч {file_name}: {e}"))?;
    Ok(Some((file_name.to_string(), dst, count)))
}

/// Reads managed assemblies in `game_dir` read-only and generates universal Zero-Overwrite
/// offline cloud and Photon patches (`Unity.Services.Authentication.dll`,
/// `Unity.Services.CloudSave.dll`, `PhotonRealtime.dll`, `Assembly-CSharp.dll`) strictly
/// under `<data_root>/runtime/<game_id>/`.
pub fn prepare_offline_cloud_patches(
    data_root: &Path,
    game_id: &str,
    game_dir: &Path,
    cloud_save_base_url: Option<&str>,
    photon_server_host: Option<&str>,
) -> Result<Vec<(String, PathBuf, usize)>, String> {
    let Some(managed_dir) = locate_managed_dir_read_only(game_dir) else {
        return Ok(Vec::new());
    };
    let runtime_dir = data_root.join("runtime").join(sanitize_slug(game_id));
    let mut results = Vec::new();

    if let Some(hit) = try_prepare_dll_patch(
        &managed_dir.join("Unity.Services.Authentication.dll"),
        &runtime_dir,
        "Unity.Services.Authentication.dll",
        patch_unity_services_auth_in_memory,
    )? {
        results.push(hit);
    }

    if let Some(base_url) = cloud_save_base_url {
        if let Some(hit) = prepare_us_patched_dll(
            &managed_dir,
            &runtime_dir,
            "Unity.Services.CloudSave.dll",
            |bytes| patch_unity_cloud_save_in_memory(bytes, base_url),
        )? {
            results.push(hit);
        }
    }

    if let Some(photon_host) = photon_server_host {
        if let Some(hit) =
            prepare_us_patched_dll(&managed_dir, &runtime_dir, "PhotonRealtime.dll", |bytes| {
                patch_photon_realtime_in_memory(bytes, photon_host)
            })?
        {
            results.push(hit);
        }
    }

    if let Some(hit) = try_prepare_dll_patch(
        &managed_dir.join("Assembly-CSharp.dll"),
        &runtime_dir,
        "Assembly-CSharp.dll",
        patch_unity_is_local_save_in_memory,
    )? {
        results.push(hit);
    }

    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignores_non_matching_pe_buffers() {
        assert!(find_cli_field_token(&[], "IsLocalSave").is_none());
        let mut junk = b"MZ_NOT_A_CLI_BINARY".to_vec();
        assert_eq!(patch_unity_is_local_save_in_memory(&mut junk).unwrap(), 0);
        assert_eq!(patch_unity_services_auth_in_memory(&mut junk).unwrap(), 0);
        assert_eq!(
            patch_photon_realtime_in_memory(&mut junk, "127.0.0.1").unwrap(),
            0
        );
        assert!(patch_photon_realtime_in_memory(&mut junk, "too-long-hostname-over-16").is_err());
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

    #[test]
    fn patches_unity_services_authentication_universally_if_present() {
        for path in [
            Path::new(
                r"C:\Program Files (x86)\Steam\steamapps\common\Love Locks\Managed\Unity.Services.Authentication.dll",
            ),
            Path::new(
                r"C:\Program Files (x86)\Steam\steamapps\common\NeedleInAHaystack\NeedleInAHaystack_Data\Managed\Unity.Services.Authentication.dll",
            ),
        ] {
            if !path.is_file() {
                continue;
            }
            let orig = fs::read(path).unwrap();
            let mut patched = orig.clone();
            let count = patch_unity_services_auth_in_memory(&mut patched).unwrap();
            assert_eq!(
                count,
                4,
                "Expected 4 stubbed auth methods (excluding UpdatePlayerNameAsync) in {}",
                path.display()
            );
            assert_eq!(patched.len(), orig.len());
        }
    }

    #[test]
    fn patches_unity_cloud_save_user_strings_read_only_if_present() {
        let cs_path = Path::new(
            r"C:\Program Files (x86)\Steam\steamapps\common\Love Locks\Managed\Unity.Services.CloudSave.dll",
        );
        if !cs_path.is_file() {
            return;
        }
        let orig = fs::read(cs_path).unwrap();
        let mut patched = orig.clone();
        let local_url = "http://127.0.0.1:47901/g/12345678";
        let count = patch_unity_cloud_save_in_memory(&mut patched, local_url).unwrap();
        assert_eq!(count, 2);
        assert_eq!(patched.len(), orig.len());

        let utf16_needle: Vec<u8> = local_url.as_bytes().iter().flat_map(|&b| [b, 0]).collect();
        let hits = patched
            .windows(utf16_needle.len())
            .filter(|w| *w == utf16_needle.as_slice())
            .count();
        assert_eq!(hits, 2);
    }

    #[test]
    fn patches_photon_realtime_nameserver_in_memory_read_only_if_present() {
        let photon_path = Path::new(
            r"C:\Program Files (x86)\Steam\steamapps\common\REPO\REPO_Data\Managed\PhotonRealtime.dll",
        );
        if !photon_path.is_file() {
            return;
        }
        let orig = fs::read(photon_path).unwrap();
        let mut patched = orig.clone();
        let count = patch_photon_realtime_in_memory(&mut patched, "127.0.0.1").unwrap();
        assert!(
            count >= 1,
            "expected Photon NameServer string to be patched"
        );
        assert_eq!(patched.len(), orig.len());

        let needle: Vec<u8> = "127.0.0.1"
            .as_bytes()
            .iter()
            .flat_map(|&b| [b, 0])
            .collect();
        let hits = patched
            .windows(needle.len())
            .filter(|w| *w == needle.as_slice())
            .count();
        assert!(hits >= 1);
    }
}
