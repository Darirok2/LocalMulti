use crate::steam_bridge::{
    download_release_archive_with_mirrors_progress, ensure_regular_file, extract_archive_to_dir,
    fetch_github_release_via_web, validate_github_release_url, GitHubWebRelease,
};
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BepInExInstallResult {
    pub loader_dir: String,
    pub preloader_dll: String,
    pub variant: String,
}

#[derive(Debug, Clone, Default)]
pub struct PreparedModRuntime {
    pub file_redirects: Vec<(String, PathBuf)>,
    pub native_mods: Vec<PathBuf>,
    pub loader_dll: Option<PathBuf>,
    pub extra_env: Vec<(String, String)>,
    pub loaded_mod_count: usize,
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

fn read_u16(buf: &[u8], off: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(off..off.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// Checks whether a PE binary is a valid Windows PE file.
pub fn is_valid_pe_binary(bytes: &[u8]) -> bool {
    let Some(sig) = read_u16(bytes, 0) else {
        return false;
    };
    if sig != 0x5A4D {
        return false;
    }
    let Some(e_lfanew) = read_u32(bytes, 0x3C).map(|v| v as usize) else {
        return false;
    };
    read_u32(bytes, e_lfanew) == Some(0x0000_4550)
}

/// Distinguishes `.NET` managed CLI assemblies (BepInEx plugins) from native Win32/Win64 DLLs.
pub fn is_dotnet_cli_assembly(bytes: &[u8]) -> bool {
    if !is_valid_pe_binary(bytes) {
        return false;
    }
    let Some(e_lfanew) = read_u32(bytes, 0x3C).map(|v| v as usize) else {
        return false;
    };
    let Some(opt) = e_lfanew.checked_add(24) else {
        return false;
    };
    let Some(magic) = read_u16(bytes, opt) else {
        return false;
    };
    let dir_base = match magic {
        0x010B => opt + 96,
        0x020B => opt + 112,
        _ => return false,
    };
    let Some(num_dirs) = read_u32(bytes, dir_base.saturating_sub(4)).map(|v| v as usize) else {
        return false;
    };
    if num_dirs <= 14 {
        return false;
    }
    let cli_rva = read_u32(bytes, dir_base + 14 * 8).unwrap_or(0);
    let cli_size = read_u32(bytes, dir_base + 14 * 8 + 4).unwrap_or(0);
    cli_rva != 0 && cli_size >= 16
}

fn find_doorstop_and_core(root: &Path, depth: usize) -> Option<(PathBuf, PathBuf, String)> {
    let winhttp = root.join("winhttp.dll");
    let core_dir = root.join("BepInEx").join("core");
    if winhttp.is_file() && core_dir.is_dir() {
        for candidate in [
            "BepInEx.Preloader.dll",
            "BepInEx.Unity.Mono.Preloader.dll",
            "BepInEx.Unity.IL2CPP.dll",
        ] {
            if core_dir.join(candidate).is_file() {
                return Some((winhttp, core_dir, candidate.to_string()));
            }
        }
    }
    if depth == 0 {
        return None;
    }
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() && !ft.is_symlink() {
            if let Some(hit) = find_doorstop_and_core(&entry.path(), depth - 1) {
                return Some(hit);
            }
        }
    }
    None
}

fn copy_dir_tree_safe(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst)
        .map_err(|e| format!("Не удалось создать папку {}: {e}", dst.display()))?;
    let entries =
        fs::read_dir(src).map_err(|e| format!("Не удалось прочитать {}: {e}", src.display()))?;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_tree_safe(&sp, &dp)?;
        } else if ft.is_file() {
            fs::copy(&sp, &dp).map_err(|e| format!("Ошибка копирования {}: {e}", sp.display()))?;
        }
    }
    Ok(())
}

/// Checks if an isolated BepInEx loader (`winhttp.dll` + `BepInEx/core/*`) is installed.
pub fn is_bepinex_loader_present(data_root: &Path) -> bool {
    let loader_dir = data_root.join("loaders").join("bepinex");
    find_doorstop_and_core(&loader_dir, 0).is_some()
}

