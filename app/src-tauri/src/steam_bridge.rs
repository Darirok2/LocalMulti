use serde::Serialize;
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const GBE_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/Detanup01/gbe_fork/releases/latest";
const MIN_VALID_DLL_BYTES: u64 = 32 * 1024;
const MAX_VALID_DLL_BYTES: u64 = 64 * 1024 * 1024;

pub const STEAM_LAN_DEFAULT_PORT: u16 = 47584;
pub const STEAM_LAN_PORTHOLE_CLIENT_PORT: u16 = 47586;

#[derive(Debug, Clone)]
pub struct SteamBridgeLaunchParams {
    pub game_id: String,
    pub steam_app_id: Option<String>,
    pub player_name: String,
    pub instance_id: u32,
    pub session_role: String,
    pub host_addr: Option<String>,
    pub peer_addrs: Vec<String>,
    pub porthole_game_endpoint: Option<String>,
    pub custom_game_port: Option<u16>,
    pub overlay_enabled: bool,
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

/// Collects deduplicated broadcast targets and IPv4 addresses from room peers and Porthole endpoints.
pub fn collect_broadcast_lists(
    host_addr: Option<&str>,
    peer_addrs: &[String],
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
    let listen_port = if params.session_role == "client" && params.porthole_game_endpoint.is_some()
    {
        if base_port == STEAM_LAN_PORTHOLE_CLIENT_PORT {
            base_port.saturating_add(1)
        } else {
            STEAM_LAN_PORTHOLE_CLIENT_PORT
        }
    } else {
        base_port
    };

    let (broadcast_targets, broadcast_ipv4s) = collect_broadcast_lists(
        params.host_addr.as_deref(),
        &params.peer_addrs,
        params.porthole_game_endpoint.as_deref(),
    );

    let effective_name = if params.player_name.trim().is_empty() {
        "Player".to_string()
    } else if params.instance_id > 1 {
        format!("{}_{}", params.player_name.trim(), params.instance_id)
    } else {
        params.player_name.trim().to_string()
    };
    let steam_id64 = deterministic_steam_id64(&effective_name, params.instance_id);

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
        "[main::connectivity]\nlisten_port={listen_port}\ndisable_networking=0\ndisable_lan_only=0\n"
    );
    fs::write(settings_dir.join("configs.main.ini"), main_ini)
        .map_err(|e| format!("Ошибка записи configs.main.ini: {e}"))?;

    let overlay_flag = if params.overlay_enabled { 1 } else { 0 };
    let overlay_ini = format!("[overlay::general]\nenable_experimental_overlay={overlay_flag}\n");
    fs::write(settings_dir.join("configs.overlay.ini"), overlay_ini)
        .map_err(|e| format!("Ошибка записи configs.overlay.ini: {e}"))?;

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

fn sanitize_archive_name(raw: &str) -> String {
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

pub(crate) fn extract_archive_to_dir(
    archive_path: &Path,
    asset_name: &str,
    extract_dir: &Path,
) -> Result<(), String> {
    fs::create_dir_all(extract_dir)
        .map_err(|e| format!("Не удалось создать папку распаковки: {e}"))?;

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
        let is_zip = asset_name.to_ascii_lowercase().ends_with(".zip");
        if is_zip {
            let ps = system32_tool(r"WindowsPowerShell\v1.0\powershell.exe");
            let mut ps_cmd = Command::new(ps);
            ps_cmd.args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                    archive_path.to_string_lossy().replace('\'', "''"),
                    extract_dir.to_string_lossy().replace('\'', "''")
                ),
            ]);
            #[cfg(windows)]
            ps_cmd.creation_flags(CREATE_NO_WINDOW);
            let ps_out = ps_cmd
                .output()
                .map_err(|e| format!("Не удалось распаковать ZIP через PowerShell: {e}"))?;
            if !ps_out.status.success() {
                let err_tail = String::from_utf8_lossy(&tar_out.stderr).trim().to_string();
                return Err(format!("Ошибка распаковки архива {asset_name}: {err_tail}"));
            }
        } else {
            let err_tail = String::from_utf8_lossy(&tar_out.stderr).trim().to_string();
            return Err(format!("Ошибка распаковки {asset_name}: {err_tail}"));
        }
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

/// Downloads the latest official `Detanup01/gbe_fork` Windows release from GitHub via native
/// Rust WinHTTP, extracts `steam_api64.dll` / `steam_api.dll` into `steam_bridge_dir`, and cleans temp files.
pub fn install_gbe_fork_steam_bridge(
    data_root: &Path,
    steam_bridge_dir: &Path,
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

    let meta_bytes = crate::http_client::https_get_bytes(
        GBE_LATEST_RELEASE_API,
        2 * 1024 * 1024,
        Some("application/vnd.github+json"),
    )?;
    let release_json = String::from_utf8_lossy(&meta_bytes);
    let (tag_name, asset_name, download_url) = select_gbe_release_asset(&release_json)?;
    validate_github_release_url(&download_url)?;

    let archive_path = tmp_root.join(sanitize_archive_name(&asset_name));
    crate::http_client::https_download_to_file(&download_url, &archive_path, 128 * 1024 * 1024)?;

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
            porthole_game_endpoint: Some("127.0.0.1:47584".to_string()),
            custom_game_port: None,
            overlay_enabled: true,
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
}
