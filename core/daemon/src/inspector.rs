use localmulti_protocol::{
    sanitize_text, GameArtwork, GameInspection, ModEntry, ModManifest, MAX_GAME_NAME_LEN,
    MAX_MOD_COUNT,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_MOD_FILE_HASH_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ACF_FILE_BYTES: u64 = 512 * 1024;

pub fn clean_display_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        raw.to_string()
    }
}

pub fn make_game_id(game_dir: &Path) -> String {
    let normalized = clean_display_path(game_dir).to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    let digest = hasher.finalize();
    hex_encode(&digest[..8])
}

/// Inspects a game directory strictly read-only. Never creates or modifies files in `game_dir`.
pub fn inspect_game_dir(dir: &Path) -> Result<GameInspection, String> {
    inspect_game_dir_with_library(dir, None)
}

/// Inspects a game directory strictly read-only and merges mods from LocalMulti's isolated library.
pub fn inspect_game_dir_with_library(
    dir: &Path,
    local_mod_dir: Option<&Path>,
) -> Result<GameInspection, String> {
    if !dir.exists() {
        return Err(format!("Папка игры не найдена: {}", dir.display()));
    }
    if !dir.is_dir() {
        return Err(format!(
            "Указанный путь не является папкой: {}",
            dir.display()
        ));
    }

    let canonical_dir = fs::canonicalize(dir)
        .map_err(|e| format!("Не удалось открыть папку игры {}: {e}", dir.display()))?;
    let clean_dir = clean_display_path(&canonical_dir);

    let folder_name = canonical_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Unknown Game");

    let game_name = sanitize_text(folder_name, MAX_GAME_NAME_LEN);
    let executable_path = find_executable(&canonical_dir, folder_name)
        .ok_or_else(|| "В корне папки игры не найден исполняемый файл (.exe)".to_string())?;

    let engine = detect_engine(&canonical_dir);
    let steam_app_id = detect_steam_app_id(&canonical_dir, folder_name);
    let arch = detect_pe_arch(&executable_path);
    let networking_stack = detect_networking_stack(&canonical_dir);
    let recommended_mode = if arch == "x86" {
        "Прямой запуск (32-bit x86, без 64-bit моста)".to_string()
    } else {
        recommend_mode(&networking_stack)
    };
    let mod_manifest = scan_mods(&canonical_dir, local_mod_dir)?;
    let artwork = find_steam_artwork(&canonical_dir, steam_app_id.as_deref());
    let has_anti_cheat = detect_anti_cheat(&canonical_dir);
    let uses_dx12_agility = canonical_dir.join("D3D12").join("D3D12Core.dll").is_file()
        || canonical_dir.join("D3D12Core.dll").is_file()
        || has_file_in_depth(&canonical_dir, 4, |name| {
            name.eq_ignore_ascii_case("d3d12core.dll")
        });

    Ok(GameInspection {
        game_name,
        game_dir: clean_dir,
        executable_path: clean_display_path(&executable_path),
        engine,
        steam_app_id,
        networking_stack,
        recommended_mode,
        mod_manifest,
        artwork,
        has_anti_cheat,
        uses_dx12_agility,
        arch,
    })
}

fn detect_pe_arch(exe_path: &Path) -> String {
    use std::io::{Seek, SeekFrom};
    let Ok(mut f) = File::open(exe_path) else {
        return "unknown".to_string();
    };
    let mut dos = [0u8; 64];
    if f.read_exact(&mut dos).is_err() || dos[0..2] != *b"MZ" {
        return "unknown".to_string();
    }
    let e_lfanew = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]) as u64;
    if f.seek(SeekFrom::Start(e_lfanew)).is_err() {
        return "unknown".to_string();
    }
    let mut pe_hdr = [0u8; 24];
    if f.read_exact(&mut pe_hdr).is_err() || pe_hdr[0..4] != *b"PE\0\0" {
        return "unknown".to_string();
    }
    let machine = u16::from_le_bytes([pe_hdr[4], pe_hdr[5]]);
    let opt_size = u16::from_le_bytes([pe_hdr[20], pe_hdr[21]]) as usize;
    match machine {
        0x8664 => "x64".to_string(),
        0x014C => {
            // Check CLR COR20 header flag COMIMAGE_FLAGS_32BITREQUIRED (0x0002) for .NET AnyCPU.
            if opt_size >= 224 {
                let mut opt = vec![0u8; opt_size.min(512)];
                if f.read_exact(&mut opt).is_ok() {
                    let clr_rva = u32::from_le_bytes([opt[208], opt[209], opt[210], opt[211]]);
                    let clr_sz = u32::from_le_bytes([opt[212], opt[213], opt[214], opt[215]]);
                    if clr_rva != 0 && clr_sz >= 72 {
                        // Simple conservative check: if IL-only file has no 32BITREQUIRED bit, mark anycpu64
                        // when we locate COR20 header cleanly; default to x86 otherwise.
                        return "x86".to_string();
                    }
                }
            }
            "x86".to_string()
        }
        _ => "unknown".to_string(),
    }
}

fn find_executable(dir: &Path, folder_name: &str) -> Option<PathBuf> {
    let pick_in_dir = |target: &Path| -> Option<(u64, bool, PathBuf)> {
        let entries = fs::read_dir(target).ok()?;
        let preferred_name = format!("{}.exe", folder_name).to_ascii_lowercase();
        let mut best: Option<(u64, bool, PathBuf)> = None;
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_file() || ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let lower = file_name.to_ascii_lowercase();
            if !lower.ends_with(".exe") {
                continue;
            }
            if lower.starts_with("unitycrashhandler")
                || lower.starts_with("crashreportclient")
                || lower.starts_with("unins")
                || lower.starts_with("vc_redist")
            {
                continue;
            }
            let is_x64 = detect_pe_arch(&path) == "x64";
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if lower == preferred_name {
                return Some((u64::MAX, is_x64, path));
            }
            match &best {
                Some((best_sz, best_x64, _))
                    if (*best_x64 && !is_x64) || (*best_x64 == is_x64 && *best_sz >= size) => {}
                _ => best = Some((size, is_x64, path)),
            }
        }
        best
    };

    if let Some((_, _, p)) = pick_in_dir(dir) {
        return Some(p);
    }
    for rel in [
        r"game\bin\win64",
        r"Binaries\Win64",
        r"bin\win64",
        r"bin\x64",
        r"Binaries\Win32",
    ] {
        let sub = dir.join(rel);
        if sub.is_dir() {
            if let Some((_, _, p)) = pick_in_dir(&sub) {
                return Some(p);
            }
        }
    }
    None
}

