use crate::console_text::{decode_console_bytes, display_safe_path, scrub_tool_output};
use flate2::read::DeflateDecoder;
use serde::Serialize;
use serde_json::Value;
use sevenz_rust::{Password, SevenZReader};
use std::fs;
use std::io::{Cursor, Read};
use std::net::Ipv4Addr;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const GBE_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/Detanup01/gbe_fork/releases/latest";
const GBE_MIRROR_RELEASE_APIS: &[&str] =
    &["https://gh-proxy.com/https://api.github.com/repos/Detanup01/gbe_fork/releases/latest"];
pub(crate) const GITHUB_MIRROR_PREFIXES: &[&str] = &["https://gh-proxy.com/"];
const MIN_VALID_DLL_BYTES: u64 = 32 * 1024;
const MAX_VALID_DLL_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 4096;
const MAX_ZIP_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

pub const STEAM_LAN_DEFAULT_PORT: u16 = 47584;
pub const STEAM_LAN_PORTHOLE_CLIENT_PORT: u16 = 47586;

#[derive(Debug, Clone)]
pub struct WorkshopMount {
    pub workshop_id: String,
    pub title: String,
    pub source_dir: PathBuf,
    pub total_size_bytes: u64,
    pub time_updated: u64,
}

#[derive(Debug, Clone)]
pub struct SteamBridgeLaunchParams {
    pub game_id: String,
    pub steam_app_id: Option<String>,
    pub player_name: String,
    pub instance_id: u32,
    pub session_role: String,
    pub host_addr: Option<String>,
    pub peer_addrs: Vec<String>,
    pub extra_broadcast_addrs: Vec<String>,
    pub porthole_game_endpoint: Option<String>,
    pub custom_game_port: Option<u16>,
    pub overlay_enabled: bool,
    pub workshop_packs: Vec<WorkshopMount>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SteamBridgeInstallResult {
    pub tag_name: String,
    pub variant: String,
    pub installed_files: Vec<String>,
    pub steam_bridge_dir: String,
}

#[derive(Debug, Clone)]
pub struct PreparedSteamBridge {
    pub steam_api64_path: PathBuf,
    #[cfg_attr(not(test), allow(dead_code))]
    pub runtime_dir: PathBuf,
    #[cfg_attr(not(test), allow(dead_code))]
    pub steam_id64: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub listen_port: u16,
    #[cfg_attr(not(test), allow(dead_code))]
    pub broadcast_targets: Vec<String>,
    pub broadcast_ipv4s: Vec<String>,
}

/// Computes a deterministic, public-range 64-bit SteamID from sanitized player name and instance ID.
pub fn deterministic_steam_id64(player_name: &str, instance_id: u32) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let prime: u64 = 0x0100_0000_01b3;
    for b in player_name.trim().as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(prime);
    }
    for b in instance_id.to_le_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(prime);
    }
    76_561_198_000_000_000u64 + (hash % 999_999_999u64)
}

/// Computes a machine-salted SteamID64 to avoid collisions if two friends keep the same default name.
pub fn machine_salted_steam_id64(player_name: &str, instance_id: u32) -> u64 {
    let host_salt = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    if host_salt.trim().is_empty() {
        deterministic_steam_id64(player_name, instance_id)
    } else {
        let salted = format!("{}@{}", player_name.trim(), host_salt.trim());
        deterministic_steam_id64(&salted, instance_id)
    }
}

pub(crate) fn sanitize_game_slug(game_id: &str) -> String {
    let slug: String = game_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    if slug.is_empty() {
        "game".to_string()
    } else {
        slug
    }
}

fn extract_ipv4(endpoint_or_ip: &str) -> Option<Ipv4Addr> {
    let trimmed = endpoint_or_ip.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = trimmed.split_once(':').map(|(ip, _)| ip).unwrap_or(trimmed);
    let ip: Ipv4Addr = candidate.parse().ok()?;
    if ip.is_unspecified() || ip.is_broadcast() {
        return None;
    }
    Some(ip)
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.iter().any(|existing| existing == &value) {
        list.push(value);
    }
}

/// Collects deduplicated broadcast targets and IPv4 addresses from room peers, subnet broadcasts, and Porthole endpoints.
pub fn collect_broadcast_lists(
    host_addr: Option<&str>,
    peer_addrs: &[String],
    extra_broadcast_addrs: &[String],
    porthole_game_endpoint: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    let mut targets = Vec::new();
    let mut ipv4s = Vec::new();

    if let Some(ep) = porthole_game_endpoint
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        push_unique(&mut targets, ep.to_string());
        if let Some(ip) = extract_ipv4(ep) {
            push_unique(&mut ipv4s, ip.to_string());
        }
    }

    for raw in host_addr
        .into_iter()
        .chain(peer_addrs.iter().map(String::as_str))
        .chain(extra_broadcast_addrs.iter().map(String::as_str))
    {
        if let Some(ip) = extract_ipv4(raw) {
            let ip_str = ip.to_string();
            push_unique(&mut targets, ip_str.clone());
            push_unique(&mut ipv4s, ip_str);
        }
    }

    (targets, ipv4s)
}

pub(crate) fn ensure_regular_file(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("Не удалось проверить файл {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "Файл {} должен быть обычным файлом (не симлинком)",
            path.display()
        ));
    }
    Ok(())
}

pub(crate) fn sync_dll_if_needed(src: &Path, dst: &Path) -> Result<(), String> {
    ensure_regular_file(src)?;
    let src_meta = fs::metadata(src)
        .map_err(|e| format!("Ошибка чтения метаданных {}: {e}", src.display()))?;

    let needs_copy = match fs::metadata(dst) {
        Ok(dst_meta) => {
            dst_meta.len() != src_meta.len() || dst_meta.modified().ok() != src_meta.modified().ok()
        }
        Err(_) => true,
    };

    if needs_copy {
        fs::copy(src, dst).map_err(|e| {
            format!(
                "Не удалось скопировать {} в изолированную среду {}: {e}",
                src.display(),
                dst.display()
            )
        })?;
    }
    Ok(())
}

fn clear_workshop_mods_dir_safely(mods_dir: &Path) {
    let Ok(rd) = fs::read_dir(mods_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                // Remove ONLY the junction/symlink, never recursing into the target directory.
                let _ = fs::remove_dir(&p).or_else(|_| fs::remove_file(&p));
                continue;
            }
        }
        if meta.file_type().is_symlink() {
            let _ = fs::remove_dir(&p).or_else(|_| fs::remove_file(&p));
        } else if meta.is_dir() {
            let _ = fs::remove_dir_all(&p);
        } else {
            let _ = fs::remove_file(&p);
        }
    }
}

fn mount_workshop_packs(settings_dir: &Path, packs: &[WorkshopMount]) -> Result<(), String> {
    let mods_dir = settings_dir.join("mods");
    let mods_json_path = settings_dir.join("mods.json");
    if mods_dir.exists() {
        // Safely unlink any legacy junctions without touching Steam's workshop folders.
        clear_workshop_mods_dir_safely(&mods_dir);
        let _ = fs::remove_dir(&mods_dir);
    }
    if packs.is_empty() {
        let _ = fs::remove_file(&mods_json_path);
        return Ok(());
    }

    let mut json_root = serde_json::Map::new();
    for pack in packs {
        if pack.workshop_id.is_empty() || !pack.workshop_id.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let mut obj = serde_json::Map::new();
        obj.insert(
            "title".to_string(),
            serde_json::Value::String(pack.title.clone()),
        );
        obj.insert(
            "description".to_string(),
            serde_json::Value::String(String::new()),
        );
        // gbe_fork requires `steam_id_owner` as a JSON integer (not a string),
        // otherwise it silently rejects the entire mods.json entry.
        obj.insert("steam_id_owner".to_string(), serde_json::Value::from(0u64));
        obj.insert(
            "time_created".to_string(),
            serde_json::Value::from(pack.time_updated),
        );
        obj.insert(
            "time_updated".to_string(),
            serde_json::Value::from(pack.time_updated),
        );
        obj.insert(
            "time_added".to_string(),
            serde_json::Value::from(pack.time_updated),
        );
        obj.insert("tags".to_string(), serde_json::Value::String(String::new()));
        obj.insert(
            "primary_filename".to_string(),
            serde_json::Value::String("_pack_info.ini".to_string()),
        );
        obj.insert(
            "primary_filesize".to_string(),
            serde_json::Value::from(pack.total_size_bytes),
        );
        obj.insert(
            "preview_filename".to_string(),
            serde_json::Value::String(String::new()),
        );
        obj.insert(
            "preview_filesize".to_string(),
            serde_json::Value::from(0u64),
        );
        obj.insert(
            "total_files_sizes".to_string(),
            serde_json::Value::from(pack.total_size_bytes),
        );
        let safe_dir = crate::workshop::to_ascii_safe_path(&pack.source_dir);
        obj.insert(
            "path".to_string(),
            serde_json::Value::String(safe_dir.to_string_lossy().to_string()),
        );
        json_root.insert(pack.workshop_id.clone(), serde_json::Value::Object(obj));
    }

    if json_root.is_empty() {
        let _ = fs::remove_file(&mods_json_path);
        return Ok(());
    }
    let text = serde_json::to_string_pretty(&serde_json::Value::Object(json_root))
        .map_err(|e| format!("Ошибка сериализации mods.json: {e}"))?;
    fs::write(&mods_json_path, text).map_err(|e| format!("Ошибка записи mods.json: {e}"))?;
    Ok(())
}

