mod achievements;
mod av_exclusions;
mod cloud_save_server;
mod console_text;
mod daemon_client;
mod deeplink;
mod diagnostics;
mod eos_bridge;
mod firewall;
mod history;
mod http_client;
mod injector;
mod invite;
mod job_object;
mod mod_loader;
mod network;
mod overlay;
mod plugins;
mod porthole;
mod save_manager;
mod settings;
mod steam_bridge;
mod unity_patcher;
mod updater;
mod workshop;

use localmulti_tunnel::{
    IrohTunnelProvider, TunnelPortSpec, TunnelProto, TunnelProvider, TunnelStatus,
};

use base64::Engine;
use daemon_client::DaemonClient;
use localmulti_protocol::ipc::{IpcCommand, IpcPayload};
use localmulti_protocol::{DaemonStateSnapshot, GameInspection, GameProfile};
use network::{list_network_adapters, NetAdapterOption};
use porthole::{PortholeManager, PortholeStatus};
use serde::Serialize;
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write as IoWrite};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, RunEvent, State, WindowEvent};

const MAX_ARTWORK_BYTES: u64 = 5 * 1024 * 1024;
const GITHUB_REPO_PREFIX: &str = "https://github.com/Darirok2/LocalMulti/";

pub(crate) struct AppState {
    instance_id: u32,
    daemon: Arc<DaemonClient>,
    porthole: Arc<PortholeManager>,
    iroh_tunnel: Arc<IrohTunnelProvider>,
    pending_deep_link: Arc<Mutex<Option<String>>>,
    settings_lock: Arc<Mutex<settings::UiSettings>>,
    minimize_to_tray: Arc<AtomicBool>,
    cloud_save_server: Arc<Mutex<Option<cloud_save_server::LocalCloudSaveServer>>>,
    photon_server: Arc<Mutex<Option<localmulti_photon::LocalPhotonServer>>>,
    allowed_artwork: Arc<Mutex<HashSet<PathBuf>>>,
    known_game_dirs: Arc<Mutex<HashSet<PathBuf>>>,
    cached_update: Arc<Mutex<Option<updater::UpdateCheckResult>>>,
    pub(crate) overlay: Arc<overlay::OverlayManager>,
    pub(crate) plugins: Arc<plugins::AppPlugins>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct GameCrashReport {
    game_id: String,
    game_name: String,
    exit_code: u32,
    elapsed_secs: u64,
    summary: String,
    log_tail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticCheck {
    id: String,
    title: String,
    status: String,
    detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct NetworkDiagnosticsReport {
    checks: Vec<DiagnosticCheck>,
    summary: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PhotonStatusInfo {
    running: bool,
    nameserver_port: u16,
    master_port: u16,
    game_port: u16,
    active_peers: usize,
    active_rooms: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RunningGameStatus {
    game_id: String,
    running: bool,
    pid: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BootstrapInfo {
    instance_id: u32,
    adapters: Vec<NetAdapterOption>,
    state: DaemonStateSnapshot,
    porthole: PortholeStatus,
    bridges: BridgesStatus,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanResponse {
    added_count: usize,
    state: DaemonStateSnapshot,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModSyncResponse {
    synced_files: Vec<String>,
    state: DaemonStateSnapshot,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BridgesStatus {
    bridge_dll_ready: bool,
    bridge_dll_path: Option<String>,
    steam_bridge_dir: String,
    steam_bridge_present: bool,
    eos_bridge_dir: String,
    eos_bridge_present: bool,
    bepinex_loader_dir: String,
    bepinex_loader_present: bool,
}

fn expect_state(payload: Option<IpcPayload>) -> Result<DaemonStateSnapshot, String> {
    match payload {
        Some(IpcPayload::State { state }) => Ok(state),
        _ => Err("Неожиданный ответ от демона (ожидалось состояние)".to_string()),
    }
}

fn find_bridge_dll() -> Option<PathBuf> {
    let dll_name = "localmulti_bridge.dll";
    if let Ok(current_exe) = std::env::current_exe() {
        if let Some(dir) = current_exe.parent() {
            let sibling = dir.join(dll_name);
            if sibling.is_file() {
                return Some(sibling);
            }
            for ancestor in dir.ancestors().take(4) {
                let rel = ancestor.join("target").join("release").join(dll_name);
                if rel.is_file() {
                    return Some(rel);
                }
                let dbg = ancestor.join("target").join("debug").join(dll_name);
                if dbg.is_file() {
                    return Some(dbg);
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let rel = cwd.join("target").join("release").join(dll_name);
        if rel.is_file() {
            return Some(rel);
        }
        let dbg = cwd.join("target").join("debug").join(dll_name);
        if dbg.is_file() {
            return Some(dbg);
        }
    }
    None
}

fn local_data_root() -> PathBuf {
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        if !local_app_data.trim().is_empty() {
            return PathBuf::from(local_app_data).join("LocalMulti");
        }
    }
    PathBuf::from("data")
}

fn compute_bridges_status() -> BridgesStatus {
    let bridge_dll = find_bridge_dll();
    let root = local_data_root().join("bridges");
    let steam_dir = root.join("steamworks");
    let steam_dll = steam_dir.join("steam_api64.dll");
    let eos_dir = root.join("eos");
    let eos_dll = eos_dir.join("EOSSDK-Win64-Shipping.dll");
    let bepinex_dir = local_data_root().join("loaders").join("bepinex");
    BridgesStatus {
        bridge_dll_ready: bridge_dll.is_some(),
        bridge_dll_path: bridge_dll.map(|p| p.to_string_lossy().to_string()),
        steam_bridge_dir: steam_dir.to_string_lossy().to_string(),
        steam_bridge_present: steam_dll.is_file(),
        eos_bridge_dir: eos_dir.to_string_lossy().to_string(),
        eos_bridge_present: eos_bridge::is_valid_eos_dll(&eos_dll).is_ok(),
        bepinex_loader_dir: bepinex_dir.to_string_lossy().to_string(),
        bepinex_loader_present: mod_loader::is_bepinex_loader_present(&local_data_root()),
    }
}

#[tauri::command]
fn get_bootstrap_info(app: State<'_, AppState>) -> Result<BootstrapInfo, String> {
    let adapters = list_network_adapters();
    let payload = app.daemon.send_command(IpcCommand::GetState)?;
    let state = expect_state(payload)?;
    update_artwork_allowlist_from_games(
        &app.allowed_artwork,
        &app.known_game_dirs,
        &state.games,
        true,
    );
    Ok(BootstrapInfo {
        instance_id: app.instance_id,
        adapters,
        state,
        porthole: app.porthole.status(),
        bridges: compute_bridges_status(),
    })
}

#[tauri::command]
fn get_state(app: State<'_, AppState>) -> Result<DaemonStateSnapshot, String> {
    let payload = app.daemon.send_command(IpcCommand::GetState)?;
    let state = expect_state(payload)?;
    update_artwork_allowlist_from_games(
        &app.allowed_artwork,
        &app.known_game_dirs,
        &state.games,
        true,
    );
    Ok(state)
}

#[tauri::command]
fn get_bridges_status() -> BridgesStatus {
    compute_bridges_status()
}

#[tauri::command]
async fn pick_game_folder() -> Option<String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(|| {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let ps = network::powershell_path();
            let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description = 'Выберите папку игры или библиотеку с играми'; $d.UseDescriptionForTitle = $true; $d.ShowNewFolderButton = $false; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.SelectedPath }";
            let out = Command::new(ps)
                .args(["-NoProfile", "-STA", "-Command", script])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if path.is_empty() {
                None
            } else {
                Some(path)
            }
        })
        .await
        .ok()
        .flatten()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[tauri::command]
async fn pick_bridge_file() -> Option<String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(|| {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let ps = network::powershell_path();
            let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Title = 'Выберите архив (.7z, .zip) или DLL моста (steam_api64.dll / EOSSDK)'; $d.Filter = 'Файлы мостов (*.7z;*.zip;*.dll)|*.7z;*.zip;*.dll|Все файлы (*.*)|*.*'; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.FileName }";
            let out = Command::new(ps)
                .args(["-NoProfile", "-STA", "-Command", script])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if path.is_empty() {
                None
            } else {
                Some(path)
            }
        })
        .await
        .ok()
        .flatten()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[tauri::command]
async fn pick_mod_file() -> Option<String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(|| {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let ps = network::powershell_path();
            let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Title = 'Выберите файл мода (.dll, .zip, .pak)'; $d.Filter = 'Файлы модов (*.dll;*.zip;*.pak;*.json;*.cfg)|*.dll;*.zip;*.pak;*.json;*.cfg|Все файлы (*.*)|*.*'; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.FileName }";
            let out = Command::new(ps)
                .args(["-NoProfile", "-STA", "-Command", script])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if path.is_empty() {
                None
            } else {
                Some(path)
            }
        })
        .await
        .ok()
        .flatten()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[tauri::command]
async fn pick_porthole_exe(app: State<'_, AppState>) -> Result<Option<PortholeStatus>, String> {
    #[cfg(windows)]
    {
        let porthole = Arc::clone(&app.porthole);
        tauri::async_runtime::spawn_blocking(move || {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let ps = network::powershell_path();
            let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Title = 'Укажите porthole.exe'; $d.Filter = 'Porthole CLI (porthole.exe)|porthole.exe|Исполняемые файлы (*.exe)|*.exe'; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.FileName }";
            let out = Command::new(ps)
                .args(["-NoProfile", "-STA", "-Command", script])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| format!("Ошибка диалога выбора файла: {e}"))?;
            if !out.status.success() {
                return Ok(None);
            }
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if path.is_empty() {
                return Ok(None);
            }
            let status = porthole.set_custom_exe(PathBuf::from(path))?;
            Ok(Some(status))
        })
        .await
        .map_err(|e| format!("Ошибка фоновой задачи диалога: {e}"))?
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Ok(None)
    }
}

#[tauri::command]
fn open_folder_in_explorer(path: String) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty()
        || trimmed.contains("://")
        || trimmed.starts_with(r"\\")
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err("Недопустимый путь папки".to_string());
    }
    let p = Path::new(trimmed);
    if p.components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("Недопустимый относительный переход в пути".to_string());
    }

    let data_root = local_data_root();
    let canonical_root = std::fs::canonicalize(&data_root).unwrap_or(data_root);
    let inside_data_root = if let Ok(canon) = std::fs::canonicalize(p) {
        canon.starts_with(&canonical_root)
    } else {
        p.starts_with(&canonical_root) || p.starts_with(local_data_root())
    };

    if inside_data_root {
        std::fs::create_dir_all(p)
            .map_err(|e| format!("Не удалось подготовить папку {}: {e}", p.display()))?;
    } else if !p.is_dir() {
        return Err(format!("Папка не найдена: {}", p.display()));
    }

    #[cfg(windows)]
    {
        let explorer = std::env::var("SystemRoot")
            .map(|r| format!(r"{r}\explorer.exe"))
            .unwrap_or_else(|_| r"C:\Windows\explorer.exe".to_string());
        Command::new(explorer)
            .arg(p)
            .spawn()
            .map_err(|e| format!("Не удалось открыть Проводник: {e}"))?;
    }
    Ok(())
}

fn collect_inspection_artwork_paths(
    insp: &GameInspection,
    out_art: &mut HashSet<PathBuf>,
    out_dirs: &mut HashSet<PathBuf>,
) {
    if let Ok(canon_dir) = std::fs::canonicalize(&insp.game_dir) {
        out_dirs.insert(canon_dir);
    }
    for candidate in [
        insp.artwork.capsule_path.as_deref(),
        insp.artwork.header_path.as_deref(),
        insp.artwork.hero_path.as_deref(),
        insp.artwork.logo_path.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(canon_art) = std::fs::canonicalize(candidate) {
            out_art.insert(canon_art);
        }
    }
}

fn collect_game_artwork_paths(
    game: &GameProfile,
    out_art: &mut HashSet<PathBuf>,
    out_dirs: &mut HashSet<PathBuf>,
) {
    collect_inspection_artwork_paths(&game.inspection, out_art, out_dirs);
}

fn update_artwork_allowlist_from_games(
    artwork_cache: &Arc<Mutex<HashSet<PathBuf>>>,
    game_dirs_cache: &Arc<Mutex<HashSet<PathBuf>>>,
    games: &[GameProfile],
    replace: bool,
) {
    let mut new_art = HashSet::new();
    let mut new_dirs = HashSet::new();
    for g in games {
        collect_game_artwork_paths(g, &mut new_art, &mut new_dirs);
    }
    let mut art_guard = artwork_cache.lock().unwrap_or_else(|e| e.into_inner());
    let mut dir_guard = game_dirs_cache.lock().unwrap_or_else(|e| e.into_inner());
    if replace {
        *art_guard = new_art;
        *dir_guard = new_dirs;
    } else {
        art_guard.extend(new_art);
        dir_guard.extend(new_dirs);
    }
}

fn update_artwork_allowlist_from_inspection(
    artwork_cache: &Arc<Mutex<HashSet<PathBuf>>>,
    game_dirs_cache: &Arc<Mutex<HashSet<PathBuf>>>,
    insp: &GameInspection,
) {
    let mut new_art = HashSet::new();
    let mut new_dirs = HashSet::new();
    collect_inspection_artwork_paths(insp, &mut new_art, &mut new_dirs);
    artwork_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(new_art);
    game_dirs_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(new_dirs);
}

fn is_artwork_path_allowed(
    canon_art: &Path,
    data_root_canon: &Path,
    allowed_art: &HashSet<PathBuf>,
    known_dirs: &HashSet<PathBuf>,
) -> bool {
    canon_art.starts_with(data_root_canon)
        || allowed_art.contains(canon_art)
        || known_dirs.iter().any(|gd| canon_art.starts_with(gd))
}

#[tauri::command]
async fn read_artwork_data_url(app: State<'_, AppState>, path: String) -> Result<String, String> {
    let daemon = Arc::clone(&app.daemon);
    let artwork_cache = Arc::clone(&app.allowed_artwork);
    let game_dirs_cache = Arc::clone(&app.known_game_dirs);

    tauri::async_runtime::spawn_blocking(move || {
        let p = Path::new(&path);
        let meta = std::fs::symlink_metadata(p).map_err(|e| format!("Обложка недоступна: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("Недопустимый файл обложки".to_string());
        }
        if meta.len() > MAX_ARTWORK_BYTES {
            return Err("Файл обложки превышает 5 MiB".to_string());
        }

        let canon_art = std::fs::canonicalize(p)
            .map_err(|e| format!("Не удалось разрешить путь обложки: {e}"))?;
        let data_root_canon =
            std::fs::canonicalize(local_data_root()).unwrap_or_else(|_| local_data_root());

        let mut allowed = {
            let art_guard = artwork_cache.lock().unwrap_or_else(|e| e.into_inner());
            let dir_guard = game_dirs_cache.lock().unwrap_or_else(|e| e.into_inner());
            is_artwork_path_allowed(&canon_art, &data_root_canon, &art_guard, &dir_guard)
        };

        if !allowed {
            let state = expect_state(daemon.send_command(IpcCommand::GetState)?)?;
            update_artwork_allowlist_from_games(
                &artwork_cache,
                &game_dirs_cache,
                &state.games,
                true,
            );
            let art_guard = artwork_cache.lock().unwrap_or_else(|e| e.into_inner());
            let dir_guard = game_dirs_cache.lock().unwrap_or_else(|e| e.into_inner());
            allowed = is_artwork_path_allowed(&canon_art, &data_root_canon, &art_guard, &dir_guard);
        }

        if !allowed {
            return Err(
                "Чтение изображений вне каталогов игр и данных LocalMulti запрещено".to_string(),
            );
        }

        let ext = canon_art
            .extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        let mime = match ext.as_str() {
            "jpg" | "jpeg" => "image/jpeg",
            "png" => "image/png",
            "webp" => "image/webp",
            _ => return Err("Неподдерживаемый формат обложки".to_string()),
        };
        let mut file =
            std::fs::File::open(&canon_art).map_err(|e| format!("Ошибка чтения обложки: {e}"))?;
        let mut bytes = Vec::new();
        let mut limited = std::io::Read::take(&mut file, MAX_ARTWORK_BYTES.saturating_add(1));
        std::io::Read::read_to_end(&mut limited, &mut bytes)
            .map_err(|e| format!("Ошибка чтения обложки: {e}"))?;
        if (bytes.len() as u64) > MAX_ARTWORK_BYTES {
            return Err("Файл обложки превышает допустимый размер".to_string());
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        Ok(format!("data:{mime};base64,{encoded}"))
    })
    .await
    .map_err(|e| format!("Ошибка фонового чтения обложки: {e}"))?
}

#[tauri::command]
fn inspect_game(app: State<'_, AppState>, game_dir: String) -> Result<GameInspection, String> {
    let payload = app
        .daemon
        .send_command(IpcCommand::InspectGame { game_dir })?;
    match payload {
        Some(IpcPayload::Inspection { inspection }) => {
            update_artwork_allowlist_from_inspection(
                &app.allowed_artwork,
                &app.known_game_dirs,
                &inspection,
            );
            Ok(inspection)
        }
        _ => Err("Неожиданный ответ инспектора игры".to_string()),
    }
}

#[tauri::command]
fn add_game(app: State<'_, AppState>, game_dir: String) -> Result<GameProfile, String> {
    let payload = app.daemon.send_command(IpcCommand::AddGame { game_dir })?;
    match payload {
        Some(IpcPayload::GameAdded { game }) => {
            update_artwork_allowlist_from_games(
                &app.allowed_artwork,
                &app.known_game_dirs,
                std::slice::from_ref(&game),
                false,
            );
            Ok(game)
        }
        _ => Err("Неожиданный ответ при добавлении игры".to_string()),
    }
}

#[tauri::command]
async fn scan_directory(
    app: State<'_, AppState>,
    root_dir: String,
    max_depth: Option<u8>,
) -> Result<ScanResponse, String> {
    let daemon = Arc::clone(&app.daemon);
    let artwork_cache = Arc::clone(&app.allowed_artwork);
    let game_dirs_cache = Arc::clone(&app.known_game_dirs);
    tauri::async_runtime::spawn_blocking(move || {
        let payload = daemon.send_command(IpcCommand::ScanDirectory {
            root_dir,
            max_depth: max_depth.unwrap_or(3),
        })?;
        match payload {
            Some(IpcPayload::ScanResult { added_count, state }) => {
                update_artwork_allowlist_from_games(
                    &artwork_cache,
                    &game_dirs_cache,
                    &state.games,
                    true,
                );
                Ok(ScanResponse {
                    added_count,
                    state: *state,
                })
            }
            _ => Err("Неожиданный ответ сканера директорий".to_string()),
        }
    })
    .await
    .map_err(|e| format!("Ошибка фонового сканирования: {e}"))?
}

#[tauri::command]
async fn auto_discover_store_games(app: State<'_, AppState>) -> Result<ScanResponse, String> {
    let daemon = Arc::clone(&app.daemon);
    let artwork_cache = Arc::clone(&app.allowed_artwork);
    let game_dirs_cache = Arc::clone(&app.known_game_dirs);
    tauri::async_runtime::spawn_blocking(move || {
        let payload = daemon.send_command(IpcCommand::AutoDiscoverStoreGames)?;
        match payload {
            Some(IpcPayload::ScanResult { added_count, state }) => {
                update_artwork_allowlist_from_games(
                    &artwork_cache,
                    &game_dirs_cache,
                    &state.games,
                    true,
                );
                Ok(ScanResponse {
                    added_count,
                    state: *state,
                })
            }
            _ => Err("Неожиданный ответ автопоиска игр из магазинов".to_string()),
        }
    })
    .await
    .map_err(|e| format!("Ошибка фонового автопоиска: {e}"))?
}

#[tauri::command]
fn import_mod(
    app: State<'_, AppState>,
    game_id: String,
    file_path: String,
) -> Result<GameProfile, String> {
    let payload = app
        .daemon
        .send_command(IpcCommand::ImportMod { game_id, file_path })?;
    match payload {
        Some(IpcPayload::GameAdded { game }) => Ok(game),
        _ => Err("Неожиданный ответ при импорте мода".to_string()),
    }
}

#[tauri::command]
async fn sync_mods_from_host(app: State<'_, AppState>) -> Result<ModSyncResponse, String> {
    let daemon = Arc::clone(&app.daemon);
    tauri::async_runtime::spawn_blocking(move || {
        let payload = daemon.send_command(IpcCommand::SyncModsFromHost)?;
        match payload {
            Some(IpcPayload::ModSyncResult {
                synced_files,
                state,
            }) => Ok(ModSyncResponse {
                synced_files,
                state: *state,
            }),
            _ => Err("Неожиданный ответ при синхронизации модов".to_string()),
        }
    })
    .await
    .map_err(|e| format!("Ошибка фоновой синхронизации модов: {e}"))?
}

#[tauri::command]
fn get_mod_library_dir(app: State<'_, AppState>, game_id: String) -> Result<String, String> {
    let payload = app
        .daemon
        .send_command(IpcCommand::GetModLibraryDir { game_id })?;
    match payload {
        Some(IpcPayload::PathValue { path }) => Ok(path),
        _ => Err("Неожиданный ответ при получении папки модов".to_string()),
    }
}

#[tauri::command]
fn remove_game(app: State<'_, AppState>, game_id: String) -> Result<DaemonStateSnapshot, String> {
    let payload = app
        .daemon
        .send_command(IpcCommand::RemoveGame { game_id })?;
    let state = expect_state(payload)?;
    update_artwork_allowlist_from_games(
        &app.allowed_artwork,
        &app.known_game_dirs,
        &state.games,
        true,
    );
    Ok(state)
}

#[tauri::command]
fn set_profile(
    app: State<'_, AppState>,
    player_name: String,
    bind_ip: String,
    broadcast_addrs: Vec<String>,
    local_loopback_discovery: bool,
) -> Result<DaemonStateSnapshot, String> {
    let payload = app.daemon.send_command(IpcCommand::SetProfile {
        player_name,
        bind_ip,
        broadcast_addrs,
        local_loopback_discovery,
    })?;
    expect_state(payload)
}

fn publish_one_bridge(
    daemon: &DaemonClient,
    kind: &str,
    src_dir: &Path,
    marker_file: &str,
    bundle_name: &str,
    variant: &str,
) -> Option<DaemonStateSnapshot> {
    if !src_dir.join(marker_file).is_file() {
        return None;
    }
    let tmp_dir = local_data_root().join("tmp");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let bundle_path = tmp_dir.join(bundle_name);
    save_manager::pack_snapshot_to_bundle(src_dir, &bundle_path).ok()?;
    let payload = daemon
        .send_command(IpcCommand::PublishSharedBridge {
            kind: kind.to_string(),
            bundle_path: bundle_path.to_string_lossy().to_string(),
            variant: variant.to_string(),
        })
        .ok()?;
    expect_state(payload).ok()
}

fn publish_host_bridges_if_ready_with_daemon(daemon: &DaemonClient) -> Option<DaemonStateSnapshot> {
    let root = local_data_root();
    let mut latest = None;
    if let Some(snap) = publish_one_bridge(
        daemon,
        "steam",
        &root.join("bridges").join("steamworks"),
        "steam_api64.dll",
        "shared_steam_bridge.lmbridge",
        "Steam LAN-мост",
    ) {
        latest = Some(snap);
    }
    let eos_dir = root.join("bridges").join("eos");
    let eos_dll = eos_dir.join("EOSSDK-Win64-Shipping.dll");
    if eos_bridge::is_valid_eos_dll(&eos_dll).is_ok() {
        if let Some(snap) = publish_one_bridge(
            daemon,
            "eos",
            &eos_dir,
            "EOSSDK-Win64-Shipping.dll",
            "shared_eos_bridge.lmbridge",
            "EOS LAN-мост",
        ) {
            latest = Some(snap);
        }
    }
    if let Some(snap) = publish_one_bridge(
        daemon,
        "bepinex",
        &root.join("loaders").join("bepinex"),
        "winhttp.dll",
        "shared_bepinex_loader.lmbridge",
        "BepInEx Zero-Overwrite",
    ) {
        latest = Some(snap);
    }
    latest
}

fn publish_host_bridges_if_ready(app: &AppState) -> Option<DaemonStateSnapshot> {
    publish_host_bridges_if_ready_with_daemon(&app.daemon)
}

fn publish_host_bridges_async(daemon: Arc<DaemonClient>) {
    tauri::async_runtime::spawn_blocking(move || {
        let _ = publish_host_bridges_if_ready_with_daemon(&daemon);
    });
}

fn game_uses_photon(snapshot: &DaemonStateSnapshot, game_id: &str) -> bool {
    snapshot.games.iter().any(|g| {
        g.id == game_id
            && (g
                .inspection
                .networking_stack
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("photon"))
                || g.inspection
                    .recommended_mode
                    .to_ascii_lowercase()
                    .contains("photon"))
    })
}

fn ensure_photon_server_for_game(
    app: &AppState,
    snapshot: &DaemonStateSnapshot,
    game_id: &str,
) -> Result<(), String> {
    let mut guard = app.photon_server.lock().unwrap_or_else(|e| e.into_inner());
    if !game_uses_photon(snapshot, game_id) {
        if let Some(mut srv) = guard.take() {
            srv.stop();
        }
        return Ok(());
    }
    if guard.is_some() {
        return Ok(());
    }
    let cfg = localmulti_photon::PhotonServerConfig {
        lan_advertise_ip: Some(snapshot.bind_ip.clone())
            .filter(|ip| ip != "0.0.0.0" && !ip.is_empty()),
        ..localmulti_photon::PhotonServerConfig::default()
    };
    let srv = localmulti_photon::LocalPhotonServer::start(cfg).map_err(|e| {
        format!("Не удалось запустить локальный Photon UDP-сервер (порты 5058/5055/5056): {e}")
    })?;
    *guard = Some(srv);
    Ok(())
}

fn stop_photon_server(app: &AppState) {
    let mut guard = app.photon_server.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut srv) = guard.take() {
        srv.stop();
    }
}

#[tauri::command]
fn get_photon_status(app: State<'_, AppState>) -> PhotonStatusInfo {
    if let Ok(guard) = app.photon_server.lock() {
        if let Some(srv) = guard.as_ref() {
            let st = srv.stats();
            return PhotonStatusInfo {
                running: st.running,
                nameserver_port: st.ports.nameserver_port,
                master_port: st.ports.master_port,
                game_port: st.ports.game_port,
                active_peers: st.active_peers,
                active_rooms: st.active_rooms,
            };
        }
    }
    PhotonStatusInfo {
        running: false,
        nameserver_port: localmulti_photon::DEFAULT_NAMESERVER_PORT,
        master_port: localmulti_photon::DEFAULT_MASTER_PORT,
        game_port: localmulti_photon::DEFAULT_GAME_PORT,
        active_peers: 0,
        active_rooms: 0,
    }
}

static HOST_WORKSHOP_WATCHER_GEN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn stop_host_workshop_watcher() {
    HOST_WORKSHOP_WATCHER_GEN.fetch_add(1, Ordering::AcqRel);
}

fn start_host_workshop_watcher(
    daemon: Arc<DaemonClient>,
    data_root: PathBuf,
    game_id: String,
    game_dir: PathBuf,
    app_id: String,
) {
    let gen = HOST_WORKSHOP_WATCHER_GEN.fetch_add(1, Ordering::AcqRel) + 1;
    std::thread::spawn(move || {
        let mut published_sig: Vec<(String, u64, u64)> = Vec::new();
        while HOST_WORKSHOP_WATCHER_GEN.load(Ordering::Acquire) == gen {
            let packs = workshop::discover_workshop_packs(&data_root, &game_dir, &app_id, false);
            let _ = workshop::write_live_workshop_manifest(&data_root, &game_id, &packs, &[], None);
            let sig: Vec<(String, u64, u64)> = packs
                .iter()
                .map(|p| (p.workshop_id.clone(), p.total_size_bytes, p.time_updated))
                .collect();
            if sig != published_sig {
                let _ =
                    workshop::publish_host_workshop_packs(&daemon, &data_root, &game_dir, &app_id);
                published_sig = sig;
            }
            for _ in 0..30 {
                if HOST_WORKSHOP_WATCHER_GEN.load(Ordering::Acquire) != gen {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    });
}

#[tauri::command]
fn host_room(
    app: State<'_, AppState>,
    game_id: String,
    room_name: String,
    max_players: u8,
    session_port: u16,
) -> Result<DaemonStateSnapshot, String> {
    app.porthole.stop();
    app.iroh_tunnel.stop();
    let _ = app
        .daemon
        .send_command(IpcCommand::SetModSyncEndpoint { endpoint: None });
    let payload = app.daemon.send_command(IpcCommand::HostRoom {
        game_id: game_id.clone(),
        room_name,
        max_players,
        session_port,
    })?;
    let initial = expect_state(payload)?;
    ensure_photon_server_for_game(&app, &initial, &game_id)?;
    let updated = publish_host_bridges_if_ready(&app).unwrap_or(initial);
    if let Some(game) = updated.games.iter().find(|g| g.id == game_id) {
        if let Some(app_id) = game.inspection.steam_app_id.clone() {
            let game_dir = PathBuf::from(game.inspection.game_dir.clone());
            let daemon = Arc::clone(&app.daemon);
            let data_root = local_data_root();
            start_host_workshop_watcher(daemon, data_root, game_id.clone(), game_dir, app_id);
        }
    }
    Ok(updated)
}

fn cleanup_shared_bridge_temp_files() {
    let tmp_dir = local_data_root().join("tmp");
    for name in [
        "shared_steam_bridge.lmbridge",
        "shared_eos_bridge.lmbridge",
        "shared_bepinex_loader.lmbridge",
    ] {
        let _ = std::fs::remove_file(tmp_dir.join(name));
    }
}

#[tauri::command]
fn close_room(app: State<'_, AppState>) -> Result<DaemonStateSnapshot, String> {
    stop_host_workshop_watcher();
    stop_photon_server(&app);
    app.porthole.stop();
    app.iroh_tunnel.stop();
    cleanup_shared_bridge_temp_files();
    let _ = app
        .daemon
        .send_command(IpcCommand::SetModSyncEndpoint { endpoint: None });
    let payload = app.daemon.send_command(IpcCommand::CloseRoom)?;
    expect_state(payload)
}

#[tauri::command]
fn join_room(
    app: State<'_, AppState>,
    host_ip: String,
    session_port: u16,
    game_id: String,
) -> Result<DaemonStateSnapshot, String> {
    // Leaving a host session via JoinRoom skips close_room/leave_room, so tear down
    // the local Photon stub here. Keep Porthole when joining a loopback tunnel from
    // porthole_connect.
    stop_photon_server(&app);
    let trimmed = host_ip.trim();
    let via_porthole_tunnel =
        trimmed == "127.0.0.1" || trimmed == "::1" || trimmed.starts_with("127.");
    if !via_porthole_tunnel {
        app.porthole.stop();
        app.iroh_tunnel.stop();
        let _ = app
            .daemon
            .send_command(IpcCommand::SetModSyncEndpoint { endpoint: None });
    }
    let payload = match app.daemon.send_command(IpcCommand::JoinRoom {
        host_ip,
        session_port,
        game_id,
    }) {
        Ok(p) => p,
        Err(err) => {
            app.porthole.stop();
            app.iroh_tunnel.stop();
            return Err(err);
        }
    };
    match expect_state(payload) {
        Ok(snap) => {
            if via_porthole_tunnel {
                let transfer_ep = app
                    .iroh_tunnel
                    .status()
                    .endpoints
                    .get("transfer")
                    .cloned()
                    .or_else(|| app.porthole.status().transfer_endpoint);
                if let Some(ep) = transfer_ep {
                    let _ = app
                        .daemon
                        .send_command(IpcCommand::SetModSyncEndpoint { endpoint: Some(ep) });
                }
            }
            Ok(snap)
        }
        Err(err) => {
            app.porthole.stop();
            app.iroh_tunnel.stop();
            Err(err)
        }
    }
}

#[tauri::command]
fn leave_room(app: State<'_, AppState>) -> Result<DaemonStateSnapshot, String> {
    stop_host_workshop_watcher();
    stop_photon_server(&app);
    app.porthole.stop();
    app.iroh_tunnel.stop();
    let _ = app
        .daemon
        .send_command(IpcCommand::SetModSyncEndpoint { endpoint: None });
    let payload = app.daemon.send_command(IpcCommand::LeaveRoom)?;
    expect_state(payload)
}

#[tauri::command]
fn refresh_discovery(app: State<'_, AppState>) -> Result<DaemonStateSnapshot, String> {
    let payload = app.daemon.send_command(IpcCommand::RefreshDiscovery)?;
    expect_state(payload)
}

#[tauri::command]
fn get_porthole_status(app: State<'_, AppState>) -> PortholeStatus {
    app.porthole.status()
}

#[tauri::command]
async fn porthole_expose(
    app: State<'_, AppState>,
    port: u16,
    game_port: Option<u16>,
) -> Result<PortholeStatus, String> {
    let photon_active = app
        .photon_server
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false);
    let daemon = Arc::clone(&app.daemon);
    let porthole = Arc::clone(&app.porthole);
    let iroh = Arc::clone(&app.iroh_tunnel);
    tauri::async_runtime::spawn_blocking(move || {
        let _ = iroh.stop();
        // The hosting daemon listens on all interfaces (see SessionManager::host_room), so
        // Porthole must forward to loopback: on Windows a forwarder socket bound to
        // 127.0.0.1 cannot reach an adapter address such as a LAN or Radmin VPN IP.
        // Prefer the port the daemon actually bound over the one the UI requested.
        // Also forward the host TCP mod-sync port so world/bridge/mod downloads work
        // through the tunnel (UDP-only expose left that channel unreachable).
        let hosted = daemon
            .send_command(IpcCommand::GetState)
            .ok()
            .and_then(|p| expect_state(p).ok())
            .filter(|s| s.session.status == "hosting");
        let hosted_port = hosted.as_ref().and_then(|s| s.session.session_port);
        let transfer_port = hosted.as_ref().and_then(|s| s.session.mod_sync_port);
        porthole.expose_udp(
            "127.0.0.1",
            hosted_port.unwrap_or(port),
            game_port,
            transfer_port,
            photon_active,
        )
    })
    .await
    .map_err(|e| format!("Ошибка фонового запуска Porthole: {e}"))?
}

#[tauri::command]
async fn porthole_connect(
    app: State<'_, AppState>,
    share_code: String,
    expected_session_port: Option<u16>,
) -> Result<PortholeStatus, String> {
    let porthole = Arc::clone(&app.porthole);
    let iroh = Arc::clone(&app.iroh_tunnel);
    let daemon = Arc::clone(&app.daemon);
    let status = tauri::async_runtime::spawn_blocking(move || {
        let _ = iroh.stop();
        porthole.connect(&share_code, expected_session_port)
    })
    .await
    .map_err(|e| format!("Ошибка фонового подключения Porthole: {e}"))??;
    // When Porthole remaps the host TCP sync port, downloads must use the local
    // tunnel endpoint rather than host_addr:mod_sync_port from JoinAccepted.
    let _ = daemon.send_command(IpcCommand::SetModSyncEndpoint {
        endpoint: status.transfer_endpoint.clone(),
    });
    Ok(status)
}

#[tauri::command]
fn porthole_stop(app: State<'_, AppState>) -> PortholeStatus {
    app.porthole.stop();
    let _ = app
        .daemon
        .send_command(IpcCommand::SetModSyncEndpoint { endpoint: None });
    app.porthole.status()
}

#[tauri::command]
fn open_porthole_gui(app: State<'_, AppState>) -> Result<(), String> {
    app.porthole.open_gui()
}

#[tauri::command]
fn get_tunnel_status(app: State<'_, AppState>) -> TunnelStatus {
    let iroh = app.iroh_tunnel.status();
    if iroh.active_mode.is_some() {
        return iroh;
    }
    let ph = app.porthole.status();
    if ph.active_mode.is_some() {
        let mut endpoints = std::collections::HashMap::new();
        if let Some(ep) = ph.local_endpoint {
            endpoints.insert("session".to_string(), ep);
        }
        if let Some(ep) = ph.game_endpoint {
            endpoints.insert("game".to_string(), ep);
        }
        if let Some(ep) = ph.transfer_endpoint {
            endpoints.insert("transfer".to_string(), ep);
        }
        return TunnelStatus {
            provider: "porthole".to_string(),
            available: ph.available,
            active_mode: ph.active_mode,
            share_token: ph.share_code,
            connection_kind: Some("relay".to_string()),
            rtt_ms: None,
            endpoints,
        };
    }
    iroh
}

#[tauri::command]
async fn tunnel_expose(
    app: State<'_, AppState>,
    provider: Option<String>,
    port: u16,
    game_port: Option<u16>,
) -> Result<TunnelStatus, String> {
    let kind = provider
        .unwrap_or_else(|| "iroh".to_string())
        .to_ascii_lowercase();
    if kind == "porthole" {
        let ph = porthole_expose(app, port, game_port).await?;
        let mut endpoints = std::collections::HashMap::new();
        if let Some(ep) = ph.local_endpoint {
            endpoints.insert("session".to_string(), ep);
        }
        if let Some(ep) = ph.game_endpoint {
            endpoints.insert("game".to_string(), ep);
        }
        if let Some(ep) = ph.transfer_endpoint {
            endpoints.insert("transfer".to_string(), ep);
        }
        return Ok(TunnelStatus {
            provider: "porthole".to_string(),
            available: ph.available,
            active_mode: ph.active_mode,
            share_token: ph.share_code,
            connection_kind: Some("relay".to_string()),
            rtt_ms: None,
            endpoints,
        });
    }

    let relay_urls = app
        .settings_lock
        .lock()
        .map(|s| s.tunnel_relay_urls.clone())
        .unwrap_or_default();
    app.iroh_tunnel.set_relay_urls(relay_urls);
    app.porthole.stop();

    let daemon = Arc::clone(&app.daemon);
    let iroh = Arc::clone(&app.iroh_tunnel);
    let photon_active = app
        .photon_server
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let hosted = daemon
            .send_command(IpcCommand::GetState)
            .ok()
            .and_then(|p| expect_state(p).ok())
            .filter(|s| s.session.status == "hosting");
        let session_port = hosted
            .as_ref()
            .and_then(|s| s.session.session_port)
            .unwrap_or(port);
        let transfer_port = hosted.as_ref().and_then(|s| s.session.mod_sync_port);
        let effective_game = game_port
            .filter(|&gp| gp >= 1024 && gp != session_port)
            .unwrap_or(steam_bridge::STEAM_LAN_DEFAULT_PORT);

        let mut specs = vec![
            TunnelPortSpec {
                id: "session".to_string(),
                proto: TunnelProto::Udp,
                local_addr: std::net::SocketAddr::from(([127, 0, 0, 1], session_port)),
            },
            TunnelPortSpec {
                id: "game".to_string(),
                proto: TunnelProto::Udp,
                local_addr: std::net::SocketAddr::from(([127, 0, 0, 1], effective_game)),
            },
            TunnelPortSpec {
                id: "game_tcp".to_string(),
                proto: TunnelProto::Tcp,
                local_addr: std::net::SocketAddr::from(([127, 0, 0, 1], effective_game)),
            },
        ];
        if photon_active {
            for (id, ph_port) in [
                ("photon_ns", 5058u16),
                ("photon_ms", 5055u16),
                ("photon_gs", 5056u16),
            ] {
                if ph_port != session_port && ph_port != effective_game {
                    specs.push(TunnelPortSpec {
                        id: id.to_string(),
                        proto: TunnelProto::Udp,
                        local_addr: std::net::SocketAddr::from(([127, 0, 0, 1], ph_port)),
                    });
                }
            }
        }
        if let Some(tp) = transfer_port.filter(|&p| p >= 1024) {
            specs.push(TunnelPortSpec {
                id: "transfer".to_string(),
                proto: TunnelProto::Tcp,
                local_addr: std::net::SocketAddr::from(([127, 0, 0, 1], tp)),
            });
        }
        iroh.expose(&specs)
    })
    .await
    .map_err(|e| format!("Ошибка запуска P2P-туннеля iroh: {e}"))?
}

#[tauri::command]
async fn tunnel_connect(
    app: State<'_, AppState>,
    provider: Option<String>,
    share_token: String,
    expected_session_port: Option<u16>,
) -> Result<TunnelStatus, String> {
    let trimmed = share_token.trim().to_string();
    let is_iroh = provider
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("iroh"))
        || trimmed.starts_with(localmulti_tunnel::ticket::IROH_TICKET_PREFIX);
    if !is_iroh {
        let ph = porthole_connect(app, trimmed, expected_session_port).await?;
        let mut endpoints = std::collections::HashMap::new();
        if let Some(ep) = ph.local_endpoint {
            endpoints.insert("session".to_string(), ep);
        }
        if let Some(ep) = ph.game_endpoint {
            endpoints.insert("game".to_string(), ep);
        }
        if let Some(ep) = ph.transfer_endpoint {
            endpoints.insert("transfer".to_string(), ep);
        }
        return Ok(TunnelStatus {
            provider: "porthole".to_string(),
            available: ph.available,
            active_mode: ph.active_mode,
            share_token: ph.share_code,
            connection_kind: Some("relay".to_string()),
            rtt_ms: None,
            endpoints,
        });
    }

    let relay_urls = app
        .settings_lock
        .lock()
        .map(|s| s.tunnel_relay_urls.clone())
        .unwrap_or_default();
    app.iroh_tunnel.set_relay_urls(relay_urls);
    app.porthole.stop();

    let iroh = Arc::clone(&app.iroh_tunnel);
    let daemon = Arc::clone(&app.daemon);
    let status = tauri::async_runtime::spawn_blocking(move || iroh.connect(&trimmed))
        .await
        .map_err(|e| format!("Ошибка подключения через iroh: {e}"))??;
    let _ = daemon.send_command(IpcCommand::SetModSyncEndpoint {
        endpoint: status.endpoints.get("transfer").cloned(),
    });
    Ok(status)
}

#[tauri::command]
fn tunnel_update_game_port(app: State<'_, AppState>, game_port: u16) -> Result<(), String> {
    app.iroh_tunnel.update_game_port(game_port)
}

#[tauri::command]
fn tunnel_stop(app: State<'_, AppState>) -> TunnelStatus {
    app.porthole.stop();
    let st = app.iroh_tunnel.stop();
    let _ = app
        .daemon
        .send_command(IpcCommand::SetModSyncEndpoint { endpoint: None });
    st
}

#[tauri::command]
async fn install_standalone_porthole(app_handle: tauri::AppHandle) -> Result<String, String> {
    let data_root = local_data_root();
    let emitter = app_handle.clone();
    let path = tauri::async_runtime::spawn_blocking(move || {
        porthole::install_standalone_porthole(&data_root, |msg| {
            let _ = emitter.emit("bridge-download-progress", msg);
        })
    })
    .await
    .map_err(|e| format!("Ошибка фоновой установки standalone Porthole: {e}"))??;
    Ok(path.to_string_lossy().to_string())
}

#[tauri::command]
fn take_pending_deep_link_invite(app: State<'_, AppState>) -> Option<String> {
    app.pending_deep_link.lock().ok().and_then(|mut g| g.take())
}

#[tauri::command]
fn read_clipboard_invite() -> Option<String> {
    deeplink::read_clipboard_invite_code()
}

#[tauri::command]
fn read_clipboard_text() -> Option<String> {
    deeplink::read_clipboard_text()
}

#[tauri::command]
fn write_clipboard_text(text: String) -> Result<(), String> {
    deeplink::write_clipboard_text(&text)
}

#[tauri::command]
fn read_bridge_log() -> Result<String, String> {
    let log_path = local_data_root().join("bridge.log");
    if !log_path.is_file() {
        return Ok(
            "Лог моста (bridge.log) пока не создан — запустите игру в режиме «LAN-мост»."
                .to_string(),
        );
    }
    let bytes = std::fs::read(&log_path)
        .map_err(|e| format!("Не удалось прочитать {}: {e}", log_path.display()))?;
    const MAX_TAIL: usize = 64 * 1024;
    let slice = if bytes.len() > MAX_TAIL {
        &bytes[bytes.len() - MAX_TAIL..]
    } else {
        &bytes
    };
    Ok(String::from_utf8_lossy(slice).into_owned())
}

#[tauri::command]
async fn install_steam_bridge(
    app_handle: tauri::AppHandle,
    app: State<'_, AppState>,
) -> Result<steam_bridge::SteamBridgeInstallResult, String> {
    let emitter = app_handle.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let data_root = local_data_root();
        let steam_dir = data_root.join("bridges").join("steamworks");
        steam_bridge::install_gbe_fork_steam_bridge_with_progress(&data_root, &steam_dir, |msg| {
            let _ = emitter.emit("bridge-download-progress", msg);
        })
    })
    .await
    .map_err(|e| format!("Ошибка фоновой задачи установки Steam-моста: {e}"))??;
    publish_host_bridges_async(Arc::clone(&app.daemon));
    Ok(res)
}