pub(crate) fn install_bepinex_from_extracted(
    data_root: &Path,
    extract_dir: &Path,
) -> Result<BepInExInstallResult, String> {
    let (winhttp, core_dir, preloader_name) =
        find_doorstop_and_core(extract_dir, 2).ok_or_else(|| {
            "В архиве не найдены winhttp.dll и BepInEx/core/*.Preloader.dll".to_string()
        })?;

    let loader_dir = data_root.join("loaders").join("bepinex");
    let _ = fs::remove_dir_all(&loader_dir);
    fs::create_dir_all(loader_dir.join("BepInEx"))
        .map_err(|e| format!("Не удалось создать папку лоадера: {e}"))?;

    fs::copy(&winhttp, loader_dir.join("winhttp.dll"))
        .map_err(|e| format!("Не удалось скопировать winhttp.dll: {e}"))?;
    copy_dir_tree_safe(&core_dir, &loader_dir.join("BepInEx").join("core"))?;
    if let Some(root_dir) = winhttp.parent() {
        let dotnet_src = root_dir.join("dotnet");
        if dotnet_src.is_dir() {
            copy_dir_tree_safe(&dotnet_src, &loader_dir.join("dotnet"))?;
        }
    }

    let variant = if preloader_name.contains("IL2CPP") {
        "Unity IL2CPP".to_string()
    } else if preloader_name.contains("Mono") {
        "BepInEx 6 Mono".to_string()
    } else {
        "BepInEx 5 Mono".to_string()
    };

    Ok(BepInExInstallResult {
        loader_dir: loader_dir.to_string_lossy().to_string(),
        preloader_dll: preloader_name,
        variant,
    })
}

pub(crate) fn select_bepinex_web_asset(
    release: &GitHubWebRelease,
) -> Option<(String, String, String)> {
    let mut best: Option<(i32, String, String)> = None;
    for asset in &release.assets {
        let lower = asset.name.to_ascii_lowercase();
        if (!lower.ends_with(".zip") && !lower.ends_with(".7z")) || !lower.contains("bepinex") {
            continue;
        }
        if lower.contains("linux") || lower.contains("macos") || lower.contains("unix") {
            continue;
        }
        if validate_github_release_url(&asset.download_url).is_err() {
            continue;
        }
        let mut score = 1;
        if lower.contains("win_x64") {
            score += 20;
        } else if lower.contains("x64") {
            score += 10;
        }
        if lower.ends_with(".zip") {
            score += 5;
        }
        if best.as_ref().is_none_or(|(b, _, _)| score > *b) {
            best = Some((score, asset.name.clone(), asset.download_url.clone()));
        }
    }
    best.map(|(_, name, url)| (release.tag_name.clone(), name, url))
}

