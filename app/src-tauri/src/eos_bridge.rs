use crate::steam_bridge::{
    collect_broadcast_lists, ensure_regular_file, extract_archive_to_dir, sanitize_game_slug,
    sync_dll_if_needed, validate_pe_dll_file, TempDirGuard,
};
use serde::Serialize;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct EosBridgeLaunchParams {
    pub game_id: String,
    pub player_name: String,
    pub instance_id: u32,
    pub host_addr: Option<String>,
    pub peer_addrs: Vec<String>,
    pub extra_broadcast_addrs: Vec<String>,
    pub porthole_game_endpoint: Option<String>,
    pub overlay_enabled: bool,
}

#[derive(Debug, Clone)]
pub struct PreparedEosBridge {
    pub eos_dll_path: PathBuf,
    #[cfg_attr(not(test), allow(dead_code))]
    pub runtime_dir: PathBuf,
    #[cfg_attr(not(test), allow(dead_code))]
    pub epic_id: String,
    pub broadcast_ipv4s: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EosBridgeInstallResult {
    pub variant: String,
    pub installed_files: Vec<String>,
    pub eos_bridge_dir: String,
}

/// Computes a deterministic 32-character lowercase hex Epic Account ID from player name and instance ID.
pub fn deterministic_epic_id(player_name: &str, instance_id: u32) -> String {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
    let prime: u64 = 0x0100_0000_01b3;
    for b in player_name.trim().as_bytes() {
        h1 ^= u64::from(*b);
        h1 = h1.wrapping_mul(prime);
        h2 = h2.wrapping_mul(prime) ^ u64::from(*b);
    }
    for b in instance_id.to_le_bytes() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(prime);
        h2 = h2.wrapping_mul(prime) ^ u64::from(b);
    }
    if let Ok(host) = std::env::var("COMPUTERNAME") {
        for b in host.trim().to_ascii_lowercase().as_bytes() {
            h1 ^= u64::from(*b);
            h1 = h1.wrapping_mul(prime);
            h2 = h2.wrapping_mul(prime) ^ u64::from(*b);
        }
    }
    format!("{h1:016x}{h2:016x}")
}

/// Prepares an isolated EOS LAN emulator directory and `nepice_settings/NemirtingasEpicEmu.json`
/// under `data_root` (never touching files inside the game's folder).
pub fn prepare_eos_bridge_runtime(
    data_root: &Path,
    eos_bridge_dir: &Path,
    params: &EosBridgeLaunchParams,
) -> Result<PreparedEosBridge, String> {
    let src_eos64 = eos_bridge_dir.join("EOSSDK-Win64-Shipping.dll");
    if !src_eos64.exists() {
        return Err(format!(
            "Внешний EOS-мост не найден: {}",
            src_eos64.display()
        ));
    }
    ensure_regular_file(&src_eos64)?;

    let safe_slug = sanitize_game_slug(&params.game_id);
    let runtime_dir = data_root.join("runtime").join(&safe_slug).join("eos");
    let settings_dir = runtime_dir.join("nepice_settings");
    let saves_dir = data_root.join("saves").join(format!("{safe_slug}_eos"));

    fs::create_dir_all(&settings_dir)
        .map_err(|e| format!("Не удалось создать папку nepice_settings: {e}"))?;
    fs::create_dir_all(&saves_dir)
        .map_err(|e| format!("Не удалось создать изолированную папку сохранений EOS: {e}"))?;

    let dst_eos64 = runtime_dir.join("EOSSDK-Win64-Shipping.dll");
    sync_dll_if_needed(&src_eos64, &dst_eos64)?;

    let src_eos32 = eos_bridge_dir.join("EOSSDK-Win32-Shipping.dll");
    if src_eos32.is_file() {
        let _ = sync_dll_if_needed(&src_eos32, &runtime_dir.join("EOSSDK-Win32-Shipping.dll"));
    }

    let (broadcast_targets, broadcast_ipv4s) = collect_broadcast_lists(
        params.host_addr.as_deref(),
        &params.peer_addrs,
        &params.extra_broadcast_addrs,
        params.porthole_game_endpoint.as_deref(),
    );
    let clean_broadcast_ips: Vec<String> = broadcast_targets
        .into_iter()
        .map(|s| s.split(':').next().unwrap_or(&s).to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let effective_name = if params.player_name.trim().is_empty() {
        "Player".to_string()
    } else if params.instance_id > 1 {
        format!("{}_{}", params.player_name.trim(), params.instance_id)
    } else {
        params.player_name.trim().to_string()
    };
    let epic_id = deterministic_epic_id(&effective_name, params.instance_id);

    let cfg = json!({
        "username": effective_name,
        "epicid": epic_id,
        "language": "ru",
        "savepath": saves_dir.to_string_lossy().to_string(),
        "enable_overlay": params.overlay_enabled,
        "broadcast_addresses": clean_broadcast_ips,
        "nepice_settings": {
            "username": effective_name,
            "epicid": epic_id,
            "language": "ru",
            "savepath": saves_dir.to_string_lossy().to_string(),
            "enable_overlay": params.overlay_enabled
        }
    });

    let cfg_body = serde_json::to_string_pretty(&cfg)
        .map_err(|e| format!("Ошибка сериализации NemirtingasEpicEmu.json: {e}"))?;
    fs::write(settings_dir.join("NemirtingasEpicEmu.json"), cfg_body)
        .map_err(|e| format!("Ошибка записи NemirtingasEpicEmu.json: {e}"))?;

    Ok(PreparedEosBridge {
        eos_dll_path: dst_eos64,
        runtime_dir,
        epic_id,
        broadcast_ipv4s,
    })
}

fn collect_eos_candidates(
    dir: &Path,
    depth: usize,
    out_64: &mut Vec<PathBuf>,
    out_32: &mut Vec<PathBuf>,
) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_eos_candidates(&path, depth + 1, out_64, out_32);
        } else if meta.is_file() {
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                if name.eq_ignore_ascii_case("eossdk-win64-shipping.dll") {
                    out_64.push(path);
                } else if name.eq_ignore_ascii_case("eossdk-win32-shipping.dll") {
                    out_32.push(path);
                }
            }
        }
    }
}