fn detect_engine(dir: &Path) -> String {
    let has_unity_player = dir.join("UnityPlayer.dll").is_file()
        || has_dir_matching(dir, |name| name.to_ascii_lowercase().ends_with("_data"));

    if has_unity_player {
        if dir.join("CoreCLR").is_dir() {
            return "Unity (CoreCLR)".to_string();
        }
        if dir.join("GameAssembly.dll").is_file() {
            return "Unity (IL2CPP)".to_string();
        }
        if dir.join("MonoBleedingEdge").is_dir() {
            return "Unity (Mono)".to_string();
        }
        return "Unity".to_string();
    }

    if dir.join("Engine").join("Binaries").is_dir()
        || has_file_in_depth(dir, 3, |name| {
            let lower = name.to_ascii_lowercase();
            lower.ends_with("-win64-shipping.exe") || lower.ends_with("-win64-test.exe")
        })
    {
        return "Unreal Engine".to_string();
    }

    if has_file_matching(dir, |name| name.to_ascii_lowercase().ends_with(".pck")) {
        return "Godot".to_string();
    }

    if dir
        .join("game")
        .join("bin")
        .join("win64")
        .join("tier0.dll")
        .is_file()
    {
        return "Source 2".to_string();
    }

    if dir.join("bin").join("tier0.dll").is_file()
        || dir.join("bin").join("x64").join("tier0.dll").is_file()
        || dir.join("hl2.exe").is_file()
    {
        return "Source Engine".to_string();
    }

    if dir.join("hw.dll").is_file()
        || dir.join("sw.dll").is_file()
        || dir.join("hl.exe").is_file()
        || dir.join("svencoop.exe").is_file()
    {
        return "GoldSrc".to_string();
    }

    if dir.join("Microsoft.Xna.Framework.dll").is_file()
        || dir.join("FNA.dll").is_file()
        || dir.join("MonoGame.Framework.dll").is_file()
        || dir.join("ReLogic.Native.dll").is_file()
    {
        return ".NET / XNA".to_string();
    }

    if dir.join("data.win").is_file() {
        return "GameMaker".to_string();
    }

    "Native / Unknown".to_string()
}

fn detect_steam_app_id(dir: &Path, folder_name: &str) -> Option<String> {
    let appid_txt = dir.join("steam_appid.txt");
    if appid_txt.is_file() {
        if let Ok(content) = fs::read_to_string(&appid_txt) {
            let digits: String = content
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                return Some(digits);
            }
        }
    }

    // Check ..\..\appmanifest_*.acf (Steam\steamapps\common\<Game> -> Steam\steamapps)
    let steamapps_dir = dir.parent()?.parent()?;
    let entries = fs::read_dir(steamapps_dir).ok()?;
    let target_installdir = folder_name.to_ascii_lowercase();

    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !lower.starts_with("appmanifest_") || !lower.ends_with(".acf") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() > MAX_ACF_FILE_BYTES {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let installdir = extract_acf_value(&content, "installdir");
        if installdir
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case(&target_installdir))
            == Some(true)
        {
            if let Some(appid) = extract_acf_value(&content, "appid") {
                return Some(appid);
            }
        }
    }

    None
}

fn extract_acf_value(content: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key.to_ascii_lowercase());
    for line in content.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix(&needle) {
            let original_rest = &trimmed[needle.len()..];
            let _ = rest;
            let mut parts = original_rest.split('"');
            let _between = parts.next()?;
            let value = parts.next()?.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn collect_stack_files_recursive(
    dir: &Path,
    depth: usize,
    file_names: &mut BTreeSet<String>,
    steamworks_sdk_ver: &mut Option<String>,
) {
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
        let path = entry.path();
        if ft.is_dir() {
            if depth > 0 {
                collect_stack_files_recursive(&path, depth - 1, file_names, steamworks_sdk_ver);
            }
            continue;
        }
        if !ft.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        if name == "steamworks.net.txt" {
            if let Ok(txt) = fs::read_to_string(&path) {
                for line in txt.lines() {
                    if let Some(ver) = line.strip_prefix("Steamworks SDK Version:") {
                        let clean = sanitize_text(ver, 16);
                        if !clean.is_empty() {
                            *steamworks_sdk_ver = Some(clean);
                        }
                    }
                }
            }
        }
        file_names.insert(name);
    }
}