#[tauri::command]
async fn import_steam_bridge(
    app: State<'_, AppState>,
    file_path: String,
) -> Result<steam_bridge::SteamBridgeInstallResult, String> {
    let res = tauri::async_runtime::spawn_blocking(move || {
        let data_root = local_data_root();
        let steam_dir = data_root.join("bridges").join("steamworks");
        steam_bridge::import_steam_bridge_from_path(&data_root, &steam_dir, Path::new(&file_path))
    })
    .await
    .map_err(|e| format!("Ошибка фоновой задачи импорта Steam-моста: {e}"))??;
    publish_host_bridges_async(Arc::clone(&app.daemon));
    Ok(res)
}

fn accept_shared_bridge_bundle<F>(
    daemon: &DaemonClient,
    kind: &str,
    tmp_prefix: &str,
    installer: F,
) -> Result<BridgesStatus, String>
where
    F: FnOnce(&Path, &Path) -> Result<(), String>,
{
    let payload = daemon.send_command(IpcCommand::DownloadSharedBridge {
        kind: kind.to_string(),
    })?;
    let bundle_path = match payload {
        Some(IpcPayload::PathValue { path }) => PathBuf::from(path),
        _ => {
            return Err(format!("Демон не вернул путь к скачанному пакету ({kind})"));
        }
    };

    let data_root = local_data_root();
    let extract_dir = data_root
        .join("tmp")
        .join(format!("{tmp_prefix}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&extract_dir);
    let unpack_res: Result<(), String> = (|| {
        save_manager::unpack_bundle_to_dir(&bundle_path, &extract_dir)?;
        installer(&data_root, &extract_dir)
    })();

    let _ = std::fs::remove_dir_all(&extract_dir);
    let _ = std::fs::remove_file(&bundle_path);
    unpack_res?;
    Ok(compute_bridges_status())
}

#[tauri::command]
async fn accept_shared_steam_bridge(app: State<'_, AppState>) -> Result<BridgesStatus, String> {
    let daemon = Arc::clone(&app.daemon);
    tauri::async_runtime::spawn_blocking(move || {
        accept_shared_bridge_bundle(
            &daemon,
            "steam",
            "steam_bridge_in",
            |data_root, extract_dir| {
                let (api64_src, api32_opt, _) =
                    steam_bridge::find_extracted_steam_dlls(extract_dir)?;
                let steam_dir = data_root.join("bridges").join("steamworks");
                std::fs::create_dir_all(&steam_dir)
                    .map_err(|e| format!("Не удалось создать папку Steam-моста: {e}"))?;
                std::fs::copy(&api64_src, steam_dir.join("steam_api64.dll"))
                    .map_err(|e| format!("Не удалось сохранить steam_api64.dll: {e}"))?;
                if let Some(api32_src) = api32_opt {
                    let _ = std::fs::copy(&api32_src, steam_dir.join("steam_api.dll"));
                }
                Ok(())
            },
        )
    })
    .await
    .map_err(|e| format!("Ошибка фонового принятия Steam-моста: {e}"))?
}

#[tauri::command]
async fn accept_shared_eos_bridge(app: State<'_, AppState>) -> Result<BridgesStatus, String> {
    let daemon = Arc::clone(&app.daemon);
    tauri::async_runtime::spawn_blocking(move || {
        accept_shared_bridge_bundle(&daemon, "eos", "eos_bridge_in", |data_root, extract_dir| {
            let eos_dir = data_root.join("bridges").join("eos");
            let _ = eos_bridge::install_eos_from_extracted(extract_dir, &eos_dir)?;
            Ok(())
        })
    })
    .await
    .map_err(|e| format!("Ошибка фонового принятия EOS-моста: {e}"))?
}

#[tauri::command]
async fn accept_shared_bepinex_loader(app: State<'_, AppState>) -> Result<BridgesStatus, String> {
    let daemon = Arc::clone(&app.daemon);
    tauri::async_runtime::spawn_blocking(move || {
        accept_shared_bridge_bundle(
            &daemon,
            "bepinex",
            "bepinex_in",
            |data_root, extract_dir| {
                let _ = mod_loader::install_bepinex_from_extracted(data_root, extract_dir)?;
                Ok(())
            },
        )
    })
    .await
    .map_err(|e| format!("Ошибка фонового принятия BepInEx: {e}"))?
}

#[tauri::command]
async fn import_eos_bridge(
    app: State<'_, AppState>,
    file_path: String,
) -> Result<eos_bridge::EosBridgeInstallResult, String> {
    let res = tauri::async_runtime::spawn_blocking(move || {
        let data_root = local_data_root();
        let eos_dir = data_root.join("bridges").join("eos");
        eos_bridge::import_eos_bridge_from_path(&data_root, &eos_dir, Path::new(&file_path))
    })
    .await
    .map_err(|e| format!("Ошибка фоновой задачи импорта EOS-моста: {e}"))??;
    publish_host_bridges_async(Arc::clone(&app.daemon));
    Ok(res)
}

fn resolve_unreal_shipping_exe(game_dir: &Path, fallback_exe: &Path) -> PathBuf {
    let mut best: Option<(u64, PathBuf)> = None;
    if let Ok(entries) = std::fs::read_dir(game_dir) {
        for entry in entries.flatten() {
            let sub = entry.path();
            if !sub.is_dir() {
                continue;
            }
            if sub
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("Engine"))
            {
                continue;
            }
            let win64 = sub.join("Binaries").join("Win64");
            if let Ok(bins) = std::fs::read_dir(&win64) {
                for b in bins.flatten() {
                    let bp = b.path();
                    if !bp.is_file() {
                        continue;
                    }
                    if let Some(fname) = bp.file_name().and_then(|s| s.to_str()) {
                        let lower = fname.to_ascii_lowercase();
                        if lower.ends_with("-win64-shipping.exe")
                            || lower.ends_with("-win64-test.exe")
                        {
                            let sz = b.metadata().map(|m| m.len()).unwrap_or(0);
                            if best.as_ref().is_none_or(|(bsz, _)| sz > *bsz) {
                                best = Some((sz, bp));
                            }
                        }
                    }
                }
            }
        }
    }
    best.map(|(_, p)| p)
        .unwrap_or_else(|| fallback_exe.to_path_buf())
}

#[cfg_attr(not(test), allow(dead_code))]
fn parse_semver_triplet(raw: &str) -> Option<(u64, u64, u64)> {
    let clean = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .split('-')
        .next()?;
    let mut parts = clean.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

#[tauri::command]
fn get_ui_settings(app: State<'_, AppState>) -> Result<settings::UiSettings, String> {
    let guard = app
        .settings_lock
        .lock()
        .map_err(|_| "Внутренняя блокировка настроек повреждена".to_string())?;
    Ok(guard.clone())
}

#[tauri::command]
fn send_chat_message(
    app: State<'_, AppState>,
    text: String,
    kind: Option<String>,
) -> Result<DaemonStateSnapshot, String> {
    let payload = app.daemon.send_command(IpcCommand::SendChatMessage {
        text,
        kind: kind.unwrap_or_else(|| "chat".to_string()),
    })?;
    expect_state(payload)
}

#[tauri::command]
async fn get_game_achievements(
    app: State<'_, AppState>,
    game_id: String,
) -> Result<achievements::GameAchievementsSnapshot, String> {
    let daemon = Arc::clone(&app.daemon);
    tauri::async_runtime::spawn_blocking(move || {
        let state = expect_state(daemon.send_command(IpcCommand::GetState)?)?;
        let app_id = state
            .games
            .iter()
            .find(|g| g.id == game_id)
            .and_then(|g| g.inspection.steam_app_id.clone());
        Ok(achievements::load_game_achievements(
            &local_data_root(),
            &game_id,
            app_id.as_deref(),
        ))
    })
    .await
    .map_err(|e| format!("Ошибка загрузки достижений: {e}"))?
}

#[tauri::command]
fn get_overlay_state(app: State<'_, AppState>) -> overlay::OverlayStatePayload {
    app.overlay.state_payload()
}

#[tauri::command]
fn set_overlay_interactive(
    app_handle: tauri::AppHandle,
    app: State<'_, AppState>,
    interactive: bool,
    tab: Option<String>,
    restore_focus: Option<bool>,
) -> Result<overlay::OverlayStatePayload, String> {
    app.overlay.set_interactive_ex(
        &app_handle,
        interactive,
        tab.as_deref(),
        restore_focus.unwrap_or(true),
    )
}

#[tauri::command]
fn trigger_test_overlay_toast(
    app_handle: tauri::AppHandle,
    app: State<'_, AppState>,
) -> Result<(), String> {
    app.overlay.push_toast(
        &app_handle,
        "achievement",
        "Достижение: Проверка оверлея".to_string(),
        "Внешний Rust-оверлей LocalMulti активен без GPU-хуков.".to_string(),
        None,
        None,
        None,
    );
    Ok(())
}

#[tauri::command]
fn get_game_notes(game_id: String) -> Vec<overlay::GameNote> {
    overlay::load_game_notes(&local_data_root(), &game_id)
}

#[tauri::command]
fn save_game_notes(
    app_handle: tauri::AppHandle,
    app: State<'_, AppState>,
    game_id: String,
    notes: Vec<overlay::GameNote>,
) -> Result<Vec<overlay::GameNote>, String> {
    let saved = overlay::save_game_notes(&local_data_root(), &game_id, notes)?;
    app.overlay
        .set_has_pinned_note(&app_handle, saved.iter().any(|n| n.pinned));
    let _ = app_handle.emit("game-notes-updated", &game_id);
    Ok(saved)
}

#[tauri::command]
fn focus_main_window(app_handle: tauri::AppHandle) {
    show_main_window(&app_handle);
}

#[tauri::command]
fn save_ui_settings(
    app_handle: tauri::AppHandle,
    app: State<'_, AppState>,
    new_settings: settings::UiSettings,
) -> Result<settings::UiSettings, String> {
    let saved = settings::save_ui_settings(&local_data_root(), new_settings)?;
    app.minimize_to_tray
        .store(saved.minimize_to_tray, Ordering::Relaxed);
    app.overlay.sync_settings(&saved);
    if let Ok(mut guard) = app.settings_lock.lock() {
        *guard = saved.clone();
    }
    let _ = app_handle.emit("ui-settings-changed", &saved);
    Ok(saved)
}

#[tauri::command]
fn encode_palette_code(palette: settings::CustomPalette) -> Result<String, String> {
    settings::encode_palette_code(&palette)
}

#[tauri::command]
fn decode_palette_code(code: String) -> Result<settings::CustomPalette, String> {
    settings::decode_palette_code(&code)
}

#[tauri::command]
fn encode_invite_code(payload: invite::InvitePayload) -> Result<String, String> {
    invite::encode_invite_code(&payload)
}

#[tauri::command]
fn decode_invite_code(code: String) -> Result<invite::InvitePayload, String> {
    invite::decode_invite_code(&code)
}

fn build_save_status_for_game_parts(
    daemon: &DaemonClient,
    settings_lock: &Mutex<settings::UiSettings>,
    game_id: &str,
) -> Result<
    (
        GameProfile,
        Option<PathBuf>,
        save_manager::SaveStatusResponse,
    ),
    String,
> {
    let state = expect_state(daemon.send_command(IpcCommand::GetState)?)?;
    let game = state
        .games
        .into_iter()
        .find(|g| g.id == game_id)
        .ok_or_else(|| "Выбранная игра не найдена".to_string())?;

    let custom_dir = settings_lock
        .lock()
        .ok()
        .and_then(|s| s.custom_save_dirs.get(game_id).cloned());

    let detected = save_manager::resolve_game_save_dir(
        &game.inspection.game_name,
        &game.inspection.engine,
        Path::new(&game.inspection.game_dir),
        custom_dir.as_deref(),
    );

    let root = local_data_root();
    let snapshots = save_manager::list_save_snapshots(&root, game_id);
    let snapshots_root = save_manager::snapshots_game_root(&root, game_id)
        .to_string_lossy()
        .to_string();

    let resp = save_manager::SaveStatusResponse {
        detected_save_dir: detected.as_ref().map(|p| p.to_string_lossy().to_string()),
        snapshots_root,
        snapshots,
    };
    Ok((game, detected, resp))
}

fn build_save_status_for_game(
    app: &AppState,
    game_id: &str,
) -> Result<
    (
        GameProfile,
        Option<PathBuf>,
        save_manager::SaveStatusResponse,
    ),
    String,
> {
    build_save_status_for_game_parts(&app.daemon, &app.settings_lock, game_id)
}

#[tauri::command]
fn get_save_status(
    app: State<'_, AppState>,
    game_id: String,
) -> Result<save_manager::SaveStatusResponse, String> {
    let (_, _, resp) = build_save_status_for_game(&app, &game_id)?;
    Ok(resp)
}

#[tauri::command]
async fn pick_save_folder(
    app: State<'_, AppState>,
    game_id: String,
) -> Result<Option<save_manager::SaveStatusResponse>, String> {
    #[cfg(windows)]
    {
        let daemon = Arc::clone(&app.daemon);
        let settings_lock = Arc::clone(&app.settings_lock);
        tauri::async_runtime::spawn_blocking(move || {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let (game, _, _) = build_save_status_for_game_parts(&daemon, &settings_lock, &game_id)?;
            let ps = network::powershell_path();
            let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description = 'Выберите папку сохранений игры (вне папки самой игры)'; $d.UseDescriptionForTitle = $true; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.SelectedPath }";
            let out = Command::new(ps)
                .args(["-NoProfile", "-STA", "-Command", script])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .map_err(|e| format!("Ошибка диалога выбора папки: {e}"))?;
            if !out.status.success() {
                return Ok(None);
            }
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if path.is_empty() {
                return Ok(None);
            }
            save_manager::validate_save_dir_safe(
                Path::new(&path),
                Path::new(&game.inspection.game_dir),
            )?;
            let updated_settings = {
                let mut guard = settings_lock
                    .lock()
                    .map_err(|_| "Блокировка настроек".to_string())?;
                guard.custom_save_dirs.insert(game_id.clone(), path);
                guard.clone()
            };
            let saved = settings::save_ui_settings(&local_data_root(), updated_settings)?;
            if let Ok(mut guard) = settings_lock.lock() {
                *guard = saved;
            }
            let (_, _, resp) =
                build_save_status_for_game_parts(&daemon, &settings_lock, &game_id)?;
            Ok(Some(resp))
        })
        .await
        .map_err(|e| format!("Ошибка фонового выбора папки сохранений: {e}"))?
    }
    #[cfg(not(windows))]
    {
        let _ = (app, game_id);
        Ok(None)
    }
}

#[tauri::command]
fn create_save_snapshot(
    app: State<'_, AppState>,
    game_id: String,
    note: Option<String>,
) -> Result<save_manager::SaveStatusResponse, String> {
    let (game, detected, _) = build_save_status_for_game(&app, &game_id)?;
    let save_dir = detected.ok_or_else(|| {
        "Папка сохранений игры не найдена автоматически — укажите её кнопкой «Папка сейвов»."
            .to_string()
    })?;
    save_manager::create_save_snapshot(
        &local_data_root(),
        &game_id,
        &save_dir,
        Path::new(&game.inspection.game_dir),
        note.as_deref().unwrap_or("Ручное сохранение"),
    )?;
    let (_, _, resp) = build_save_status_for_game(&app, &game_id)?;
    Ok(resp)
}

#[tauri::command]
fn restore_save_snapshot(
    app: State<'_, AppState>,
    game_id: String,
    snapshot_id: String,
) -> Result<usize, String> {
    let (game, detected, _) = build_save_status_for_game(&app, &game_id)?;
    let target_dir = detected.ok_or_else(|| {
        "Папка сохранений игры не определена — укажите её перед откатом.".to_string()
    })?;
    save_manager::restore_save_snapshot(
        &local_data_root(),
        &game_id,
        &snapshot_id,
        &target_dir,
        Path::new(&game.inspection.game_dir),
    )
}

#[tauri::command]
fn get_save_slots(game_id: String) -> save_manager::SaveSlotsState {
    save_manager::list_save_slots(&local_data_root(), &game_id)
}

#[tauri::command]
fn create_save_slot(
    app: State<'_, AppState>,
    game_id: String,
    name: String,
    copy_current: bool,
) -> Result<save_manager::SaveSlotsState, String> {
    let (game, detected, _) = build_save_status_for_game(&app, &game_id)?;
    let copy_src = if copy_current {
        detected.as_deref()
    } else {
        None
    };
    save_manager::create_save_slot(
        &local_data_root(),
        &game_id,
        &name,
        copy_src,
        Path::new(&game.inspection.game_dir),
    )
}

#[tauri::command]
fn switch_save_slot(
    app: State<'_, AppState>,
    game_id: String,
    slot_id: String,
) -> Result<save_manager::SaveSlotsState, String> {
    let (game, detected, _) = build_save_status_for_game(&app, &game_id)?;
    let save_dir = detected.ok_or_else(|| {
        "Папка сохранений игры не определена — укажите её кнопкой «Папка…».".to_string()
    })?;
    save_manager::switch_save_slot(
        &local_data_root(),
        &game_id,
        &slot_id,
        &save_dir,
        Path::new(&game.inspection.game_dir),
    )
}

#[tauri::command]
fn delete_save_slot(
    game_id: String,
    slot_id: String,
) -> Result<save_manager::SaveSlotsState, String> {
    save_manager::delete_save_slot(&local_data_root(), &game_id, &slot_id)
}

#[tauri::command]
fn get_play_history() -> history::PlayHistoryData {
    history::load_play_history(&local_data_root())
}

#[tauri::command]
fn remove_local_friend(name: String) -> Result<history::PlayHistoryData, String> {
    history::remove_friend(&local_data_root(), &name)
}

#[tauri::command]
fn clear_session_history() -> Result<history::PlayHistoryData, String> {
    history::clear_sessions(&local_data_root())
}

fn compute_exe_preflight(
    exe_path: &Path,
    bridge_ready: bool,
    ready: bool,
    auto_join_lobby: bool,
) -> localmulti_protocol::PreflightInfo {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};

    let Ok(meta) = std::fs::metadata(exe_path) else {
        return localmulti_protocol::PreflightInfo {
            bridge_ready,
            ready,
            auto_join_lobby,
            ..Default::default()
        };
    };
    let size = meta.len();
    let mut hasher = Sha256::new();
    hasher.update(size.to_le_bytes());
    if let Ok(mut f) = std::fs::File::open(exe_path) {
        let mut buf = vec![0u8; 64 * 1024];
        if let Ok(n) = f.read(&mut buf) {
            hasher.update(&buf[..n]);
        }
        if size > 64 * 1024 && f.seek(SeekFrom::End(-(64 * 1024))).is_ok() {
            if let Ok(n) = f.read(&mut buf) {
                hasher.update(&buf[..n]);
            }
        }
    }
    let digest = hasher.finalize();
    let mut fp = String::with_capacity(16);
    for b in &digest[..8] {
        fp.push_str(&format!("{b:02x}"));
    }
    localmulti_protocol::PreflightInfo {
        exe_size_bytes: size,
        exe_fingerprint: fp,
        bridge_ready,
        ready,
        auto_join_lobby,
    }
}