/// Prepares an isolated Steamworks LAN runtime directory and `steam_settings` configuration
/// under `data_root` (never modifying any file inside the game's directory).
pub fn prepare_steam_bridge_runtime(
    data_root: &Path,
    steam_bridge_dir: &Path,
    params: &SteamBridgeLaunchParams,
) -> Result<PreparedSteamBridge, String> {
    let src_api64 = steam_bridge_dir.join("steam_api64.dll");
    if !src_api64.exists() {
        return Err(format!(
            "Внешний Steam-мост не найден: {}",
            src_api64.display()
        ));
    }
    ensure_regular_file(&src_api64)?;

    let safe_slug = sanitize_game_slug(&params.game_id);
    let runtime_dir = data_root.join("runtime").join(&safe_slug);
    let settings_dir = runtime_dir.join("steam_settings");
    let saves_dir = data_root.join("saves").join(&safe_slug);

    fs::create_dir_all(&settings_dir)
        .map_err(|e| format!("Не удалось создать папку steam_settings: {e}"))?;
    fs::create_dir_all(&saves_dir)
        .map_err(|e| format!("Не удалось создать изолированную папку сохранений: {e}"))?;

    let dst_api64 = runtime_dir.join("steam_api64.dll");
    sync_dll_if_needed(&src_api64, &dst_api64)?;

    let src_api32 = steam_bridge_dir.join("steam_api.dll");
    if src_api32.is_file() {
        let _ = sync_dll_if_needed(&src_api32, &runtime_dir.join("steam_api.dll"));
    }

    let base_port = params.custom_game_port.unwrap_or(STEAM_LAN_DEFAULT_PORT);
    let ep_is_loopback_same_port = params
        .porthole_game_endpoint
        .as_deref()
        .and_then(|s| s.parse::<std::net::SocketAddr>().ok())
        .is_some_and(|sa| sa.ip().is_loopback() && sa.port() == base_port);
    let listen_port = if ep_is_loopback_same_port
        || (matches!(params.session_role.as_str(), "client" | "joined")
            && params.porthole_game_endpoint.is_some())
    {
        if base_port == STEAM_LAN_PORTHOLE_CLIENT_PORT {
            base_port.saturating_add(1)
        } else {
            STEAM_LAN_PORTHOLE_CLIENT_PORT
        }
    } else if params.instance_id > 1 {
        let offset = (params.instance_id - 1).min(50) as u16;
        base_port.saturating_add(offset)
    } else {
        base_port
    };

    let (broadcast_targets, broadcast_ipv4s) = collect_broadcast_lists(
        params.host_addr.as_deref(),
        &params.peer_addrs,
        &params.extra_broadcast_addrs,
        params.porthole_game_endpoint.as_deref(),
    );

    let effective_name = if params.player_name.trim().is_empty() {
        "Player".to_string()
    } else if params.instance_id > 1 {
        format!("{}_{}", params.player_name.trim(), params.instance_id)
    } else {
        params.player_name.trim().to_string()
    };
    let steam_id64 = machine_salted_steam_id64(&effective_name, params.instance_id);

    // Classic Goldberg text config files
    fs::write(settings_dir.join("force_account_name.txt"), &effective_name)
        .map_err(|e| format!("Ошибка записи force_account_name.txt: {e}"))?;
    fs::write(
        settings_dir.join("force_steamid.txt"),
        steam_id64.to_string(),
    )
    .map_err(|e| format!("Ошибка записи force_steamid.txt: {e}"))?;
    fs::write(
        settings_dir.join("force_listen_port.txt"),
        listen_port.to_string(),
    )
    .map_err(|e| format!("Ошибка записи force_listen_port.txt: {e}"))?;
    fs::write(settings_dir.join("force_language.txt"), "russian")
        .map_err(|e| format!("Ошибка записи force_language.txt: {e}"))?;
    fs::write(
        settings_dir.join("local_save.txt"),
        saves_dir.to_string_lossy().as_ref(),
    )
    .map_err(|e| format!("Ошибка записи local_save.txt: {e}"))?;

    if let Some(app_id) = params
        .steam_app_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
    {
        fs::write(settings_dir.join("steam_appid.txt"), app_id)
            .map_err(|e| format!("Ошибка записи steam_appid.txt: {e}"))?;
    }

    let broadcasts_body = broadcast_targets.join("\n");
    fs::write(settings_dir.join("custom_broadcasts.txt"), &broadcasts_body)
        .map_err(|e| format!("Ошибка записи custom_broadcasts.txt: {e}"))?;

    // Modern gbe_fork INI config files
    let user_ini = format!(
        "[user::general]\naccount_name={effective_name}\naccount_steamid={steam_id64}\nlanguage=russian\n[user::saves]\nlocal_save_path={}\n",
        saves_dir.to_string_lossy()
    );
    fs::write(settings_dir.join("configs.user.ini"), user_ini)
        .map_err(|e| format!("Ошибка записи configs.user.ini: {e}"))?;

    let main_ini = format!(
        "[main::connectivity]\nlisten_port={listen_port}\ndisable_networking=0\ndisable_lan_only=0\ndisable_lobby_creation=0\noffline=0\n"
    );
    fs::write(settings_dir.join("configs.main.ini"), main_ini)
        .map_err(|e| format!("Ошибка записи configs.main.ini: {e}"))?;

    let overlay_ini = if params.overlay_enabled {
        "[overlay::general]\nenable_experimental_overlay=1\n".to_string()
    } else {
        "[overlay::general]\nenable_experimental_overlay=0\ndisable_achievement_notification=1\ndisable_friend_notification=1\n".to_string()
    };
    fs::write(settings_dir.join("configs.overlay.ini"), overlay_ini)
        .map_err(|e| format!("Ошибка записи configs.overlay.ini: {e}"))?;

    // Automatic lobby invitations without requiring manual Shift+Tab interaction
    let auto_send_path = settings_dir.join("auto_send_invite.txt");
    let auto_accept_path = settings_dir.join("auto_accept_invite.txt");
    match params.session_role.as_str() {
        "hosting" => {
            fs::write(&auto_send_path, "")
                .map_err(|e| format!("Ошибка записи auto_send_invite.txt: {e}"))?;
            let _ = fs::remove_file(&auto_accept_path);
        }
        "joined" | "client" => {
            fs::write(&auto_accept_path, "")
                .map_err(|e| format!("Ошибка записи auto_accept_invite.txt: {e}"))?;
            let _ = fs::remove_file(&auto_send_path);
        }
        _ => {
            let _ = fs::remove_file(&auto_send_path);
            let _ = fs::remove_file(&auto_accept_path);
        }
    }

    mount_workshop_packs(&settings_dir, &params.workshop_packs)?;

    Ok(PreparedSteamBridge {
        steam_api64_path: dst_api64,
        runtime_dir,
        steam_id64,
        listen_port,
        broadcast_targets,
        broadcast_ipv4s,
    })
}

pub(crate) struct TempDirGuard {
    pub(crate) path: PathBuf,
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Validates that a release/asset download URL uses HTTPS on trusted GitHub hosts.
pub fn validate_github_release_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("URL релиза содержит недопустимые символы".to_string());
    }
    let rest = trimmed
        .strip_prefix("https://")
        .ok_or_else(|| "Разрешены только HTTPS-ссылки GitHub".to_string())?;
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err("Некорректный хост в URL релиза".to_string());
    }
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let trusted = host == "github.com"
        || host == "api.github.com"
        || host.ends_with(".githubusercontent.com");
    if !trusted {
        return Err(format!("Недоверенный хост загрузки: {host}"));
    }
    Ok(())
}