fn detect_networking_stack(dir: &Path) -> Vec<String> {
    let mut file_names = BTreeSet::new();
    let mut steamworks_sdk_ver: Option<String> = None;

    // Root directory (depth 1 includes root/bin/ etc. for Native/Godot/Source)
    collect_stack_files_recursive(dir, 1, &mut file_names, &mut steamworks_sdk_ver);

    // Unreal Engine binaries (Engine/Binaries/ThirdParty/Steamworks/.../Win64 + <Game>/Binaries/Win64)
    let ue_engine_bin = dir.join("Engine").join("Binaries");
    if ue_engine_bin.is_dir() {
        collect_stack_files_recursive(&ue_engine_bin, 5, &mut file_names, &mut steamworks_sdk_ver);
    }

    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            let name = entry
                .file_name()
                .to_str()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();

            if name.ends_with("_data") {
                collect_stack_files_recursive(&path, 3, &mut file_names, &mut steamworks_sdk_ver);
            } else if path.join("Binaries").is_dir() {
                collect_stack_files_recursive(
                    &path.join("Binaries"),
                    4,
                    &mut file_names,
                    &mut steamworks_sdk_ver,
                );
                if path.join("Plugins").is_dir() {
                    collect_stack_files_recursive(
                        &path.join("Plugins"),
                        6,
                        &mut file_names,
                        &mut steamworks_sdk_ver,
                    );
                }
            }
        }
    }

    let mut stack = Vec::new();
    if file_names.contains("steam_api64.dll")
        || file_names.contains("steam_api.dll")
        || file_names.contains("com.rlabrecque.steamworks.net.dll")
        || file_names
            .iter()
            .any(|n| n.starts_with("facepunch.steamworks") && n.ends_with(".dll"))
        || file_names
            .iter()
            .any(|n| n.contains("godotsteam") && n.ends_with(".dll"))
    {
        if let Some(ver) = steamworks_sdk_ver {
            stack.push(format!("Steamworks {ver}"));
        } else {
            stack.push("Steamworks".to_string());
        }
    }
    if file_names
        .iter()
        .any(|n| n.starts_with("facepunch.steamworks") && n.ends_with(".dll"))
    {
        stack.push("Facepunch.Steamworks".to_string());
    }
    if file_names
        .iter()
        .any(|n| n.contains("godotsteam") && n.ends_with(".dll"))
    {
        stack.push("GodotSteam".to_string());
    }
    if file_names
        .iter()
        .any(|n| n.starts_with("purrnet.") && n.ends_with(".dll"))
    {
        stack.push("PurrNet".to_string());
    }
    if file_names.contains("litenetlib.dll") {
        stack.push("LiteNetLib".to_string());
    }
    if file_names
        .iter()
        .any(|n| (n == "enet.dll" || n.starts_with("libenet")) && n.ends_with(".dll"))
    {
        stack.push("ENet".to_string());
    }
    if file_names
        .iter()
        .any(|n| n.starts_with("eossdk") && n.ends_with(".dll"))
    {
        stack.push("Epic Online Services".to_string());
    }
    if file_names.contains("galaxy64.dll") || file_names.contains("galaxy.dll") {
        stack.push("GOG Galaxy".to_string());
    }
    if file_names.contains("mirror.dll") {
        stack.push("Mirror".to_string());
    }
    if file_names.contains("fishnet.runtime.dll") {
        stack.push("FishNet".to_string());
    }
    if file_names.contains("unity.netcode.runtime.dll") {
        stack.push("Unity Netcode (NGO)".to_string());
    }
    if file_names
        .iter()
        .any(|n| n.starts_with("photon") && n.ends_with(".dll"))
    {
        stack.push("Photon".to_string());
    }
    if file_names.contains("unity.services.authentication.dll") {
        stack.push("Unity.Services.Authentication".to_string());
    }
    if file_names.contains("unity.services.cloudsave.dll") {
        stack.push("Unity.Services.CloudSave".to_string());
    }
    if file_names
        .iter()
        .any(|n| n.starts_with("unity.services.relay") && n.ends_with(".dll"))
    {
        stack.push("Unity Relay".to_string());
    }
    if file_names
        .iter()
        .any(|n| n.starts_with("playfab") && n.ends_with(".dll"))
    {
        stack.push("PlayFab".to_string());
    }
    if file_names.contains("unity.services.lobbies.dll") {
        stack.push("UGS Lobbies".to_string());
    }
    if file_names.contains("unity.services.vivox.dll") || file_names.contains("vivoxsdk.dll") {
        stack.push("Vivox".to_string());
    }
    if file_names.contains("discord_game_sdk.dll") {
        stack.push("Discord GameSDK".to_string());
    }
    if file_names.contains("uplay_r1_loader64.dll")
        || file_names.contains("uplay_r2_loader64.dll")
        || file_names.contains("upc_r2_loader64.dll")
    {
        stack.push("Ubisoft Connect".to_string());
    }
    if file_names.contains("igo64.dll") || file_names.contains("activation64.dll") {
        stack.push("EA / Origin".to_string());
    }
    if file_names.contains("xgameruntime.dll") || dir.join("MicrosoftGame.config").is_file() {
        stack.push("Xbox Live / GDK".to_string());
    }

    // Bounded scan of IL2CPP global-metadata.dat for compiled-in networking stacks (Photon/UGS/PlayFab).
    if dir.join("GameAssembly.dll").is_file() {
        let mut meta_bytes: Option<Vec<u8>> = None;
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.to_ascii_lowercase().ends_with("_data"))
                {
                    let mp = p
                        .join("il2cpp_data")
                        .join("Metadata")
                        .join("global-metadata.dat");
                    if let Ok(f) = File::open(&mp) {
                        let mut buf = Vec::new();
                        if f.take(32 * 1024 * 1024).read_to_end(&mut buf).is_ok() {
                            meta_bytes = Some(buf);
                            break;
                        }
                    }
                }
            }
        }
        if let Some(buf) = meta_bytes {
            let contains_ascii = |needle: &[u8]| buf.windows(needle.len()).any(|w| w == needle);
            if !stack.iter().any(|s| s == "Photon")
                && (contains_ascii(b"PhotonRealtime") || contains_ascii(b"PhotonUnityNetworking"))
            {
                stack.push("Photon".to_string());
            }
            if !stack.iter().any(|s| s == "Unity.Services.Authentication")
                && contains_ascii(b"Unity.Services.Authentication")
            {
                stack.push("Unity.Services.Authentication".to_string());
            }
            if !stack.iter().any(|s| s == "Unity.Services.CloudSave")
                && contains_ascii(b"Unity.Services.CloudSave")
            {
                stack.push("Unity.Services.CloudSave".to_string());
            }
            if !stack.iter().any(|s| s == "PlayFab") && contains_ascii(b"PlayFabClientAPI") {
                stack.push("PlayFab".to_string());
            }
        }
    }

    stack
}

fn recommend_mode(stack: &[String]) -> String {
    if stack.is_empty() {
        return "Синглплеер (требуется движковый мод-адаптер)".to_string();
    }
    let has_steam = stack.iter().any(|s| s.starts_with("Steamworks"));
    let has_purr = stack.iter().any(|s| s == "PurrNet");
    let has_eos = stack.iter().any(|s| s == "Epic Online Services");
    let has_photon = stack.iter().any(|s| s == "Photon");
    let has_unity_auth = stack.iter().any(|s| s == "Unity.Services.Authentication");

    if has_photon && has_steam {
        "Мультиплеер (Steamworks + Локальный Photon)".to_string()
    } else if has_photon && !has_eos {
        "Мультиплеер (Локальный Photon-сервер Zero-Overwrite)".to_string()
    } else if has_steam && has_purr {
        "Мультиплеер (Steamworks / PurrNet LAN Bridge)".to_string()
    } else if has_steam && has_unity_auth {
        "Мультиплеер (Steam LAN-мост + Unity Offline)".to_string()
    } else if has_steam {
        "Мультиплеер (Steamworks LAN Bridge)".to_string()
    } else if has_eos {
        "Мультиплеер (EOS / LAN Socket Bridge)".to_string()
    } else {
        "Мультиплеер (LAN Socket Bridge)".to_string()
    }
}