#[tauri::command]
async fn set_peer_ready(
    app: State<'_, AppState>,
    game_id: String,
    ready: bool,
    auto_join_lobby: bool,
) -> Result<DaemonStateSnapshot, String> {
    let daemon = Arc::clone(&app.daemon);
    tauri::async_runtime::spawn_blocking(move || {
        let snap = expect_state(daemon.send_command(IpcCommand::GetState)?)?;
        let exe_path = snap
            .games
            .iter()
            .find(|g| g.id == game_id)
            .map(|g| PathBuf::from(&g.inspection.executable_path))
            .unwrap_or_default();
        let bridges = get_bridges_status();
        let bridge_ready = bridges.steam_bridge_present || bridges.eos_bridge_present;
        let pf = compute_exe_preflight(&exe_path, bridge_ready, ready, auto_join_lobby);
        expect_state(daemon.send_command(IpcCommand::SetPeerPreflight { preflight: pf })?)
    })
    .await
    .map_err(|e| format!("Ошибка отправки статуса готовности: {e}"))?
}

#[tauri::command]
fn trigger_sync_start(app: State<'_, AppState>) -> Result<DaemonStateSnapshot, String> {
    expect_state(app.daemon.send_command(IpcCommand::TriggerSyncStart)?)
}

fn detect_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        Some("png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("jpg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

#[tauri::command]
async fn pick_and_set_custom_cover(
    app: State<'_, AppState>,
    game_id: String,
) -> Result<Option<settings::UiSettings>, String> {
    let settings_lock = Arc::clone(&app.settings_lock);
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        let picked = {
            let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d=New-Object System.Windows.Forms.OpenFileDialog; $d.Title='Выберите обложку игры (PNG, JPG, WebP)'; $d.Filter='Изображения (*.png;*.jpg;*.jpeg;*.webp)|*.png;*.jpg;*.jpeg;*.webp'; if($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK){$d.FileName}";
            let mut cmd = Command::new("powershell");
            cmd.args(["-NoProfile", "-STA", "-Command", script]);
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let out = cmd.output().ok();
            out.and_then(|o| {
                let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if s.is_empty() { None } else { Some(s) }
            })
        };
        #[cfg(not(windows))]
        let picked: Option<String> = None;

        let Some(src_path_str) = picked else {
            return Ok(None);
        };
        let src_path = Path::new(&src_path_str);
        let meta = std::fs::symlink_metadata(src_path)
            .map_err(|e| format!("Выбранный файл недоступен: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err("Недопустимый файл изображения".to_string());
        }
        if meta.len() > MAX_ARTWORK_BYTES {
            return Err("Размер обложки превышает 5 MiB".to_string());
        }
        let bytes =
            std::fs::read(src_path).map_err(|e| format!("Не удалось прочитать файл обложки: {e}"))?;
        let ext = detect_image_ext(&bytes)
            .ok_or_else(|| "Поддерживаются только изображения PNG, JPG или WebP".to_string())?;

        let covers_dir = local_data_root().join("covers");
        std::fs::create_dir_all(&covers_dir)
            .map_err(|e| format!("Не удалось создать папку обложек: {e}"))?;
        let slug = steam_bridge::sanitize_game_slug(&game_id);
        for old_ext in ["png", "jpg", "webp"] {
            let _ = std::fs::remove_file(covers_dir.join(format!("{slug}.{old_ext}")));
        }
        let dst = covers_dir.join(format!("{slug}.{ext}"));
        std::fs::write(&dst, &bytes).map_err(|e| format!("Не удалось сохранить обложку: {e}"))?;

        let mut next = settings_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        next.custom_covers
            .insert(game_id, dst.to_string_lossy().to_string());
        let saved = settings::save_ui_settings(&local_data_root(), next)?;
        *settings_lock.lock().unwrap_or_else(|e| e.into_inner()) = saved.clone();
        Ok(Some(saved))
    })
    .await
    .map_err(|e| format!("Ошибка выбора обложки: {e}"))?
}