/// Parses GitHub release JSON and selects the official Windows archive asset (`emu-win-release`).
pub fn select_gbe_release_asset(release_json: &str) -> Result<(String, String, String), String> {
    let root: Value = serde_json::from_str(release_json)
        .map_err(|e| format!("Некорректный ответ GitHub Releases API: {e}"))?;

    let tag_name = root
        .get("tag_name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("latest")
        .to_string();

    let assets = root
        .get("assets")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "В ответе GitHub Releases отсутствует список файлов (assets)".to_string())?;

    let mut best: Option<(i32, String, String)> = None;
    for asset in assets {
        let Some(name) = asset.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(url) = asset.get("browser_download_url").and_then(|v| v.as_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let is_archive = lower.ends_with(".7z") || lower.ends_with(".zip");
        let is_win_release = lower.contains("emu-win-release")
            || (lower.contains("win") && lower.contains("release"));
        if !is_archive || !is_win_release {
            continue;
        }
        if validate_github_release_url(url).is_err() {
            continue;
        }
        let mut score = 1;
        if lower.contains("emu-win-release") {
            score += 10;
        }
        if lower.ends_with(".zip") {
            score += 2;
        }
        if best.as_ref().is_none_or(|(b_score, _, _)| score > *b_score) {
            best = Some((score, name.to_string(), url.trim().to_string()));
        }
    }

    let (_, asset_name, download_url) = best.ok_or_else(|| {
        "Не найден архив Windows-релиза gbe_fork (emu-win-release*.7z/.zip)".to_string()
    })?;

    Ok((tag_name, asset_name, download_url))
}

pub(crate) fn validate_pe_dll_file(path: &Path) -> Result<(), String> {
    ensure_regular_file(path)?;
    let meta =
        fs::metadata(path).map_err(|e| format!("Ошибка чтения размера {}: {e}", path.display()))?;
    let size = meta.len();
    if !(MIN_VALID_DLL_BYTES..=MAX_VALID_DLL_BYTES).contains(&size) {
        return Err(format!(
            "Неожиданный размер DLL {}: {} байт",
            path.display(),
            size
        ));
    }
    let mut f =
        fs::File::open(path).map_err(|e| format!("Не удалось открыть {}: {e}", path.display()))?;
    let mut magic = [0u8; 2];
    f.read_exact(&mut magic)
        .map_err(|e| format!("Не удалось прочитать заголовок {}: {e}", path.display()))?;
    if magic != [0x4D, 0x5A] {
        return Err(format!(
            "Файл {} не является валидной PE DLL",
            path.display()
        ));
    }
    Ok(())
}

fn collect_dll_candidates(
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
            collect_dll_candidates(&path, depth + 1, out_64, out_32);
        } else if meta.is_file() {
            if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
                if name.eq_ignore_ascii_case("steam_api64.dll") {
                    out_64.push(path);
                } else if name.eq_ignore_ascii_case("steam_api.dll") {
                    out_32.push(path);
                }
            }
        }
    }
}

fn score_dll_path(path: &Path, expect_arch: &str) -> i32 {
    let lower = path
        .to_string_lossy()
        .to_ascii_lowercase()
        .replace('\\', "/");
    let mut score = 0;
    if lower.contains("experimental") {
        score += 100;
    } else if lower.contains("regular") {
        score += 50;
    }
    if lower.contains(expect_arch) {
        score += 20;
    }
    score
}

/// Locates extracted `steam_api64.dll` (and optional 32-bit `steam_api.dll`), preferring
/// the `experimental` build with built-in LAN overlay support, and validates PE headers.
pub fn find_extracted_steam_dlls(
    extract_root: &Path,
) -> Result<(PathBuf, Option<PathBuf>, String), String> {
    let mut cands_64 = Vec::new();
    let mut cands_32 = Vec::new();
    collect_dll_candidates(extract_root, 0, &mut cands_64, &mut cands_32);

    cands_64.sort_by_key(|p| -score_dll_path(p, "/x64/"));
    cands_32.sort_by_key(|p| -score_dll_path(p, "/x86/"));

    let api64 = cands_64
        .into_iter()
        .next()
        .ok_or_else(|| "В распакованном архиве не найден steam_api64.dll".to_string())?;
    validate_pe_dll_file(&api64)?;

    let api32 = match cands_32.into_iter().next() {
        Some(p) => {
            validate_pe_dll_file(&p)?;
            Some(p)
        }
        None => None,
    };

    let lower = api64.to_string_lossy().to_ascii_lowercase();
    let variant = if lower.contains("experimental") {
        "experimental (с LAN-оверлеем)".to_string()
    } else {
        "regular".to_string()
    };

    Ok((api64, api32, variant))
}

fn system32_tool(tool_name: &str) -> PathBuf {
    if let Ok(sys_root) = std::env::var("SystemRoot") {
        let p = Path::new(&sys_root).join("System32").join(tool_name);
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from(tool_name)
}

pub(crate) fn sanitize_archive_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '_' || *c == '-')
        .take(96)
        .collect();
    if cleaned.is_empty() {
        "gbe_release.7z".to_string()
    } else {
        cleaned
    }
}

fn is_reserved_windows_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg).trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn ensure_ancestors_no_symlink(root: &Path, dst: &Path) -> Result<(), String> {
    let Ok(rel) = dst.strip_prefix(root) else {
        return Err("Целевой путь вышел за пределы каталога распаковки".to_string());
    };
    let mut cur = root.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(part) = comp {
            cur.push(part);
            if let Ok(meta) = fs::symlink_metadata(&cur) {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "Целевой путь {} содержит симлинк",
                        display_safe_path(&cur)
                    ));
                }
            }
        }
    }
    Ok(())
}

fn safe_zip_rel_path(raw: &str) -> Result<Option<PathBuf>, String> {
    let normalized = raw.replace('\\', "/");
    if normalized.ends_with('/') {
        return Ok(None);
    }
    if normalized.contains(':') || normalized.chars().any(char::is_control) {
        return Err(format!(
            "Опасный путь внутри архива (недопустимые символы): {raw}"
        ));
    }
    let mut out = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s.ends_with('.') || s.ends_with(' ') || is_reserved_windows_name(&s) {
                    return Err(format!(
                        "Опасный сегмент пути внутри архива (Windows device name): {raw}"
                    ));
                }
                out.push(part);
            }
            Component::CurDir => {}
            _ => {
                return Err(format!(
                    "Опасный путь внутри ZIP-архива (path traversal): {raw}"
                ));
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(out))
}

fn read_le_u16(buf: &[u8], off: usize) -> Result<u16, String> {
    let slice: [u8; 2] = buf
        .get(off..off.saturating_add(2))
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| "Повреждённый ZIP-заголовок (u16)".to_string())?;
    Ok(u16::from_le_bytes(slice))
}

fn read_le_u32(buf: &[u8], off: usize) -> Result<u32, String> {
    let slice: [u8; 4] = buf
        .get(off..off.saturating_add(4))
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| "Повреждённый ZIP-заголовок (u32)".to_string())?;
    Ok(u32::from_le_bytes(slice))
}

/// Pure-Rust ZIP extractor supporting Store (0) and Deflate (8) without spawning external executables.
pub fn extract_zip_pure_rust(archive_path: &Path, extract_dir: &Path) -> Result<usize, String> {
    extract_zip_pure_rust_with_budget(archive_path, extract_dir, MAX_ZIP_TOTAL_BYTES)
}