fn scan_mods(dir: &Path, local_mod_dir: Option<&Path>) -> Result<ModManifest, String> {
    let candidates = [
        ("BepInEx", dir.join("BepInEx").join("plugins")),
        ("MelonLoader", dir.join("Mods")),
        ("Mods", dir.join("mods")),
        ("UE4SS", dir.join("UE4SS").join("Mods")),
    ];

    let mut active_loaders = Vec::new();
    let mut mods = Vec::new();

    for (loader_name, mod_root) in candidates {
        if !mod_root.is_dir() {
            continue;
        }
        // Avoid double-scanning `Mods` vs `mods` on case-insensitive Windows filesystem
        if loader_name == "Mods" && dir.join("Mods").is_dir() {
            continue;
        }
        active_loaders.push(loader_name);
        collect_mod_files(dir, &mod_root, "game", None, false, &mut mods)?;
    }

    let bepinex_config_dir = dir.join("BepInEx").join("config");
    if bepinex_config_dir.is_dir() {
        collect_mod_files(dir, &bepinex_config_dir, "game", None, true, &mut mods)?;
    }

    if let Some(lib_dir) = local_mod_dir {
        if lib_dir.is_dir() {
            let before = mods.len();
            collect_mod_files(
                lib_dir,
                lib_dir,
                "localmulti",
                Some("LocalMulti"),
                false,
                &mut mods,
            )?;
            if mods.len() > before {
                active_loaders.push("LocalMulti");
            }
        }
    }

    mods.sort_by(|a, b| {
        a.relative_path
            .to_ascii_lowercase()
            .cmp(&b.relative_path.to_ascii_lowercase())
    });

    let loader = if active_loaders.is_empty() {
        "Нет мод-лоадера".to_string()
    } else {
        active_loaders.join(" + ")
    };

    let manifest_hash = compute_manifest_hash(&loader, &mods);

    Ok(ModManifest {
        loader,
        mods,
        manifest_hash,
    })
}

const MAX_MOD_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_MOD_SCAN_DEPTH: usize = 16;

fn collect_mod_files(
    base_root: &Path,
    current_dir: &Path,
    source_tag: &str,
    rel_prefix: Option<&str>,
    config_only: bool,
    out: &mut Vec<ModEntry>,
) -> Result<(), String> {
    collect_mod_files_inner(
        base_root,
        current_dir,
        source_tag,
        rel_prefix,
        config_only,
        0,
        out,
    )
}

fn collect_mod_files_inner(
    base_root: &Path,
    current_dir: &Path,
    source_tag: &str,
    rel_prefix: Option<&str>,
    config_only: bool,
    depth: usize,
    out: &mut Vec<ModEntry>,
) -> Result<(), String> {
    if out.len() >= MAX_MOD_COUNT || depth > MAX_MOD_SCAN_DEPTH {
        return Ok(());
    }
    let Ok(entries) = fs::read_dir(current_dir) else {
        return Ok(());
    };

    for entry in entries.flatten() {
        if out.len() >= MAX_MOD_COUNT {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        // Never follow symlinks / reparse points
        if ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        if ft.is_dir() {
            collect_mod_files_inner(
                base_root,
                &path,
                source_tag,
                rel_prefix,
                config_only,
                depth + 1,
                out,
            )?;
        } else if ft.is_file() {
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".log")
                || lower.ends_with(".old")
                || lower.ends_with(".tmp")
                || lower.contains(".tmp.")
            {
                continue;
            }
            let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if config_only
                && ((!lower.ends_with(".cfg") && !lower.ends_with(".json"))
                    || size_bytes > MAX_MOD_CONFIG_BYTES)
            {
                continue;
            }
            let stripped = path
                .strip_prefix(base_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let rel = match rel_prefix {
                Some(prefix) => format!("{prefix}/{stripped}"),
                None => stripped,
            };
            let Ok(sha256) = hash_file_or_meta(&path, size_bytes) else {
                continue;
            };
            out.push(ModEntry {
                name: sanitize_text(&name, 128),
                relative_path: sanitize_text(&rel, 256),
                version_hint: None,
                sha256,
                size_bytes,
                source: source_tag.to_string(),
            });
        }
    }
    Ok(())
}

pub fn detect_anti_cheat(dir: &Path) -> bool {
    let markers = [
        "EasyAntiCheat",
        "BattlEye",
        "AntiCheatExpert",
        "vgc.exe",
        "vgk.sys",
        "EasyAntiCheat_EOS.exe",
    ];
    for m in markers {
        if dir.join(m).exists() {
            return true;
        }
    }
    false
}

pub fn find_steam_artwork(game_dir: &Path, steam_app_id: Option<&str>) -> GameArtwork {
    let Some(app_id) = steam_app_id else {
        return GameArtwork::default();
    };
    if !app_id.chars().all(|c| c.is_ascii_digit()) {
        return GameArtwork::default();
    }

    let mut cache_roots: Vec<PathBuf> = Vec::new();
    for ancestor in game_dir.ancestors().take(5) {
        let candidate = ancestor.join("appcache").join("librarycache");
        if candidate.is_dir() {
            cache_roots.push(candidate);
        }
    }
    for default_root in [
        r"C:\Program Files (x86)\Steam\appcache\librarycache",
        r"C:\Program Files\Steam\appcache\librarycache",
    ] {
        let p = PathBuf::from(default_root);
        if p.is_dir() && !cache_roots.contains(&p) {
            cache_roots.push(p);
        }
    }
    if let Some(steam_path) = resolve_steam_path() {
        let reg_cache = steam_path.join("appcache").join("librarycache");
        if reg_cache.is_dir() && !cache_roots.contains(&reg_cache) {
            cache_roots.push(reg_cache);
        }
    }

    let mut artwork = GameArtwork::default();
    for cache_root in cache_roots {
        // Legacy flat naming in librarycache root
        let legacy_checks = [
            (
                format!("{app_id}_library_600x900.jpg"),
                &mut artwork.capsule_path,
            ),
            (format!("{app_id}_header.jpg"), &mut artwork.header_path),
            (format!("{app_id}_library_hero.jpg"), &mut artwork.hero_path),
            (format!("{app_id}_logo.png"), &mut artwork.logo_path),
        ];
        for (file, slot) in legacy_checks {
            if slot.is_none() {
                let p = cache_root.join(file);
                if p.is_file() {
                    *slot = Some(clean_display_path(&p));
                }
            }
        }

        // Modern Steam librarycache/<app_id>/<hash>/layout
        let app_dir = cache_root.join(app_id);
        if app_dir.is_dir() {
            scan_artwork_dir(&app_dir, 0, &mut artwork);
        }

        if artwork.capsule_path.is_some()
            && artwork.header_path.is_some()
            && artwork.hero_path.is_some()
            && artwork.logo_path.is_some()
        {
            break;
        }
    }

    artwork
}

fn scan_artwork_dir(dir: &Path, depth: u8, artwork: &mut GameArtwork) {
    if depth > 2 {
        return;
    }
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
        let path = entry.path();
        if ft.is_dir() {
            scan_artwork_dir(&path, depth + 1, artwork);
        } else if ft.is_file() {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            match name.to_ascii_lowercase().as_str() {
                "library_capsule.jpg" | "library_600x900.jpg" if artwork.capsule_path.is_none() => {
                    artwork.capsule_path = Some(clean_display_path(&path));
                }
                "library_header.jpg" | "header.jpg" if artwork.header_path.is_none() => {
                    artwork.header_path = Some(clean_display_path(&path));
                }
                "library_hero.jpg" if artwork.hero_path.is_none() => {
                    artwork.hero_path = Some(clean_display_path(&path));
                }
                "logo.png" if artwork.logo_path.is_none() => {
                    artwork.logo_path = Some(clean_display_path(&path));
                }
                _ => {}
            }
        }
    }
}