fn pe_exports_any_symbol(bytes: &[u8], expected: &[&str]) -> bool {
    let read_u16 = |off: usize| -> Option<u16> {
        let s = bytes.get(off..off.checked_add(2)?)?;
        Some(u16::from_le_bytes([s[0], s[1]]))
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let s = bytes.get(off..off.checked_add(4)?)?;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };

    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return false;
    }
    let e_lfanew = match read_u32(0x3C) {
        Some(v) => v as usize,
        None => return false,
    };
    if bytes.get(e_lfanew..e_lfanew.saturating_add(4)) != Some(b"PE\0\0") {
        return false;
    }
    let file_hdr = e_lfanew.checked_add(4);
    let (num_sections, size_of_opt) = match file_hdr.and_then(|fh| {
        Some((
            read_u16(fh.checked_add(2)?)? as usize,
            read_u16(fh.checked_add(16)?)? as usize,
        ))
    }) {
        Some(v) => v,
        None => return false,
    };
    let opt_off = match e_lfanew.checked_add(24) {
        Some(v) => v,
        None => return false,
    };
    let magic = match read_u16(opt_off) {
        Some(v) => v,
        None => return false,
    };
    let export_dir_off = match magic {
        0x020B => opt_off.checked_add(112), // PE32+
        0x010B => opt_off.checked_add(96),  // PE32
        _ => None,
    };
    let Some(exp_dir_off) = export_dir_off else {
        return false;
    };
    let (exp_rva, exp_sz) = (
        read_u32(exp_dir_off),
        read_u32(exp_dir_off.saturating_add(4)),
    );
    let (Some(exp_rva), Some(exp_sz)) = (exp_rva, exp_sz) else {
        return false;
    };
    if size_of_opt < if magic == 0x020B { 120 } else { 104 } || exp_rva == 0 || exp_sz < 40 {
        return false;
    }

    let sec_table_off = match opt_off.checked_add(size_of_opt) {
        Some(v) => v,
        None => return false,
    };
    let mut sections: Vec<(u32, u32, u32, u32)> = Vec::with_capacity(num_sections.min(128));
    for idx in 0..num_sections.min(128) {
        let Some(off) = sec_table_off.checked_add(idx * 40) else {
            break;
        };
        let (Some(vsz), Some(va), Some(rsz), Some(rptr)) = (
            read_u32(off + 8),
            read_u32(off + 12),
            read_u32(off + 16),
            read_u32(off + 20),
        ) else {
            break;
        };
        sections.push((va, vsz, rptr, rsz));
    }

    let rva_to_off = |rva: u32| -> Option<usize> {
        for &(va, vsz, rptr, rsz) in &sections {
            let span = vsz.max(rsz);
            if rva >= va && rva < va.saturating_add(span) {
                let delta = rva - va;
                if delta < rsz {
                    return rptr.checked_add(delta).map(|v| v as usize);
                }
            }
        }
        None
    };

    let Some(exp_off) = rva_to_off(exp_rva) else {
        return false;
    };
    let (Some(num_names), Some(names_rva)) = (
        read_u32(exp_off.saturating_add(24)),
        read_u32(exp_off.saturating_add(32)),
    ) else {
        return false;
    };
    let Some(names_off) = rva_to_off(names_rva) else {
        return false;
    };

    for idx in 0..num_names.min(65_536) as usize {
        let Some(entry_off) = names_off.checked_add(idx * 4) else {
            break;
        };
        let Some(name_rva) = read_u32(entry_off) else {
            break;
        };
        let Some(name_off) = rva_to_off(name_rva) else {
            continue;
        };
        let Some(slice) = bytes.get(name_off..) else {
            continue;
        };
        let limit = slice.len().min(256);
        let Some(nul) = slice[..limit].iter().position(|&b| b == 0) else {
            continue;
        };
        if let Ok(name) = std::str::from_utf8(&slice[..nul]) {
            if expected.contains(&name) {
                return true;
            }
        }
    }
    false
}