#[tauri::command]
fn clear_custom_cover(
    app: State<'_, AppState>,
    game_id: String,
) -> Result<settings::UiSettings, String> {
    let mut next = app
        .settings_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(old) = next.custom_covers.remove(&game_id) {
        let old_p = Path::new(&old);
        if old_p.starts_with(local_data_root().join("covers")) {
            let _ = std::fs::remove_file(old_p);
        }
    }
    let saved = settings::save_ui_settings(&local_data_root(), next)?;
    *app.settings_lock.lock().unwrap_or_else(|e| e.into_inner()) = saved.clone();
    Ok(saved)
}

#[tauri::command]
fn open_save_snapshots_dir(game_id: String) -> Result<(), String> {
    let root = save_manager::snapshots_game_root(&local_data_root(), &game_id);
    open_folder_in_explorer(root.to_string_lossy().to_string())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ShareWorldSaveResponse {
    mode: String,
    bundle_size: u64,
    snapshots_root: String,
    state: Option<DaemonStateSnapshot>,
}

#[tauri::command]
async fn share_world_save(
    app: State<'_, AppState>,
    game_id: String,
) -> Result<ShareWorldSaveResponse, String> {
    let daemon = Arc::clone(&app.daemon);
    let settings_lock = Arc::clone(&app.settings_lock);
    tauri::async_runtime::spawn_blocking(move || {
        let (game, detected, _) =
            build_save_status_for_game_parts(&daemon, &settings_lock, &game_id)?;
        let root = local_data_root();
        let snap = if let Some(save_dir) = detected {
            save_manager::create_save_snapshot(
                &root,
                &game_id,
                &save_dir,
                Path::new(&game.inspection.game_dir),
                "Перед передачей другу",
            )?
        } else {
            save_manager::list_save_snapshots(&root, &game_id)
                .into_iter()
                .next()
                .ok_or_else(|| {
                    "Папка сохранений не найдена и нет готовых бэкапов — укажите «Папка…»."
                        .to_string()
                })?
        };

        let snap_root = save_manager::snapshots_game_root(&root, &game_id);
        let snap_files = snap_root.join(&snap.id).join("files");
        let outgoing_bundle = snap_root.join("outgoing_world.lmsave");
        let bundle_size = save_manager::pack_snapshot_to_bundle(&snap_files, &outgoing_bundle)?;

        let current_state = expect_state(daemon.send_command(IpcCommand::GetState)?)?;
        if current_state.session.status == "hosting" {
            if current_state.session.game_id.as_deref() != Some(game_id.as_str()) {
                return Err(
                    "Активная комната принадлежит другой игре — откройте её или закройте перед передачей мира."
                        .to_string(),
                );
            }
            let payload = daemon.send_command(IpcCommand::PublishSharedSave {
                bundle_path: outgoing_bundle.to_string_lossy().to_string(),
                created_at_display: snap.created_at_display,
            })?;
            let updated = expect_state(payload)?;
            return Ok(ShareWorldSaveResponse {
                mode: "p2p".to_string(),
                bundle_size,
                snapshots_root: snap_root.to_string_lossy().to_string(),
                state: Some(updated),
            });
        }

        open_folder_in_explorer(snap_root.to_string_lossy().to_string())?;
        Ok(ShareWorldSaveResponse {
            mode: "folder".to_string(),
            bundle_size,
            snapshots_root: snap_root.to_string_lossy().to_string(),
            state: None,
        })
    })
    .await
    .map_err(|e| format!("Ошибка фоновой упаковки сохранения: {e}"))?
}

#[tauri::command]
async fn accept_shared_save(app: State<'_, AppState>, game_id: String) -> Result<usize, String> {
    let daemon = Arc::clone(&app.daemon);
    let settings_lock = Arc::clone(&app.settings_lock);
    tauri::async_runtime::spawn_blocking(move || {
        let current_state = expect_state(daemon.send_command(IpcCommand::GetState)?)?;
        if current_state.session.status != "joined"
            || current_state.session.game_id.as_deref() != Some(game_id.as_str())
        {
            return Err(
                "Принятие мира доступно только в активной комнате для этой же игры.".to_string(),
            );
        }

        let (game, detected, _) =
            build_save_status_for_game_parts(&daemon, &settings_lock, &game_id)?;
        let target_dir = detected.ok_or_else(|| {
            "Папка сохранений игры не определена — нажмите «Папка…» или один раз запустите игру."
                .to_string()
        })?;

        let payload = daemon.send_command(IpcCommand::DownloadSharedSave)?;
        let bundle_path = match payload {
            Some(IpcPayload::PathValue { path }) => PathBuf::from(path),
            _ => return Err("Демон не вернул путь к скачанному сохранению".to_string()),
        };

        let res = save_manager::unpack_bundle_to_save_dir(
            &bundle_path,
            &target_dir,
            Path::new(&game.inspection.game_dir),
            &local_data_root(),
            &game_id,
        );
        let _ = std::fs::remove_file(&bundle_path);
        res
    })
    .await
    .map_err(|e| format!("Ошибка фонового принятия сохранения: {e}"))?
}

#[tauri::command]
async fn import_bepinex_loader(
    app: State<'_, AppState>,
    file_path: String,
) -> Result<mod_loader::BepInExInstallResult, String> {
    let res = tauri::async_runtime::spawn_blocking(move || {
        mod_loader::import_bepinex_loader_from_path(&local_data_root(), Path::new(&file_path))
    })
    .await
    .map_err(|e| format!("Ошибка фонового импорта BepInEx: {e}"))??;
    publish_host_bridges_async(Arc::clone(&app.daemon));
    Ok(res)
}

#[tauri::command]
async fn install_bepinex_loader(
    app_handle: tauri::AppHandle,
    app: State<'_, AppState>,
) -> Result<mod_loader::BepInExInstallResult, String> {
    let emitter = app_handle.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        mod_loader::install_latest_bepinex_loader_with_progress(&local_data_root(), |msg| {
            let _ = emitter.emit("bridge-download-progress", msg);
        })
    })
    .await
    .map_err(|e| format!("Ошибка фоновой установки BepInEx: {e}"))??;
    publish_host_bridges_async(Arc::clone(&app.daemon));
    Ok(res)
}

#[tauri::command]
async fn check_github_update(
    app: State<'_, AppState>,
) -> Result<updater::UpdateCheckResult, String> {
    let current_version = env!("CARGO_PKG_VERSION").to_string();
    let current_clone = current_version.clone();
    let res = match tauri::async_runtime::spawn_blocking(move || {
        updater::check_latest_update(&current_clone)
    })
    .await
    {
        Ok(r) => r,
        Err(err) => updater::UpdateCheckResult {
            current_version,
            latest_version: None,
            update_available: false,
            release_url: None,
            setup_asset_name: None,
            setup_download_url: None,
            checksums_download_url: None,
            can_auto_update: false,
            error: Some(format!("Ошибка фоновой проверки обновлений: {err}")),
        },
    };
    if res.error.is_none() {
        if let Ok(mut cached) = app.cached_update.lock() {
            *cached = Some(res.clone());
        }
    }
    Ok(res)
}

#[tauri::command]
async fn install_github_update(
    app_handle: tauri::AppHandle,
    app: State<'_, AppState>,
    setup_url: String,
    setup_name: String,
    checksums_url: String,
) -> Result<String, String> {
    let cached = app.cached_update.lock().ok().and_then(|g| g.clone());
    let checked = match cached {
        Some(c) if c.can_auto_update => c,
        _ => {
            let current_version = env!("CARGO_PKG_VERSION").to_string();
            let refreshed = tauri::async_runtime::spawn_blocking(move || {
                updater::check_latest_update(&current_version)
            })
            .await
            .map_err(|e| format!("Ошибка фоновой проверки обновления: {e}"))?;
            if let Ok(mut g) = app.cached_update.lock() {
                *g = Some(refreshed.clone());
            }
            refreshed
        }
    };
    if !checked.can_auto_update {
        return Err("Автообновление недоступно для текущего релиза".to_string());
    }
    let expected_setup_url = checked
        .setup_download_url
        .ok_or_else(|| "URL установщика отсутствует в данных релиза".to_string())?;
    let expected_setup_name = checked
        .setup_asset_name
        .ok_or_else(|| "Имя установщика отсутствует в данных релиза".to_string())?;
    let expected_checksums_url = checked
        .checksums_download_url
        .ok_or_else(|| "URL SHA256SUMS.txt отсутствует в данных релиза".to_string())?;
    if setup_url != expected_setup_url
        || setup_name != expected_setup_name
        || checksums_url != expected_checksums_url
    {
        return Err(
            "Параметры обновления не совпадают с последним проверенным релизом GitHub".to_string(),
        );
    }

    let target_install_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .ok_or_else(|| "Не удалось определить папку установки LocalMulti".to_string())?;
    let updates_dir = local_data_root().join("updates");
    let emitter = app_handle.clone();
    let msg = tauri::async_runtime::spawn_blocking(move || {
        updater::download_verify_and_launch_update(
            &expected_setup_url,
            &expected_setup_name,
            &expected_checksums_url,
            &updates_dir,
            &target_install_dir,
            |ev| {
                let _ = emitter.emit("app-update-progress", ev);
            },
        )
    })
    .await
    .map_err(|e| format!("Ошибка фонового обновления: {e}"))??;
    Ok(msg)
}

#[tauri::command]
fn open_release_url(url: String) -> Result<(), String> {
    if !url.starts_with(GITHUB_REPO_PREFIX)
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Разрешены только официальные ссылки GitHub-релиза LocalMulti".to_string());
    }
    #[cfg(windows)]
    {
        let explorer = std::env::var("SystemRoot")
            .map(|r| format!(r"{r}\explorer.exe"))
            .unwrap_or_else(|_| r"C:\Windows\explorer.exe".to_string());
        Command::new(explorer)
            .arg(&url)
            .spawn()
            .map_err(|e| format!("Не удалось открыть ссылку в браузере: {e}"))?;
    }
    Ok(())
}

fn sanitize_log_snippet(raw: &str, max_lines: usize) -> String {
    let lines: Vec<String> = raw
        .lines()
        .map(|l| l.chars().filter(|c| !c.is_control()).collect::<String>())
        .filter(|l| !l.trim().is_empty())
        .collect();
    let start = lines.len().saturating_sub(max_lines);
    let mut joined = lines[start..].join("\n");
    if joined.len() > 2000 {
        let mut end = 2000;
        while !joined.is_char_boundary(end) {
            end -= 1;
        }
        joined.truncate(end);
    }
    joined
}