/// Downloads the latest official `BepInEx/BepInEx` x64 Windows release via GitHub web releases
/// (with `gh-proxy.com` fallback), extracts in pure Rust, installs into `<data_root>/loaders/bepinex/`,
/// and reports human-readable progress messages.
pub fn install_latest_bepinex_loader_with_progress<F: FnMut(&str)>(
    data_root: &Path,
    mut on_status: F,
) -> Result<BepInExInstallResult, String> {
    on_status("Поиск последнего релиза BepInEx на GitHub…");
    let release = fetch_github_release_via_web("BepInEx/BepInEx")?;
    let (tag_name, asset_name, download_url) = select_bepinex_web_asset(&release)
        .ok_or_else(|| "В релизе BepInEx не найден Windows x64 архив".to_string())?;

    let tmp_root = data_root
        .join("tmp")
        .join(format!("bepinex_dl_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    fs::create_dir_all(&tmp_root)
        .map_err(|e| format!("Не удалось создать временную папку BepInEx: {e}"))?;

    let safe_asset_name = crate::steam_bridge::sanitize_archive_name(&asset_name);
    let archive_path = tmp_root.join(&safe_asset_name);
    let extract_dir = tmp_root.join("extracted");

    let res = (|| {
        download_release_archive_with_mirrors_progress(
            &download_url,
            &safe_asset_name,
            &archive_path,
            &mut on_status,
        )?;
        on_status(&format!("Распаковка {safe_asset_name} (BepInEx)…"));
        extract_archive_to_dir(&archive_path, &safe_asset_name, &extract_dir)?;
        let mut installed = install_bepinex_from_extracted(data_root, &extract_dir)?;
        installed.variant = format!("{} ({})", installed.variant, tag_name);
        Ok(installed)
    })();

    let _ = fs::remove_dir_all(&tmp_root);
    res
}

/// Imports a `BepInEx` ZIP/7z archive into `%LOCALAPPDATA%\LocalMulti\loaders\bepinex\`.
pub fn import_bepinex_loader_from_path(
    data_root: &Path,
    source_path: &Path,
) -> Result<BepInExInstallResult, String> {
    ensure_regular_file(source_path)?;
    let file_name = source_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Некорректное имя файла архива BepInEx".to_string())?;
    let lower = file_name.to_ascii_lowercase();
    if !lower.ends_with(".zip") && !lower.ends_with(".7z") {
        return Err(
            "Укажите архив BepInEx (.zip или .7z), например BepInEx_win_x64_*.zip".to_string(),
        );
    }

    let tmp_root = data_root
        .join("tmp")
        .join(format!("bepinex_imp_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    let extract_dir = tmp_root.join("extracted");
    extract_archive_to_dir(source_path, file_name, &extract_dir)?;

    let res = install_bepinex_from_extracted(data_root, &extract_dir);
    let _ = fs::remove_dir_all(&tmp_root);
    res
}

fn collect_game_filenames_read_only(dir: &Path, depth: usize, out: &mut HashSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if depth > 0 {
                collect_game_filenames_read_only(&entry.path(), depth - 1, out);
            }
        } else if ft.is_file() {
            if let Some(name) = entry.file_name().to_str() {
                out.insert(name.to_ascii_lowercase());
            }
        }
    }
}

/// Stages mods from `%LOCALAPPDATA%\LocalMulti\mods\<game_id>\` inside an isolated runtime
/// directory and builds virtual `CreateFile`/`LoadLibrary` redirects, Doorstop env vars,
/// and native mod DLL lists (Zero-Overwrite: game directory is never written).
pub fn prepare_zero_overwrite_mods(
    data_root: &Path,
    game_id: &str,
    game_dir: &Path,
    mod_lib_dir: &Path,
    mod_profile: &str,
) -> Result<PreparedModRuntime, String> {
    let mut runtime = PreparedModRuntime::default();
    if mod_profile == "vanilla" || !mod_lib_dir.is_dir() {
        return Ok(runtime);
    }

    let mut existing_game_files = HashSet::new();
    collect_game_filenames_read_only(game_dir, 4, &mut existing_game_files);

    let safe_slug = sanitize_slug(game_id);
    let rt_root = data_root.join("runtime").join(&safe_slug);
    let overrides_dir = rt_root.join("mods").join("overrides");
    let native_dir = rt_root.join("mods").join("native");
    let bepinex_root = rt_root.join("bepinex");
    let bepinex_plugins = bepinex_root.join("BepInEx").join("plugins");
    let bepinex_config = bepinex_root.join("BepInEx").join("config");

    // Clear staged mod directories so plugins/configs removed from the library
    // never linger inside runtime/<slug>/.
    for stale_dir in [
        &overrides_dir,
        &native_dir,
        &bepinex_plugins,
        &bepinex_config,
    ] {
        if stale_dir.exists() {
            let _ = fs::remove_dir_all(stale_dir);
        }
    }

    let mut config_files: Vec<(PathBuf, String)> = Vec::new();
    for cfg_sub in [
        mod_lib_dir.join("config"),
        mod_lib_dir.join("BepInEx").join("config"),
    ] {
        if let Ok(sub_entries) = fs::read_dir(&cfg_sub) {
            for e in sub_entries.flatten() {
                let Ok(ft) = e.file_type() else {
                    continue;
                };
                if ft.is_symlink() || !ft.is_file() {
                    continue;
                }
                if let Some(fname) = e.file_name().to_str().map(|s| s.to_string()) {
                    let lower = fname.to_ascii_lowercase();
                    if lower.ends_with(".cfg") || lower.ends_with(".json") {
                        config_files.push((e.path(), fname));
                    }
                }
            }
        }
    }

    let entries = fs::read_dir(mod_lib_dir)
        .map_err(|e| format!("Не удалось открыть библиотеку модов: {e}"))?;

    let mut has_managed_plugins = false;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let src_path = entry.path();
        let Some(fname) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        let lower = fname.to_ascii_lowercase();

        if existing_game_files.contains(&lower) {
            fs::create_dir_all(&overrides_dir)
                .map_err(|e| format!("Ошибка подготовки папки overrides: {e}"))?;
            let dst = overrides_dir.join(&fname);
            fs::copy(&src_path, &dst)
                .map_err(|e| format!("Ошибка копирования override-мода {fname}: {e}"))?;
            runtime.file_redirects.push((fname, dst));
            runtime.loaded_mod_count += 1;
            continue;
        }

        if lower.ends_with(".dll") {
            let bytes =
                fs::read(&src_path).map_err(|e| format!("Ошибка чтения мода {fname}: {e}"))?;
            if is_dotnet_cli_assembly(&bytes) {
                fs::create_dir_all(&bepinex_plugins)
                    .map_err(|e| format!("Ошибка подготовки BepInEx plugins: {e}"))?;
                let dst = bepinex_plugins.join(&fname);
                fs::write(&dst, &bytes)
                    .map_err(|e| format!("Ошибка копирования плагина {fname}: {e}"))?;
                has_managed_plugins = true;
                runtime.loaded_mod_count += 1;
            } else if is_valid_pe_binary(&bytes) {
                fs::create_dir_all(&native_dir)
                    .map_err(|e| format!("Ошибка подготовки native-модов: {e}"))?;
                let dst = native_dir.join(&fname);
                fs::write(&dst, &bytes)
                    .map_err(|e| format!("Ошибка копирования native-мода {fname}: {e}"))?;
                runtime.native_mods.push(dst);
                runtime.loaded_mod_count += 1;
            }
        } else if lower.ends_with(".asi") {
            let bytes =
                fs::read(&src_path).map_err(|e| format!("Ошибка чтения ASI-мода {fname}: {e}"))?;
            if is_valid_pe_binary(&bytes) {
                fs::create_dir_all(&native_dir)
                    .map_err(|e| format!("Ошибка подготовки ASI-модов: {e}"))?;
                let dst = native_dir.join(&fname);
                fs::write(&dst, &bytes)
                    .map_err(|e| format!("Ошибка копирования ASI-мода {fname}: {e}"))?;
                runtime.native_mods.push(dst);
                runtime.loaded_mod_count += 1;
            }
        } else if lower.ends_with(".cfg") || lower.ends_with(".json") {
            config_files.push((src_path, fname));
        }
    }

    for (src_cfg, fname) in config_files {
        fs::create_dir_all(&bepinex_config)
            .map_err(|e| format!("Ошибка подготовки BepInEx config: {e}"))?;
        let dst = bepinex_config.join(&fname);
        fs::copy(&src_cfg, &dst).map_err(|e| format!("Ошибка копирования конфига {fname}: {e}"))?;
        runtime.loaded_mod_count += 1;
    }

    if has_managed_plugins {
        let loader_src = data_root.join("loaders").join("bepinex");
        if let Some((winhttp, core_dir, preloader_name)) = find_doorstop_and_core(&loader_src, 0) {
            let dst_core = bepinex_root.join("BepInEx").join("core");
            if !dst_core.join(&preloader_name).is_file() {
                copy_dir_tree_safe(&core_dir, &dst_core)?;
            }
            let target_asm = dst_core.join(&preloader_name);
            runtime.loader_dll = Some(winhttp);
            runtime
                .extra_env
                .push(("DOORSTOP_ENABLED".to_string(), "1".to_string()));
            runtime
                .extra_env
                .push(("DOORSTOP_ENABLE".to_string(), "TRUE".to_string()));
            runtime
                .extra_env
                .push(("DOORSTOP_IGNORE_DISABLED_ENV".to_string(), "0".to_string()));
            runtime.extra_env.push((
                "DOORSTOP_TARGET_ASSEMBLY".to_string(),
                target_asm.to_string_lossy().to_string(),
            ));
            let dotnet_src = loader_src.join("dotnet");
            if preloader_name.contains("IL2CPP") && dotnet_src.join("coreclr.dll").is_file() {
                let dst_dotnet = bepinex_root.join("dotnet");
                if !dst_dotnet.join("coreclr.dll").is_file() {
                    copy_dir_tree_safe(&dotnet_src, &dst_dotnet)?;
                }
                runtime.extra_env.push((
                    "DOORSTOP_CLR_RUNTIME_CORECLR_PATH".to_string(),
                    dst_dotnet.join("coreclr.dll").to_string_lossy().to_string(),
                ));
                runtime.extra_env.push((
                    "DOORSTOP_CLR_CORLIB_DIR".to_string(),
                    dst_dotnet.to_string_lossy().to_string(),
                ));
            }
        }
    }

    Ok(runtime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_synthetic_pe(is_dotnet: bool) -> Vec<u8> {
        let mut pe = vec![0u8; 512];
        pe[0] = b'M';
        pe[1] = b'Z';
        pe[0x3C] = 0x80; // e_lfanew = 0x80
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        let opt = 0x80 + 24;
        pe[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+
        pe[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes
        if is_dotnet {
            let dir14 = opt + 112 + 14 * 8;
            pe[dir14..dir14 + 4].copy_from_slice(&0x2000u32.to_le_bytes());
            pe[dir14 + 4..dir14 + 8].copy_from_slice(&72u32.to_le_bytes());
        }
        pe
    }

    #[test]
    fn stages_vanilla_override_managed_and_native_mods_zero_overwrite() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("localmulti_modloader_{nanos}"));
        let data_root = root.join("data");
        let game_dir = root.join("Game");
        let mod_lib = data_root.join("mods").join("g1");
        let loader_core = data_root
            .join("loaders")
            .join("bepinex")
            .join("BepInEx")
            .join("core");
        fs::create_dir_all(game_dir.join("Game_Data")).unwrap();
        fs::create_dir_all(&mod_lib).unwrap();
        fs::create_dir_all(&loader_core).unwrap();

        fs::write(game_dir.join("Game_Data").join("shared.assets"), b"orig").unwrap();
        fs::write(
            data_root
                .join("loaders")
                .join("bepinex")
                .join("winhttp.dll"),
            make_synthetic_pe(false),
        )
        .unwrap();
        fs::write(
            loader_core.join("BepInEx.Preloader.dll"),
            make_synthetic_pe(true),
        )
        .unwrap();

        // Populate isolated library with 1 override, 1 managed plugin, 1 native mod, 1 config
        fs::write(mod_lib.join("shared.assets"), b"modded").unwrap();
        fs::write(mod_lib.join("MorePlayers.dll"), make_synthetic_pe(true)).unwrap();
        fs::write(mod_lib.join("NativeFix.dll"), make_synthetic_pe(false)).unwrap();
        fs::write(mod_lib.join("MorePlayers.cfg"), b"[General]\nMax=8\n").unwrap();

        // 1. Vanilla profile loads nothing
        let vanilla =
            prepare_zero_overwrite_mods(&data_root, "g1", &game_dir, &mod_lib, "vanilla").unwrap();
        assert_eq!(vanilla.loaded_mod_count, 0);
        assert!(vanilla.file_redirects.is_empty());
        assert!(vanilla.loader_dll.is_none());

        // 2. Coop profile routes each mod to its Zero-Overwrite layer
        let coop =
            prepare_zero_overwrite_mods(&data_root, "g1", &game_dir, &mod_lib, "coop").unwrap();
        assert_eq!(coop.loaded_mod_count, 4);
        assert_eq!(coop.file_redirects.len(), 1);
        assert_eq!(coop.file_redirects[0].0, "shared.assets");
        assert_eq!(coop.native_mods.len(), 1);
        assert!(coop.loader_dll.is_some());
        assert!(data_root
            .join("runtime")
            .join("g1")
            .join("bepinex")
            .join("BepInEx")
            .join("config")
            .join("MorePlayers.cfg")
            .is_file());
        assert!(coop
            .extra_env
            .iter()
            .any(|(k, v)| k == "DOORSTOP_TARGET_ASSEMBLY" && v.contains("BepInEx.Preloader.dll")));

        // Verify game directory untouched
        assert_eq!(
            fs::read(game_dir.join("Game_Data").join("shared.assets")).unwrap(),
            b"orig"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn selects_bepinex_win_x64_release_asset() {
        let rel = GitHubWebRelease {
            tag_name: "v5.4.23.2".to_string(),
            html_url: "https://github.com/BepInEx/BepInEx/releases/tag/v5.4.23.2".to_string(),
            assets: vec![
                crate::steam_bridge::GitHubWebAsset {
                    name: "BepInEx_linux_x64_5.4.23.2.zip".to_string(),
                    download_url: "https://github.com/BepInEx/BepInEx/releases/download/v5.4.23.2/BepInEx_linux_x64_5.4.23.2.zip".to_string(),
                },
                crate::steam_bridge::GitHubWebAsset {
                    name: "BepInEx_win_x86_5.4.23.2.zip".to_string(),
                    download_url: "https://github.com/BepInEx/BepInEx/releases/download/v5.4.23.2/BepInEx_win_x86_5.4.23.2.zip".to_string(),
                },
                crate::steam_bridge::GitHubWebAsset {
                    name: "BepInEx_win_x64_5.4.23.2.zip".to_string(),
                    download_url: "https://github.com/BepInEx/BepInEx/releases/download/v5.4.23.2/BepInEx_win_x64_5.4.23.2.zip".to_string(),
                },
            ],
        };
        let picked = select_bepinex_web_asset(&rel).unwrap();
        assert_eq!(picked.0, "v5.4.23.2");
        assert_eq!(picked.1, "BepInEx_win_x64_5.4.23.2.zip");
    }
}