fn extract_zip_pure_rust_with_budget(
    archive_path: &Path,
    extract_dir: &Path,
    max_total_bytes: u64,
) -> Result<usize, String> {
    let meta = fs::symlink_metadata(archive_path).map_err(|e| {
        format!(
            "Не удалось прочитать свойства ZIP-архива {}: {e}",
            archive_path.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("ZIP-архив должен быть обычным файлом".to_string());
    }
    if meta.len() > MAX_ZIP_TOTAL_BYTES {
        return Err("Размер ZIP-архива превышает допустимый лимит".to_string());
    }

    let data = fs::read(archive_path).map_err(|e| {
        format!(
            "Не удалось прочитать ZIP-архив {}: {e}",
            archive_path.display()
        )
    })?;
    if data.len() < 22 {
        return Err("Файл слишком мал для корректного ZIP-архива".to_string());
    }

    let min_off = data.len().saturating_sub(22 + 65_535);
    let mut eocd_off = None;
    let mut i = data.len() - 22;
    loop {
        if data[i..i + 4] == [0x50, 0x4B, 0x05, 0x06] {
            let cmt_len = read_le_u16(&data, i + 20)? as usize;
            if i + 22 + cmt_len == data.len() {
                eocd_off = Some(i);
                break;
            }
        }
        if i == min_off {
            break;
        }
        i -= 1;
    }

    let eocd = eocd_off.ok_or_else(|| "Не найден каталог ZIP-архива (EOCD)".to_string())?;
    let total_entries = read_le_u16(&data, eocd + 10)? as usize;
    if total_entries > MAX_ZIP_ENTRIES {
        return Err("В ZIP-архиве слишком много файлов".to_string());
    }
    let cd_size = read_le_u32(&data, eocd + 12)? as usize;
    let cd_offset = read_le_u32(&data, eocd + 16)? as usize;
    if cd_offset.saturating_add(cd_size) > eocd {
        return Err("Повреждён центральный каталог ZIP-архива".to_string());
    }

    fs::create_dir_all(extract_dir)
        .map_err(|e| format!("Не удалось создать папку распаковки: {e}"))?;

    let mut pos = cd_offset;
    let mut extracted_count = 0usize;
    let mut total_uncompressed: u64 = 0;
    let mut total_actual_uncompressed: u64 = 0;

    for _ in 0..total_entries {
        if pos + 46 > cd_offset + cd_size || data[pos..pos + 4] != [0x50, 0x4B, 0x01, 0x02] {
            return Err("Некорректная запись центрального каталога ZIP".to_string());
        }
        let method = read_le_u16(&data, pos + 10)?;
        let comp_size = read_le_u32(&data, pos + 20)? as usize;
        let uncomp_size = read_le_u32(&data, pos + 24)? as u64;
        let fname_len = read_le_u16(&data, pos + 28)? as usize;
        let extra_len = read_le_u16(&data, pos + 30)? as usize;
        let cmt_len = read_le_u16(&data, pos + 32)? as usize;
        let local_off = read_le_u32(&data, pos + 42)? as usize;

        let name_end = pos + 46 + fname_len;
        if name_end > cd_offset + cd_size {
            return Err("Некорректная длина имени файла в ZIP".to_string());
        }
        let raw_name = String::from_utf8_lossy(&data[pos + 46..name_end]).to_string();
        pos = name_end + extra_len + cmt_len;

        let Some(rel_path) = safe_zip_rel_path(&raw_name)? else {
            continue;
        };

        if local_off + 30 > data.len() || data[local_off..local_off + 4] != [0x50, 0x4B, 0x03, 0x04]
        {
            return Err(format!("Повреждён локальный заголовок ZIP для {raw_name}"));
        }
        let local_fname_len = read_le_u16(&data, local_off + 26)? as usize;
        let local_extra_len = read_le_u16(&data, local_off + 28)? as usize;
        let data_start = local_off + 30 + local_fname_len + local_extra_len;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| "Переполнение смещения в ZIP".to_string())?;
        if data_end > data.len() {
            return Err(format!("Обрезаны данные файла {raw_name} в ZIP"));
        }

        total_uncompressed = total_uncompressed.saturating_add(uncomp_size);
        if total_uncompressed > max_total_bytes {
            return Err("Суммарный размер распакованного ZIP превышает лимит".to_string());
        }

        let remaining_budget = max_total_bytes.saturating_sub(total_actual_uncompressed);
        let compressed = &data[data_start..data_end];
        let payload = match method {
            0 => {
                if (compressed.len() as u64) > remaining_budget {
                    return Err("Суммарный размер файлов в ZIP превышает лимит".to_string());
                }
                compressed.to_vec()
            }
            8 => {
                let decoder = DeflateDecoder::new(Cursor::new(compressed));
                let mut bounded = decoder.take(remaining_budget + 1);
                let mut buf = Vec::new();
                bounded
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("Ошибка распаковки Deflate для {raw_name}: {e}"))?;
                if (buf.len() as u64) > remaining_budget {
                    return Err(format!(
                        "Обнаружена ZIP-бомба: фактический размер {raw_name} превышает лимит"
                    ));
                }
                buf
            }
            other => {
                return Err(format!(
                    "Неподдерживаемый метод сжатия ZIP ({other}) для {raw_name}"
                ));
            }
        };
        total_actual_uncompressed = total_actual_uncompressed.saturating_add(payload.len() as u64);
        if total_actual_uncompressed > max_total_bytes {
            return Err("Суммарный размер распакованного ZIP превышает лимит".to_string());
        }

        let dst = extract_dir.join(&rel_path);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Не удалось создать папку {}: {e}", parent.display()))?;
        }
        if fs::symlink_metadata(&dst).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("Целевой путь {} является симлинком", dst.display()));
        }
        fs::write(&dst, payload)
            .map_err(|e| format!("Не удалось записать {}: {e}", dst.display()))?;
        extracted_count += 1;
    }

    Ok(extracted_count)
}

fn find_external_7z_tool() -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut push_if_file = |p: PathBuf| {
        if p.is_file() && !found.contains(&p) {
            found.push(p);
        }
    };

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for bin in ["7z.exe", "7za.exe", "7zr.exe"] {
                push_if_file(dir.join(bin));
            }
        }
    }
    for dir in [r"C:\Program Files\7-Zip", r"C:\Program Files (x86)\7-Zip"] {
        for bin in ["7z.exe", "7za.exe"] {
            push_if_file(Path::new(dir).join(bin));
        }
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        push_if_file(
            Path::new(&local_app)
                .join("Programs")
                .join("7-Zip")
                .join("7z.exe"),
        );
    }
    found
}

fn find_winrar_or_unrar_tool() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in [r"C:\Program Files\WinRAR", r"C:\Program Files (x86)\WinRAR"] {
        for bin in ["UnRAR.exe", "WinRAR.exe"] {
            let p = Path::new(dir).join(bin);
            if p.is_file() && !found.contains(&p) {
                found.push(p);
            }
        }
    }
    found
}