fn is_single_normal_segment(raw: &str) -> bool {
    !raw.is_empty()
        && raw != "."
        && raw != ".."
        && !raw.contains('/')
        && !raw.contains('\\')
        && !raw.contains(':')
        && !raw.chars().any(char::is_control)
}

fn find_unity_player_log(game_dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(game_dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let is_data = p
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.ends_with("_Data"));
        if !is_data {
            continue;
        }
        let app_info = p.join("app.info");
        if let Ok(content) = std::fs::read_to_string(&app_info) {
            let mut lines = content.lines().map(str::trim).filter(|s| !s.is_empty());
            if let (Some(company), Some(product)) = (lines.next(), lines.next()) {
                if !is_single_normal_segment(company) || !is_single_normal_segment(product) {
                    continue;
                }
                if let Ok(profile) = std::env::var("USERPROFILE") {
                    let candidate = Path::new(&profile)
                        .join("AppData")
                        .join("LocalLow")
                        .join(company)
                        .join(product)
                        .join("Player.log");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    None
}

fn collect_crash_log_tail(game_dir: &Path, bridge_log: Option<&Path>) -> String {
    let mut sections = Vec::new();
    if let Some(blog) = bridge_log {
        if let Ok(raw) = std::fs::read_to_string(blog) {
            let snip = sanitize_log_snippet(&raw, 10);
            if !snip.is_empty() {
                sections.push(format!("[bridge.log]\n{snip}"));
            }
        }
    }
    if let Some(plog) = find_unity_player_log(game_dir) {
        if let Ok(raw) = std::fs::read_to_string(&plog) {
            let snip = sanitize_log_snippet(&raw, 12);
            if !snip.is_empty() {
                sections.push(format!("[Player.log]\n{snip}"));
            }
        }
    }
    sections.join("\n\n")
}

fn emit_crash_if_early_exit(
    app_handle: &tauri::AppHandle,
    game_id: &str,
    game_name: &str,
    game_dir: &Path,
    bridge_log: Option<&Path>,
    exit_code: u32,
    elapsed_secs: u64,
) {
    if exit_code == 0 {
        return;
    }
    let summary = format!(
        "Игра завершилась через {elapsed_secs} с (код 0x{exit_code:X}). Можно сразу запустить Ваниллу без модов или откатить сохранение."
    );
    let log_tail = collect_crash_log_tail(game_dir, bridge_log);
    let _ = app_handle.emit(
        "game-crash-detected",
        GameCrashReport {
            game_id: game_id.to_string(),
            game_name: game_name.to_string(),
            exit_code,
            elapsed_secs,
            summary,
            log_tail,
        },
    );
}

fn handle_game_session_exit(
    app_handle: &tauri::AppHandle,
    game_id: &str,
    game_name: &str,
    game_dir: &Path,
    elapsed_secs: u64,
) {
    let Some(app_state) = app_handle.try_state::<AppState>() else {
        return;
    };
    let root = local_data_root();
    let (auto_backup, async_relay) = app_state
        .settings_lock
        .lock()
        .map(|s| (s.auto_backup_on_exit, s.async_coop_relay))
        .unwrap_or((true, false));
    let invite_code = app_state
        .settings_lock
        .lock()
        .ok()
        .and_then(|s| s.last_session.as_ref().map(|ls| ls.invite_code.clone()));
    let transport = app_state
        .settings_lock
        .lock()
        .map(|s| s.host_transport.clone())
        .unwrap_or_else(|_| "iroh".to_string());

    let daemon_snap = app_state
        .daemon
        .send_command(IpcCommand::GetState)
        .ok()
        .and_then(|p| expect_state(p).ok());

    let (room_name, role, peers) = if let Some(ref snap) = daemon_snap {
        if snap.session.game_id.as_deref() == Some(game_id)
            && (snap.session.status == "hosting" || snap.session.status == "joined")
        {
            let names: Vec<String> = snap
                .session
                .peers
                .iter()
                .filter(|p| p.player_name != snap.player_name)
                .map(|p| p.player_name.clone())
                .collect();
            (
                snap.session
                    .room_name
                    .clone()
                    .unwrap_or_else(|| "Комната".to_string()),
                snap.session.status.clone(),
                names,
            )
        } else {
            ("Соло".to_string(), "solo".to_string(), Vec::new())
        }
    } else {
        ("Соло".to_string(), "solo".to_string(), Vec::new())
    };

    let slot_name = save_manager::active_save_slot_name(&root, game_id);
    if let Some(app_state) = app_handle.try_state::<AppState>() {
        let _ = app_state.plugins.run_launch_hooks(
            "on_game_exit",
            serde_json::json!({
                "game_id": game_id,
                "game_name": game_name,
                "game_dir": game_dir.to_string_lossy(),
                "elapsed_secs": elapsed_secs,
            }),
        );
    }
    if let Ok(updated_hist) = history::record_completed_session(
        &root,
        game_id,
        game_name,
        &room_name,
        &role,
        &transport,
        if role == "solo" { None } else { invite_code },
        elapsed_secs,
        peers,
        Some(slot_name.clone()),
    ) {
        let _ = app_handle.emit("play-history-updated", updated_hist);
    }

    if auto_backup || (async_relay && role == "hosting") {
        if let Ok((_, Some(save_dir), _)) =
            build_save_status_for_game_parts(&app_state.daemon, &app_state.settings_lock, game_id)
        {
            let note = format!("После выхода · {slot_name}");
            let snap_res = if auto_backup {
                let s =
                    save_manager::create_save_snapshot(&root, game_id, &save_dir, game_dir, &note);
                let _ = save_manager::sync_active_slot_from_save_dir(
                    &root, game_id, &save_dir, game_dir,
                );
                s
            } else {
                save_manager::create_save_snapshot(&root, game_id, &save_dir, game_dir, &note)
            };
            if let Ok(snap) = snap_res {
                if auto_backup {
                    let _ =
                        app_handle.emit("saves-updated", serde_json::json!({ "gameId": game_id }));
                }
                if async_relay && role == "hosting" {
                    let snap_root = save_manager::snapshots_game_root(&root, game_id);
                    let snap_files = snap_root.join(&snap.id).join("files");
                    let outgoing = snap_root.join("outgoing_world.lmsave");
                    if save_manager::pack_snapshot_to_bundle(&snap_files, &outgoing).is_ok() {
                        let _ = app_state
                            .daemon
                            .send_command(IpcCommand::PublishSharedSave {
                                bundle_path: outgoing.to_string_lossy().to_string(),
                                created_at_display: snap.created_at_display,
                            });
                        let _ = app_state.daemon.send_command(IpcCommand::SendChatMessage {
                            text: format!(
                                "Эстафета мира: обновлённый мир «{slot_name}» опубликован после выхода из игры"
                            ),
                            kind: "system".to_string(),
                        });
                        let _ = app_handle.emit(
                            "async-coop-relayed",
                            serde_json::json!({ "gameId": game_id, "slotName": slot_name }),
                        );
                    }
                }
            }
        }
    }
}

fn spawn_crash_guard_for_pid(
    app_handle: tauri::AppHandle,
    pid: u32,
    game_id: String,
    game_name: String,
    game_dir: PathBuf,
    bridge_log: Option<PathBuf>,
) {
    std::thread::spawn(move || {
        let mut crashed_early = false;
        if let Some((_code, elapsed)) =
            injector::wait_for_pid_lifecycle(pid, 15_000, |early_code, early_elapsed| {
                crashed_early = true;
                emit_crash_if_early_exit(
                    &app_handle,
                    &game_id,
                    &game_name,
                    &game_dir,
                    bridge_log.as_deref(),
                    early_code,
                    early_elapsed,
                );
            })
        {
            if !crashed_early || elapsed >= 5 {
                handle_game_session_exit(&app_handle, &game_id, &game_name, &game_dir, elapsed);
            }
        }
    });
}

fn spawn_crash_guard_for_child(
    app_handle: tauri::AppHandle,
    mut child: std::process::Child,
    game_id: String,
    game_name: String,
    game_dir: PathBuf,
) {
    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let deadline = started + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let code = status.code().unwrap_or(1) as u32;
                    let elapsed = started.elapsed().as_secs();
                    emit_crash_if_early_exit(
                        &app_handle,
                        &game_id,
                        &game_name,
                        &game_dir,
                        None,
                        code,
                        elapsed,
                    );
                    if elapsed >= 5 {
                        handle_game_session_exit(
                            &app_handle,
                            &game_id,
                            &game_name,
                            &game_dir,
                            elapsed,
                        );
                    }
                    return;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(250)),
                Err(_) => return,
            }
        }
        if child.wait().is_ok() {
            let elapsed = started.elapsed().as_secs();
            handle_game_session_exit(&app_handle, &game_id, &game_name, &game_dir, elapsed);
        }
    });
}

#[tauri::command]
async fn run_network_diagnostics(
    app: State<'_, AppState>,
) -> Result<NetworkDiagnosticsReport, String> {
    let mut checks = Vec::new();

    // 1. Daemon IPC
    let daemon = Arc::clone(&app.daemon);
    let snapshot_res = tauri::async_runtime::spawn_blocking(move || {
        daemon
            .send_command(IpcCommand::GetState)
            .and_then(expect_state)
    })
    .await
    .map_err(|e| format!("Ошибка проверки демона: {e}"))?;
    let bind_ip_copy = match &snapshot_res {
        Ok(snap) => {
            checks.push(DiagnosticCheck {
                id: "daemon".to_string(),
                title: "Локальный демон (IPC)".to_string(),
                status: "ok".to_string(),
                detail: format!("Активен · игр: {}", snap.games.len()),
            });
            snap.bind_ip.clone()
        }
        Err(err) => {
            checks.push(DiagnosticCheck {
                id: "daemon".to_string(),
                title: "Локальный демон (IPC)".to_string(),
                status: "err".to_string(),
                detail: err.clone(),
            });
            "0.0.0.0".to_string()
        }
    };

    // 2. Adapters
    let adapters = tauri::async_runtime::spawn_blocking(list_network_adapters)
        .await
        .map_err(|e| format!("Ошибка опроса сетевых адаптеров: {e}"))?;
    checks.push(DiagnosticCheck {
        id: "adapter".to_string(),
        title: "Сетевой интерфейс".to_string(),
        status: if adapters.is_empty() { "warn" } else { "ok" }.to_string(),
        detail: format!("bind_ip={} · адаптеров: {}", bind_ip_copy, adapters.len()),
    });

    // 3. Bridges
    let bridges = compute_bridges_status();
    let bridges_ready = bridges.bridge_dll_ready
        && (bridges.steam_bridge_present || bridges.bepinex_loader_present);
    checks.push(DiagnosticCheck {
        id: "bridges".to_string(),
        title: "Мосты (Zero-Overwrite)".to_string(),
        status: if bridges_ready { "ok" } else { "warn" }.to_string(),
        detail: format!(
            "DLL={} · Steam={} · EOS={} · BepInEx={}",
            if bridges.bridge_dll_ready {
                "OK"
            } else {
                "нет"
            },
            if bridges.steam_bridge_present {
                "OK"
            } else {
                "нет"
            },
            if bridges.eos_bridge_present {
                "OK"
            } else {
                "нет"
            },
            if bridges.bepinex_loader_present {
                "OK"
            } else {
                "нет"
            }
        ),
    });

    // 4. Photon ports
    let photon_running = app
        .photon_server
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false);
    let photon_check = tauri::async_runtime::spawn_blocking(move || {
        if photon_running {
            return DiagnosticCheck {
                id: "photon".to_string(),
                title: "Локальный Photon UDP (5058/5055/5056)".to_string(),
                status: "ok".to_string(),
                detail: "Сервер уже запущен для текущей сессии".to_string(),
            };
        }
        let mut busy = Vec::new();
        for port in [
            localmulti_photon::DEFAULT_NAMESERVER_PORT,
            localmulti_photon::DEFAULT_MASTER_PORT,
            localmulti_photon::DEFAULT_GAME_PORT,
        ] {
            if std::net::UdpSocket::bind(("127.0.0.1", port)).is_err() {
                busy.push(port.to_string());
            }
        }
        if busy.is_empty() {
            DiagnosticCheck {
                id: "photon".to_string(),
                title: "Локальный Photon UDP (5058/5055/5056)".to_string(),
                status: "ok".to_string(),
                detail: "Все 3 UDP-порта свободны".to_string(),
            }
        } else {
            DiagnosticCheck {
                id: "photon".to_string(),
                title: "Локальный Photon UDP (5058/5055/5056)".to_string(),
                status: "warn".to_string(),
                detail: format!("Заняты порты: {}", busy.join(", ")),
            }
        }
    })
    .await
    .map_err(|e| format!("Ошибка проверки портов Photon: {e}"))?;
    checks.push(photon_check);

    // 5. Porthole CLI selftest
    let porthole_status = app.porthole.status();
    let porthole_check = if !porthole_status.available {
        DiagnosticCheck {
            id: "porthole".to_string(),
            title: "Туннель Porthole".to_string(),
            status: "warn".to_string(),
            detail: "porthole.exe не найден (LAN работает без него)".to_string(),
        }
    } else {
        let porthole = Arc::clone(&app.porthole);
        let res = tauri::async_runtime::spawn_blocking(move || porthole.run_selftest())
            .await
            .map_err(|e| format!("Ошибка selftest Porthole: {e}"))?;
        match res {
            Ok(msg) => DiagnosticCheck {
                id: "porthole".to_string(),
                title: "Туннель Porthole (selftest)".to_string(),
                status: "ok".to_string(),
                detail: msg
                    .lines()
                    .next()
                    .unwrap_or("Готов")
                    .chars()
                    .take(120)
                    .collect(),
            },
            Err(err) => DiagnosticCheck {
                id: "porthole".to_string(),
                title: "Туннель Porthole (selftest)".to_string(),
                status: "warn".to_string(),
                detail: err.chars().take(140).collect(),
            },
        }
    };
    checks.push(porthole_check);

    // 6. GitHub download path check
    let gh_check = tauri::async_runtime::spawn_blocking(|| {
        match http_client::https_get_bytes(
            "https://github.com/Darirok2/LocalMulti/releases/latest",
            64 * 1024,
            Some("text/html"),
        ) {
            Ok(_) => DiagnosticCheck {
                id: "github".to_string(),
                title: "Доступ к релизам GitHub".to_string(),
                status: "ok".to_string(),
                detail: "Прямое соединение с github.com работает".to_string(),
            },
            Err(_) => match http_client::https_get_bytes(
                "https://gh-proxy.com/https://github.com/Darirok2/LocalMulti/releases/latest",
                64 * 1024,
                Some("text/html"),
            ) {
                Ok(_) => DiagnosticCheck {
                    id: "github".to_string(),
                    title: "Доступ к релизам GitHub".to_string(),
                    status: "ok".to_string(),
                    detail: "Работает через зеркало gh-proxy.com".to_string(),
                },
                Err(err) => DiagnosticCheck {
                    id: "github".to_string(),
                    title: "Доступ к релизам GitHub".to_string(),
                    status: "warn".to_string(),
                    detail: format!(
                        "Офлайн или блокировка ({})",
                        err.chars().take(90).collect::<String>()
                    ),
                },
            },
        }
    })
    .await
    .map_err(|e| format!("Ошибка проверки GitHub: {e}"))?;
    checks.push(gh_check);

    let err_count = checks.iter().filter(|c| c.status == "err").count();
    let warn_count = checks.iter().filter(|c| c.status == "warn").count();
    let summary = if err_count > 0 {
        format!("Ошибок: {err_count}, предупреждений: {warn_count}")
    } else if warn_count > 0 {
        format!("Готово с замечаниями: {warn_count}")
    } else {
        "Все проверки пройдены — можно играть!".to_string()
    };

    Ok(NetworkDiagnosticsReport { checks, summary })
}

/// Locates the first original unmodified DLL matching `candidates` (in priority order) inside
/// `game_dir` up to `max_depth` levels deep. Used to pass the original game DLL path to
/// `localmulti_bridge.dll` so integrity checks see the untouched file on disk (Zero-Overwrite).
fn find_original_game_dll(
    game_dir: &Path,
    candidates: &[&str],
    max_depth: usize,
) -> Option<PathBuf> {
    let mut found: Vec<(usize, PathBuf)> = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(game_dir.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_file() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if let Some(prio) = candidates.iter().position(|c| name.eq_ignore_ascii_case(c))
                    {
                        found.push((prio, path));
                    }
                }
            } else if ft.is_dir() && depth < max_depth {
                stack.push((path, depth + 1));
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().next().map(|(_, p)| p)
}