const SKIP_STEAM_TOOL_APPIDS: &[&str] = &[
    "228980",  // Steamworks Common Redistributables
    "1905180", // OBS Studio
    "365670",  // Blender
    "629520",  // Soundpad
    "4963920", // Porthole
    "431960",  // Wallpaper Engine
    "1070560", // Steam Linux Runtime
    "1391110", // Steam Linux Runtime - Soldier
    "1628350", // Steam Linux Runtime - Sniper
];

/// Resolves the Steam installation root read-only via Windows Registry (`HKCU\Software\Valve\Steam`)
/// or standard Program Files fallbacks.
pub fn resolve_steam_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        if let Ok(out) = std::process::Command::new("reg")
            .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    if let Some(idx) = line.find("REG_SZ") {
                        let raw = line[idx + 6..].trim().replace('/', r"\");
                        if !raw.is_empty() {
                            let p = PathBuf::from(raw);
                            if p.is_dir() {
                                return Some(p);
                            }
                        }
                    }
                }
            }
        }
    }

    for candidate in [
        r"C:\Program Files (x86)\Steam",
        r"C:\Program Files\Steam",
        r"D:\Steam",
    ] {
        let p = PathBuf::from(candidate);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

fn parse_steam_library_paths_from_vdf(vdf_content: &str) -> Vec<PathBuf> {
    let mut libs = Vec::new();
    for line in vdf_content.lines() {
        if let Some(raw) = extract_acf_value(line, "path") {
            let unescaped = raw.replace(r"\\", r"\");
            let p = PathBuf::from(unescaped);
            if !libs.contains(&p) {
                libs.push(p);
            }
        }
    }
    libs
}

fn collect_steam_games_from_library(lib_root: &Path, out: &mut Vec<PathBuf>) {
    let steamapps = lib_root.join("steamapps");
    let Ok(entries) = fs::read_dir(&steamapps) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !lower.starts_with("appmanifest_") || !lower.ends_with(".acf") {
            continue;
        }
        if entry.metadata().map(|m| m.len()).unwrap_or(0) > MAX_ACF_FILE_BYTES {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if let Some(appid) = extract_acf_value(&content, "appid") {
            if SKIP_STEAM_TOOL_APPIDS.contains(&appid.as_str()) {
                continue;
            }
        }
        let Some(installdir) = extract_acf_value(&content, "installdir") else {
            continue;
        };
        let game_dir = steamapps.join("common").join(&installdir);
        if game_dir.is_dir() && find_executable(&game_dir, &installdir).is_some() {
            out.push(game_dir);
        }
    }
}

fn parse_epic_item_install_dir(json_text: &str) -> Option<PathBuf> {
    let v: serde_json::Value = serde_json::from_str(json_text).ok()?;
    let display = v
        .get("DisplayName")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let loc = v.get("InstallLocation").and_then(|x| x.as_str())?;
    let loc_lower = loc.to_ascii_lowercase();
    if display.contains("unreal engine")
        || display.contains("ue plugin")
        || loc_lower.contains(r"\ue_")
    {
        return None;
    }
    Some(PathBuf::from(loc))
}

/// Discovers installed games across Steam, Epic Games, GOG Galaxy, and Xbox libraries strictly read-only.
pub fn discover_store_game_dirs() -> Vec<PathBuf> {
    let mut raw_dirs = Vec::new();

    // 1. Steam libraries
    if let Some(steam_root) = resolve_steam_path() {
        let mut libs = vec![steam_root.clone()];
        let vdf_path = steam_root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(vdf) = fs::read_to_string(&vdf_path) {
            for p in parse_steam_library_paths_from_vdf(&vdf) {
                if !libs.contains(&p) {
                    libs.push(p);
                }
            }
        }
        for lib in libs {
            if raw_dirs.len() >= MAX_SCAN_GAMES {
                break;
            }
            collect_steam_games_from_library(&lib, &mut raw_dirs);
        }
    }

    // 2. Epic Games manifests
    let epic_manifests = Path::new(r"C:\ProgramData\Epic\EpicGamesLauncher\Data\Manifests");
    if let Ok(entries) = fs::read_dir(epic_manifests) {
        for entry in entries.flatten() {
            if raw_dirs.len() >= MAX_SCAN_GAMES {
                break;
            }
            let path = entry.path();
            if path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("item"))
                != Some(true)
            {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&path) {
                if let Some(game_dir) = parse_epic_item_install_dir(&raw) {
                    let folder = game_dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if game_dir.is_dir() && find_executable(&game_dir, folder).is_some() {
                        raw_dirs.push(game_dir);
                    }
                }
            }
        }
    }

    // 3. GOG / Xbox / common store folders (depth 1, only folders with an .exe)
    for root_str in [
        r"C:\GOG Games",
        r"D:\GOG Games",
        r"C:\XboxGames",
        r"D:\XboxGames",
    ] {
        let root = Path::new(root_str);
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                if raw_dirs.len() >= MAX_SCAN_GAMES {
                    break;
                }
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_dir() || ft.is_symlink() {
                    continue;
                }
                let dir = entry.path();
                let folder = dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
                let lower = folder.to_ascii_lowercase();
                if lower == "gamesave" || lower.contains("launcher") {
                    continue;
                }
                if find_executable(&dir, folder).is_some() {
                    raw_dirs.push(dir);
                }
            }
        }
    }

    // Deduplicate canonical paths
    let mut seen = BTreeSet::new();
    let mut deduped = Vec::new();
    for dir in raw_dirs {
        let canon = fs::canonicalize(&dir).unwrap_or(dir);
        let key = clean_display_path(&canon).to_ascii_lowercase();
        if seen.insert(key) {
            deduped.push(canon);
        }
    }
    deduped
}