/// Pure-Rust .7z extractor with path-traversal checks and size budget.
/// Supports BCJ2 (used by official gbe_fork Windows archives), so Steam-bridge
/// install does not require an external 7-Zip install.
pub(crate) fn extract_7z_pure_rust(
    archive_path: &Path,
    extract_dir: &Path,
) -> Result<usize, String> {
    let meta = fs::symlink_metadata(archive_path).map_err(|e| {
        format!(
            "Не удалось прочитать свойства 7z-архива {}: {e}",
            display_safe_path(archive_path)
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("7z-архив должен быть обычным файлом".to_string());
    }
    if meta.len() > MAX_ZIP_TOTAL_BYTES {
        return Err("Размер 7z-архива превышает допустимый лимит".to_string());
    }

    fs::create_dir_all(extract_dir)
        .map_err(|e| format!("Не удалось создать папку распаковки: {e}"))?;

    let mut reader = SevenZReader::open(archive_path, Password::empty()).map_err(|e| {
        format!(
            "Не удалось открыть 7z-архив {}: {e}",
            display_safe_path(archive_path)
        )
    })?;

    let mut extracted = 0usize;
    let mut total_bytes: u64 = 0;
    let mut entries = 0usize;

    reader
        .for_each_entries(|entry, rdr| {
            entries += 1;
            if entries > MAX_ZIP_ENTRIES {
                return Err(sevenz_rust::Error::other(
                    "В 7z-архиве слишком много файлов".to_string(),
                ));
            }
            let name = entry.name();
            if entry.is_directory() {
                return Ok(true);
            }
            let Some(rel) = safe_zip_rel_path(name).map_err(sevenz_rust::Error::other)? else {
                return Ok(true);
            };
            let remaining = MAX_ZIP_TOTAL_BYTES.saturating_sub(total_bytes);
            let mut payload = Vec::new();
            std::io::Read::take(rdr, remaining.saturating_add(1))
                .read_to_end(&mut payload)
                .map_err(sevenz_rust::Error::io)?;
            if payload.len() as u64 > remaining {
                return Err(sevenz_rust::Error::other(
                    "Суммарный размер распакованного 7z превышает лимит".to_string(),
                ));
            }
            total_bytes = total_bytes.saturating_add(payload.len() as u64);
            let dst = extract_dir.join(&rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).map_err(|e| {
                    sevenz_rust::Error::other(format!(
                        "Не удалось создать папку {}: {e}",
                        display_safe_path(parent)
                    ))
                })?;
            }
            ensure_ancestors_no_symlink(extract_dir, &dst).map_err(sevenz_rust::Error::other)?;
            fs::write(&dst, &payload).map_err(|e| {
                sevenz_rust::Error::other(format!(
                    "Не удалось записать {}: {e}",
                    display_safe_path(&dst)
                ))
            })?;
            extracted += 1;
            Ok(true)
        })
        .map_err(|e| format!("Ошибка распаковки 7z: {e}"))?;

    if extracted == 0 {
        return Err("В 7z-архиве не найдено файлов для распаковки".to_string());
    }
    Ok(extracted)
}

pub(crate) fn extract_archive_to_dir(
    archive_path: &Path,
    asset_name: &str,
    extract_dir: &Path,
) -> Result<(), String> {
    fs::create_dir_all(extract_dir)
        .map_err(|e| format!("Не удалось создать папку распаковки: {e}"))?;

    let mut magic = [0u8; 6];
    let magic_len = fs::File::open(archive_path)
        .ok()
        .and_then(|mut f| f.read(&mut magic).ok())
        .unwrap_or(0);
    let is_zip_magic = magic_len >= 4 && magic[..4] == [0x50, 0x4B, 0x03, 0x04];
    let is_7z_magic = magic_len >= 6 && magic[..6] == [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];
    let is_zip_ext = asset_name.to_ascii_lowercase().ends_with(".zip");

    // 1. Pure-Rust ZIP extractor handles all standard .zip files directly.
    // Never fall through to external extractors if pure-Rust ZIP validation/extraction fails.
    if is_zip_magic || (is_zip_ext && !is_7z_magic) {
        extract_zip_pure_rust(archive_path, extract_dir)?;
        return Ok(());
    }

    // 2. Pure-Rust 7z extractor handles all .7z archives directly (including BCJ2).
    // Never fall through to external extractors on security/limit/corruption errors.
    let is_7z_ext = asset_name.to_ascii_lowercase().ends_with(".7z");
    if is_7z_magic || is_7z_ext {
        if let Err(err) = extract_7z_pure_rust(archive_path, extract_dir) {
            let _ = fs::remove_dir_all(extract_dir);
            return Err(err);
        }
        return Ok(());
    }

    // 3. Optional external 7-Zip / WinRAR only for non-.zip / non-.7z formats.
    let pure_7z_err: Option<String> = None;
    if !is_zip_ext {
        for exe_7z in find_external_7z_tool() {
            let mut cmd = Command::new(&exe_7z);
            cmd.args([
                "x",
                "-y",
                &format!("-o{}", extract_dir.to_string_lossy()),
                &archive_path.to_string_lossy(),
            ]);
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            if let Ok(out) = cmd.output() {
                if out.status.success() {
                    return Ok(());
                }
            }
        }
        for exe_rar in find_winrar_or_unrar_tool() {
            let mut cmd = Command::new(&exe_rar);
            cmd.args([
                "x",
                "-o+",
                "-ibck",
                &archive_path.to_string_lossy(),
                &format!("{}\\", extract_dir.to_string_lossy()),
            ]);
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            if let Ok(out) = cmd.output() {
                if out.status.success() {
                    return Ok(());
                }
            }
        }
    }

    // 4. Fallback to Windows built-in tar.exe (cannot decode BCJ2)
    let tar = system32_tool("tar.exe");
    let mut tar_cmd = Command::new(&tar);
    tar_cmd.args([
        "-xf",
        &archive_path.to_string_lossy(),
        "-C",
        &extract_dir.to_string_lossy(),
    ]);
    #[cfg(windows)]
    tar_cmd.creation_flags(CREATE_NO_WINDOW);

    let tar_out = tar_cmd
        .output()
        .map_err(|e| format!("Не удалось запустить tar.exe для распаковки: {e}"))?;

    if !tar_out.status.success() {
        let err_tail = decode_console_bytes(&tar_out.stderr).trim().to_string();
        let scrubbed = scrub_tool_output(&err_tail);
        if is_7z_magic || asset_name.to_ascii_lowercase().ends_with(".7z") {
            let detail = pure_7z_err.as_deref().unwrap_or(scrubbed.as_str());
            return Err(format!(
                "Не удалось распаковать .7z-архив (нужна поддержка BCJ2). Детали: {detail}"
            ));
        }
        return Err(format!("Ошибка распаковки {asset_name}: {scrubbed}"));
    }
    Ok(())
}

fn extract_and_install_archive(
    tmp_root: &Path,
    archive_path: &Path,
    asset_name: &str,
    steam_bridge_dir: &Path,
    tag_name: String,
) -> Result<SteamBridgeInstallResult, String> {
    let extract_dir = tmp_root.join("extracted");
    extract_archive_to_dir(archive_path, asset_name, &extract_dir)?;

    let (api64_src, api32_src_opt, variant) = find_extracted_steam_dlls(&extract_dir)?;

    fs::create_dir_all(steam_bridge_dir)
        .map_err(|e| format!("Не удалось создать папку Steam-моста: {e}"))?;

    let mut installed_files = Vec::new();
    let dst64 = steam_bridge_dir.join("steam_api64.dll");
    fs::copy(&api64_src, &dst64)
        .map_err(|e| format!("Не удалось скопировать steam_api64.dll: {e}"))?;
    installed_files.push("steam_api64.dll".to_string());

    if let Some(api32_src) = api32_src_opt {
        let dst32 = steam_bridge_dir.join("steam_api.dll");
        fs::copy(&api32_src, &dst32)
            .map_err(|e| format!("Не удалось скопировать steam_api.dll: {e}"))?;
        installed_files.push("steam_api.dll".to_string());
    }

    Ok(SteamBridgeInstallResult {
        tag_name,
        variant,
        installed_files,
        steam_bridge_dir: steam_bridge_dir.to_string_lossy().to_string(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitHubWebAsset {
    pub name: String,
    pub download_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitHubWebRelease {
    pub tag_name: String,
    pub html_url: String,
    pub assets: Vec<GitHubWebAsset>,
}

pub(crate) fn parse_github_release_tag(html: &str, owner_repo: &str) -> Option<String> {
    let needle = format!("/{owner_repo}/releases/tag/");
    for (idx, _) in html.match_indices(&needle) {
        let rest = &html[idx + needle.len()..];
        let tag: String = rest
            .chars()
            .take_while(|c| {
                !matches!(
                    c,
                    '"' | '\'' | '<' | '>' | '?' | '#' | '&' | '/' | ' ' | '\r' | '\n' | '\t'
                )
            })
            .collect();
        if !tag.is_empty() && !tag.eq_ignore_ascii_case("latest") {
            return Some(tag);
        }
    }
    None
}

pub(crate) fn parse_github_expanded_assets(html: &str, owner_repo: &str) -> Vec<GitHubWebAsset> {
    let prefix = format!("/{owner_repo}/releases/download/");
    let mut assets = Vec::new();
    let mut seen_urls = std::collections::HashSet::new();
    for (idx, _) in html.match_indices(&prefix) {
        let path_part: String = html[idx..]
            .chars()
            .take_while(|c| !matches!(c, '"' | '\'' | '<' | '>' | ' ' | '\r' | '\n' | '\t' | '#'))
            .collect();
        if path_part.contains("..") {
            continue;
        }
        let Some(name_raw) = path_part.rsplit('/').next() else {
            continue;
        };
        if name_raw.is_empty() {
            continue;
        }
        let decoded_name = name_raw.replace("%2B", "+");
        if decoded_name.is_empty()
            || decoded_name.contains("..")
            || decoded_name.contains('/')
            || decoded_name.contains('\\')
            || decoded_name.contains(':')
            || decoded_name.chars().any(|c| c.is_control())
        {
            continue;
        }
        let full_url = format!("https://github.com{path_part}");
        if validate_github_release_url(&full_url).is_err() || !seen_urls.insert(full_url.clone()) {
            continue;
        }
        assets.push(GitHubWebAsset {
            name: decoded_name,
            download_url: full_url,
        });
    }
    assets
}

fn fetch_web_page_with_mirrors(url: &str, max_bytes: usize) -> Result<String, String> {
    let mut last_err = match crate::http_client::https_get_bytes(url, max_bytes, Some("text/html"))
    {
        Ok(bytes) => return Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) => e,
    };
    for prefix in GITHUB_MIRROR_PREFIXES {
        let mirrored = format!("{prefix}{url}");
        match crate::http_client::https_get_bytes(&mirrored, max_bytes, Some("text/html")) {
            Ok(bytes) => return Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Resolves the latest release tag and downloadable asset URLs directly via `github.com` HTML
/// (`releases/latest` -> `releases/expanded_assets/<tag>`), falling back to working mirrors.
/// Avoids relying on `api.github.com` when the API host is blocked or throttled.
pub(crate) fn fetch_github_release_via_web(owner_repo: &str) -> Result<GitHubWebRelease, String> {
    let clean = owner_repo.trim().trim_matches('/');
    let valid_repo = clean.split('/').count() == 2
        && clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.'));
    if !valid_repo {
        return Err("Некорректный идентификатор репозитория GitHub".to_string());
    }

    let latest_url = format!("https://github.com/{clean}/releases/latest");
    let latest_html = fetch_web_page_with_mirrors(&latest_url, 2 * 1024 * 1024)?;
    let tag_name = parse_github_release_tag(&latest_html, clean)
        .ok_or_else(|| format!("Не удалось извлечь тег последнего релиза для {clean}"))?;

    let expanded_url = format!("https://github.com/{clean}/releases/expanded_assets/{tag_name}");
    let mut assets = match fetch_web_page_with_mirrors(&expanded_url, 2 * 1024 * 1024) {
        Ok(expanded_html) => parse_github_expanded_assets(&expanded_html, clean),
        Err(_) => Vec::new(),
    };
    if assets.is_empty() {
        assets = parse_github_expanded_assets(&latest_html, clean);
    }

    Ok(GitHubWebRelease {
        html_url: format!("https://github.com/{clean}/releases/tag/{tag_name}"),
        tag_name,
        assets,
    })
}

pub(crate) fn select_best_gbe_web_asset(
    release: &GitHubWebRelease,
) -> Option<(String, String, String)> {
    let mut best: Option<(i32, String, String)> = None;
    for asset in &release.assets {
        let lower = asset.name.to_ascii_lowercase();
        let is_archive = lower.ends_with(".7z") || lower.ends_with(".zip");
        let is_win_release = lower.contains("emu-win-release")
            || (lower.contains("win") && lower.contains("release"));
        if !is_archive || !is_win_release {
            continue;
        }
        if validate_github_release_url(&asset.download_url).is_err() {
            continue;
        }
        let mut score = 1;
        if lower.contains("emu-win-release") {
            score += 10;
        }
        if lower.ends_with(".zip") {
            score += 2;
        }
        if best.as_ref().is_none_or(|(b_score, _, _)| score > *b_score) {
            best = Some((score, asset.name.clone(), asset.download_url.clone()));
        }
    }
    best.map(|(_, name, url)| (release.tag_name.clone(), name, url))
}

/// Fetches the latest gbe_fork release metadata directly via GitHub web releases first,
/// falling back to GitHub Releases API + mirrors.
fn fetch_latest_gbe_release_metadata() -> Result<(String, String, String), String> {
    let mut last_err = match fetch_github_release_via_web("Detanup01/gbe_fork") {
        Ok(web_rel) => {
            if let Some(hit) = select_best_gbe_web_asset(&web_rel) {
                return Ok(hit);
            }
            "В HTML-странице релиза gbe_fork не найден архив Windows".to_string()
        }
        Err(e) => e,
    };

    for api_url in
        std::iter::once(GBE_LATEST_RELEASE_API).chain(GBE_MIRROR_RELEASE_APIS.iter().copied())
    {
        match crate::http_client::https_get_bytes(
            api_url,
            2 * 1024 * 1024,
            Some("application/vnd.github+json"),
        ) {
            Ok(bytes) => {
                let release_json = String::from_utf8_lossy(&bytes);
                if let Ok(parsed) = select_gbe_release_asset(&release_json) {
                    return Ok(parsed);
                }
            }
            Err(e) => last_err = e,
        }
    }
    Err(format!(
        "Не удалось получить метаданные релиза gbe_fork ({last_err}). Можно импортировать steam_api64.dll вручную или принять от хоста по P2P."
    ))
}

fn format_download_status(
    asset_name: &str,
    downloaded: u64,
    total: Option<u64>,
    mirror: bool,
) -> String {
    let mb = downloaded as f64 / (1024.0 * 1024.0);
    let prefix = if mirror {
        "Зеркало"
    } else {
        "Скачивание"
    };
    match total {
        Some(tot) if tot > 0 => {
            let tot_mb = tot as f64 / (1024.0 * 1024.0);
            let pct = ((downloaded.saturating_mul(100)) / tot).min(100);
            format!("{prefix} {asset_name}: {mb:.1} / {tot_mb:.1} МБ ({pct}%)…")
        }
        _ => format!("{prefix} {asset_name}: {mb:.1} МБ…"),
    }
}

pub(crate) fn download_release_archive_with_mirrors_progress<F: FnMut(&str)>(
    download_url: &str,
    asset_name: &str,
    archive_path: &Path,
    mut on_status: F,
) -> Result<(), String> {
    validate_github_release_url(download_url)?;
    on_status(&format!("Подключение к GitHub для {asset_name}…"));
    let mut last_err = match crate::http_client::https_download_to_file_with_progress(
        download_url,
        archive_path,
        128 * 1024 * 1024,
        |dl, tot| {
            on_status(&format_download_status(asset_name, dl, tot, false));
        },
    ) {
        Ok(_) => return Ok(()),
        Err(e) => e,
    };

    on_status(&format!(
        "Прямое скачивание {asset_name} не удалось — пробую зеркало…"
    ));
    for prefix in GITHUB_MIRROR_PREFIXES {
        let mirrored = format!("{prefix}{download_url}");
        let _ = fs::remove_file(archive_path);
        match crate::http_client::https_download_to_file_with_progress(
            &mirrored,
            archive_path,
            128 * 1024 * 1024,
            |dl, tot| {
                on_status(&format_download_status(asset_name, dl, tot, true));
            },
        ) {
            Ok(_) => return Ok(()),
            Err(e) => last_err = e,
        }
    }

    Err(format!(
        "Не удалось скачать архив с GitHub ни напрямую, ни через зеркало ({last_err}). Если вы подключаетесь к хосту, примите файлы от хоста в окне комнаты или укажите архив вручную."
    ))
}

/// Downloads the latest official `Detanup01/gbe_fork` Windows release from GitHub (or mirror fallback)
/// via native Rust WinHTTP, extracts `steam_api64.dll` / `steam_api.dll`, and reports progress.
pub fn install_gbe_fork_steam_bridge_with_progress<F: FnMut(&str)>(
    data_root: &Path,
    steam_bridge_dir: &Path,
    mut on_status: F,
) -> Result<SteamBridgeInstallResult, String> {
    let tmp_root = data_root
        .join("tmp")
        .join(format!("gbe_install_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_root);
    fs::create_dir_all(&tmp_root)
        .map_err(|e| format!("Не удалось создать временную папку установки: {e}"))?;
    let _cleanup = TempDirGuard {
        path: tmp_root.clone(),
    };

    on_status("Поиск последнего релиза gbe_fork на GitHub…");
    let (tag_name, asset_name, download_url) = fetch_latest_gbe_release_metadata()?;
    let archive_path = tmp_root.join(sanitize_archive_name(&asset_name));
    download_release_archive_with_mirrors_progress(
        &download_url,
        &asset_name,
        &archive_path,
        &mut on_status,
    )?;

    on_status(&format!("Распаковка {asset_name} (gbe_fork)…"));
    extract_and_install_archive(
        &tmp_root,
        &archive_path,
        &asset_name,
        steam_bridge_dir,
        tag_name,
    )
}

/// Imports an external Steam LAN bridge from a local `.7z`/`.zip` archive or `.dll` file.
pub fn import_steam_bridge_from_path(
    data_root: &Path,
    steam_bridge_dir: &Path,
    source_path: &Path,
) -> Result<SteamBridgeInstallResult, String> {
    ensure_regular_file(source_path)?;
    let file_name = source_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("bridge");
    let lower = file_name.to_ascii_lowercase();

    if lower.ends_with(".dll") {
        validate_pe_dll_file(source_path)?;
        fs::create_dir_all(steam_bridge_dir)
            .map_err(|e| format!("Не удалось создать папку Steam-моста: {e}"))?;
        let target_name = if lower == "steam_api.dll" {
            "steam_api.dll"
        } else {
            "steam_api64.dll"
        };
        let dst = steam_bridge_dir.join(target_name);
        fs::copy(source_path, &dst)
            .map_err(|e| format!("Не удалось скопировать {target_name}: {e}"))?;
        return Ok(SteamBridgeInstallResult {
            tag_name: "локальный импорт".to_string(),
            variant: "DLL".to_string(),
            installed_files: vec![target_name.to_string()],
            steam_bridge_dir: steam_bridge_dir.to_string_lossy().to_string(),
        });
    }

    if lower.ends_with(".7z") || lower.ends_with(".zip") {
        let tmp_root = data_root
            .join("tmp")
            .join(format!("gbe_import_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        fs::create_dir_all(&tmp_root)
            .map_err(|e| format!("Не удалось создать временную папку импорта: {e}"))?;
        let _cleanup = TempDirGuard {
            path: tmp_root.clone(),
        };
        return extract_and_install_archive(
            &tmp_root,
            source_path,
            file_name,
            steam_bridge_dir,
            "локальный архив".to_string(),
        );
    }

    Err("Поддерживаются только архивы .7z / .zip или файлы .dll".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_steam_id64_is_valid_and_distinct() {
        let a = deterministic_steam_id64("PlayerOne", 1);
        let a2 = deterministic_steam_id64("PlayerOne", 2);
        let b = deterministic_steam_id64("FriendTwo", 1);
        assert_eq!(a, deterministic_steam_id64("PlayerOne", 1));
        assert_ne!(a, a2);
        assert_ne!(a, b);
        assert!(a >= 76_561_198_000_000_000);
        assert!(a < 76_561_199_000_000_000);
    }

    #[test]
    fn prepares_isolated_runtime_and_avoids_porthole_port_collision() {
        let temp_root =
            std::env::temp_dir().join(format!("localmulti_sb_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_root);
        let data_root = temp_root.join("data");
        let bridge_src = temp_root.join("bridge_src");
        fs::create_dir_all(&bridge_src).unwrap();
        fs::write(bridge_src.join("steam_api64.dll"), b"MZ_FAKE_BRIDGE_DLL").unwrap();

        let params = SteamBridgeLaunchParams {
            game_id: "steam_5288650".to_string(),
            steam_app_id: Some("5288650".to_string()),
            player_name: "PlayerOne".to_string(),
            instance_id: 1,
            session_role: "client".to_string(),
            host_addr: Some("10.8.0.1:47821".to_string()),
            peer_addrs: vec!["10.8.0.2:47821".to_string(), "10.8.0.1:47821".to_string()],
            extra_broadcast_addrs: vec!["10.8.0.255".to_string()],
            porthole_game_endpoint: Some("127.0.0.1:47584".to_string()),
            custom_game_port: None,
            overlay_enabled: true,
            workshop_packs: Vec::new(),
        };

        let prep = prepare_steam_bridge_runtime(&data_root, &bridge_src, &params).unwrap();
        assert!(prep.steam_api64_path.is_file());
        assert_eq!(prep.listen_port, STEAM_LAN_PORTHOLE_CLIENT_PORT);
        assert!(prep
            .broadcast_targets
            .iter()
            .any(|t| t == "127.0.0.1:47584"));
        assert!(prep.broadcast_ipv4s.contains(&"127.0.0.1".to_string()));
        assert!(prep.broadcast_ipv4s.contains(&"10.8.0.1".to_string()));
        assert!(prep.broadcast_ipv4s.contains(&"10.8.0.255".to_string()));

        let settings = prep.runtime_dir.join("steam_settings");
        assert_eq!(
            fs::read_to_string(settings.join("steam_appid.txt")).unwrap(),
            "5288650"
        );
        let user_ini = fs::read_to_string(settings.join("configs.user.ini")).unwrap();
        assert!(user_ini.contains("account_name=PlayerOne"));
        assert!(user_ini.contains(&format!("account_steamid={}", prep.steam_id64)));
        let main_ini = fs::read_to_string(settings.join("configs.main.ini")).unwrap();
        assert!(main_ini.contains("listen_port=47586"));
        let overlay_ini = fs::read_to_string(settings.join("configs.overlay.ini")).unwrap();
        assert!(overlay_ini.contains("enable_experimental_overlay=1"));
        let broadcasts = fs::read_to_string(settings.join("custom_broadcasts.txt")).unwrap();
        assert!(broadcasts.contains("127.0.0.1:47584"));
        assert!(settings.join("auto_accept_invite.txt").is_file());
        assert!(!settings.join("auto_send_invite.txt").exists());

        let mut joined_params = params.clone();
        joined_params.session_role = "joined".to_string();
        let joined_prep =
            prepare_steam_bridge_runtime(&data_root, &bridge_src, &joined_params).unwrap();
        assert_eq!(joined_prep.listen_port, STEAM_LAN_PORTHOLE_CLIENT_PORT);
        assert!(settings.join("auto_accept_invite.txt").is_file());
        assert!(!settings.join("auto_send_invite.txt").exists());

        let mut host_params = params.clone();
        host_params.session_role = "hosting".to_string();
        prepare_steam_bridge_runtime(&data_root, &bridge_src, &host_params).unwrap();
        assert!(settings.join("auto_send_invite.txt").is_file());
        assert!(!settings.join("auto_accept_invite.txt").exists());

        let mut idle_params = params;
        idle_params.session_role = "idle".to_string();
        prepare_steam_bridge_runtime(&data_root, &bridge_src, &idle_params).unwrap();
        assert!(!settings.join("auto_send_invite.txt").exists());
        assert!(!settings.join("auto_accept_invite.txt").exists());

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn mounts_workshop_pack_and_cleans_junction_without_touching_source() {
        let temp_root =
            std::env::temp_dir().join(format!("localmulti_steam_ws_mount_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_root);
        let data_root = temp_root.join("data");
        let bridge_src = temp_root.join("bridge_src");
        let pack_src = temp_root.join("steam_ws").join("3813990972");
        fs::create_dir_all(&bridge_src).unwrap();
        fs::create_dir_all(&pack_src).unwrap();
        fs::write(bridge_src.join("steam_api64.dll"), vec![0x4Du8; 64]).unwrap();
        fs::write(pack_src.join("sample.mp3"), b"audio-bytes").unwrap();

        let params = SteamBridgeLaunchParams {
            game_id: "dub_test".to_string(),
            steam_app_id: Some("5020310".to_string()),
            player_name: "Host".to_string(),
            instance_id: 1,
            session_role: "hosting".to_string(),
            host_addr: None,
            peer_addrs: Vec::new(),
            extra_broadcast_addrs: Vec::new(),
            porthole_game_endpoint: None,
            custom_game_port: None,
            overlay_enabled: false,
            workshop_packs: vec![WorkshopMount {
                workshop_id: "3813990972".to_string(),
                title: "Мы один человек".to_string(),
                source_dir: pack_src.clone(),
                total_size_bytes: 11,
                time_updated: 1_700_000_000,
            }],
        };

        let prep = prepare_steam_bridge_runtime(&data_root, &bridge_src, &params).unwrap();
        let settings = prep.runtime_dir.join("steam_settings");
        let mods_json = fs::read_to_string(settings.join("mods.json")).unwrap();
        assert!(mods_json.contains("\"3813990972\""));
        assert!(mods_json.contains("Мы один человек"));
        let parsed: serde_json::Value = serde_json::from_str(&mods_json).unwrap();
        assert_eq!(parsed["3813990972"]["steam_id_owner"], 0);
        assert_eq!(parsed["3813990972"]["primary_filesize"], 11);
        assert_eq!(
            parsed["3813990972"]["path"].as_str(),
            Some(pack_src.to_string_lossy().as_ref())
        );

        // Clear workshop packs and re-prepare: source directory must stay intact.
        let mut empty_params = params;
        empty_params.workshop_packs.clear();
        prepare_steam_bridge_runtime(&data_root, &bridge_src, &empty_params).unwrap();
        assert!(!settings.join("mods.json").exists());
        assert!(pack_src.join("sample.mp3").is_file());

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn selects_gbe_win_release_asset_and_rejects_untrusted_urls() {
        assert!(validate_github_release_url(
            "https://github.com/Detanup01/gbe_fork/releases/download/v1/emu-win-release.7z"
        )
        .is_ok());
        assert!(
            validate_github_release_url("https://objects.githubusercontent.com/some/file.7z")
                .is_ok()
        );
        assert!(validate_github_release_url("http://github.com/file.7z").is_err());
        assert!(validate_github_release_url("https://github.com@evil.example/file.7z").is_err());
        assert!(validate_github_release_url("https://evil.example/emu-win-release.7z").is_err());

        let sample = r#"{
            "tag_name": "release-2026-01",
            "assets": [
                {
                    "name": "emu-linux-release.tar.bz2",
                    "browser_download_url": "https://github.com/Detanup01/gbe_fork/releases/download/release-2026-01/emu-linux-release.tar.bz2"
                },
                {
                    "name": "emu-win-release-untrusted.7z",
                    "browser_download_url": "https://untrusted.example/emu-win-release.7z"
                },
                {
                    "name": "emu-win-release.7z",
                    "browser_download_url": "https://github.com/Detanup01/gbe_fork/releases/download/release-2026-01/emu-win-release.7z"
                }
            ]
        }"#;

        let (tag, name, url) = select_gbe_release_asset(sample).unwrap();
        assert_eq!(tag, "release-2026-01");
        assert_eq!(name, "emu-win-release.7z");
        assert!(url.starts_with("https://github.com/"));
    }

    #[test]
    fn finds_experimental_dlls_preferentially_over_regular() {
        let temp_root =
            std::env::temp_dir().join(format!("localmulti_gbe_extract_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_root);

        let reg64 = temp_root.join("release/regular/x64");
        let exp64 = temp_root.join("release/experimental/x64");
        let exp86 = temp_root.join("release/experimental/x86");
        fs::create_dir_all(&reg64).unwrap();
        fs::create_dir_all(&exp64).unwrap();
        fs::create_dir_all(&exp86).unwrap();

        let mut fake_dll = vec![0u8; 40 * 1024];
        fake_dll[0] = b'M';
        fake_dll[1] = b'Z';

        fs::write(reg64.join("steam_api64.dll"), &fake_dll).unwrap();
        fs::write(exp64.join("steam_api64.dll"), &fake_dll).unwrap();
        fs::write(exp86.join("steam_api.dll"), &fake_dll).unwrap();

        let (api64, api32, variant) = find_extracted_steam_dlls(&temp_root).unwrap();
        assert!(api64
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("experimental"));
        assert!(api32
            .unwrap()
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("experimental"));
        assert!(variant.contains("experimental"));

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn imports_steam_bridge_directly_from_dll_file() {
        let temp_root =
            std::env::temp_dir().join(format!("localmulti_dll_imp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_root);
        let data_root = temp_root.join("data");
        let bridge_dir = temp_root.join("bridge_dst");
        fs::create_dir_all(&temp_root).unwrap();

        let src_dll = temp_root.join("steam_api64.dll");
        let mut fake_dll = vec![0u8; 40 * 1024];
        fake_dll[0] = b'M';
        fake_dll[1] = b'Z';
        fs::write(&src_dll, &fake_dll).unwrap();

        let res = import_steam_bridge_from_path(&data_root, &bridge_dir, &src_dll).unwrap();
        assert_eq!(res.installed_files, vec!["steam_api64.dll".to_string()]);
        assert!(bridge_dir.join("steam_api64.dll").is_file());

        let _ = fs::remove_dir_all(&temp_root);
    }

    fn build_minimal_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();
        for &(name, data) in entries {
            let local_off = out.len() as u32;
            let name_bytes = name.as_bytes();
            let size = data.len() as u32;
            out.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // Store
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            cd.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&size.to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_off.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }
        let cd_off = out.len() as u32;
        let cd_size = cd.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_off.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn extracts_zip_in_pure_rust_and_rejects_traversal() {
        let temp_root =
            std::env::temp_dir().join(format!("localmulti_zip_rs_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_root);
        fs::create_dir_all(&temp_root).unwrap();

        let good_zip = temp_root.join("good.zip");
        let out_dir = temp_root.join("out");
        fs::write(
            &good_zip,
            build_minimal_zip(&[("release/experimental/x64/steam_api64.dll", b"MZ_TEST")]),
        )
        .unwrap();
        let cnt = extract_zip_pure_rust(&good_zip, &out_dir).unwrap();
        assert_eq!(cnt, 1);
        assert_eq!(
            fs::read(out_dir.join("release/experimental/x64/steam_api64.dll")).unwrap(),
            b"MZ_TEST"
        );

        let bad_zip = temp_root.join("evil.zip");
        fs::write(&bad_zip, build_minimal_zip(&[("../evil.dll", b"MZ")])).unwrap();
        assert!(extract_zip_pure_rust(&bad_zip, &out_dir).is_err());
        assert!(extract_archive_to_dir(&bad_zip, "evil.zip", &out_dir).is_err());

        // Deflate ZIP bomb: header lies uncompressed size is 16 bytes, actual Deflate output is 4096 bytes.
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut encoder, &vec![b'A'; 4096]).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut bomb = Vec::new();
        let mut cd = Vec::new();
        let fname = b"bomb.bin";
        let comp_sz = compressed.len() as u32;
        bomb.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        bomb.extend_from_slice(&20u16.to_le_bytes());
        bomb.extend_from_slice(&0u16.to_le_bytes());
        bomb.extend_from_slice(&8u16.to_le_bytes()); // Deflate
        bomb.extend_from_slice(&0u32.to_le_bytes());
        bomb.extend_from_slice(&0u32.to_le_bytes());
        bomb.extend_from_slice(&comp_sz.to_le_bytes());
        bomb.extend_from_slice(&16u32.to_le_bytes()); // spoofed small uncomp_size
        bomb.extend_from_slice(&(fname.len() as u16).to_le_bytes());
        bomb.extend_from_slice(&0u16.to_le_bytes());
        bomb.extend_from_slice(fname);
        bomb.extend_from_slice(&compressed);
        cd.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&8u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&comp_sz.to_le_bytes());
        cd.extend_from_slice(&16u32.to_le_bytes());
        cd.extend_from_slice(&(fname.len() as u16).to_le_bytes());
        cd.extend_from_slice(&[0u8; 12]);
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(fname);
        let cd_off = bomb.len() as u32;
        let cd_sz = cd.len() as u32;
        bomb.extend_from_slice(&cd);
        bomb.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06, 0, 0, 0, 0]);
        bomb.extend_from_slice(&1u16.to_le_bytes());
        bomb.extend_from_slice(&1u16.to_le_bytes());
        bomb.extend_from_slice(&cd_sz.to_le_bytes());
        bomb.extend_from_slice(&cd_off.to_le_bytes());
        bomb.extend_from_slice(&0u16.to_le_bytes());

        let bomb_zip = temp_root.join("bomb.zip");
        fs::write(&bomb_zip, bomb).unwrap();
        let bomb_err = extract_zip_pure_rust_with_budget(&bomb_zip, &out_dir, 1024).unwrap_err();
        assert!(bomb_err.contains("ZIP-бомба"));

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn parses_github_web_release_tag_and_expanded_assets() {
        let html = r#"
            <link rel="canonical" href="https://github.com/Detanup01/gbe_fork/releases/tag/release-2026_09_27" />
            <a href="/Detanup01/gbe_fork/releases/expanded_assets/release-2026_09_27">Assets</a>
        "#;
        let tag = parse_github_release_tag(html, "Detanup01/gbe_fork").unwrap();
        assert_eq!(tag, "release-2026_09_27");

        let expanded = r#"
            <a href="/Detanup01/gbe_fork/releases/download/release-2026_09_27/emu-win-release-vs22.7z">win</a>
            <a href="/Detanup01/gbe_fork/releases/download/release-2026_09_27/emu-linux-release.tar.bz2">linux</a>
        "#;
        let assets = parse_github_expanded_assets(expanded, "Detanup01/gbe_fork");
        assert_eq!(assets.len(), 2);
        let rel = GitHubWebRelease {
            tag_name: tag,
            html_url: "https://github.com/Detanup01/gbe_fork/releases/tag/release-2026_09_27"
                .to_string(),
            assets,
        };
        let picked = select_best_gbe_web_asset(&rel).unwrap();
        assert_eq!(picked.1, "emu-win-release-vs22.7z");
        assert_eq!(
            picked.2,
            "https://github.com/Detanup01/gbe_fork/releases/download/release-2026_09_27/emu-win-release-vs22.7z"
        );
    }

    #[test]
    fn rejects_unsafe_archive_paths_and_invalid_7z_without_fallback() {
        assert!(safe_zip_rel_path("../evil.dll").is_err());
        assert!(safe_zip_rel_path("dir/file.dll:ads").is_err());
        assert!(safe_zip_rel_path("CON.txt").is_err());
        assert!(safe_zip_rel_path("bad\u{0}name.dll").is_err());
        assert!(safe_zip_rel_path("trail.").is_err());
        assert!(safe_zip_rel_path("ok/steam_api64.dll").unwrap().is_some());

        let root = std::env::temp_dir().join(format!("lm_bad_7z_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let fake_7z = root.join("bad.7z");
        fs::write(&fake_7z, [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C, 0x00, 0x01]).unwrap();
        let out_dir = root.join("out");
        assert!(extract_archive_to_dir(&fake_7z, "bad.7z", &out_dir).is_err());
        assert!(!out_dir.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