fn spawn_host_lobby_watcher(daemon: Arc<DaemonClient>, pid: u32, lobby_file: PathBuf) {
    std::thread::spawn(move || {
        let mut last_sent: Option<String> = None;
        loop {
            if let Ok(raw) = std::fs::read_to_string(&lobby_file) {
                if let Some(valid) = localmulti_protocol::sanitize_game_lobby_id(&raw) {
                    if last_sent.as_deref() != Some(valid.as_str()) {
                        let _ = daemon.send_command(IpcCommand::SetGameLobbyId {
                            lobby_id: Some(valid.clone()),
                        });
                        last_sent = Some(valid);
                    }
                }
            }
            if injector::wait_for_pid_exit(pid, 1500).is_some() {
                if last_sent.is_some() {
                    let _ = daemon.send_command(IpcCommand::SetGameLobbyId { lobby_id: None });
                }
                let _ = std::fs::remove_file(&lobby_file);
                break;
            }
        }
    });
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn launch_game(
    app_handle: tauri::AppHandle,
    app: State<'_, AppState>,
    game_id: String,
    use_bridge: Option<bool>,
    launch_mode: Option<String>,
    game_port: Option<u16>,
    enable_overlay: Option<bool>,
    enable_offline_cloud_patch: Option<bool>,
    mod_profile: Option<String>,
    connect_lobby_id: Option<String>,
) -> Result<(), String> {
    let instance_id = app.instance_id;
    let daemon = Arc::clone(&app.daemon);
    let porthole = Arc::clone(&app.porthole);
    let iroh_tunnel = Arc::clone(&app.iroh_tunnel);
    let settings_lock = Arc::clone(&app.settings_lock);
    let cloud_save_server = Arc::clone(&app.cloud_save_server);
    let photon_server = Arc::clone(&app.photon_server);
    let overlay_mgr = Arc::clone(&app.overlay);
    let app_plugins_for_launch = Arc::clone(&app.plugins);

    tauri::async_runtime::spawn_blocking(move || {
        let state = expect_state(daemon.send_command(IpcCommand::GetState)?)?;
        let game = state
            .games
            .iter()
            .find(|g| g.id == game_id)
            .ok_or_else(|| "Выбранная игра не найдена".to_string())?;

        let mode = launch_mode.unwrap_or_else(|| {
            if use_bridge.unwrap_or(false) {
                "bridge".to_string()
            } else {
                "direct".to_string()
            }
        });

        let sanitized_lobby_id = match connect_lobby_id {
            Some(raw) if !raw.trim().is_empty() => Some(
                localmulti_protocol::sanitize_game_lobby_id(&raw)
                    .ok_or_else(|| "Некорректный ID игрового лобби".to_string())?,
            ),
            _ => None,
        };

        if mode == "steam" {
            let app_id = game.inspection.steam_app_id.as_deref().ok_or_else(|| {
                "У этой игры не определён Steam AppID для запуска через steam://".to_string()
            })?;
            if app_id.is_empty() || !app_id.chars().all(|c| c.is_ascii_digit()) {
                return Err("Некорректный Steam AppID".to_string());
            }
            #[cfg(windows)]
            {
                let explorer = std::env::var("SystemRoot")
                    .map(|r| format!(r"{r}\explorer.exe"))
                    .unwrap_or_else(|_| r"C:\Windows\explorer.exe".to_string());
                let steam_uri = if let Some(lobby_id) = sanitized_lobby_id.as_deref() {
                    format!("steam://joinlobby/{app_id}/{lobby_id}")
                } else {
                    format!("steam://rungameid/{app_id}")
                };
                Command::new(explorer)
                    .arg(steam_uri)
                    .spawn()
                    .map_err(|e| format!("Не удалось запустить игру через Steam: {e}"))?;
                return Ok(());
            }
            #[cfg(not(windows))]
            {
                return Err("Запуск через steam:// поддерживается только на Windows".to_string());
            }
        }

        let exe_path = Path::new(&game.inspection.executable_path);
        if !exe_path.is_file() {
            return Err(format!(
                "Исполняемый файл не найден: {}",
                exe_path.display()
            ));
        }

        let profile_tag = match mod_profile.as_deref() {
            Some("vanilla") => "vanilla",
            _ => "coop",
        };

        // Automatic non-fatal pre-launch local save snapshot
        let custom_save_dir = settings_lock
            .lock()
            .ok()
            .and_then(|s| s.custom_save_dirs.get(&game.id).cloned());
        if let Some(save_dir) = save_manager::resolve_game_save_dir(
            &game.inspection.game_name,
            &game.inspection.engine,
            Path::new(&game.inspection.game_dir),
            custom_save_dir.as_deref(),
        ) {
            let _ = save_manager::auto_backup_before_launch(
                &local_data_root(),
                &game.id,
                &save_dir,
                Path::new(&game.inspection.game_dir),
            );
        }

        let mut extra_env = vec![
            (
                "LOCALMULTI_IPC_PORT".to_string(),
                daemon.ipc_port().to_string(),
            ),
            ("LOCALMULTI_ROLE".to_string(), state.session.status.clone()),
            (
                "LOCALMULTI_PEER_NAME".to_string(),
                state.player_name.clone(),
            ),
            (
                "LOCALMULTI_MOD_PROFILE".to_string(),
                profile_tag.to_string(),
            ),
        ];
        if let Some(room_id) = &state.session.room_id {
            extra_env.push(("LOCALMULTI_ROOM_ID".to_string(), room_id.clone()));
        }
        if let Some(app_id) = &game.inspection.steam_app_id {
            extra_env.push(("SteamAppId".to_string(), app_id.clone()));
        }

        if mode == "bridge" {
            if game.inspection.has_anti_cheat {
                return Err(
                    "Обнаружен системный античит — запуск с LAN-мостом в память заблокирован"
                        .to_string(),
                );
            }
            let bridge_dll = find_bridge_dll()
                .ok_or_else(|| "Не найден localmulti_bridge.dll рядом с лаунчером".to_string())?;

            let bridges = compute_bridges_status();
            let porthole_status = porthole.status();
            let peer_addrs: Vec<String> = state.session.peers.iter().map(|p| p.addr.clone()).collect();

            let has_cloud_save = game
                .inspection
                .networking_stack
                .iter()
                .any(|s| s.eq_ignore_ascii_case("Unity.Services.CloudSave"));

            let cloud_save_url = if enable_offline_cloud_patch.unwrap_or(true) && has_cloud_save {
                if let Ok(mut guard) = cloud_save_server.lock() {
                    if guard.is_none() {
                        if let Ok(srv) =
                            cloud_save_server::LocalCloudSaveServer::start(local_data_root())
                        {
                            *guard = Some(srv);
                        }
                    }
                    guard.as_ref().map(|srv| srv.base_url_for_game(&game.id))
                } else {
                    None
                }
            } else {
                None
            };

            let iroh_status_early = iroh_tunnel.status();
            let photon_server_host: Option<String> = if game_uses_photon(&state, &game.id) {
                if state.session.status == "joined" {
                    if iroh_status_early.active_mode.as_deref() == Some("connect")
                        || porthole_status.active_mode.as_deref() == Some("connect")
                    {
                        Some("127.0.0.1".to_string())
                    } else {
                        let parsed = state
                            .session
                            .host_addr
                            .as_deref()
                            .and_then(|addr| {
                                let host = addr.split(':').next().unwrap_or("").trim();
                                (!host.is_empty() && host.is_ascii() && host.len() <= 16)
                                    .then(|| host.to_string())
                            })
                            .unwrap_or_else(|| "127.0.0.1".to_string());
                        Some(parsed)
                    }
                } else {
                    let mut guard = photon_server
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if guard.is_none() {
                        let cfg = localmulti_photon::PhotonServerConfig {
                            lan_advertise_ip: Some(state.bind_ip.clone())
                                .filter(|ip| ip != "0.0.0.0" && !ip.is_empty()),
                            ..localmulti_photon::PhotonServerConfig::default()
                        };
                        let srv = localmulti_photon::LocalPhotonServer::start(cfg).map_err(|e| {
                            format!(
                                "Не удалось запустить локальный Photon UDP-сервер (порты 5058/5055/5056): {e}"
                            )
                        })?;
                        *guard = Some(srv);
                    }
                    Some("127.0.0.1".to_string())
                }
            } else {
                None
            };

            let offline_patches = if enable_offline_cloud_patch.unwrap_or(true) {
                unity_patcher::prepare_offline_cloud_patches(
                    &local_data_root(),
                    &game.id,
                    Path::new(&game.inspection.game_dir),
                    cloud_save_url.as_deref(),
                    photon_server_host.as_deref(),
                )?
            } else if let Some(host) = photon_server_host.as_deref() {
                unity_patcher::prepare_offline_cloud_patches(
                    &local_data_root(),
                    &game.id,
                    Path::new(&game.inspection.game_dir),
                    None,
                    Some(host),
                )?
            } else {
                Vec::new()
            };

            let mod_lib_path = match daemon
                .send_command(IpcCommand::GetModLibraryDir {
                    game_id: game.id.clone(),
                })
                .ok()
                .flatten()
            {
                Some(IpcPayload::PathValue { path }) => PathBuf::from(path),
                _ => local_data_root().join("mods").join(&game.id),
            };

            let mod_rt = mod_loader::prepare_zero_overwrite_mods(
                &local_data_root(),
                &game.id,
                Path::new(&game.inspection.game_dir),
                &mod_lib_path,
                profile_tag,
            )?;

            let mut all_redirects: Vec<(String, PathBuf)> = offline_patches
                .iter()
                .map(|(target_name, patched_path, _)| (target_name.clone(), patched_path.clone()))
                .collect();
            for (name, path) in mod_rt.file_redirects {
                all_redirects.push((name, path));
            }

            if !all_redirects.is_empty() {
                let joined: Vec<String> = all_redirects
                    .iter()
                    .map(|(target_name, patched_path)| {
                        format!("{target_name}={}", patched_path.to_string_lossy())
                    })
                    .collect();
                extra_env.push(("LOCALMULTI_FILE_REDIRECTS".to_string(), joined.join(";")));
            }

            if let Some(loader_dll) = mod_rt.loader_dll {
                extra_env.push((
                    "LOCALMULTI_LOADER_DLL".to_string(),
                    loader_dll.to_string_lossy().to_string(),
                ));
            }
            if !mod_rt.native_mods.is_empty() {
                let joined: Vec<String> = mod_rt
                    .native_mods
                    .iter()
                    .map(|p| p.to_string_lossy().to_string())
                    .collect();
                extra_env.push(("LOCALMULTI_NATIVE_MODS".to_string(), joined.join(";")));
            }
            for (k, v) in mod_rt.extra_env {
                extra_env.push((k, v));
            }

            let selected_engine = settings_lock
                .lock()
                .ok()
                .and_then(|s| s.game_bridge_engines.get(&game.id).cloned())
                .unwrap_or_else(|| "auto".to_string());
            let explicit_plugin_bridge = selected_engine.strip_prefix("plugin:").map(str::to_string);
            let explicit_builtin_sw = selected_engine == "builtin_sw";
            let explicit_builtin_eos = selected_engine == "builtin_eos";

            let has_eos_stack = game
                .inspection
                .networking_stack
                .iter()
                .any(|s| s.eq_ignore_ascii_case("Epic Online Services"));

            if !bridges.steam_bridge_present
                && !(has_eos_stack && bridges.eos_bridge_present)
                && !explicit_builtin_sw
                && !explicit_builtin_eos
                && explicit_plugin_bridge.is_none()
                && offline_patches.is_empty()
                && (game.inspection.steam_app_id.is_some() || has_eos_stack)
            {
                if has_eos_stack && !bridges.eos_bridge_present {
                    return Err(
                        "EOS LAN-мост (EOSSDK-Win64-Shipping.dll) не установлен. Откройте «Диагностика и Мост» и импортируйте архив/DLL через «Импорт EOS»."
                            .to_string(),
                    );
                }
                return Err(
                    "Steam LAN-мост (steam_api64.dll) не установлен. Откройте «Диагностика и Мост» и нажмите «Установить Steam» или «Импорт Steam»."
                        .to_string(),
                );
            }

            let iroh_status = iroh_tunnel.status();
            if iroh_status.active_mode.as_deref() == Some("expose") {
                let effective_gp = game_port.unwrap_or(steam_bridge::STEAM_LAN_DEFAULT_PORT);
                if effective_gp >= 1024 {
                    let _ = iroh_tunnel.update_game_port(effective_gp);
                }
            }
            let client_porthole_game_ep = if iroh_status.active_mode.as_deref() == Some("connect") {
                iroh_status.endpoints.get("game").cloned()
            } else if porthole_status.active_mode.as_deref() == Some("connect") {
                porthole_status.game_endpoint.clone()
            } else {
                None
            };
            extra_env.push((
                "LOCALMULTI_GAME_DIR".to_string(),
                game.inspection.game_dir.clone(),
            ));

            let use_external_overlay = settings_lock
                .lock()
                .map(|s| s.external_overlay_enabled)
                .unwrap_or(true);
            if let Some((shim_ep, shim_tok)) = daemon.shim_ipc_credentials() {
                extra_env.push(("LOCALMULTI_SHIM_ENDPOINT".to_string(), shim_ep.to_string()));
                extra_env.push(("LOCALMULTI_SHIM_TOKEN".to_string(), shim_tok.to_string()));
            }
            extra_env.push((
                "LOCALMULTI_PLAYER_NAME".to_string(),
                state.player_name.clone(),
            ));
            let sw_saves_dir = local_data_root()
                .join("saves")
                .join("steam")
                .join(steam_bridge::sanitize_game_slug(&game.id));
            let eos_saves_dir = local_data_root()
                .join("saves")
                .join("eos")
                .join(steam_bridge::sanitize_game_slug(&game.id));
            extra_env.push((
                "LOCALMULTI_SW_SAVES_DIR".to_string(),
                sw_saves_dir.to_string_lossy().to_string(),
            ));
            extra_env.push((
                "LOCALMULTI_EOS_SAVES_DIR".to_string(),
                eos_saves_dir.to_string_lossy().to_string(),
            ));
            if let Some(app_id) = game.inspection.steam_app_id.as_deref() {
                let depots = plugins::read_local_steam_depot_ids(
                    Path::new(&game.inspection.game_dir),
                    app_id,
                );
                if !depots.is_empty() {
                    let joined = depots
                        .iter()
                        .map(|d| d.to_string())
                        .collect::<Vec<_>>()
                        .join(",");
                    extra_env.push(("LOCALMULTI_LOCAL_DLC_IDS".to_string(), joined));
                }
            }
            let engine_low = game.inspection.engine.to_ascii_lowercase();
            let has_photon = game
                .inspection
                .networking_stack
                .iter()
                .any(|s| s.to_ascii_lowercase().contains("photon"));
            if has_photon && engine_low.contains("il2cpp") {
                let target_ip = photon_server_host.as_deref().unwrap_or("127.0.0.1");
                extra_env.push((
                    "LOCALMULTI_DNS_REDIRECTS".to_string(),
                    format!(
                        "ns.photonengine.io={target_ip};*.photonengine.io={target_ip};ns.photonengine.cn={target_ip};*.photonengine.cn={target_ip};ns.exitgames.com={target_ip};*.exitgames.com={target_ip}"
                    ),
                ));
            }
            let recipe_ctx = localmulti_plugins::GameMatchContext {
                steam_app_id: game.inspection.steam_app_id.as_deref(),
                exe_name: Path::new(&game.inspection.executable_path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(""),
                engine: &game.inspection.engine,
                game_dir: Path::new(&game.inspection.game_dir),
            };
            let plugin_mgr_for_launch = Arc::clone(&app_plugins_for_launch);
            let player_override = enable_overlay.map(|ov| localmulti_plugins::GameRecipe {
                schema_version: 1,
                id: "player-override".to_string(),
                matcher: Default::default(),
                launch: localmulti_plugins::declarative::RecipeLaunch {
                    disable_overlay: Some(!ov),
                    ..Default::default()
                },
                bridge: Default::default(),
                saves: Default::default(),
                mods: Default::default(),
                notes: String::new(),
            });
            let effective_recipe = plugin_mgr_for_launch.effective_recipe_for_game(
                &[],
                player_override.as_ref(),
                &recipe_ctx,
            );
            let mut plugin_extra_env: Vec<(String, String)> = Vec::new();
            let mut plugin_extra_args: Vec<String> = effective_recipe.extra_args.clone();
            for (k, v) in effective_recipe.extra_env {
                if !localmulti_plugins::is_blocked_plugin_env_key(&k) {
                    plugin_extra_env.push((k, v));
                }
            }
            let hook_responses = plugin_mgr_for_launch.run_launch_hooks(
                "before_launch",
                serde_json::json!({
                    "game_id": game.id,
                    "game_name": game.inspection.game_name,
                    "engine": game.inspection.engine,
                    "steam_app_id": game.inspection.steam_app_id,
                    "exe_path": game.inspection.executable_path,
                    "game_dir": game.inspection.game_dir,
                }),
            );
            for hr in hook_responses {
                for (k, v) in hr.extra_env {
                    if !localmulti_plugins::is_blocked_plugin_env_key(&k) {
                        plugin_extra_env.push((k, v));
                    }
                }
                plugin_extra_args.extend(hr.extra_args);
            }
            // Insert plugin env vars BEFORE core LOCALMULTI_* invariants so core always wins.
            if !plugin_extra_env.is_empty() {
                plugin_extra_env.append(&mut extra_env);
                extra_env = plugin_extra_env;
            }
            if !effective_recipe.skip_iat_modules.is_empty() {
                extra_env.push((
                    "LOCALMULTI_SKIP_IAT_MODULES".to_string(),
                    effective_recipe.skip_iat_modules.join(","),
                ));
            }
            if !effective_recipe.abi_aliases.is_empty() {
                let alias_str = effective_recipe
                    .abi_aliases
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(";");
                extra_env.push(("LOCALMULTI_ABI_ALIASES".to_string(), alias_str));
            }
            let _ = &plugin_extra_args;
            let effective_overlay = if use_external_overlay
                || effective_recipe.disable_overlay == Some(true)
            {
                false
            } else {
                enable_overlay.unwrap_or(true)
                    && !game_uses_dx12_agility_sdk(Path::new(&game.inspection.game_dir))
            };
            let mut broadcast_ipv4s = Vec::new();
            let prefer_builtin_sw = explicit_builtin_sw;
            if let Some(plugin_id) = explicit_plugin_bridge.as_deref() {
                let prepared = plugin_mgr_for_launch.prepare_bridge_provider(
                    plugin_id,
                    serde_json::json!({
                        "game_id": game.id,
                        "steam_app_id": game.inspection.steam_app_id,
                        "player_name": state.player_name,
                        "instance_id": instance_id,
                    }),
                    Path::new(&game.inspection.game_dir),
                )?;
                extra_env.push(("LOCALMULTI_STEAM_BRIDGE_DLL".to_string(), prepared.dll_path));
                for (k, v) in prepared.extra_env {
                    if !localmulti_plugins::is_blocked_plugin_env_key(&k) {
                        extra_env.push((k, v));
                    }
                }
            } else if !prefer_builtin_sw && bridges.steam_bridge_present {
                let effective_app_id = game.inspection.steam_app_id.clone().or_else(|| {
                    state
                        .session
                        .shared_workshop
                        .first()
                        .map(|o| o.app_id.clone())
                });
                let mut workshop_packs = Vec::new();
                let data_root = local_data_root();
                let discovered_packs = if let Some(app_id) = effective_app_id.as_deref() {
                    let prefer_synced = state.session.status == "joined";
                    workshop::discover_workshop_packs(
                        &data_root,
                        Path::new(&game.inspection.game_dir),
                        app_id,
                        prefer_synced,
                    )
                } else {
                    Vec::new()
                };
                if let Ok(live_path) = workshop::write_live_workshop_manifest(
                    &data_root,
                    &game.id,
                    &discovered_packs,
                    &state.session.shared_workshop,
                    None,
                ) {
                    extra_env.push((
                        "LOCALMULTI_WORKSHOP_LIVE_FILE".to_string(),
                        live_path.to_string_lossy().to_string(),
                    ));
                    extra_env.push((
                        "LOCALMULTI_WORKSHOP_PRIORITY_FILE".to_string(),
                        workshop::priority_request_path(&data_root, &game.id)
                            .to_string_lossy()
                            .to_string(),
                    ));
                }
                if let Some(ref app_id) = effective_app_id {
                    extra_env.push(("LOCALMULTI_STEAM_APP_ID".to_string(), app_id.clone()));
                }
                workshop_packs.extend(discovered_packs.into_iter().map(|p| {
                    steam_bridge::WorkshopMount {
                        workshop_id: p.workshop_id,
                        title: p.title,
                        source_dir: p.dir,
                        total_size_bytes: p.total_size_bytes,
                        time_updated: p.time_updated,
                    }
                }));
                let params = steam_bridge::SteamBridgeLaunchParams {
                    game_id: game.id.clone(),
                    steam_app_id: effective_app_id,
                    player_name: state.player_name.clone(),
                    instance_id,
                    session_role: state.session.status.clone(),
                    host_addr: state.session.host_addr.clone(),
                    peer_addrs: peer_addrs.clone(),
                    extra_broadcast_addrs: state.broadcast_addrs.clone(),
                    porthole_game_endpoint: client_porthole_game_ep.clone(),
                    custom_game_port: game_port,
                    overlay_enabled: effective_overlay,
                    workshop_packs,
                };
                let prepared = steam_bridge::prepare_steam_bridge_runtime(
                    &local_data_root(),
                    Path::new(&bridges.steam_bridge_dir),
                    &params,
                )?;
                extra_env.push((
                    "LOCALMULTI_STEAM_BRIDGE_DLL".to_string(),
                    prepared.steam_api64_path.to_string_lossy().to_string(),
                ));
                if let Some(orig_steam) = find_original_game_dll(
                    Path::new(&game.inspection.game_dir),
                    &["steam_api64.dll", "steam_api.dll"],
                    10,
                ) {
                    extra_env.push((
                        "LOCALMULTI_ORIG_STEAM_DLL".to_string(),
                        orig_steam.to_string_lossy().to_string(),
                    ));
                }
                for ip in prepared.broadcast_ipv4s {
                    if !broadcast_ipv4s.contains(&ip) {
                        broadcast_ipv4s.push(ip);
                    }
                }
            } else if prefer_builtin_sw {
                if let Some(builtin_sw) = plugins::find_builtin_shim_dll("lm_sw_shim64.dll") {
                    extra_env.push((
                        "LOCALMULTI_STEAM_BRIDGE_DLL".to_string(),
                        builtin_sw.to_string_lossy().to_string(),
                    ));
                    if let Some(orig_steam) = find_original_game_dll(
                        Path::new(&game.inspection.game_dir),
                        &["steam_api64.dll", "steam_api.dll"],
                        10,
                    ) {
                        extra_env.push((
                            "LOCALMULTI_ORIG_STEAM_DLL".to_string(),
                            orig_steam.to_string_lossy().to_string(),
                        ));
                    }
                }
            }

            if !explicit_builtin_eos && has_eos_stack && bridges.eos_bridge_present {
                let eos_params = eos_bridge::EosBridgeLaunchParams {
                    game_id: game.id.clone(),
                    player_name: state.player_name.clone(),
                    instance_id,
                    host_addr: state.session.host_addr.clone(),
                    peer_addrs: peer_addrs.clone(),
                    extra_broadcast_addrs: state.broadcast_addrs.clone(),
                    porthole_game_endpoint: client_porthole_game_ep.clone(),
                    overlay_enabled: effective_overlay,
                };
                let prepared_eos = eos_bridge::prepare_eos_bridge_runtime(
                    &local_data_root(),
                    Path::new(&bridges.eos_bridge_dir),
                    &eos_params,
                )?;
                extra_env.push((
                    "LOCALMULTI_EOS_BRIDGE_DLL".to_string(),
                    prepared_eos.eos_dll_path.to_string_lossy().to_string(),
                ));
                if let Some(orig_eos) = find_original_game_dll(
                    Path::new(&game.inspection.game_dir),
                    &["EOSSDK-Win64-Shipping.dll", "EOSSDK-Win32-Shipping.dll"],
                    10,
                ) {
                    extra_env.push((
                        "LOCALMULTI_ORIG_EOS_DLL".to_string(),
                        orig_eos.to_string_lossy().to_string(),
                    ));
                }
                for ip in prepared_eos.broadcast_ipv4s {
                    if !broadcast_ipv4s.contains(&ip) {
                        broadcast_ipv4s.push(ip);
                    }
                }
            } else if explicit_builtin_eos && has_eos_stack {
                if let Some(builtin_eos) = plugins::find_builtin_shim_dll("lm_eos_shim64.dll") {
                    extra_env.push((
                        "LOCALMULTI_EOS_BRIDGE_DLL".to_string(),
                        builtin_eos.to_string_lossy().to_string(),
                    ));
                    if let Some(orig_eos) = find_original_game_dll(
                        Path::new(&game.inspection.game_dir),
                        &["EOSSDK-Win64-Shipping.dll", "EOSSDK-Win32-Shipping.dll"],
                        10,
                    ) {
                        extra_env.push((
                            "LOCALMULTI_ORIG_EOS_DLL".to_string(),
                            orig_eos.to_string_lossy().to_string(),
                        ));
                    }
                }
            }

            if broadcast_ipv4s.is_empty() {
                broadcast_ipv4s = steam_bridge::collect_broadcast_lists(
                    state.session.host_addr.as_deref(),
                    &peer_addrs,
                    &state.broadcast_addrs,
                    client_porthole_game_ep.as_deref(),
                )
                .1;
            }

            if !broadcast_ipv4s.is_empty() {
                extra_env.push((
                    "LOCALMULTI_LAN_BROADCAST_TARGETS".to_string(),
                    broadcast_ipv4s.join(","),
                ));
            }

            if let Some(host_addr) = &state.session.host_addr {
                if let Some((ip_part, _)) = host_addr.split_once(':') {
                    if ip_part != "0.0.0.0" {
                        extra_env.push(("LOCALMULTI_LAN_HOST_IP".to_string(), ip_part.to_string()));
                    }
                }
            }

            let log_path = local_data_root().join("bridge.log");
            extra_env.push((
                "LOCALMULTI_BRIDGE_LOG".to_string(),
                log_path.to_string_lossy().to_string(),
            ));

            let slug = steam_bridge::sanitize_game_slug(&game.id);
            let rt_dir = local_data_root().join("runtime").join(&slug);
            let _ = std::fs::create_dir_all(&rt_dir);

            let overlay_events_file = rt_dir.join("overlay_events.jsonl");
            let overlay_cmd_file = rt_dir.join("overlay_cmd.txt");
            let _ = std::fs::write(&overlay_events_file, "");
            let _ = std::fs::remove_file(&overlay_cmd_file);
            if use_external_overlay {
                extra_env.push(("LOCALMULTI_EXTERNAL_OVERLAY".to_string(), "1".to_string()));
                extra_env.push((
                    "LOCALMULTI_OVERLAY_EVENTS_FILE".to_string(),
                    overlay_events_file.to_string_lossy().to_string(),
                ));
                extra_env.push((
                    "LOCALMULTI_OVERLAY_CMD_FILE".to_string(),
                    overlay_cmd_file.to_string_lossy().to_string(),
                ));
            }

            let join_cmd_file = rt_dir.join("join_lobby_cmd.txt");
            let _ = std::fs::remove_file(&join_cmd_file);
            if bridges.steam_bridge_present {
                extra_env.push((
                    "LOCALMULTI_JOIN_CMD_FILE".to_string(),
                    join_cmd_file.to_string_lossy().to_string(),
                ));
            }

            let host_lobby_file = if state.session.status == "hosting" && bridges.steam_bridge_present
            {
                let lf = rt_dir.join("active_lobby.txt");
                let _ = std::fs::remove_file(&lf);
                extra_env.push((
                    "LOCALMULTI_LOBBY_FILE".to_string(),
                    lf.to_string_lossy().to_string(),
                ));
                Some(lf)
            } else {
                None
            };

            let mut extra_args: Vec<String> = sanitized_lobby_id
                .as_ref()
                .map(|id| vec!["+connect_lobby".to_string(), id.clone()])
                .unwrap_or_default();

            let launch_exe = if game.inspection.engine == "Unreal Engine" {
                resolve_unreal_shipping_exe(Path::new(&game.inspection.game_dir), exe_path)
            } else {
                exe_path.to_path_buf()
            };

            let staged_bridge = rt_dir.join("localmulti_bridge.dll");
            let effective_bridge_dll =
                match steam_bridge::sync_dll_if_needed(&bridge_dll, &staged_bridge) {
                    Ok(()) => staged_bridge,
                    Err(_) => bridge_dll,
                };

            for arg in &plugin_extra_args {
                if !arg.is_empty() && !arg.chars().any(char::is_control) {
                    extra_args.push(arg.clone());
                }
            }
            let pid = injector::launch_game_with_bridge(
                &launch_exe,
                Path::new(&game.inspection.game_dir),
                &effective_bridge_dll,
                &extra_env,
                &extra_args,
            )?;
            let _ = plugin_mgr_for_launch.run_launch_hooks(
                "after_launch",
                serde_json::json!({
                    "game_id": game.id,
                    "game_name": game.inspection.game_name,
                    "pid": pid,
                    "exe_path": launch_exe.to_string_lossy(),
                    "game_dir": game.inspection.game_dir,
                }),
            );
            if let Some(lf) = host_lobby_file {
                spawn_host_lobby_watcher(Arc::clone(&daemon), pid, lf);
            }
            if use_external_overlay {
                overlay_mgr.attach_game(
                    app_handle.clone(),
                    overlay::OverlayAttachedGame {
                        pid,
                        game_id: game.id.clone(),
                        game_name: game.inspection.game_name.clone(),
                        steam_app_id: game.inspection.steam_app_id.clone(),
                        rt_dir: rt_dir.clone(),
                        saves_dir: local_data_root().join("saves").join(&slug),
                    },
                    Arc::clone(&settings_lock),
                );
            }
            spawn_crash_guard_for_pid(
                app_handle,
                pid,
                game.id.clone(),
                game.inspection.game_name.clone(),
                PathBuf::from(&game.inspection.game_dir),
                Some(log_path),
            );
            return Ok(());
        }

        let mut cmd = Command::new(exe_path);
        cmd.current_dir(&game.inspection.game_dir);
        if let Some(lobby_id) = sanitized_lobby_id.as_deref() {
            cmd.args(["+connect_lobby", lobby_id]);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("Не удалось запустить игру: {e}"))?;
        spawn_crash_guard_for_child(
            app_handle,
            child,
            game.id.clone(),
            game.inspection.game_name.clone(),
            PathBuf::from(&game.inspection.game_dir),
        );
        Ok(())
    })
    .await
    .map_err(|e| format!("Ошибка фонового запуска игры: {e}"))?
}

#[tauri::command]
async fn get_running_game_status(
    app: State<'_, AppState>,
    game_id: String,
) -> Result<RunningGameStatus, String> {
    let daemon = Arc::clone(&app.daemon);
    tauri::async_runtime::spawn_blocking(move || {
        let state = expect_state(daemon.send_command(IpcCommand::GetState)?)?;
        let Some(game) = state.games.iter().find(|g| g.id == game_id) else {
            return Ok(RunningGameStatus {
                game_id,
                running: false,
                pid: None,
            });
        };
        let exe_path = Path::new(&game.inspection.executable_path);
        let launch_exe = if game.inspection.engine == "Unreal Engine" {
            resolve_unreal_shipping_exe(Path::new(&game.inspection.game_dir), exe_path)
        } else {
            exe_path.to_path_buf()
        };
        let pid = injector::find_running_process_by_exe(&launch_exe)
            .or_else(|| injector::find_running_process_by_exe(exe_path));
        Ok(RunningGameStatus {
            game_id,
            running: pid.is_some(),
            pid,
        })
    })
    .await
    .map_err(|e| format!("Ошибка проверки процесса игры: {e}"))?
}

#[tauri::command]
async fn join_running_game_lobby(
    app: State<'_, AppState>,
    game_id: String,
    lobby_id: String,
) -> Result<(), String> {
    let valid_lobby = localmulti_protocol::sanitize_game_lobby_id(&lobby_id)
        .ok_or_else(|| "Некорректный ID игрового лобби".to_string())?;
    let daemon = Arc::clone(&app.daemon);
    tauri::async_runtime::spawn_blocking(move || {
        let state = expect_state(daemon.send_command(IpcCommand::GetState)?)?;
        let game = state
            .games
            .iter()
            .find(|g| g.id == game_id)
            .ok_or_else(|| "Выбранная игра не найдена".to_string())?;
        let exe_path = Path::new(&game.inspection.executable_path);
        let launch_exe = if game.inspection.engine == "Unreal Engine" {
            resolve_unreal_shipping_exe(Path::new(&game.inspection.game_dir), exe_path)
        } else {
            exe_path.to_path_buf()
        };
        let running = injector::find_running_process_by_exe(&launch_exe).is_some()
            || injector::find_running_process_by_exe(exe_path).is_some();
        if !running {
            return Err("Игра сейчас не запущена".to_string());
        }
        let slug = steam_bridge::sanitize_game_slug(&game.id);
        let rt_dir = local_data_root().join("runtime").join(slug);
        let has_steam_bridge =
            rt_dir.join("steam_api64.dll").is_file() || rt_dir.join("steam_api.dll").is_file();
        if !has_steam_bridge {
            if let Some(app_id) = game.inspection.steam_app_id.as_deref() {
                let app_id = app_id.trim();
                if !app_id.is_empty()
                    && app_id.bytes().all(|b| b.is_ascii_digit())
                    && valid_lobby.bytes().all(|b| b.is_ascii_digit())
                {
                    let steam_url = format!("steam://joinlobby/{app_id}/{valid_lobby}");
                    let mut cmd = std::process::Command::new("rundll32.exe");
                    cmd.args(["url.dll,FileProtocolHandler", &steam_url]);
                    #[cfg(windows)]
                    {
                        use std::os::windows::process::CommandExt;
                        cmd.creation_flags(0x0800_0000);
                    }
                    cmd.spawn()
                        .map_err(|e| format!("Не удалось открыть ссылку Steam: {e}"))?;
                    return Ok(());
                }
            }
        }
        std::fs::create_dir_all(&rt_dir)
            .map_err(|e| format!("Не удалось подготовить папку runtime: {e}"))?;
        let cmd_file = rt_dir.join("join_lobby_cmd.txt");
        let tmp_file = rt_dir.join(format!("join_lobby_cmd.{}.tmp", std::process::id()));
        std::fs::write(&tmp_file, &valid_lobby)
            .map_err(|e| format!("Не удалось записать команду входа в лобби: {e}"))?;
        std::fs::rename(&tmp_file, &cmd_file).or_else(|_| {
            let _ = std::fs::remove_file(&tmp_file);
            std::fs::write(&cmd_file, &valid_lobby)
                .map_err(|e| format!("Не удалось записать команду входа в лобби: {e}"))
        })?;
        Ok(())
    })
    .await
    .map_err(|e| format!("Ошибка отправки команды входа в игру: {e}"))?
}

fn launcher_av_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.to_path_buf());
        }
    }
    if let Some(data) = av_exclusions::local_data_dir() {
        out.push(data);
    }
    out
}