/// Verifies that `path` is a valid PE DLL and exports EOS SDK entry points
/// (`EOS_Initialize` or `EOS_Platform_Create`).
pub fn is_valid_eos_dll(path: &Path) -> Result<(), String> {
    validate_pe_dll_file(path)?;
    let bytes = fs::read(path).map_err(|e| {
        format!(
            "Не удалось прочитать библиотеку EOS {}: {e}",
            path.display()
        )
    })?;
    if !pe_exports_any_symbol(
        &bytes,
        &[
            "EOS_Initialize",
            "EOS_Platform_Create",
            "_EOS_Initialize@4",
            "_EOS_Platform_Create@4",
        ],
    ) {
        return Err(
            "Выбранная DLL не является библиотекой EOS SDK (отсутствует экспорт EOS_Initialize)"
                .to_string(),
        );
    }
    Ok(())
}

pub(crate) fn install_eos_from_extracted(
    extract_dir: &Path,
    eos_bridge_dir: &Path,
) -> Result<Vec<String>, String> {
    let mut cands_64 = Vec::new();
    let mut cands_32 = Vec::new();
    collect_eos_candidates(extract_dir, 0, &mut cands_64, &mut cands_32);

    let src64 = cands_64
        .into_iter()
        .next()
        .ok_or_else(|| "В архиве не найден EOSSDK-Win64-Shipping.dll".to_string())?;
    is_valid_eos_dll(&src64)?;

    fs::create_dir_all(eos_bridge_dir)
        .map_err(|e| format!("Не удалось создать папку EOS-моста: {e}"))?;
    let mut installed_files = Vec::new();
    fs::copy(&src64, eos_bridge_dir.join("EOSSDK-Win64-Shipping.dll"))
        .map_err(|e| format!("Не удалось скопировать EOSSDK-Win64-Shipping.dll: {e}"))?;
    installed_files.push("EOSSDK-Win64-Shipping.dll".to_string());

    if let Some(src32) = cands_32.into_iter().next() {
        if is_valid_eos_dll(&src32).is_ok() {
            fs::copy(&src32, eos_bridge_dir.join("EOSSDK-Win32-Shipping.dll"))
                .map_err(|e| format!("Не удалось скопировать EOSSDK-Win32-Shipping.dll: {e}"))?;
            installed_files.push("EOSSDK-Win32-Shipping.dll".to_string());
        }
    }
    Ok(installed_files)
}

