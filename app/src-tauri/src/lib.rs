mod daemon_client;
mod http_client;
mod injector;
mod network;
mod porthole;
mod steam_bridge;
mod unity_patcher;

use base64::Engine;
use daemon_client::DaemonClient;
use localmulti_protocol::ipc::{IpcCommand, IpcPayload};
use localmulti_protocol::{DaemonStateSnapshot, GameInspection, GameProfile};
use network::{list_network_adapters, NetAdapterOption};
use porthole::{PortholeManager, PortholeStatus};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tauri::{Manager, RunEvent, State};

const MAX_ARTWORK_BYTES: u64 = 5 * 1024 * 1024;

struct AppState {
    instance_id: u32,
    daemon: Arc<DaemonClient>,
    porthole: PortholeManager,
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
    let steam_dir = local_data_root().join("bridges").join("steamworks");
    let steam_dll = steam_dir.join("steam_api64.dll");
    BridgesStatus {
        bridge_dll_ready: bridge_dll.is_some(),
        bridge_dll_path: bridge_dll.map(|p| p.to_string_lossy().to_string()),
        steam_bridge_dir: steam_dir.to_string_lossy().to_string(),
        steam_bridge_present: steam_dll.is_file(),
    }
}

#[tauri::command]
fn get_bootstrap_info(app: State<'_, AppState>) -> Result<BootstrapInfo, String> {
    let adapters = list_network_adapters();
    let payload = app.daemon.send_command(IpcCommand::GetState)?;
    let state = expect_state(payload)?;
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
    expect_state(payload)
}

#[tauri::command]
fn get_bridges_status() -> BridgesStatus {
    compute_bridges_status()
}