#[tauri::command]
fn get_av_exclusion_paths() -> Result<Vec<String>, String> {
    av_exclusions::collect_paths(&launcher_av_candidates())
        .map(|p| av_exclusions::paths_to_strings(&p))
}

/// Runs only on an explicit button press; Windows shows a UAC prompt.
#[tauri::command]
async fn add_av_exclusions() -> Result<av_exclusions::AvExclusionOutcome, String> {
    tauri::async_runtime::spawn_blocking(|| {
        av_exclusions::add_defender_exclusions(&launcher_av_candidates())
    })
    .await
    .map_err(|e| format!("Ошибка фонового запуска PowerShell: {e}"))?
}

#[tauri::command]
fn open_defender_settings() -> Result<(), String> {
    av_exclusions::open_defender_settings()
}

fn launcher_firewall_targets(
    daemon: &Arc<DaemonClient>,
    game_id: Option<&str>,
) -> Vec<firewall::FirewallTarget> {
    let mut targets = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let daemon_exe = dir.join("localmulti-daemon.exe");
            if daemon_exe.is_file() {
                targets.push(firewall::FirewallTarget {
                    display_name: "Daemon".to_string(),
                    exe_path: daemon_exe,
                });
            }
        }
        if exe.is_file() {
            targets.push(firewall::FirewallTarget {
                display_name: "Launcher".to_string(),
                exe_path: exe,
            });
        }
    }
    if let Some(gid) = game_id.filter(|s| !s.trim().is_empty()) {
        if let Ok(payload) = daemon.send_command(IpcCommand::GetState) {
            if let Ok(snap) = expect_state(payload) {
                if let Some(game) = snap.games.iter().find(|g| g.id == gid) {
                    let game_exe = PathBuf::from(&game.inspection.executable_path);
                    if game_exe.is_file() {
                        targets.push(firewall::FirewallTarget {
                            display_name: game.inspection.game_name.clone(),
                            exe_path: game_exe,
                        });
                    }
                }
            }
        }
    }
    targets
}

#[tauri::command]
async fn check_firewall_status(
    state: tauri::State<'_, AppState>,
    game_id: Option<String>,
) -> Result<firewall::FirewallStatusReport, String> {
    let targets = launcher_firewall_targets(&state.daemon, game_id.as_deref());
    tauri::async_runtime::spawn_blocking(move || firewall::check_firewall_status(&targets))
        .await
        .map_err(|e| format!("Ошибка проверки Брандмауэра: {e}"))
}

#[tauri::command]
async fn add_firewall_rules(
    state: tauri::State<'_, AppState>,
    game_id: Option<String>,
) -> Result<firewall::FirewallOutcome, String> {
    let targets = launcher_firewall_targets(&state.daemon, game_id.as_deref());
    tauri::async_runtime::spawn_blocking(move || firewall::add_firewall_rules(&targets))
        .await
        .map_err(|e| format!("Ошибка настройки Брандмауэра: {e}"))?
}

#[tauri::command]
fn open_firewall_settings() -> Result<(), String> {
    firewall::open_firewall_settings()
}

#[tauri::command]
fn clear_game_runtime_cache(
    state: tauri::State<'_, AppState>,
    game_id: String,
) -> Result<String, String> {
    let snap = expect_state(state.daemon.send_command(IpcCommand::GetState)?)?;
    let game = snap
        .games
        .iter()
        .find(|g| g.id == game_id)
        .ok_or_else(|| "Игра не найдена в библиотеке".to_string())?;
    if !game.inspection.executable_path.is_empty()
        && injector::find_running_process_by_exe(Path::new(&game.inspection.executable_path))
            .is_some()
    {
        return Err(
            "Нельзя очистить runtime-кэш, пока игра запущена — сначала закройте её.".to_string(),
        );
    }
    let slug = steam_bridge::sanitize_game_slug(&game.id);
    let rt_dir = local_data_root().join("runtime").join(&slug);
    if rt_dir.exists() {
        std::fs::remove_dir_all(&rt_dir)
            .map_err(|e| format!("Не удалось очистить runtime-кэш: {e}"))?;
        Ok(format!(
            "Runtime-кэш для «{}» очищен. При следующем запуске он пересоздастся автоматически.",
            game.inspection.game_name
        ))
    } else {
        Ok("Runtime-кэш для этой игры уже пуст.".to_string())
    }
}

#[tauri::command]
async fn export_crash_report_bundle(
    state: tauri::State<'_, AppState>,
    game_id: Option<String>,
    exit_code: Option<u32>,
    elapsed_secs: Option<u64>,
    summary: Option<String>,
) -> Result<String, String> {
    let daemon = Arc::clone(&state.daemon);
    let snap = expect_state(daemon.send_command(IpcCommand::GetState)?)?;
    let game_opt = game_id
        .as_deref()
        .and_then(|gid| snap.games.iter().find(|g| g.id == gid).cloned());
    let reports_dir = local_data_root().join("reports");
    let bridge_log = local_data_root().join("bridge.log");
    let app_version = env!("CARGO_PKG_VERSION").to_string();

    let archive = tauri::async_runtime::spawn_blocking(move || {
        let (slug, game_name, engine, stack, player_log, ss_dir) = if let Some(game) = game_opt {
            let slug = steam_bridge::sanitize_game_slug(&game.id);
            let plog = find_unity_player_log(Path::new(&game.inspection.game_dir));
            let ss = local_data_root()
                .join("runtime")
                .join(&slug)
                .join("steam_settings");
            (
                slug,
                game.inspection.game_name,
                game.inspection.engine,
                if game.inspection.networking_stack.is_empty() {
                    "—".to_string()
                } else {
                    game.inspection.networking_stack.join(", ")
                },
                plog,
                if ss.is_dir() { Some(ss) } else { None },
            )
        } else {
            (
                "general".to_string(),
                "Не выбрана".to_string(),
                "—".to_string(),
                "—".to_string(),
                None,
                None,
            )
        };
        diagnostics::export_crash_bundle(diagnostics::CrashBundleRequest {
            app_version: &app_version,
            game_slug: &slug,
            game_name: &game_name,
            engine: &engine,
            network_stack: &stack,
            exit_code,
            elapsed_secs,
            summary: summary
                .as_deref()
                .unwrap_or("Ручная выгрузка отчёта из лаунчера"),
            reports_dir: &reports_dir,
            bridge_log_path: if bridge_log.is_file() {
                Some(&bridge_log)
            } else {
                None
            },
            player_log_path: player_log.as_deref(),
            steam_settings_dir: ss_dir.as_deref(),
        })
    })
    .await
    .map_err(|e| format!("Ошибка сборки отчёта: {e}"))??;
    Ok(archive.to_string_lossy().to_string())
}

static NEXT_EXTRA_INSTANCE_ID: AtomicU32 = AtomicU32::new(2);

#[tauri::command]
fn spawn_second_instance() -> Result<(), String> {
    let next_id = NEXT_EXTRA_INSTANCE_ID.fetch_add(1, Ordering::Relaxed);
    let exe = std::env::current_exe()
        .map_err(|e| format!("Не удалось определить путь к лаунчеру: {e}"))?;
    Command::new(exe)
        .args(["--instance", &next_id.to_string()])
        .spawn()
        .map_err(|e| format!("Не удалось запустить дополнительное окно: {e}"))?;
    Ok(())
}