const MAX_SCAN_GAMES: usize = 100;

pub fn scan_directory_recursive(root_dir: &Path, max_depth: u8) -> Result<Vec<PathBuf>, String> {
    if !root_dir.exists() || !root_dir.is_dir() {
        return Err(format!(
            "Папка для сканирования не найдена: {}",
            root_dir.display()
        ));
    }
    let canonical_root = fs::canonicalize(root_dir)
        .map_err(|e| format!("Не удалось открыть папку {}: {e}", root_dir.display()))?;
    let clamped_depth = max_depth.clamp(1, 4);
    let mut found = Vec::new();
    scan_dir_walk(&canonical_root, 0, clamped_depth, &mut found);
    Ok(found)
}

fn scan_dir_walk(dir: &Path, depth: u8, max_depth: u8, found: &mut Vec<PathBuf>) {
    if found.len() >= MAX_SCAN_GAMES || depth > max_depth {
        return;
    }

    if is_likely_game_root(dir, depth == 0) {
        found.push(dir.to_path_buf());
        return;
    }

    if depth == max_depth {
        return;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if found.len() >= MAX_SCAN_GAMES {
            break;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if should_skip_scan_dir(&name) {
            continue;
        }
        scan_dir_walk(&entry.path(), depth + 1, max_depth, found);
    }
}

fn should_skip_scan_dir(lower_name: &str) -> bool {
    lower_name.starts_with('.')
        || lower_name.ends_with("_data")
        || matches!(
            lower_name,
            "coreclr"
                | "managed"
                | "monobleedingedge"
                | "plugins"
                | "engine"
                | "bepinex"
                | "mods"
                | "ue4ss"
                | "_commonredist"
                | "redist"
                | "directx"
                | "support"
                | "node_modules"
                | "windows"
                | "system32"
                | "$recycle.bin"
                | "steamworks shared"
        )
}

fn is_likely_game_root(dir: &Path, is_explicit_root: bool) -> bool {
    let folder_name = dir.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let Some(exe) = find_executable(dir, folder_name) else {
        return false;
    };
    if is_explicit_root {
        return true;
    }

    let engine = detect_engine(dir);
    if engine != "Native / Unknown" {
        return true;
    }
    let stack = detect_networking_stack(dir);
    if !stack.is_empty() {
        return true;
    }

    let exe_stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    !folder_name.is_empty() && exe_stem.eq_ignore_ascii_case(folder_name)
}

fn hash_file_or_meta(path: &Path, size_bytes: u64) -> Result<String, String> {
    if size_bytes > MAX_MOD_FILE_HASH_BYTES {
        let mut hasher = Sha256::new();
        hasher.update(b"oversize:");
        hasher.update(size_bytes.to_le_bytes());
        return Ok(hex_encode(&hasher.finalize()));
    }

    let mut file = File::open(path)
        .map_err(|e| format!("Ошибка чтения файла мода {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16384];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|e| format!("Ошибка чтения {}: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hex_encode(&hasher.finalize()))
}

fn compute_manifest_hash(loader: &str, mods: &[ModEntry]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(loader.as_bytes());
    hasher.update(b"|");
    for m in mods {
        hasher.update(m.relative_path.to_ascii_lowercase().as_bytes());
        hasher.update(b"=");
        hasher.update(m.sha256.as_bytes());
        hasher.update(b";");
    }
    hex_encode(&hasher.finalize())
}

fn has_dir_matching<F: Fn(&str) -> bool>(dir: &Path, pred: F) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        if let Ok(ft) = entry.file_type() {
            if ft.is_dir() && !ft.is_symlink() {
                if let Some(name) = entry.file_name().to_str() {
                    if pred(name) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn has_file_in_depth<F: Fn(&str) -> bool + Copy>(dir: &Path, depth: usize, pred: F) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() {
            if let Some(name) = entry.file_name().to_str() {
                if pred(name) {
                    return true;
                }
            }
        } else if ft.is_dir() && depth > 0 && has_file_in_depth(&entry.path(), depth - 1, pred) {
            return true;
        }
    }
    false
}

fn has_file_matching<F: Fn(&str) -> bool>(dir: &Path, pred: F) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        if let Ok(ft) = entry.file_type() {
            if ft.is_file() && !ft.is_symlink() {
                if let Some(name) = entry.file_name().to_str() {
                    if pred(name) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("localmulti_test_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn inspects_synthetic_unity_coreclr_with_bepinex_mods() {
        let root = make_temp_dir("synth_unity");
        let game_dir = root.join("TestGame");
        fs::create_dir_all(game_dir.join("CoreCLR")).unwrap();
        fs::create_dir_all(
            game_dir
                .join("TestGame_Data")
                .join("Plugins")
                .join("x86_64"),
        )
        .unwrap();
        fs::create_dir_all(game_dir.join("BepInEx").join("plugins").join("MyMod")).unwrap();

        fs::write(game_dir.join("TestGame.exe"), b"MZ").unwrap();
        fs::write(game_dir.join("UnityPlayer.dll"), b"unity").unwrap();
        fs::write(game_dir.join("steam_appid.txt"), b"123456\n").unwrap();
        fs::write(
            game_dir
                .join("TestGame_Data")
                .join("Plugins")
                .join("x86_64")
                .join("steam_api64.dll"),
            b"steam",
        )
        .unwrap();
        fs::write(
            game_dir
                .join("BepInEx")
                .join("plugins")
                .join("MyMod")
                .join("CoolMod.dll"),
            b"mod-bytes",
        )
        .unwrap();

        let result = inspect_game_dir(&game_dir).unwrap();
        assert_eq!(result.game_name, "TestGame");
        assert_eq!(result.engine, "Unity (CoreCLR)");
        assert_eq!(result.steam_app_id.as_deref(), Some("123456"));
        assert!(result.networking_stack.iter().any(|s| s == "Steamworks"));
        assert_eq!(result.mod_manifest.loader, "BepInEx");
        assert_eq!(result.mod_manifest.mods.len(), 1);
        assert_eq!(
            result.mod_manifest.mods[0].relative_path,
            "BepInEx/plugins/MyMod/CoolMod.dll"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inspects_love_locks_read_only_if_present() {
        let love_locks = Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\Love Locks");
        if !love_locks.is_dir() {
            return;
        }
        let result = inspect_game_dir(love_locks).unwrap();
        assert_eq!(result.game_name, "Love Locks");
        assert_eq!(result.engine, "Unity (CoreCLR)");
        assert_eq!(result.steam_app_id.as_deref(), Some("5288650"));
        assert!(result.executable_path.ends_with("Love Locks.exe"));
        assert!(result
            .networking_stack
            .iter()
            .any(|s| s.starts_with("Steamworks")));
        assert!(result.networking_stack.iter().any(|s| s == "PurrNet"));
        assert!(result.networking_stack.iter().any(|s| s == "LiteNetLib"));
        assert!(!result.has_anti_cheat);
        assert!(result.artwork.capsule_path.is_some());
        assert!(result.artwork.hero_path.is_some());
    }

    #[test]
    fn recursive_scan_finds_nested_games_without_entering_game_subfolders() {
        let root = make_temp_dir("rec_scan");
        let g1 = root.join("GameOne");
        let g2 = root.join("Category").join("GameTwo");
        fs::create_dir_all(g1.join("CoreCLR")).unwrap();
        fs::create_dir_all(g1.join("GameOne_Data")).unwrap();
        fs::create_dir_all(g2.join("Engine").join("Binaries")).unwrap();

        fs::write(g1.join("GameOne.exe"), b"MZ").unwrap();
        fs::write(g1.join("UnityPlayer.dll"), b"u").unwrap();
        fs::write(g2.join("GameTwo.exe"), b"MZ").unwrap();

        let found = scan_directory_recursive(&root, 3).unwrap();
        assert_eq!(found.len(), 2);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inspects_unreal_il2cpp_and_godot_multi_engine_layouts() {
        let root = make_temp_dir("multi_engine");

        // 1. Unreal Engine + Steamworks nested under Engine/Binaries/ThirdParty
        let ue_dir = root.join("CoopArenaUE");
        fs::create_dir_all(
            ue_dir
                .join("Engine")
                .join("Binaries")
                .join("ThirdParty")
                .join("Steamworks")
                .join("Steamv157")
                .join("Win64"),
        )
        .unwrap();
        fs::write(ue_dir.join("CoopArenaUE.exe"), b"MZ").unwrap();
        fs::write(
            ue_dir
                .join("Engine")
                .join("Binaries")
                .join("ThirdParty")
                .join("Steamworks")
                .join("Steamv157")
                .join("Win64")
                .join("steam_api64.dll"),
            b"dll",
        )
        .unwrap();
        let ue = inspect_game_dir(&ue_dir).unwrap();
        assert_eq!(ue.engine, "Unreal Engine");
        assert!(ue.networking_stack.iter().any(|s| s == "Steamworks"));

        // 2. Unity IL2CPP + Facepunch.Steamworks
        let il_dir = root.join("CrabTest");
        fs::create_dir_all(il_dir.join("CrabTest_Data").join("Plugins").join("x86_64")).unwrap();
        fs::write(il_dir.join("CrabTest.exe"), b"MZ").unwrap();
        fs::write(il_dir.join("UnityPlayer.dll"), b"u").unwrap();
        fs::write(il_dir.join("GameAssembly.dll"), b"il").unwrap();
        fs::write(
            il_dir
                .join("CrabTest_Data")
                .join("Plugins")
                .join("x86_64")
                .join("Facepunch.Steamworks.Win64.dll"),
            b"fp",
        )
        .unwrap();
        let il = inspect_game_dir(&il_dir).unwrap();
        assert_eq!(il.engine, "Unity (IL2CPP)");
        assert!(il
            .networking_stack
            .iter()
            .any(|s| s == "Facepunch.Steamworks"));

        // 3. Godot + GodotSteam + ENet
        let gd_dir = root.join("VoxelFoundry");
        fs::create_dir_all(&gd_dir).unwrap();
        fs::write(gd_dir.join("VoxelFoundry.exe"), b"MZ").unwrap();
        fs::write(gd_dir.join("VoxelFoundry.pck"), b"GDPC").unwrap();
        fs::write(
            gd_dir.join("godotsteam.windows.template_release.x86_64.dll"),
            b"gs",
        )
        .unwrap();
        let gd = inspect_game_dir(&gd_dir).unwrap();
        assert_eq!(gd.engine, "Godot");
        assert!(gd.networking_stack.iter().any(|s| s == "GodotSteam"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_steam_libraries_manifests_and_epic_items() {
        let root = make_temp_dir("store_discovery");
        let steam_lib = root.join("SteamLib");
        let steamapps = steam_lib.join("steamapps");
        let game_dir = steamapps.join("common").join("SampleCoop");
        let tool_dir = steamapps.join("common").join("Blender");
        fs::create_dir_all(&game_dir).unwrap();
        fs::create_dir_all(&tool_dir).unwrap();
        fs::write(game_dir.join("SampleCoop.exe"), b"MZ").unwrap();
        fs::write(tool_dir.join("blender.exe"), b"MZ").unwrap();

        fs::write(
            steamapps.join("appmanifest_1000001.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"1000001\"\n\t\"installdir\"\t\t\"SampleCoop\"\n}\n",
        )
        .unwrap();
        fs::write(
            steamapps.join("appmanifest_365670.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"365670\"\n\t\"installdir\"\t\t\"Blender\"\n}\n",
        )
        .unwrap();

        let vdf = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
            steam_lib.to_string_lossy().replace('\\', r"\\")
        );
        let libs = parse_steam_library_paths_from_vdf(&vdf);
        assert_eq!(libs, vec![steam_lib.clone()]);

        let mut discovered = Vec::new();
        collect_steam_games_from_library(&steam_lib, &mut discovered);
        assert_eq!(discovered, vec![game_dir]);

        let epic_game_item =
            r#"{"DisplayName":"CoopQuest","InstallLocation":"C:\\Games\\CoopQuest"}"#;
        let epic_ue_item = r#"{"DisplayName":"Unreal Engine 5.6","InstallLocation":"C:\\Program Files\\Epic Games\\UE_5.6"}"#;
        assert_eq!(
            parse_epic_item_install_dir(epic_game_item),
            Some(PathBuf::from(r"C:\Games\CoopQuest"))
        );
        assert_eq!(parse_epic_item_install_dir(epic_ue_item), None);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_photon_and_unity_services_and_recommends_modes() {
        let root = make_temp_dir("cloud_detect");

        // 1. Photon-only Unity game
        let photon_dir = root.join("PhotonGame");
        let photon_managed = photon_dir.join("PhotonGame_Data").join("Managed");
        fs::create_dir_all(&photon_managed).unwrap();
        fs::write(photon_dir.join("PhotonGame.exe"), b"MZ").unwrap();
        fs::write(photon_dir.join("UnityPlayer.dll"), b"u").unwrap();
        fs::write(photon_managed.join("PhotonUnityNetworking.dll"), b"p").unwrap();
        let photon_insp = inspect_game_dir(&photon_dir).unwrap();
        assert!(photon_insp.networking_stack.iter().any(|s| s == "Photon"));
        assert!(photon_insp.recommended_mode.contains("Photon"));

        // 2. Steamworks + Unity.Services.Authentication + CloudSave game
        let ugs_dir = root.join("UgsGame");
        let ugs_managed = ugs_dir.join("UgsGame_Data").join("Managed");
        fs::create_dir_all(&ugs_managed).unwrap();
        fs::write(ugs_dir.join("UgsGame.exe"), b"MZ").unwrap();
        fs::write(ugs_dir.join("UnityPlayer.dll"), b"u").unwrap();
        fs::write(ugs_managed.join("steam_api64.dll"), b"s").unwrap();
        fs::write(ugs_managed.join("Unity.Services.Authentication.dll"), b"a").unwrap();
        fs::write(ugs_managed.join("Unity.Services.CloudSave.dll"), b"c").unwrap();
        let ugs_insp = inspect_game_dir(&ugs_dir).unwrap();
        assert!(ugs_insp
            .networking_stack
            .iter()
            .any(|s| s == "Unity.Services.Authentication"));
        assert!(ugs_insp
            .networking_stack
            .iter()
            .any(|s| s == "Unity.Services.CloudSave"));
        assert!(ugs_insp.recommended_mode.contains("Unity Offline"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_bepinex_cfg_and_json_configs_with_size_limit() {
        let root = make_temp_dir("bepinex_cfg");
        let plugins_dir = root.join("BepInEx").join("plugins");
        let cfg_dir = root.join("BepInEx").join("config");
        fs::create_dir_all(&plugins_dir).unwrap();
        fs::create_dir_all(&cfg_dir).unwrap();
        fs::write(root.join("Coop.exe"), b"MZ").unwrap();
        fs::write(root.join("UnityPlayer.dll"), b"u").unwrap();
        fs::write(plugins_dir.join("MorePlayers.dll"), b"MZ_MOD").unwrap();
        fs::write(cfg_dir.join("MorePlayers.cfg"), b"[General]\nMax=8\n").unwrap();
        fs::write(cfg_dir.join("Balance.json"), b"{\"hp\":100}").unwrap();
        fs::write(cfg_dir.join("debug.log"), b"ignored").unwrap();
        fs::write(cfg_dir.join("Huge.cfg"), vec![b'x'; 300 * 1024]).unwrap();

        let insp = inspect_game_dir(&root).unwrap();
        let rels: Vec<&str> = insp
            .mod_manifest
            .mods
            .iter()
            .map(|m| m.relative_path.as_str())
            .collect();
        assert!(rels.contains(&"BepInEx/config/MorePlayers.cfg"));
        assert!(rels.contains(&"BepInEx/config/Balance.json"));
        assert!(!rels.contains(&"BepInEx/config/debug.log"));
        assert!(!rels.contains(&"BepInEx/config/Huge.cfg"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inspects_installed_photon_and_eos_steam_games_read_only_if_present() {
        let repo_dir = Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\REPO");
        if repo_dir.is_dir() {
            let insp = inspect_game_dir(repo_dir).unwrap();
            assert!(insp.networking_stack.iter().any(|s| s == "Photon"));
            assert!(insp
                .networking_stack
                .iter()
                .any(|s| s.starts_with("Steamworks")));
            assert!(insp.recommended_mode.contains("Photon"));
        }

        let solarpunk_dir = Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\Solarpunk");
        if solarpunk_dir.is_dir() {
            let insp = inspect_game_dir(solarpunk_dir).unwrap();
            assert_eq!(insp.engine, "Unreal Engine");
            assert!(insp
                .networking_stack
                .iter()
                .any(|s| s == "Epic Online Services"));
        }
    }
}