#[tauri::command]
fn pick_game_folder() -> Option<String> {
    #[cfg(windows)]
    {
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
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[tauri::command]
fn pick_bridge_file() -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let ps = network::powershell_path();
        let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Title = 'Выберите архив gbe_fork (.7z, .zip) или steam_api64.dll'; $d.Filter = 'Мост Steamworks (*.7z;*.zip;*.dll)|*.7z;*.zip;*.dll|Все файлы (*.*)|*.*'; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { Write-Output $d.FileName }";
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
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[tauri::command]
fn pick_mod_file() -> Option<String> {
    #[cfg(windows)]
    {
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
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[tauri::command]
fn pick_porthole_exe(app: State<'_, AppState>) -> Result<Option<PortholeStatus>, String> {
    #[cfg(windows)]
    {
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
        let status = app.porthole.set_custom_exe(PathBuf::from(path))?;
        Ok(Some(status))
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        Ok(None)
    }
}

#[tauri::command]
fn open_folder_in_explorer(path: String) -> Result<(), String> {
    let p = Path::new(&path);
    std::fs::create_dir_all(p)
        .map_err(|e| format!("Не удалось подготовить папку {}: {e}", p.display()))?;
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

#[tauri::command]
fn read_artwork_data_url(path: String) -> Result<String, String> {
    let p = Path::new(&path);
    let meta = std::fs::symlink_metadata(p).map_err(|e| format!("Обложка недоступна: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Недопустимый файл обложки".to_string());
    }
    if meta.len() > MAX_ARTWORK_BYTES {
        return Err("Файл обложки превышает 5 MiB".to_string());
    }
    let ext = p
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
    let bytes = std::fs::read(p).map_err(|e| format!("Ошибка чтения обложки: {e}"))?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{mime};base64,{encoded}"))
}

#[tauri::command]
fn inspect_game(app: State<'_, AppState>, game_dir: String) -> Result<GameInspection, String> {
    let payload = app
        .daemon
        .send_command(IpcCommand::InspectGame { game_dir })?;
    match payload {
        Some(IpcPayload::Inspection { inspection }) => Ok(inspection),
        _ => Err("Неожиданный ответ инспектора игры".to_string()),
    }
}

#[tauri::command]
fn add_game(app: State<'_, AppState>, game_dir: String) -> Result<GameProfile, String> {
    let payload = app.daemon.send_command(IpcCommand::AddGame { game_dir })?;
    match payload {
        Some(IpcPayload::GameAdded { game }) => Ok(game),
        _ => Err("Неожиданный ответ при добавлении игры".to_string()),
    }
}

#[tauri::command]
fn scan_directory(
    app: State<'_, AppState>,
    root_dir: String,
    max_depth: Option<u8>,
) -> Result<ScanResponse, String> {
    let payload = app.daemon.send_command(IpcCommand::ScanDirectory {
        root_dir,
        max_depth: max_depth.unwrap_or(3),
    })?;
    match payload {
        Some(IpcPayload::ScanResult { added_count, state }) => Ok(ScanResponse {
            added_count,
            state: *state,
        }),
        _ => Err("Неожиданный ответ сканера директорий".to_string()),
    }
}

#[tauri::command]
fn auto_discover_store_games(app: State<'_, AppState>) -> Result<ScanResponse, String> {
    let payload = app
        .daemon
        .send_command(IpcCommand::AutoDiscoverStoreGames)?;
    match payload {
        Some(IpcPayload::ScanResult { added_count, state }) => Ok(ScanResponse {
            added_count,
            state: *state,
        }),
        _ => Err("Неожиданный ответ автопоиска игр из магазинов".to_string()),
    }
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
fn sync_mods_from_host(app: State<'_, AppState>) -> Result<ModSyncResponse, String> {
    let payload = app.daemon.send_command(IpcCommand::SyncModsFromHost)?;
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
    expect_state(payload)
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

#[tauri::command]
fn host_room(
    app: State<'_, AppState>,
    game_id: String,
    room_name: String,
    max_players: u8,
    session_port: u16,
) -> Result<DaemonStateSnapshot, String> {
    let payload = app.daemon.send_command(IpcCommand::HostRoom {
        game_id,
        room_name,
        max_players,
        session_port,
    })?;
    expect_state(payload)
}

#[tauri::command]
fn close_room(app: State<'_, AppState>) -> Result<DaemonStateSnapshot, String> {
    app.porthole.stop();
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
    let payload = app.daemon.send_command(IpcCommand::JoinRoom {
        host_ip,
        session_port,
        game_id,
    })?;
    expect_state(payload)
}

#[tauri::command]
fn leave_room(app: State<'_, AppState>) -> Result<DaemonStateSnapshot, String> {
    app.porthole.stop();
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
fn porthole_expose(
    app: State<'_, AppState>,
    port: u16,
    game_port: Option<u16>,
) -> Result<PortholeStatus, String> {
    app.porthole.expose_udp(port, game_port)
}

#[tauri::command]
fn porthole_connect(
    app: State<'_, AppState>,
    share_code: String,
) -> Result<PortholeStatus, String> {
    app.porthole.connect(&share_code)
}

#[tauri::command]
fn porthole_stop(app: State<'_, AppState>) -> PortholeStatus {
    app.porthole.stop();
    app.porthole.status()
}

#[tauri::command]
fn open_porthole_gui(app: State<'_, AppState>) -> Result<(), String> {
    app.porthole.open_gui()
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
async fn install_steam_bridge() -> Result<steam_bridge::SteamBridgeInstallResult, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let data_root = local_data_root();
        let steam_dir = data_root.join("bridges").join("steamworks");
        steam_bridge::install_gbe_fork_steam_bridge(&data_root, &steam_dir)
    })
    .await
    .map_err(|e| format!("Ошибка фоновой задачи установки Steam-моста: {e}"))?
}

#[tauri::command]
async fn import_steam_bridge(
    file_path: String,
) -> Result<steam_bridge::SteamBridgeInstallResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let data_root = local_data_root();
        let steam_dir = data_root.join("bridges").join("steamworks");
        steam_bridge::import_steam_bridge_from_path(&data_root, &steam_dir, Path::new(&file_path))
    })
    .await
    .map_err(|e| format!("Ошибка фоновой задачи импорта Steam-моста: {e}"))?
}

#[tauri::command]
fn launch_game(
    app: State<'_, AppState>,
    game_id: String,
    use_bridge: Option<bool>,
    launch_mode: Option<String>,
    game_port: Option<u16>,
    enable_overlay: Option<bool>,
    enable_offline_cloud_patch: Option<bool>,
) -> Result<(), String> {
    let state = expect_state(app.daemon.send_command(IpcCommand::GetState)?)?;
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
            Command::new(explorer)
                .arg(format!("steam://rungameid/{app_id}"))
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

    let mut extra_env = vec![
        (
            "LOCALMULTI_IPC_PORT".to_string(),
            app.daemon.ipc_port().to_string(),
        ),
        ("LOCALMULTI_ROLE".to_string(), state.session.status.clone()),
        (
            "LOCALMULTI_PEER_NAME".to_string(),
            state.player_name.clone(),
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
        let porthole_status = app.porthole.status();
        let peer_addrs: Vec<String> = state.session.peers.iter().map(|p| p.addr.clone()).collect();

        let offline_patch = if enable_offline_cloud_patch.unwrap_or(true) {
            unity_patcher::prepare_offline_cloud_patch(
                &local_data_root(),
                &game.id,
                Path::new(&game.inspection.game_dir),
            )?
        } else {
            None
        };

        if let Some((ref target_name, ref patched_path, _count)) = offline_patch {
            extra_env.push((
                "LOCALMULTI_FILE_REDIRECTS".to_string(),
                format!("{target_name}={}", patched_path.to_string_lossy()),
            ));
        }

        if !bridges.steam_bridge_present
            && offline_patch.is_none()
            && game.inspection.steam_app_id.is_some()
        {
            return Err(
                "Steam LAN-мост (steam_api64.dll) не установлен. Откройте «Диагностика и Мост» и нажмите «Установить Steam-мост» или «Импорт .7z/.dll»."
                    .to_string(),
            );
        }

        let broadcast_ipv4s = if bridges.steam_bridge_present {
            let params = steam_bridge::SteamBridgeLaunchParams {
                game_id: game.id.clone(),
                steam_app_id: game.inspection.steam_app_id.clone(),
                player_name: state.player_name.clone(),
                instance_id: app.instance_id,
                session_role: state.session.status.clone(),
                host_addr: state.session.host_addr.clone(),
                peer_addrs,
                porthole_game_endpoint: porthole_status.game_endpoint.clone(),
                custom_game_port: game_port,
                overlay_enabled: enable_overlay.unwrap_or(true),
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
            prepared.broadcast_ipv4s
        } else {
            steam_bridge::collect_broadcast_lists(
                state.session.host_addr.as_deref(),
                &peer_addrs,
                porthole_status.game_endpoint.as_deref(),
            )
            .1
        };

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

        injector::launch_game_with_bridge(
            exe_path,
            Path::new(&game.inspection.game_dir),
            &bridge_dll,
            &extra_env,
        )?;
        return Ok(());
    }

    let mut cmd = Command::new(exe_path);
    cmd.current_dir(&game.inspection.game_dir);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.spawn()
        .map_err(|e| format!("Не удалось запустить игру: {e}"))?;
    Ok(())
}

#[tauri::command]
fn spawn_second_instance() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Не удалось определить путь к лаунчеру: {e}"))?;
    Command::new(exe)
        .args(["--instance", "2"])
        .spawn()
        .map_err(|e| format!("Не удалось запустить второе окно: {e}"))?;
    Ok(())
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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let instance_id = parse_instance_id();

    let app = tauri::Builder::default()
        .setup(move |app| {
            let daemon = Arc::new(
                DaemonClient::start(instance_id, app.handle().clone())
                    .map_err(std::io::Error::other)?,
            );
            app.manage(AppState {
                instance_id,
                daemon,
                porthole: PortholeManager::new(),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_bootstrap_info,
            get_state,
            get_bridges_status,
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
            porthole_expose,
            porthole_connect,
            porthole_stop,
            open_porthole_gui,
            read_bridge_log,
            install_steam_bridge,
            import_steam_bridge,
            launch_game,
            spawn_second_instance
        ])
        .build(tauri::generate_context!())
        .expect("Ошибка запуска Tauri-приложения LocalMulti");

    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            if let Some(state) = app_handle.try_state::<AppState>() {
                state.porthole.stop();
                state.daemon.shutdown();
            }
        }
    });
}