fn instance_lock_path() -> PathBuf {
    local_data_root().join("instance1.lock")
}

fn make_instance_wake_token() -> String {
    #[cfg(windows)]
    {
        #[link(name = "bcrypt")]
        extern "system" {
            fn BCryptGenRandom(
                h_algorithm: isize,
                pb_buffer: *mut u8,
                cb_buffer: u32,
                dw_flags: u32,
            ) -> i32;
        }
        const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;
        let mut buf = [0u8; 32];
        // SAFETY: Valid writable stack buffer, system preferred CSPRNG.
        let status = unsafe {
            BCryptGenRandom(
                0,
                buf.as_mut_ptr(),
                buf.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status == 0 {
            let mut hex = String::with_capacity(64);
            for b in buf {
                hex.push_str(&format!("{b:02x}"));
            }
            return hex;
        }
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let stack_hint = (&pid as *const u128 as usize) as u128;
    format!(
        "{:016x}{:016x}",
        nanos ^ (pid << 17),
        (nanos.rotate_left(29)) ^ stack_hint
    )
}

fn try_wake_existing_primary_instance(lock_path: &Path, invite_code: Option<&str>) -> bool {
    let Ok(raw) = std::fs::read_to_string(lock_path) else {
        return false;
    };
    let mut lines = raw.lines();
    let Some(port) = lines.next().and_then(|s| s.trim().parse::<u16>().ok()) else {
        return false;
    };
    let Some(token) = lines.next().map(|s| s.trim().to_string()) else {
        return false;
    };
    if token.is_empty() {
        return false;
    }

    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300))
    else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(500)));
    let write_res = match invite_code {
        Some(code) => writeln!(stream, "WAKE {token} {code}"),
        None => writeln!(stream, "WAKE {token}"),
    };
    if write_res.is_err() || stream.flush().is_err() {
        return false;
    }
    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    matches!(reader.read_line(&mut reply), Ok(n) if n > 0 && reply.trim() == "OK")
}

fn bind_primary_instance_wake_listener(lock_path: &Path) -> Option<(TcpListener, String)> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = make_instance_wake_token();
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp_path = lock_path.with_extension(format!("lock.tmp.{}", std::process::id()));
    let content = format!("{port}\n{token}\n");
    if std::fs::write(&tmp_path, &content).is_ok() {
        if std::fs::rename(&tmp_path, lock_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            let _ = std::fs::write(lock_path, &content);
        }
    } else {
        let _ = std::fs::write(lock_path, &content);
    }
    Some((listener, token))
}

fn parse_instance_id() -> u32 {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--instance" {
            if let Some(val) = args.next() {
                if let Ok(id) = val.parse::<u32>() {
                    return id.max(1);
                }
            }
        }
    }
    1
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn cleanup_stale_old_install_files() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.contains(".old.") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    cleanup_stale_old_install_files();
    let instance_id = parse_instance_id();
    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    let pending_deep_link_val = deeplink::extract_pending_invite_from_args(&cli_args);
    #[cfg(windows)]
    let _primary_instance_mutex: Option<windows_sys::Win32::Foundation::HANDLE> = if instance_id
        == 1
    {
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let name: Vec<u16> = "Local\\LocalMulti_PrimaryInstance_v1\0"
            .encode_utf16()
            .collect();
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if h != 0 && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            let lock_path = instance_lock_path();
            for _ in 0..20 {
                if try_wake_existing_primary_instance(&lock_path, pending_deep_link_val.as_deref())
                {
                    unsafe {
                        let _ = windows_sys::Win32::Foundation::CloseHandle(h);
                    }
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            unsafe {
                let _ = windows_sys::Win32::Foundation::CloseHandle(h);
            }
            return;
        }
        if h != 0 {
            Some(h)
        } else {
            None
        }
    } else {
        None
    };
    let primary_lock_path = if instance_id == 1 {
        let lock_path = instance_lock_path();
        if try_wake_existing_primary_instance(&lock_path, pending_deep_link_val.as_deref()) {
            return;
        }
        let listener_pair = bind_primary_instance_wake_listener(&lock_path);
        Some((lock_path, listener_pair))
    } else {
        None
    };

    let initial_settings = settings::load_ui_settings(&local_data_root());
    let initial_relays = initial_settings.tunnel_relay_urls.clone();
    let minimize_flag = Arc::new(AtomicBool::new(initial_settings.minimize_to_tray));
    let tray_flag = Arc::clone(&minimize_flag);
    if instance_id == 1 {
        let _ = deeplink::register_localmulti_protocol();
    }

    let wake_setup_pair = primary_lock_path.as_ref().and_then(|(_, pair)| {
        pair.as_ref()
            .and_then(|(l, t)| l.try_clone().ok().map(|lc| (lc, t.clone())))
    });

    let app = tauri::Builder::default()
        .setup(move |app| {
            let daemon = Arc::new(
                DaemonClient::start(instance_id, app.handle().clone())
                    .map_err(std::io::Error::other)?,
            );
            let overlay_mgr = Arc::new(overlay::OverlayManager::new());
            overlay_mgr.sync_settings(&initial_settings);
            let safe_mode = std::env::args().any(|a| a == "--safe-mode");
            let plugins_mgr = Arc::new(plugins::AppPlugins::new(local_data_root(), safe_mode));
            app.manage(AppState {
                instance_id,
                daemon,
                porthole: Arc::new(PortholeManager::new()),
                iroh_tunnel: Arc::new(IrohTunnelProvider::new(initial_relays)),
                pending_deep_link: Arc::new(Mutex::new(pending_deep_link_val)),
                settings_lock: Arc::new(Mutex::new(initial_settings)),
                minimize_to_tray: tray_flag,
                cloud_save_server: Arc::new(Mutex::new(None)),
                photon_server: Arc::new(Mutex::new(None)),
                allowed_artwork: Arc::new(Mutex::new(HashSet::new())),
                known_game_dirs: Arc::new(Mutex::new(HashSet::new())),
                cached_update: Arc::new(Mutex::new(None)),
                overlay: overlay_mgr,
                plugins: plugins_mgr,
            });

            if let Some((listener, expected_token)) = wake_setup_pair {
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    for stream in listener.incoming().flatten() {
                        let _ =
                            stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
                        let _ =
                            stream.set_write_timeout(Some(std::time::Duration::from_millis(500)));
                        let Ok(mut write_stream) = stream.try_clone() else {
                            continue;
                        };
                        let mut reader = std::io::Read::take(BufReader::new(stream), 8192);
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_ok() {
                            let trimmed = line.trim();
                            let expected = format!("WAKE {expected_token}");
                            let expected_with_arg = format!("{expected} ");
                            let matched_arg = if trimmed == expected {
                                Some(None)
                            } else {
                                trimmed.strip_prefix(&expected_with_arg).map(Some)
                            };
                            if let Some(maybe_arg) = matched_arg {
                                let _ = writeln!(write_stream, "OK");
                                let _ = write_stream.flush();
                                show_main_window(&handle);
                                if let Some(rest) = maybe_arg {
                                    if let Some(code) = invite::extract_invite_code_from_text(rest)
                                    {
                                        if let Some(st) = handle.try_state::<AppState>() {
                                            if let Ok(mut pending) = st.pending_deep_link.lock() {
                                                *pending = Some(code.clone());
                                            }
                                        }
                                        let _ = handle.emit("deep-link-invite", code);
                                    }
                                }
                            }
                        }
                    }
                });
            }

            if instance_id == 1 {
                let show_item =
                    MenuItem::with_id(app, "show", "Открыть LocalMulti", true, None::<&str>)?;
                let quit_item = MenuItem::with_id(app, "quit", "Выход", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&show_item, &quit_item])?;

                let mut builder = TrayIconBuilder::new()
                    .menu(&menu)
                    .tooltip("LocalMulti")
                    .show_menu_on_left_click(false)
                    .on_menu_event(|app_handle, event| match event.id.as_ref() {
                        "show" => show_main_window(app_handle),
                        "quit" => app_handle.exit(0),
                        _ => {}
                    })
                    .on_tray_icon_event(|tray, event| {
                        if let TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            show_main_window(tray.app_handle());
                        }
                    });
                if let Some(icon) = app.default_window_icon().cloned() {
                    builder = builder.icon(icon);
                }
                let _tray = builder.build(app)?;
            }

            Ok(())
        })
        .on_window_event(move |window, event| {
            if instance_id == 1 && window.label() == "main" {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    if let Some(state) = window.app_handle().try_state::<AppState>() {
                        if state.minimize_to_tray.load(Ordering::Relaxed) {
                            api.prevent_close();
                            let _ = window.hide();
                        }
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_bootstrap_info,
            get_state,
            get_photon_status,
            get_bridges_status,
            get_ui_settings,
            save_ui_settings,
            send_chat_message,
            get_game_achievements,
            get_overlay_state,
            set_overlay_interactive,
            trigger_test_overlay_toast,
            get_game_notes,
            save_game_notes,
            focus_main_window,
            encode_palette_code,
            decode_palette_code,
            encode_invite_code,
            decode_invite_code,
            get_save_status,
            pick_save_folder,
            create_save_snapshot,
            restore_save_snapshot,
            get_save_slots,
            create_save_slot,
            switch_save_slot,
            delete_save_slot,
            get_play_history,
            remove_local_friend,
            clear_session_history,
            set_peer_ready,
            trigger_sync_start,
            pick_and_set_custom_cover,
            clear_custom_cover,
            open_save_snapshots_dir,
            share_world_save,
            accept_shared_save,
            import_bepinex_loader,
            install_bepinex_loader,
            check_github_update,
            install_github_update,
            open_release_url,
            export_crash_report_bundle,
            clear_game_runtime_cache,
            check_firewall_status,
            add_firewall_rules,
            open_firewall_settings,
            pick_game_folder,
            pick_bridge_file,
            pick_mod_file,
            pick_porthole_exe,
            open_folder_in_explorer,
            read_artwork_data_url,
            inspect_game,
            add_game,
            scan_directory,
            auto_discover_store_games,
            import_mod,
            sync_mods_from_host,
            get_mod_library_dir,
            remove_game,
            set_profile,
            host_room,
            close_room,
            join_room,
            leave_room,
            refresh_discovery,
            get_porthole_status,
            run_network_diagnostics,
            porthole_expose,
            porthole_connect,
            porthole_stop,
            open_porthole_gui,
            get_tunnel_status,
            tunnel_expose,
            tunnel_connect,
            tunnel_update_game_port,
            tunnel_stop,
            install_standalone_porthole,
            take_pending_deep_link_invite,
            read_clipboard_invite,
            read_clipboard_text,
            write_clipboard_text,
            read_bridge_log,
            install_steam_bridge,
            import_steam_bridge,
            accept_shared_steam_bridge,
            accept_shared_eos_bridge,
            accept_shared_bepinex_loader,
            import_eos_bridge,
            launch_game,
            get_running_game_status,
            join_running_game_lobby,
            spawn_second_instance,
            get_av_exclusion_paths,
            add_av_exclusions,
            open_defender_settings,
            get_plugins_state,
            install_plugin_package,
            set_plugin_enabled,
            remove_plugin,
            get_plugin_ui_slots,
            invoke_plugin_action,
            add_plugin_registry,
            remove_plugin_registry,
            fetch_plugin_registry,
            set_game_bridge_engine
        ])
        .build(tauri::generate_context!())
        .expect("Ошибка запуска Tauri-приложения LocalMulti");

    app.run(move |app_handle, event| {
        if let RunEvent::Exit = event {
            if let Some(state) = app_handle.try_state::<AppState>() {
                if let Ok(mut guard) = state.cloud_save_server.lock() {
                    if let Some(mut srv) = guard.take() {
                        srv.stop();
                    }
                }
                state.overlay.shutdown(app_handle);
                stop_photon_server(&state);
                state.porthole.stop();
                state.iroh_tunnel.stop();
                cleanup_shared_bridge_temp_files();
                state.daemon.shutdown();
            }
            if let Some((ref lock_path, ref pair)) = primary_lock_path {
                let is_ours = pair
                    .as_ref()
                    .and_then(|(_, tok)| {
                        std::fs::read_to_string(lock_path)
                            .ok()
                            .map(|raw| raw.lines().nth(1).is_some_and(|l| l.trim() == tok.as_str()))
                    })
                    .unwrap_or(false);
                if is_ours {
                    let _ = std::fs::remove_file(lock_path);
                }
            }
        }
    });
}

fn game_uses_dx12_agility_sdk(game_dir: &Path) -> bool {
    game_dir.join("D3D12").join("D3D12Core.dll").is_file()
        || game_dir.join("D3D12Core.dll").is_file()
}

#[tauri::command]
fn get_plugins_state(app: State<'_, AppState>) -> plugins::PluginsStateDto {
    app.plugins.snapshot()
}

#[tauri::command]
fn install_plugin_package(
    app: State<'_, AppState>,
    path: String,
) -> Result<plugins::PluginsStateDto, String> {
    app.plugins.install_package(Path::new(&path))
}

#[tauri::command]
fn set_plugin_enabled(
    app: State<'_, AppState>,
    plugin_id: String,
    enabled: bool,
    consent_granted: bool,
) -> Result<plugins::PluginsStateDto, String> {
    app.plugins
        .set_enabled(&plugin_id, enabled, consent_granted)
}

#[tauri::command]
fn remove_plugin(
    app: State<'_, AppState>,
    plugin_id: String,
) -> Result<plugins::PluginsStateDto, String> {
    app.plugins.remove_plugin(&plugin_id)
}

#[tauri::command]
async fn get_plugin_ui_slots(
    app: State<'_, AppState>,
    slot: String,
    context: serde_json::Value,
) -> Result<Vec<localmulti_plugins::PluginSlotContribution>, String> {
    let plugins = Arc::clone(&app.plugins);
    tauri::async_runtime::spawn_blocking(move || plugins.collect_ui_slot(&slot, context))
        .await
        .map_err(|e| format!("Ошибка потока плагинов: {e}"))
}

#[tauri::command]
async fn invoke_plugin_action(
    app: State<'_, AppState>,
    plugin_id: String,
    action_id: String,
    values: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let plugins = Arc::clone(&app.plugins);
    tauri::async_runtime::spawn_blocking(move || {
        plugins.invoke_ui_action(&plugin_id, &action_id, values)
    })
    .await
    .map_err(|e| format!("Ошибка потока плагинов: {e}"))?
}

#[tauri::command]
fn add_plugin_registry(
    app: State<'_, AppState>,
    url: String,
) -> Result<plugins::PluginsStateDto, String> {
    app.plugins.add_registry(&url)
}

#[tauri::command]
fn remove_plugin_registry(
    app: State<'_, AppState>,
    url: String,
) -> Result<plugins::PluginsStateDto, String> {
    app.plugins.remove_registry(&url)
}

#[tauri::command]
fn fetch_plugin_registry(
    app: State<'_, AppState>,
    url: String,
) -> Result<localmulti_plugins::PluginRegistry, String> {
    app.plugins.fetch_registry(&url)
}

#[tauri::command]
fn set_game_bridge_engine(
    app: State<'_, AppState>,
    game_id: String,
    engine: String,
) -> Result<settings::UiSettings, String> {
    let mut updated = {
        let mut guard = app
            .settings_lock
            .lock()
            .map_err(|_| "Блокировка настроек".to_string())?;
        guard.game_bridge_engines.insert(game_id, engine);
        guard.clone()
    };
    updated = settings::save_ui_settings(&local_data_root(), updated)?;
    if let Ok(mut guard) = app.settings_lock.lock() {
        *guard = updated.clone();
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_semver_triplets_for_update_check() {
        assert_eq!(parse_semver_triplet("v0.4.0"), Some((0, 4, 0)));
        assert_eq!(parse_semver_triplet("0.3.2-beta"), Some((0, 3, 2)));
        assert_eq!(parse_semver_triplet("V1.2.10"), Some((1, 2, 10)));
        assert!(parse_semver_triplet("v0.4.0").unwrap() > parse_semver_triplet("0.3.2").unwrap());
        assert_eq!(parse_semver_triplet("invalid"), None);
    }

    #[test]
    fn sanitizes_cyrillic_log_snippet_on_utf8_boundaries() {
        let long_cyrillic = "А".repeat(1500);
        let snip = sanitize_log_snippet(&format!("line1\n{long_cyrillic}\nline3"), 10);
        assert!(std::str::from_utf8(snip.as_bytes()).is_ok());
        assert!(snip.chars().count() <= 1405);
    }

    #[test]
    fn allows_registered_steam_artwork_and_rejects_unrelated_paths() {
        let root =
            std::env::temp_dir().join(format!("localmulti_art_allow_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let game_dir = root.join("GameDir");
        let steam_cache = root
            .join("Steam")
            .join("appcache")
            .join("librarycache")
            .join("4963520");
        let other_dir = root.join("Other");
        let data_root = root.join("Data");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::create_dir_all(&steam_cache).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::create_dir_all(&data_root).unwrap();

        let cover_in_cache = steam_cache.join("library_capsule.jpg");
        let cover_in_game = game_dir.join("header.jpg");
        let secret_other = other_dir.join("secret.png");
        std::fs::write(&cover_in_cache, b"jpg1").unwrap();
        std::fs::write(&cover_in_game, b"jpg2").unwrap();
        std::fs::write(&secret_other, b"png3").unwrap();

        let game = GameProfile {
            id: "g1".to_string(),
            inspection: GameInspection {
                game_dir: game_dir.to_string_lossy().to_string(),
                game_name: "Test".to_string(),
                executable_path: game_dir.join("Game.exe").to_string_lossy().to_string(),
                engine: "Unity".to_string(),
                steam_app_id: Some("4963520".to_string()),
                networking_stack: vec![],
                has_anti_cheat: false,
                uses_dx12_agility: false,
                recommended_mode: "bridge".to_string(),
                artwork: localmulti_protocol::GameArtwork {
                    capsule_path: Some(cover_in_cache.to_string_lossy().to_string()),
                    header_path: None,
                    hero_path: None,
                    logo_path: None,
                },
                mod_manifest: localmulti_protocol::ModManifest::default(),
                arch: "x64".to_string(),
            },
        };

        let mut allowed_art = HashSet::new();
        let mut known_dirs = HashSet::new();
        collect_game_artwork_paths(&game, &mut allowed_art, &mut known_dirs);
        let canon_data = std::fs::canonicalize(&data_root).unwrap();

        assert!(is_artwork_path_allowed(
            &std::fs::canonicalize(&cover_in_cache).unwrap(),
            &canon_data,
            &allowed_art,
            &known_dirs
        ));
        assert!(is_artwork_path_allowed(
            &std::fs::canonicalize(&cover_in_game).unwrap(),
            &canon_data,
            &allowed_art,
            &known_dirs
        ));
        assert!(!is_artwork_path_allowed(
            &std::fs::canonicalize(&secret_other).unwrap(),
            &canon_data,
            &allowed_art,
            &known_dirs
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_dx12_agility_sdk_games() {
        let root = std::env::temp_dir().join(format!("localmulti_dx12_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let plain_dir = root.join("PlainGame");
        let agility_dir = root.join("AgilityGame");
        std::fs::create_dir_all(&plain_dir).unwrap();
        std::fs::create_dir_all(agility_dir.join("D3D12")).unwrap();
        std::fs::write(agility_dir.join("D3D12").join("D3D12Core.dll"), b"MZ").unwrap();

        assert!(!game_uses_dx12_agility_sdk(&plain_dir));
        assert!(game_uses_dx12_agility_sdk(&agility_dir));

        let _ = std::fs::remove_dir_all(&root);
    }
}
