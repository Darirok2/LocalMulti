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
        &[],
        params.porthole_game_endpoint.as_deref(),
    );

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
        "broadcast_addresses": broadcast_targets,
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
    validate_pe_dll_file(&src64)?;

    fs::create_dir_all(eos_bridge_dir)
        .map_err(|e| format!("Не удалось создать папку EOS-моста: {e}"))?;
    let mut installed_files = Vec::new();
    fs::copy(&src64, eos_bridge_dir.join("EOSSDK-Win64-Shipping.dll"))
        .map_err(|e| format!("Не удалось скопировать EOSSDK-Win64-Shipping.dll: {e}"))?;
    installed_files.push("EOSSDK-Win64-Shipping.dll".to_string());

    if let Some(src32) = cands_32.into_iter().next() {
        if validate_pe_dll_file(&src32).is_ok() {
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
        validate_pe_dll_file(source_path)?;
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
        assert!(cfg_text.contains("127.0.0.1:47584"));

        let _ = fs::remove_dir_all(&temp_root);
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
        let mut fake = vec![0u8; 40 * 1024];
        fake[0] = b'M';
        fake[1] = b'Z';
        fs::write(&src_dll, &fake).unwrap();

        let res = import_eos_bridge_from_path(&data_root, &eos_dst, &src_dll).unwrap();
        assert_eq!(
            res.installed_files,
            vec!["EOSSDK-Win64-Shipping.dll".to_string()]
        );
        assert!(eos_dst.join("EOSSDK-Win64-Shipping.dll").is_file());

        let _ = fs::remove_dir_all(&temp_root);
    }
}