/// Imports an external EOS LAN emulator (`EOSSDK-Win64-Shipping.dll`) from a local `.7z`/`.zip` archive or `.dll` file.
pub fn import_eos_bridge_from_path(
    data_root: &Path,
    eos_bridge_dir: &Path,
    source_path: &Path,
) -> Result<EosBridgeInstallResult, String> {
    ensure_regular_file(source_path)?;
    let file_name = source_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("eos_bridge");
    let lower = file_name.to_ascii_lowercase();

    if lower.ends_with(".dll") {
        is_valid_eos_dll(source_path)?;
        fs::create_dir_all(eos_bridge_dir)
            .map_err(|e| format!("Не удалось создать папку EOS-моста: {e}"))?;
        let target_name = if lower.contains("win32") {
            "EOSSDK-Win32-Shipping.dll"
        } else {
            "EOSSDK-Win64-Shipping.dll"
        };
        let dst = eos_bridge_dir.join(target_name);
        fs::copy(source_path, &dst)
            .map_err(|e| format!("Не удалось скопировать {target_name}: {e}"))?;
        return Ok(EosBridgeInstallResult {
            variant: "локальный DLL".to_string(),
            installed_files: vec![target_name.to_string()],
            eos_bridge_dir: eos_bridge_dir.to_string_lossy().to_string(),
        });
    }

    if lower.ends_with(".7z") || lower.ends_with(".zip") {
        let tmp_root = data_root
            .join("tmp")
            .join(format!("eos_import_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        fs::create_dir_all(&tmp_root)
            .map_err(|e| format!("Не удалось создать временную папку импорта EOS: {e}"))?;
        let _cleanup = TempDirGuard {
            path: tmp_root.clone(),
        };

        let extract_dir = tmp_root.join("extracted");
        extract_archive_to_dir(source_path, file_name, &extract_dir)?;
        let installed_files = install_eos_from_extracted(&extract_dir, eos_bridge_dir)?;

        return Ok(EosBridgeInstallResult {
            variant: "Nemirtingas / EOS архив".to_string(),
            installed_files,
            eos_bridge_dir: eos_bridge_dir.to_string_lossy().to_string(),
        });
    }

    Err("Поддерживаются только архивы .7z / .zip или файлы EOSSDK*.dll".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_epic_id_is_32_hex_and_distinct() {
        let a = deterministic_epic_id("PlayerOne", 1);
        let a2 = deterministic_epic_id("PlayerOne", 2);
        let b = deterministic_epic_id("FriendTwo", 1);
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(a, deterministic_epic_id("PlayerOne", 1));
        assert_ne!(a, a2);
        assert_ne!(a, b);
    }

    #[test]
    fn prepares_isolated_eos_runtime_and_json_config() {
        let temp_root =
            std::env::temp_dir().join(format!("localmulti_eos_rt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_root);
        let data_root = temp_root.join("data");
        let eos_src = temp_root.join("eos_src");
        fs::create_dir_all(&eos_src).unwrap();
        fs::write(
            eos_src.join("EOSSDK-Win64-Shipping.dll"),
            b"MZ_FAKE_EOS_DLL",
        )
        .unwrap();

        let params = EosBridgeLaunchParams {
            game_id: "steam_1805110".to_string(),
            player_name: "PlayerOne".to_string(),
            instance_id: 1,
            host_addr: Some("10.8.0.1:47821".to_string()),
            peer_addrs: vec!["10.8.0.2:47821".to_string()],
            extra_broadcast_addrs: Vec::new(),
            porthole_game_endpoint: Some("127.0.0.1:47584".to_string()),
            overlay_enabled: true,
        };

        let prep = prepare_eos_bridge_runtime(&data_root, &eos_src, &params).unwrap();
        assert!(prep.eos_dll_path.is_file());
        assert!(prep.broadcast_ipv4s.contains(&"10.8.0.1".to_string()));
        assert!(prep.broadcast_ipv4s.contains(&"127.0.0.1".to_string()));

        let cfg_text = fs::read_to_string(
            prep.runtime_dir
                .join("nepice_settings")
                .join("NemirtingasEpicEmu.json"),
        )
        .unwrap();
        assert!(cfg_text.contains("\"username\": \"PlayerOne\""));
        assert!(cfg_text.contains(&prep.epic_id));
        assert!(cfg_text.contains("\"127.0.0.1\""));
        assert!(!cfg_text.contains("127.0.0.1:47584"));

        let _ = fs::remove_dir_all(&temp_root);
    }

    fn make_minimal_pe64_with_exports(exports: &[&str]) -> Vec<u8> {
        let mut buf = vec![0u8; 40 * 1024];
        buf[0] = b'M';
        buf[1] = b'Z';
        let e_lfanew = 0x80usize;
        buf[0x3C..0x40].copy_from_slice(&(e_lfanew as u32).to_le_bytes());
        buf[e_lfanew..e_lfanew + 4].copy_from_slice(b"PE\0\0");
        // NumberOfSections = 1, SizeOfOptionalHeader = 0xF0 (PE32+)
        buf[e_lfanew + 6..e_lfanew + 8].copy_from_slice(&1u16.to_le_bytes());
        buf[e_lfanew + 20..e_lfanew + 22].copy_from_slice(&0xF0u16.to_le_bytes());
        let opt = e_lfanew + 24;
        buf[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+
        let sec_rva = 0x1000u32;
        let sec_raw = 0x400u32;
        let sec_size = 0x1000u32;
        buf[opt + 112..opt + 116].copy_from_slice(&sec_rva.to_le_bytes());
        buf[opt + 116..opt + 120].copy_from_slice(&0x200u32.to_le_bytes());
        let sec = opt + 0xF0;
        buf[sec..sec + 6].copy_from_slice(b".rdata");
        buf[sec + 8..sec + 12].copy_from_slice(&sec_size.to_le_bytes());
        buf[sec + 12..sec + 16].copy_from_slice(&sec_rva.to_le_bytes());
        buf[sec + 16..sec + 20].copy_from_slice(&sec_size.to_le_bytes());
        buf[sec + 20..sec + 24].copy_from_slice(&sec_raw.to_le_bytes());

        let exp = sec_raw as usize;
        let num = exports.len() as u32;
        let names_rva = sec_rva + 40;
        buf[exp + 24..exp + 28].copy_from_slice(&num.to_le_bytes());
        buf[exp + 32..exp + 36].copy_from_slice(&names_rva.to_le_bytes());
        let mut cursor = exp + 40 + exports.len() * 4;
        for (i, sym) in exports.iter().enumerate() {
            let sym_rva = sec_rva + (cursor - exp) as u32;
            buf[exp + 40 + i * 4..exp + 40 + (i + 1) * 4].copy_from_slice(&sym_rva.to_le_bytes());
            buf[cursor..cursor + sym.len()].copy_from_slice(sym.as_bytes());
            buf[cursor + sym.len()] = 0;
            cursor += sym.len() + 1;
        }
        buf
    }

    #[test]
    fn imports_eos_bridge_from_dll_file() {
        let temp_root =
            std::env::temp_dir().join(format!("localmulti_eos_imp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_root);
        let data_root = temp_root.join("data");
        let eos_dst = temp_root.join("eos_dst");
        fs::create_dir_all(&temp_root).unwrap();

        let src_dll = temp_root.join("EOSSDK-Win64-Shipping.dll");
        fs::write(
            &src_dll,
            make_minimal_pe64_with_exports(&["EOS_Initialize"]),
        )
        .unwrap();

        let res = import_eos_bridge_from_path(&data_root, &eos_dst, &src_dll).unwrap();
        assert_eq!(
            res.installed_files,
            vec!["EOSSDK-Win64-Shipping.dll".to_string()]
        );
        assert!(eos_dst.join("EOSSDK-Win64-Shipping.dll").is_file());

        // Reject unrelated PE64 DLLs (e.g. localmulti_bridge.dll accidentally renamed)
        let bad_dll = temp_root.join("wrong.dll");
        fs::write(
            &bad_dll,
            make_minimal_pe64_with_exports(&["DllMain", "localmulti_bridge_init"]),
        )
        .unwrap();
        assert!(is_valid_eos_dll(&bad_dll).is_err());

        let _ = fs::remove_dir_all(&temp_root);
    }
}
