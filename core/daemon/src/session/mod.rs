mod types;

use crate::inspector::{
    discover_store_game_dirs, hex_encode, inspect_game_dir_with_library, make_game_id,
    scan_directory_recursive,
};
use crate::mod_sync::{
    build_host_allowlist, download_single_file, game_mod_library_dir, import_mod_file,
    sync_missing_mods, workshop_sync_key, ModSyncServer, SHARED_SAVE_SYNC_KEY,
};
use crate::storage::{ConfigStorage, PersistedConfig};
use localmulti_protocol::net::LanPacket;
use localmulti_protocol::{
    compute_mod_diff, sanitize_text, validate_max_players, validate_player_name, validate_port,
    validate_room_name, ChatMessage, DaemonStateSnapshot, GameInspection, GameProfile, ModManifest,
    PeerInfo, PreflightInfo, RoomSummary, SessionStateSnapshot, SharedBridgeOffer, SharedSaveOffer,
    SharedWorkshopOffer, MAX_CHAT_TEXT_LEN, MAX_WORKSHOP_OFFERS, PROTOCOL_VERSION,
};
use localmulti_transport::lan::LanTransport;
use localmulti_transport::{Transport, TransportError};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use types::{
    bridge_sync_meta, current_epoch_ms, format_utc_hhmm, fs_safe_game_id, parse_ipv4_list,
    push_chat_bounded, ActiveSession, DiscoveredRoomEntry, RemotePeer, SharedBridgeSlots,
};

const BEACON_INTERVAL: Duration = Duration::from_millis(1500);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(2);
const ROOM_TTL: Duration = Duration::from_secs(12);
const PEER_TIMEOUT: Duration = Duration::from_secs(25);
const JOIN_TIMEOUT: Duration = Duration::from_secs(12);
const JOIN_RETRY_INTERVAL: Duration = Duration::from_millis(1000);
const RECONNECT_INTERVAL: Duration = Duration::from_secs(3);
const MAX_RECONNECT_ATTEMPTS: u8 = 10;
const MAX_SHARED_SAVE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_SHARED_WORKSHOP_BYTES: u64 = 512 * 1024 * 1024;
const MAX_PACKETS_PER_TICK: usize = 64;
const MAX_DISCOVERED_ROOMS: usize = 64;
pub struct PreparedSingleDownload {
    pub sync_ip: String,
    pub sync_port: u16,
    pub sync_token: String,
    pub sync_key: String,
    pub expected_sha256: String,
    pub dest_dir: std::path::PathBuf,
    pub dest_name: String,
}

impl PreparedSingleDownload {
    pub fn execute(self) -> Result<String, String> {
        let out_path = download_single_file(
            &self.sync_ip,
            self.sync_port,
            &self.sync_token,
            &self.sync_key,
            &self.expected_sha256,
            &self.dest_dir,
            &self.dest_name,
        )?;
        Ok(out_path.to_string_lossy().to_string())
    }
}

pub struct PreparedModSync {
    pub sync_ip: String,
    pub sync_port: u16,
    pub sync_token: String,
    pub game_id: String,
    pub game_dir: String,
    pub host_manifest: ModManifest,
    pub diff: localmulti_protocol::ModDiff,
    pub dest_dir: std::path::PathBuf,
}

impl PreparedModSync {
    pub fn execute(self) -> Result<(String, String, ModManifest, Vec<String>), String> {
        let synced = sync_missing_mods(
            &self.sync_ip,
            self.sync_port,
            &self.sync_token,
            &self.host_manifest,
            &self.diff,
            &self.dest_dir,
        )?;
        Ok((self.game_id, self.game_dir, self.host_manifest, synced))
    }
}

pub struct SessionManager {
    storage: ConfigStorage,
    transport: LanTransport,
    peer_id: String,
    player_name: String,
    bind_ip: Ipv4Addr,
    broadcast_addrs: Vec<Ipv4Addr>,
    local_loopback_discovery: bool,
    discovery_port: u16,
    preferred_session_port: u16,
    games: Vec<GameProfile>,
    discovered_rooms: BTreeMap<String, DiscoveredRoomEntry>,
    active: ActiveSession,
    /// When joining through Porthole, TCP sync may listen on a remapped local port.
    mod_sync_endpoint_override: Option<(Ipv4Addr, u16)>,
    local_preflight: PreflightInfo,
    dirty: bool,
}

impl SessionManager {
    pub fn new(
        storage: ConfigStorage,
        discovery_port: u16,
        preferred_session_port: u16,
    ) -> Result<Self, String> {
        let cfg = storage.load_or_init()?;
        let bind_ip = cfg
            .bind_ip
            .parse::<Ipv4Addr>()
            .unwrap_or(Ipv4Addr::UNSPECIFIED);
        let broadcast_addrs = parse_ipv4_list(&cfg.broadcast_addrs);

        let transport = LanTransport::new(
            bind_ip,
            discovery_port,
            preferred_session_port,
            broadcast_addrs.clone(),
            cfg.local_loopback_discovery,
        )
        .map_err(|e| format!("Ошибка инициализации LAN-транспорта: {e}"))?;

        let actual_discovery_port = transport.local_discovery_port();
        let effective_bind_ip = transport.effective_bind_ip();

        let mut games = Vec::new();
        for dir_str in &cfg.game_dirs {
            let p = Path::new(dir_str);
            if p.is_dir() {
                let candidate_id = fs_safe_game_id(p);
                let lib_dir = candidate_id
                    .as_deref()
                    .and_then(|id| game_mod_library_dir(storage.data_dir(), id).ok());
                if let Ok(inspection) = inspect_game_dir_with_library(p, lib_dir.as_deref()) {
                    let id = make_game_id(Path::new(&inspection.game_dir));
                    if !games.iter().any(|g: &GameProfile| g.id == id) {
                        games.push(GameProfile { id, inspection });
                    }
                }
            }
        }

        let mut peer_bytes = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut peer_bytes);
        let peer_id = hex_encode(&peer_bytes);

        let player_name =
            validate_player_name(&cfg.player_name).unwrap_or_else(|_| "Игрок".to_string());

        #[cfg_attr(test, allow(unused_mut))]
        let mut mgr = Self {
            storage,
            transport,
            peer_id,
            player_name,
            bind_ip: effective_bind_ip,
            broadcast_addrs,
            local_loopback_discovery: cfg.local_loopback_discovery,
            discovery_port: actual_discovery_port,
            preferred_session_port,
            games,
            discovered_rooms: BTreeMap::new(),
            active: ActiveSession::Idle {
                error_message: None,
            },
            mod_sync_endpoint_override: None,
            local_preflight: PreflightInfo::default(),
            dirty: false,
        };

        #[cfg(not(test))]
        if cfg.game_dirs.is_empty() {
            let _ = mgr.auto_discover_store_games();
            mgr.dirty = false;
        }

        Ok(mgr)
    }

    pub fn local_session_port(&self) -> u16 {
        self.transport.local_session_port()
    }

    pub fn local_discovery_port(&self) -> u16 {
        self.transport.local_discovery_port()
    }

    pub fn take_dirty(&mut self) -> bool {
        let was = self.dirty;
        self.dirty = false;
        was
    }

    pub fn snapshot(&self) -> DaemonStateSnapshot {
        let session = match &self.active {
            ActiveSession::Idle { error_message } => SessionStateSnapshot {
                status: "idle".to_string(),
                error_message: error_message.clone(),
                ..SessionStateSnapshot::default()
            },
            ActiveSession::Hosting {
                room_id,
                room_name,
                game_id,
                game_name,
                max_players,
                mod_sync_server,
                shared_save,
                shared_bridges,
                shared_workshop,
                game_lobby_id,
                chat_messages,
                host_preflight,
                sync_start_nonce,
                remote_peers,
                ..
            } => {
                let mut peers = Vec::with_capacity(1 + remote_peers.len());
                peers.push(PeerInfo {
                    peer_id: self.peer_id.clone(),
                    player_name: self.player_name.clone(),
                    addr: format!("{}:{}", self.bind_ip, self.transport.local_session_port()),
                    is_host: true,
                    mod_diff: None,
                    ping_ms: Some(0),
                    preflight: Some(host_preflight.clone()),
                });
                for rp in remote_peers {
                    peers.push(rp.info.clone());
                }
                SessionStateSnapshot {
                    status: "hosting".to_string(),
                    room_id: Some(room_id.clone()),
                    room_name: Some(room_name.clone()),
                    game_id: Some(game_id.clone()),
                    game_name: Some(game_name.clone()),
                    host_addr: Some(format!(
                        "{}:{}",
                        self.bind_ip,
                        self.transport.local_session_port()
                    )),
                    session_port: Some(self.transport.local_session_port()),
                    max_players: *max_players,
                    peers,
                    mod_diff: None,
                    error_message: None,
                    mod_sync_port: mod_sync_server.as_ref().map(|s| s.port()),
                    host_manifest: None,
                    shared_save: shared_save.clone(),
                    shared_steam_bridge: shared_bridges.steam.clone(),
                    shared_eos_bridge: shared_bridges.eos.clone(),
                    shared_bepinex_loader: shared_bridges.bepinex.clone(),
                    shared_workshop: shared_workshop.clone(),
                    game_lobby_id: game_lobby_id.clone(),
                    chat_messages: chat_messages.clone(),
                    sync_start_nonce: *sync_start_nonce,
                }
            }
            ActiveSession::Joining {
                host_addr,
                game_id,
                game_name,
                ..
            } => SessionStateSnapshot {
                status: "joining".to_string(),
                room_id: None,
                room_name: None,
                game_id: Some(game_id.clone()),
                game_name: Some(game_name.clone()),
                host_addr: Some(host_addr.to_string()),
                session_port: Some(host_addr.port()),
                max_players: 4,
                peers: Vec::new(),
                mod_diff: None,
                error_message: None,
                mod_sync_port: None,
                host_manifest: None,
                shared_save: None,
                shared_steam_bridge: None,
                shared_eos_bridge: None,
                shared_bepinex_loader: None,
                shared_workshop: Vec::new(),
                game_lobby_id: None,
                chat_messages: Vec::new(),
                sync_start_nonce: 0,
            },
            ActiveSession::Reconnecting {
                room_id,
                room_name,
                game_id,
                game_name,
                host_addr,
                max_players,
                shared_save,
                shared_bridges,
                shared_workshop,
                game_lobby_id,
                chat_messages,
                sync_start_nonce,
                attempts,
                ..
            } => SessionStateSnapshot {
                status: "reconnecting".to_string(),
                room_id: Some(room_id.clone()),
                room_name: Some(room_name.clone()),
                game_id: Some(game_id.clone()),
                game_name: Some(game_name.clone()),
                host_addr: Some(host_addr.to_string()),
                session_port: Some(host_addr.port()),
                max_players: *max_players,
                peers: Vec::new(),
                mod_diff: None,
                error_message: Some(format!(
                    "Переподключение к хосту (попытка {attempts}/{MAX_RECONNECT_ATTEMPTS})…"
                )),
                mod_sync_port: None,
                host_manifest: None,
                shared_save: shared_save.clone(),
                shared_steam_bridge: shared_bridges.steam.clone(),
                shared_eos_bridge: shared_bridges.eos.clone(),
                shared_bepinex_loader: shared_bridges.bepinex.clone(),
                shared_workshop: shared_workshop.clone(),
                game_lobby_id: game_lobby_id.clone(),
                chat_messages: chat_messages.clone(),
                sync_start_nonce: *sync_start_nonce,
            },
            ActiveSession::Joined {
                room_id,
                room_name,
                game_id,
                game_name,
                host_addr,
                max_players,
                peers,
                mod_diff,
                mod_sync_port,
                host_manifest,
                shared_save,
                shared_bridges,
                shared_workshop,
                game_lobby_id,
                chat_messages,
                sync_start_nonce,
                ..
            } => SessionStateSnapshot {
                status: "joined".to_string(),
                room_id: Some(room_id.clone()),
                room_name: Some(room_name.clone()),
                game_id: Some(game_id.clone()),
                game_name: Some(game_name.clone()),
                host_addr: Some(host_addr.to_string()),
                session_port: Some(host_addr.port()),
                max_players: *max_players,
                peers: peers.clone(),
                mod_diff: mod_diff.clone(),
                error_message: None,
                mod_sync_port: *mod_sync_port,
                host_manifest: host_manifest.clone(),
                shared_save: shared_save.clone(),
                shared_steam_bridge: shared_bridges.steam.clone(),
                shared_eos_bridge: shared_bridges.eos.clone(),
                shared_bepinex_loader: shared_bridges.bepinex.clone(),
                shared_workshop: shared_workshop.clone(),
                game_lobby_id: game_lobby_id.clone(),
                chat_messages: chat_messages.clone(),
                sync_start_nonce: *sync_start_nonce,
            },
        };

        let discovered_rooms = self
            .discovered_rooms
            .values()
            .map(|entry| entry.summary.clone())
            .collect();

        DaemonStateSnapshot {
            player_name: self.player_name.clone(),
            bind_ip: self.bind_ip.to_string(),
            broadcast_addrs: self
                .broadcast_addrs
                .iter()
                .map(ToString::to_string)
                .collect(),
            local_loopback_discovery: self.local_loopback_discovery,
            discovery_port: self.discovery_port,
            games: self.games.clone(),
            discovered_rooms,
            session,
        }
    }

    pub fn inspect_game(&self, game_dir: &str) -> Result<GameInspection, String> {
        let p = Path::new(game_dir);
        let lib_dir = fs_safe_game_id(p)
            .and_then(|id| game_mod_library_dir(self.storage.data_dir(), &id).ok());
        inspect_game_dir_with_library(p, lib_dir.as_deref())
    }

    pub fn add_game(&mut self, game_dir: &str) -> Result<GameProfile, String> {
        let p = Path::new(game_dir);
        let candidate_id = fs_safe_game_id(p);
        let lib_dir = candidate_id
            .as_deref()
            .and_then(|id| game_mod_library_dir(self.storage.data_dir(), id).ok());
        let inspection = inspect_game_dir_with_library(p, lib_dir.as_deref())?;
        let id = make_game_id(Path::new(&inspection.game_dir));
        let profile = GameProfile {
            id: id.clone(),
            inspection,
        };

        if let Some(existing) = self.games.iter_mut().find(|g| g.id == id) {
            *existing = profile.clone();
        } else {
            self.games.push(profile.clone());
        }

        self.save_config()?;
        self.recompute_room_mod_diffs();
        self.dirty = true;
        Ok(profile)
    }

    pub fn scan_directory(&mut self, root_dir: &str, max_depth: u8) -> Result<usize, String> {
        let found = scan_directory_recursive(Path::new(root_dir), max_depth)?;
        let mut added_count = 0usize;
        for dir in found {
            let candidate_id = fs_safe_game_id(&dir);
            let lib_dir = candidate_id
                .as_deref()
                .and_then(|id| game_mod_library_dir(self.storage.data_dir(), id).ok());
            if let Ok(inspection) = inspect_game_dir_with_library(&dir, lib_dir.as_deref()) {
                let id = make_game_id(Path::new(&inspection.game_dir));
                let profile = GameProfile {
                    id: id.clone(),
                    inspection,
                };
                if let Some(existing) = self.games.iter_mut().find(|g| g.id == id) {
                    *existing = profile;
                } else {
                    self.games.push(profile);
                    added_count += 1;
                }
            }
        }
        self.save_config()?;
        self.recompute_room_mod_diffs();
        self.dirty = true;
        Ok(added_count)
    }

    pub fn auto_discover_store_games(&mut self) -> Result<usize, String> {
        let found = discover_store_game_dirs();
        let mut added_count = 0usize;
        for dir in found {
            let candidate_id = fs_safe_game_id(&dir);
            let lib_dir = candidate_id
                .as_deref()
                .and_then(|id| game_mod_library_dir(self.storage.data_dir(), id).ok());
            if let Ok(inspection) = inspect_game_dir_with_library(&dir, lib_dir.as_deref()) {
                let id = make_game_id(Path::new(&inspection.game_dir));
                let profile = GameProfile {
                    id: id.clone(),
                    inspection,
                };
                if let Some(existing) = self.games.iter_mut().find(|g| g.id == id) {
                    *existing = profile;
                } else {
                    self.games.push(profile);
                    added_count += 1;
                }
            }
        }
        self.save_config()?;
        self.recompute_room_mod_diffs();
        self.dirty = true;
        Ok(added_count)
    }

    pub fn import_mod(&mut self, game_id: &str, file_path: &str) -> Result<GameProfile, String> {
        let game_dir = self
            .games
            .iter()
            .find(|g| g.id == game_id)
            .map(|g| g.inspection.game_dir.clone())
            .ok_or_else(|| "Игра с таким ID не найдена".to_string())?;
        let _imported_name =
            import_mod_file(self.storage.data_dir(), game_id, Path::new(file_path))?;
        self.add_game(&game_dir)
    }

    pub fn get_mod_library_dir(&self, game_id: &str) -> Result<String, String> {
        let dir = game_mod_library_dir(self.storage.data_dir(), game_id)?;
        Ok(crate::inspector::clean_display_path(&dir))
    }

    pub fn set_mod_sync_endpoint(&mut self, endpoint: Option<&str>) -> Result<(), String> {
        self.mod_sync_endpoint_override = match endpoint {
            None => None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    let (ip_s, port_s) = trimmed.split_once(':').ok_or_else(|| {
                        "Некорректный TCP-адрес канала передачи (ожидается ip:port)".to_string()
                    })?;
                    let ip: Ipv4Addr = ip_s
                        .trim()
                        .parse()
                        .map_err(|_| format!("Некорректный IP канала передачи: {ip_s}"))?;
                    let port: u16 = port_s
                        .trim()
                        .parse()
                        .map_err(|_| format!("Некорректный порт канала передачи: {port_s}"))?;
                    if port < 1024 {
                        return Err("Порт канала передачи должен быть >= 1024".to_string());
                    }
                    Some((ip, port))
                }
            }
        };
        Ok(())
    }

    fn resolve_mod_sync_target(&self, host_ip: &str, mod_sync_port: u16) -> (String, u16) {
        if let Some((ip, port)) = self.mod_sync_endpoint_override {
            (ip.to_string(), port)
        } else {
            (host_ip.to_string(), mod_sync_port)
        }
    }

    pub fn local_peer_id(&self) -> &str {
        &self.peer_id
    }

    pub fn prepare_sync_mods_from_host(&self) -> Result<PreparedModSync, String> {
        let (host_ip, game_id, mod_diff, sync_port, sync_token, host_manifest) = match &self.active
        {
            ActiveSession::Joined {
                host_addr,
                game_id,
                mod_diff,
                mod_sync_port,
                mod_sync_token,
                host_manifest,
                ..
            } => (
                host_addr.ip().to_string(),
                game_id.clone(),
                mod_diff.clone(),
                *mod_sync_port,
                mod_sync_token.clone().unwrap_or_default(),
                host_manifest.clone(),
            ),
            _ => return Err("Синхронизация доступна только при подключении к комнате".to_string()),
        };

        let sync_port =
            sync_port.ok_or_else(|| "Хост не открыл канал синхронизации модов".to_string())?;
        let host_manifest =
            host_manifest.ok_or_else(|| "Манифест модов хоста отсутствует".to_string())?;
        let diff = mod_diff.ok_or_else(|| "Нет отличий модов для синхронизации".to_string())?;

        let game_dir = self
            .games
            .iter()
            .find(|g| g.id == game_id)
            .map(|g| g.inspection.game_dir.clone())
            .ok_or_else(|| "Локальный профиль игры не найден".to_string())?;

        let dest_dir = game_mod_library_dir(self.storage.data_dir(), &game_id)?;
        let (sync_ip, sync_port) = self.resolve_mod_sync_target(&host_ip, sync_port);
        Ok(PreparedModSync {
            sync_ip,
            sync_port,
            sync_token,
            game_id,
            game_dir,
            host_manifest,
            diff,
            dest_dir,
        })
    }

    pub fn finish_sync_mods_from_host(
        &mut self,
        game_id: &str,
        game_dir: &str,
        host_manifest: &ModManifest,
    ) -> Result<(), String> {
        let updated = self.add_game(game_dir)?;
        let new_diff = compute_mod_diff(host_manifest, &updated.inspection.mod_manifest);
        if let ActiveSession::Joined {
            game_id: active_gid,
            mod_diff,
            ..
        } = &mut self.active
        {
            if active_gid == game_id {
                *mod_diff = Some(new_diff);
            }
        }
        self.dirty = true;
        Ok(())
    }

    pub fn sync_mods_from_host(&mut self) -> Result<Vec<String>, String> {
        let prep = self.prepare_sync_mods_from_host()?;
        if prep.diff.missing_on_client.is_empty() && prep.diff.version_mismatch.is_empty() {
            return Ok(Vec::new());
        }
        let (game_id, game_dir, host_manifest, synced) = prep.execute()?;
        self.finish_sync_mods_from_host(&game_id, &game_dir, &host_manifest)?;
        Ok(synced)
    }

    pub fn remove_game(&mut self, game_id: &str) -> Result<(), String> {
        let before = self.games.len();
        self.games.retain(|g| g.id != game_id);
        if self.games.len() == before {
            return Err("Игра с таким ID не найдена".to_string());
        }
        self.save_config()?;
        self.dirty = true;
        Ok(())
    }

    pub fn set_profile(
        &mut self,
        player_name: String,
        bind_ip: String,
        broadcast_addrs: Vec<String>,
        local_loopback_discovery: bool,
    ) -> Result<(), String> {
        let valid_name = validate_player_name(&player_name)?;
        let parsed_ip = bind_ip
            .trim()
            .parse::<Ipv4Addr>()
            .map_err(|_| format!("Некорректный IPv4-адрес интерфейса: {bind_ip}"))?;
        let parsed_bcast = parse_ipv4_list(&broadcast_addrs);

        self.transport
            .update_network(
                parsed_ip,
                self.preferred_session_port,
                parsed_bcast.clone(),
                local_loopback_discovery,
            )
            .map_err(|e| format!("Не удалось обновить сетевой интерфейс: {e}"))?;

        self.player_name = valid_name;
        self.bind_ip = self.transport.effective_bind_ip();
        self.broadcast_addrs = parsed_bcast;
        self.local_loopback_discovery = local_loopback_discovery;
        self.save_config()?;
        self.dirty = true;
        Ok(())
    }

    pub fn host_room(
        &mut self,
        game_id: &str,
        room_name: String,
        max_players: u8,
        session_port: u16,
    ) -> Result<(), String> {
        let valid_room = validate_room_name(&room_name)?;
        let valid_max = validate_max_players(max_players)?;
        validate_port(session_port)?;

        let game = self
            .games
            .iter()
            .find(|g| g.id == game_id)
            .cloned()
            .ok_or_else(|| "Сначала выберите добавленную игру".to_string())?;

        self.leave_or_close_internal();

        if session_port != self.transport.local_session_port() {
            self.preferred_session_port = session_port;
            self.transport
                .update_network(
                    self.bind_ip,
                    session_port,
                    self.broadcast_addrs.clone(),
                    self.local_loopback_discovery,
                )
                .map_err(|e| format!("Не удалось открыть порт сессии: {e}"))?;
        }

        // Tunnels such as Porthole deliver joiners from loopback. On Windows a UDP socket
        // bound to one adapter address (LAN / Radmin VPN) neither receives datagrams from
        // 127.0.0.1 nor can reply to them, so a host pinned to an adapter IP silently drops
        // every tunnelled JoinRequest. Listen on all interfaces while hosting; the chosen
        // adapter address is still advertised and used for mod sync.
        let effective_ip = self.transport.effective_bind_ip();
        if !effective_ip.is_unspecified() && !effective_ip.is_loopback() {
            self.transport
                .update_network(
                    Ipv4Addr::UNSPECIFIED,
                    self.transport.local_session_port(),
                    self.broadcast_addrs.clone(),
                    self.local_loopback_discovery,
                )
                .map_err(|e| format!("Не удалось открыть порт сессии для туннеля: {e}"))?;
        }

        let mut room_bytes = [0u8; 6];
        rand::thread_rng().fill_bytes(&mut room_bytes);
        let room_id = hex_encode(&room_bytes);

        let local_lib = game_mod_library_dir(self.storage.data_dir(), &game.id).ok();
        let allowlist = build_host_allowlist(
            Path::new(&game.inspection.game_dir),
            local_lib.as_deref(),
            &game.inspection.mod_manifest,
        );
        // Bind on all interfaces: Porthole forwards TCP to 127.0.0.1, and a socket
        // pinned to a LAN/Radmin adapter IP is unreachable from loopback on Windows.
        // Do not swallow bind failures: a host without ModSync silently breaks mod/save
        // transfers for every joiner.
        let mod_sync_server = Some(ModSyncServer::start(Ipv4Addr::UNSPECIFIED, allowlist)?);

        self.active = ActiveSession::Hosting {
            room_id,
            room_name: valid_room,
            game_id: game.id,
            game_name: game.inspection.game_name,
            steam_app_id: game.inspection.steam_app_id,
            max_players: valid_max,
            host_manifest: game.inspection.mod_manifest,
            mod_sync_server,
            shared_save: None,
            shared_bridges: SharedBridgeSlots::default(),
            shared_workshop: Vec::new(),
            game_lobby_id: None,
            chat_messages: Vec::new(),
            next_chat_id: 1,
            host_preflight: self.local_preflight.clone(),
            sync_start_nonce: 0,
            remote_peers: Vec::new(),
            last_beacon_at: None,
        };
        self.send_beacon_if_hosting();
        self.dirty = true;
        Ok(())
    }

    pub fn set_game_lobby_id(&mut self, raw_lobby_id: Option<&str>) -> Result<(), String> {
        let normalized = match raw_lobby_id {
            Some(raw) if !raw.trim().is_empty() => Some(
                localmulti_protocol::sanitize_game_lobby_id(raw)
                    .ok_or_else(|| "Некорректный ID игрового лобби".to_string())?,
            ),
            _ => None,
        };

        let (room_id_cloned, targets) = match &mut self.active {
            ActiveSession::Hosting {
                room_id,
                game_lobby_id,
                remote_peers,
                ..
            } => {
                if *game_lobby_id == normalized {
                    return Ok(());
                }
                *game_lobby_id = normalized.clone();
                (
                    room_id.clone(),
                    remote_peers.iter().map(|p| p.sock_addr).collect::<Vec<_>>(),
                )
            }
            _ => return Ok(()),
        };

        let pkt = LanPacket::LobbySync {
            room_id: room_id_cloned,
            lobby_id: normalized,
        };
        for addr in targets {
            let _ = self.transport.send_packet(addr, &pkt);
        }
        self.dirty = true;
        Ok(())
    }

    pub fn send_chat_message(&mut self, raw_text: &str, raw_kind: &str) -> Result<(), String> {
        let text = sanitize_text(raw_text, MAX_CHAT_TEXT_LEN);
        if text.is_empty() {
            return Err("Сообщение чата не может быть пустым".to_string());
        }
        let kind = match raw_kind.trim().to_ascii_lowercase().as_str() {
            "config" => "config".to_string(),
            "system" => "system".to_string(),
            "invite" => "invite".to_string(),
            _ => "chat".to_string(),
        };
        let player_name = self.player_name.clone();
        let peer_id = self.peer_id.clone();

        match &mut self.active {
            ActiveSession::Hosting {
                room_id,
                chat_messages,
                next_chat_id,
                remote_peers,
                ..
            } => {
                let msg = ChatMessage {
                    id: *next_chat_id,
                    sender_name: player_name,
                    sender_peer_id: peer_id,
                    text,
                    timestamp_display: format_utc_hhmm(),
                    kind,
                };
                *next_chat_id = next_chat_id.saturating_add(1);
                push_chat_bounded(chat_messages, msg.clone());
                let pkt = LanPacket::ChatBroadcast {
                    room_id: room_id.clone(),
                    message: msg,
                };
                for peer in remote_peers.iter() {
                    let _ = self.transport.send_packet(peer.sock_addr, &pkt);
                }
                self.dirty = true;
                Ok(())
            }
            ActiveSession::Joined {
                room_id, host_addr, ..
            } => {
                let pkt = LanPacket::ChatSend {
                    room_id: room_id.clone(),
                    peer_id,
                    text,
                    kind,
                };
                self.transport
                    .send_packet(*host_addr, &pkt)
                    .map_err(|e| format!("Не удалось отправить сообщение в комнату: {e}"))
            }
            _ => Err("Чат доступен только в активной комнате".to_string()),
        }
    }

    pub fn set_peer_preflight(&mut self, mut preflight: PreflightInfo) -> Result<(), String> {
        preflight.exe_fingerprint = preflight
            .exe_fingerprint
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .take(16)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        self.local_preflight = preflight.clone();

        let peer_id = self.peer_id.clone();
        let mut broadcast_room_id: Option<String> = None;
        match &mut self.active {
            ActiveSession::Hosting {
                room_id,
                host_preflight,
                ..
            } => {
                *host_preflight = preflight;
                broadcast_room_id = Some(room_id.clone());
                self.dirty = true;
            }
            ActiveSession::Joined {
                room_id,
                host_addr,
                peers,
                ..
            } => {
                if let Some(local_p) = peers.iter_mut().find(|p| p.peer_id == peer_id) {
                    local_p.preflight = Some(preflight.clone());
                }
                let pkt = LanPacket::PeerPreflightUpdate {
                    room_id: room_id.clone(),
                    peer_id,
                    preflight,
                };
                self.transport
                    .send_packet(*host_addr, &pkt)
                    .map_err(|e| format!("Не удалось отправить статус готовности хосту: {e}"))?;
                self.dirty = true;
            }
            _ => {}
        }
        if let Some(rid) = broadcast_room_id {
            self.broadcast_peer_list(&rid);
        }
        Ok(())
    }

    pub fn trigger_sync_start(&mut self) -> Result<u64, String> {
        match &mut self.active {
            ActiveSession::Hosting {
                room_id,
                sync_start_nonce,
                remote_peers,
                ..
            } => {
                *sync_start_nonce = sync_start_nonce.saturating_add(1).max(1);
                let nonce = *sync_start_nonce;
                let pkt = LanPacket::SyncStartSignal {
                    room_id: room_id.clone(),
                    nonce,
                };
                for peer in remote_peers.iter() {
                    let _ = self.transport.send_packet(peer.sock_addr, &pkt);
                }
                self.dirty = true;
                Ok(nonce)
            }
            _ => Err("Синхронный старт доступен только хосту комнаты".to_string()),
        }
    }

    pub fn close_room(&mut self) {
        self.leave_or_close_internal();
        self.dirty = true;
    }

    fn send_join_request_for_game(
        &self,
        host_addr: SocketAddr,
        game: &GameProfile,
    ) -> Result<(), String> {
        let req = LanPacket::JoinRequest {
            protocol_version: PROTOCOL_VERSION,
            peer_id: self.peer_id.clone(),
            player_name: self.player_name.clone(),
            game_id: game.id.clone(),
            game_name: game.inspection.game_name.clone(),
            steam_app_id: game.inspection.steam_app_id.clone(),
            client_manifest: game.inspection.mod_manifest.clone(),
        };
        self.transport
            .send_packet(host_addr, &req)
            .map_err(|e| format!("Не удалось отправить запрос подключения: {e}"))
    }

    pub fn join_room(
        &mut self,
        host_ip: &str,
        session_port: u16,
        game_id: &str,
    ) -> Result<(), String> {
        validate_port(session_port)?;
        let parsed_ip = host_ip
            .trim()
            .parse::<Ipv4Addr>()
            .map_err(|_| format!("Некорректный IPv4-адрес хоста: {host_ip}"))?;

        let game = self
            .games
            .iter()
            .find(|g| g.id == game_id)
            .cloned()
            .ok_or_else(|| "Выберите игру для подключения к комнате".to_string())?;

        let preserved_override = if parsed_ip.is_loopback() {
            self.mod_sync_endpoint_override
        } else {
            None
        };
        self.leave_or_close_internal();
        self.mod_sync_endpoint_override = preserved_override;

        if parsed_ip.is_loopback()
            && self.transport.effective_bind_ip() != Ipv4Addr::UNSPECIFIED
            && !self.transport.effective_bind_ip().is_loopback()
        {
            self.transport
                .update_network(
                    Ipv4Addr::UNSPECIFIED,
                    self.transport.local_session_port(),
                    self.broadcast_addrs.clone(),
                    self.local_loopback_discovery,
                )
                .map_err(|e| {
                    format!("Не удалось переключить локальный UDP-сокет на loopback: {e}")
                })?;
        }

        let host_addr = SocketAddr::V4(SocketAddrV4::new(parsed_ip, session_port));
        self.send_join_request_for_game(host_addr, &game)?;

        let started = Instant::now();
        self.active = ActiveSession::Joining {
            host_addr,
            game_id: game.id,
            game_name: game.inspection.game_name,
            started_at: started,
            last_request_at: started,
        };
        self.dirty = true;
        Ok(())
    }

    fn read_validated_bundle(
        bundle_path: &str,
        fallback_name: &str,
        err_label: &str,
        max_bytes: u64,
    ) -> Result<(std::path::PathBuf, String, String, u64), String> {
        use std::io::Read;
        let path = Path::new(bundle_path);
        let meta =
            std::fs::symlink_metadata(path).map_err(|e| format!("{err_label} недоступен: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("Недопустимый файл передачи ({err_label})"));
        }
        if meta.len() == 0 || meta.len() > max_bytes {
            return Err(format!(
                "Размер файла передачи ({err_label}) превышает лимит {} MiB",
                max_bytes / (1024 * 1024)
            ));
        }

        let mut file = std::fs::File::open(path)
            .map_err(|e| format!("Не удалось прочитать {err_label}: {e}"))?;
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("Не удалось прочитать {err_label}: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let sha = hex_encode(&hasher.finalize());
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(fallback_name);

        Ok((
            path.to_path_buf(),
            sanitize_text(file_name, 128),
            sha,
            meta.len(),
        ))
    }

    pub fn publish_shared_save(
        &mut self,
        bundle_path: &str,
        created_at_display: &str,
    ) -> Result<(), String> {
        let (path, file_name, sha, size_bytes) = Self::read_validated_bundle(
            bundle_path,
            "world.lmsave",
            "сохранения",
            MAX_SHARED_SAVE_BYTES,
        )?;

        let offer = SharedSaveOffer {
            file_name,
            sha256: sha,
            size_bytes,
            created_at_display: sanitize_text(created_at_display, 32),
            host_name: self.player_name.clone(),
        };

        let (active_room_id, peers_to_notify) = match &mut self.active {
            ActiveSession::Hosting {
                room_id,
                mod_sync_server,
                shared_save,
                remote_peers,
                ..
            } => {
                let srv = mod_sync_server.as_ref().ok_or_else(|| {
                    "TCP-канал передачи файлов для этой комнаты не запущен".to_string()
                })?;
                srv.register_file(SHARED_SAVE_SYNC_KEY.to_string(), path.to_path_buf());
                *shared_save = Some(offer.clone());
                let peers: Vec<SocketAddr> = remote_peers.iter().map(|rp| rp.sock_addr).collect();
                (room_id.clone(), peers)
            }
            _ => {
                return Err("Передача мира по P2P доступна только хосту комнаты".to_string());
            }
        };

        let sync_pkt = LanPacket::SaveOfferSync {
            room_id: active_room_id,
            offer: Some(offer),
        };
        for addr in peers_to_notify {
            let _ = self.transport.send_packet(addr, &sync_pkt);
        }
        self.dirty = true;
        Ok(())
    }

    pub fn prepare_download_shared_save(&self) -> Result<PreparedSingleDownload, String> {
        let (host_ip, sync_port, sync_token, game_id, offer) = match &self.active {
            ActiveSession::Joined {
                host_addr,
                mod_sync_port,
                mod_sync_token,
                game_id,
                shared_save,
                ..
            } => {
                let port = mod_sync_port
                    .ok_or_else(|| "Хост не открыл TCP-канал передачи мира".to_string())?;
                let offer = shared_save
                    .clone()
                    .ok_or_else(|| "Хост ещё не отправил сохранение мира".to_string())?;
                (
                    host_addr.ip().to_string(),
                    port,
                    mod_sync_token.clone().unwrap_or_default(),
                    game_id.clone(),
                    offer,
                )
            }
            _ => {
                return Err(
                    "Скачивание сохранения доступно только участнику активной комнаты".to_string(),
                );
            }
        };

        let dest_dir = self.storage.data_dir().join("saves").join("_incoming");
        let dest_name = format!("{game_id}.lmsave");
        let (sync_ip, sync_port) = self.resolve_mod_sync_target(&host_ip, sync_port);
        Ok(PreparedSingleDownload {
            sync_ip,
            sync_port,
            sync_token,
            sync_key: SHARED_SAVE_SYNC_KEY.to_string(),
            expected_sha256: offer.sha256,
            dest_dir,
            dest_name,
        })
    }

    pub fn download_shared_save(&mut self) -> Result<String, String> {
        self.prepare_download_shared_save()?.execute()
    }

    pub fn publish_shared_bridge(
        &mut self,
        kind: &str,
        bundle_path: &str,
        variant: &str,
    ) -> Result<(), String> {
        let (norm_kind, sync_key, default_name, label, _) = bridge_sync_meta(kind)?;
        let (path, file_name, sha, size_bytes) =
            Self::read_validated_bundle(bundle_path, default_name, label, MAX_SHARED_SAVE_BYTES)?;

        let offer = SharedBridgeOffer {
            kind: norm_kind.to_string(),
            file_name,
            sha256: sha,
            size_bytes,
            variant: sanitize_text(variant, 64),
        };

        let (active_room_id, peers_to_notify) = match &mut self.active {
            ActiveSession::Hosting {
                room_id,
                mod_sync_server,
                shared_bridges,
                remote_peers,
                ..
            } => {
                let srv = mod_sync_server.as_ref().ok_or_else(|| {
                    "TCP-канал передачи файлов для этой комнаты не запущен".to_string()
                })?;
                srv.register_file(sync_key.to_string(), path);
                if let Some(slot) = shared_bridges.slot_mut(norm_kind) {
                    *slot = Some(offer.clone());
                }
                let peers: Vec<SocketAddr> = remote_peers.iter().map(|rp| rp.sock_addr).collect();
                (room_id.clone(), peers)
            }
            _ => {
                return Err(
                    "Раздача LAN-мостов и загрузчиков по P2P доступна только хосту комнаты"
                        .to_string(),
                );
            }
        };

        let sync_pkt = LanPacket::BridgeOfferSync {
            room_id: active_room_id,
            offer: Some(offer),
        };
        for addr in peers_to_notify {
            let _ = self.transport.send_packet(addr, &sync_pkt);
        }
        self.dirty = true;
        Ok(())
    }

    pub fn prepare_download_shared_bridge(
        &self,
        kind: &str,
    ) -> Result<PreparedSingleDownload, String> {
        let (norm_kind, sync_key, _, label, incoming_name) = bridge_sync_meta(kind)?;
        let (host_ip, sync_port, sync_token, offer) = match &self.active {
            ActiveSession::Joined {
                host_addr,
                mod_sync_port,
                mod_sync_token,
                shared_bridges,
                ..
            } => {
                let port = mod_sync_port
                    .ok_or_else(|| "Хост не открыл TCP-канал передачи файлов".to_string())?;
                let offer = shared_bridges
                    .slot(norm_kind)
                    .and_then(|s| s.clone())
                    .ok_or_else(|| format!("Хост не поделился {label} по P2P"))?;
                (
                    host_addr.ip().to_string(),
                    port,
                    mod_sync_token.clone().unwrap_or_default(),
                    offer,
                )
            }
            _ => {
                return Err(
                    "Получение моста от хоста доступно только участнику комнаты".to_string()
                );
            }
        };

        let dest_dir = self.storage.data_dir().join("tmp");
        let (sync_ip, sync_port) = self.resolve_mod_sync_target(&host_ip, sync_port);
        Ok(PreparedSingleDownload {
            sync_ip,
            sync_port,
            sync_token,
            sync_key: sync_key.to_string(),
            expected_sha256: offer.sha256,
            dest_dir,
            dest_name: incoming_name.to_string(),
        })
    }

    pub fn download_shared_bridge(&mut self, kind: &str) -> Result<String, String> {
        self.prepare_download_shared_bridge(kind)?.execute()
    }

    pub fn hash_validated_workshop_bundle(
        bundle_path: &str,
    ) -> Result<(std::path::PathBuf, String, u64), String> {
        let (path, _, sha, size_bytes) = Self::read_validated_bundle(
            bundle_path,
            "pack.lmpack",
            "пака Workshop",
            MAX_SHARED_WORKSHOP_BYTES,
        )?;
        Ok((path, sha, size_bytes))
    }

    pub fn commit_shared_workshop_pack(
        &mut self,
        app_id: &str,
        workshop_id: &str,
        title: &str,
        path: std::path::PathBuf,
        sha: String,
        size_bytes: u64,
    ) -> Result<(), String> {
        let app_clean = app_id.trim();
        let ws_clean = workshop_id.trim();
        if app_clean.is_empty()
            || app_clean.len() > 16
            || !app_clean.bytes().all(|b| b.is_ascii_digit())
        {
            return Err("Некорректный Steam AppID для пака Workshop".to_string());
        }
        let sync_key = workshop_sync_key(ws_clean)?;
        let offer = SharedWorkshopOffer {
            app_id: app_clean.to_string(),
            workshop_id: ws_clean.to_string(),
            title: sanitize_text(title, 96),
            sha256: sha,
            size_bytes,
        };

        let (active_room_id, all_offers, peers_to_notify) = match &mut self.active {
            ActiveSession::Hosting {
                room_id,
                mod_sync_server,
                shared_workshop,
                remote_peers,
                ..
            } => {
                let srv = mod_sync_server.as_ref().ok_or_else(|| {
                    "TCP-канал передачи файлов для этой комнаты не запущен".to_string()
                })?;
                srv.register_file(sync_key, path);
                if let Some(existing) = shared_workshop
                    .iter_mut()
                    .find(|o| o.workshop_id == offer.workshop_id)
                {
                    *existing = offer;
                } else {
                    if shared_workshop.len() >= MAX_WORKSHOP_OFFERS {
                        return Err(format!(
                            "Превышен лимит паков Workshop ({MAX_WORKSHOP_OFFERS})"
                        ));
                    }
                    shared_workshop.push(offer);
                }
                let peers: Vec<SocketAddr> = remote_peers.iter().map(|rp| rp.sock_addr).collect();
                (room_id.clone(), shared_workshop.clone(), peers)
            }
            _ => {
                return Err("Раздача паков Workshop доступна только хосту комнаты".to_string());
            }
        };

        let sync_pkt = LanPacket::WorkshopOfferSync {
            room_id: active_room_id,
            offers: all_offers,
        };
        for addr in peers_to_notify {
            let _ = self.transport.send_packet(addr, &sync_pkt);
        }
        self.dirty = true;
        Ok(())
    }

    pub fn publish_shared_workshop_pack(
        &mut self,
        app_id: &str,
        workshop_id: &str,
        title: &str,
        bundle_path: &str,
    ) -> Result<(), String> {
        let (path, sha, size_bytes) = Self::hash_validated_workshop_bundle(bundle_path)?;
        self.commit_shared_workshop_pack(app_id, workshop_id, title, path, sha, size_bytes)
    }

    pub fn prepare_download_shared_workshop_pack(
        &self,
        workshop_id: &str,
    ) -> Result<PreparedSingleDownload, String> {
        let ws_clean = workshop_id.trim();
        let sync_key = workshop_sync_key(ws_clean)?;
        let (host_ip, sync_port, sync_token, offer) = match &self.active {
            ActiveSession::Joined {
                host_addr,
                mod_sync_port,
                mod_sync_token,
                shared_workshop,
                ..
            } => {
                let port = mod_sync_port
                    .ok_or_else(|| "Хост не открыл TCP-канал передачи файлов".to_string())?;
                let offer = shared_workshop
                    .iter()
                    .find(|o| o.workshop_id == ws_clean)
                    .cloned()
                    .ok_or_else(|| format!("Хост не раздаёт пак Workshop #{ws_clean}"))?;
                (
                    host_addr.ip().to_string(),
                    port,
                    mod_sync_token.clone().unwrap_or_default(),
                    offer,
                )
            }
            _ => {
                return Err(
                    "Скачивание пака Workshop доступно только участнику комнаты".to_string()
                );
            }
        };

        let dest_dir = self.storage.data_dir().join("tmp");
        let dest_name = format!("workshop_in_{ws_clean}.lmpack");
        let (sync_ip, sync_port) = self.resolve_mod_sync_target(&host_ip, sync_port);
        Ok(PreparedSingleDownload {
            sync_ip,
            sync_port,
            sync_token,
            sync_key,
            expected_sha256: offer.sha256,
            dest_dir,
            dest_name,
        })
    }

    pub fn download_shared_workshop_pack(&mut self, workshop_id: &str) -> Result<String, String> {
        self.prepare_download_shared_workshop_pack(workshop_id)?
            .execute()
    }

    pub fn leave_room(&mut self) {
        self.leave_or_close_internal();
        self.dirty = true;
    }

    pub fn refresh_discovery(&mut self) {
        self.discovered_rooms.clear();
        self.dirty = true;
    }

    pub fn tick(&mut self) -> Vec<String> {
        let mut logs = Vec::new();
        let now = Instant::now();

        for _ in 0..MAX_PACKETS_PER_TICK {
            match self.transport.poll_discovery() {
                Ok(Some(msg)) => self.handle_discovery_packet(msg.from, msg.packet, now),
                Ok(None) => break,
                Err(TransportError::Protocol(_)) => continue,
                Err(_) => break,
            }
        }

        for _ in 0..MAX_PACKETS_PER_TICK {
            match self.transport.poll_packet() {
                Ok(Some(msg)) => self.handle_session_packet(msg.from, msg.packet, now, &mut logs),
                Ok(None) => break,
                Err(TransportError::Protocol(_)) => continue,
                Err(_) => break,
            }
        }

        let prev_room_count = self.discovered_rooms.len();
        self.discovered_rooms
            .retain(|_, entry| now.duration_since(entry.last_seen) <= ROOM_TTL);
        if self.discovered_rooms.len() != prev_room_count {
            self.dirty = true;
        }

        let mut retry_target: Option<(SocketAddr, String, String)> = None;

        match &mut self.active {
            ActiveSession::Hosting {
                last_beacon_at,
                remote_peers,
                room_id,
                ..
            } => {
                let due = match last_beacon_at {
                    None => true,
                    Some(prev) => now.duration_since(*prev) >= BEACON_INTERVAL,
                };
                if due {
                    *last_beacon_at = Some(now);
                    self.send_beacon_if_hosting();
                } else {
                    let before = remote_peers.len();
                    remote_peers.retain(|p| now.duration_since(p.last_seen) <= PEER_TIMEOUT);
                    if remote_peers.len() != before {
                        let room_id_cloned = room_id.clone();
                        logs.push("Отключён неактивный игрок по таймауту".to_string());
                        self.broadcast_peer_list(&room_id_cloned);
                        self.dirty = true;
                    }
                }
            }
            ActiveSession::Joining {
                host_addr,
                game_id,
                game_name,
                started_at,
                last_request_at,
            } => {
                if now.duration_since(*started_at) >= JOIN_TIMEOUT {
                    self.active = ActiveSession::Idle {
                        error_message: Some("Таймаут подключения к комнате".to_string()),
                    };
                    logs.push("Таймаут подключения к комнате".to_string());
                    self.dirty = true;
                } else if now.duration_since(*last_request_at) >= JOIN_RETRY_INTERVAL {
                    // A single UDP JoinRequest can be lost while a tunnel (Porthole/VPN)
                    // is still establishing its path, so retransmit until accepted.
                    *last_request_at = now;
                    retry_target = Some((*host_addr, game_id.clone(), game_name.clone()));
                }
            }
            ActiveSession::Reconnecting {
                host_addr,
                game_id,
                game_name,
                last_attempt_at,
                attempts,
                ..
            } => {
                if now.duration_since(*last_attempt_at) >= RECONNECT_INTERVAL {
                    if *attempts >= MAX_RECONNECT_ATTEMPTS {
                        self.active = ActiveSession::Idle {
                            error_message: Some(
                                "Не удалось восстановить связь с хостом".to_string(),
                            ),
                        };
                        logs.push("Авто-реконнект: превышено число попыток".to_string());
                        self.dirty = true;
                    } else {
                        *attempts += 1;
                        *last_attempt_at = now;
                        retry_target = Some((*host_addr, game_id.clone(), game_name.clone()));
                        self.dirty = true;
                    }
                }
            }
            ActiveSession::Joined {
                room_id,
                room_name,
                game_id,
                game_name,
                host_addr,
                max_players,
                shared_save,
                shared_bridges,
                shared_workshop,
                game_lobby_id,
                chat_messages,
                sync_start_nonce,
                last_heartbeat_sent,
                last_host_seen,
                ..
            } => {
                if now.duration_since(*last_host_seen) >= PEER_TIMEOUT {
                    let target = (*host_addr, game_id.clone(), game_name.clone());
                    self.active = ActiveSession::Reconnecting {
                        room_id: room_id.clone(),
                        room_name: room_name.clone(),
                        game_id: game_id.clone(),
                        game_name: game_name.clone(),
                        host_addr: *host_addr,
                        max_players: *max_players,
                        shared_save: shared_save.clone(),
                        shared_bridges: shared_bridges.clone(),
                        shared_workshop: shared_workshop.clone(),
                        game_lobby_id: game_lobby_id.clone(),
                        chat_messages: chat_messages.clone(),
                        sync_start_nonce: *sync_start_nonce,
                        last_attempt_at: now,
                        attempts: 1,
                    };
                    retry_target = Some(target);
                    logs.push(
                        "Связь с хостом прервалась — автоматическое переподключение…".to_string(),
                    );
                    self.dirty = true;
                } else if now.duration_since(*last_heartbeat_sent) >= HEARTBEAT_INTERVAL {
                    *last_heartbeat_sent = now;
                    let hb = LanPacket::Heartbeat {
                        room_id: room_id.clone(),
                        peer_id: self.peer_id.clone(),
                        sent_epoch_ms: current_epoch_ms(),
                    };
                    let _ = self.transport.send_packet(*host_addr, &hb);
                }
            }
            ActiveSession::Idle { .. } => {}
        }

        if let Some((host_addr, game_id, game_name)) = retry_target {
            if let Some(game) = self.games.iter().find(|g| g.id == game_id) {
                let _ = self.send_join_request_for_game(host_addr, game);
            } else {
                let req = LanPacket::JoinRequest {
                    protocol_version: PROTOCOL_VERSION,
                    peer_id: self.peer_id.clone(),
                    player_name: self.player_name.clone(),
                    game_id,
                    game_name,
                    steam_app_id: None,
                    client_manifest: ModManifest::default(),
                };
                let _ = self.transport.send_packet(host_addr, &req);
            }
        }

        logs
    }

    fn handle_discovery_packet(&mut self, from: SocketAddr, packet: LanPacket, now: Instant) {
        if let LanPacket::DiscoveryBeacon {
            room_id,
            room_name,
            game_id,
            game_name,
            host_name,
            session_port,
            current_players,
            max_players,
            host_manifest,
            ..
        } = packet
        {
            if let ActiveSession::Hosting {
                room_id: own_room_id,
                ..
            } = &self.active
            {
                if own_room_id == &room_id {
                    return;
                }
            }

            let mod_diff = self
                .find_local_manifest(&game_id, &game_name)
                .map(|local| compute_mod_diff(&host_manifest, local));

            let epoch_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);

            let summary = RoomSummary {
                room_id: room_id.clone(),
                room_name,
                game_id,
                game_name,
                host_name,
                host_ip: from.ip().to_string(),
                session_port,
                current_players,
                max_players,
                host_manifest_hash: host_manifest.manifest_hash.clone(),
                mod_diff,
                last_seen_epoch_ms: epoch_ms,
            };

            let changed = match self.discovered_rooms.get(&room_id) {
                Some(prev) => {
                    prev.summary.current_players != summary.current_players
                        || prev.summary.room_name != summary.room_name
                        || prev.summary.host_ip != summary.host_ip
                        || prev.summary.session_port != summary.session_port
                        || prev.summary.mod_diff != summary.mod_diff
                }
                None => true,
            };

            if !self.discovered_rooms.contains_key(&room_id)
                && self.discovered_rooms.len() >= MAX_DISCOVERED_ROOMS
            {
                if let Some(oldest_key) = self
                    .discovered_rooms
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_seen)
                    .map(|(k, _)| k.clone())
                {
                    self.discovered_rooms.remove(&oldest_key);
                }
            }

            self.discovered_rooms.insert(
                room_id,
                DiscoveredRoomEntry {
                    summary,
                    host_manifest,
                    last_seen: now,
                },
            );

            if changed {
                self.dirty = true;
            }
        }
    }

    fn handle_session_packet(
        &mut self,
        from: SocketAddr,
        packet: LanPacket,
        now: Instant,
        logs: &mut Vec<String>,
    ) {
        match packet {
            LanPacket::JoinRequest {
                peer_id,
                player_name,
                game_id,
                game_name: client_game_name,
                steam_app_id: client_app_id,
                client_manifest,
                ..
            } => {
                if let ActiveSession::Hosting {
                    room_id,
                    room_name,
                    game_id: hosted_game_id,
                    game_name,
                    steam_app_id: hosted_app_id,
                    max_players,
                    host_manifest,
                    mod_sync_server,
                    shared_save,
                    shared_bridges,
                    shared_workshop,
                    game_lobby_id,
                    chat_messages,
                    remote_peers,
                    ..
                } = &mut self.active
                {
                    let same_app_id = match (hosted_app_id.as_deref(), client_app_id.as_deref()) {
                        (Some(a), Some(b)) => a == b,
                        _ => false,
                    };
                    // Name-only match is a last resort for non-Steam titles that lack
                    // app ids. Never accept a different Steam app just because the
                    // display names collide.
                    let same_game = *hosted_game_id == game_id
                        || same_app_id
                        || (hosted_app_id.is_none()
                            && client_app_id.is_none()
                            && game_name.eq_ignore_ascii_case(&client_game_name));

                    if !same_game {
                        let _ = self.transport.send_packet(
                            from,
                            &LanPacket::JoinReject {
                                reason: format!("Несовпадение игры: хост запустил \"{game_name}\""),
                            },
                        );
                        return;
                    }

                    let mod_diff = compute_mod_diff(host_manifest, &client_manifest);

                    if let Some(existing) =
                        remote_peers.iter_mut().find(|p| p.info.peer_id == peer_id)
                    {
                        if existing.sock_addr.ip() != from.ip() {
                            let _ = self.transport.send_packet(
                                from,
                                &LanPacket::JoinReject {
                                    reason: "Конфликт идентификатора участника с другого IP"
                                        .to_string(),
                                },
                            );
                            return;
                        }
                        existing.sock_addr = from;
                        existing.last_seen = now;
                        existing.info.player_name = player_name.clone();
                        existing.info.addr = from.to_string();
                        existing.info.mod_diff = Some(mod_diff.clone());
                    } else {
                        if 1 + remote_peers.len() >= *max_players as usize {
                            let _ = self.transport.send_packet(
                                from,
                                &LanPacket::JoinReject {
                                    reason: "Комната заполнена".to_string(),
                                },
                            );
                            return;
                        }
                        remote_peers.push(RemotePeer {
                            info: PeerInfo {
                                peer_id: peer_id.clone(),
                                player_name: player_name.clone(),
                                addr: from.to_string(),
                                is_host: false,
                                mod_diff: Some(mod_diff.clone()),
                                ping_ms: None,
                                preflight: None,
                            },
                            sock_addr: from,
                            last_seen: now,
                        });
                    }

                    let mut all_peers = Vec::with_capacity(1 + remote_peers.len());
                    all_peers.push(PeerInfo {
                        peer_id: self.peer_id.clone(),
                        player_name: self.player_name.clone(),
                        addr: format!("{}:{}", self.bind_ip, self.transport.local_session_port()),
                        is_host: true,
                        mod_diff: None,
                        ping_ms: Some(0),
                        preflight: Some(self.local_preflight.clone()),
                    });
                    for rp in remote_peers.iter() {
                        all_peers.push(rp.info.clone());
                    }

                    let mod_sync_port = mod_sync_server.as_ref().map(|s| s.port());
                    let mod_sync_token =
                        mod_sync_server.as_ref().map(|s| s.sync_token().to_string());
                    let accept = LanPacket::JoinAccept {
                        room_id: room_id.clone(),
                        room_name: room_name.clone(),
                        game_id: hosted_game_id.clone(),
                        game_name: game_name.clone(),
                        max_players: *max_players,
                        mod_diff,
                        peers: all_peers,
                        mod_sync_port,
                        mod_sync_token,
                        host_manifest: host_manifest.clone(),
                        shared_save: shared_save.clone(),
                        shared_steam_bridge: shared_bridges.steam.clone(),
                        shared_eos_bridge: shared_bridges.eos.clone(),
                        shared_bepinex_loader: shared_bridges.bepinex.clone(),
                        shared_workshop: shared_workshop.clone(),
                        game_lobby_id: game_lobby_id.clone(),
                        chat_messages: chat_messages.clone(),
                    };
                    let _ = self.transport.send_packet(from, &accept);

                    let room_id_cloned = room_id.clone();
                    logs.push(format!("Игрок \"{player_name}\" подключился ({from})"));
                    self.broadcast_peer_list(&room_id_cloned);
                    self.send_beacon_if_hosting();
                    self.dirty = true;
                }
            }
            LanPacket::JoinAccept {
                room_id,
                room_name,
                game_id,
                game_name,
                max_players,
                mod_diff,
                peers,
                mod_sync_port,
                mod_sync_token,
                host_manifest,
                shared_save,
                shared_steam_bridge,
                shared_eos_bridge,
                shared_bepinex_loader,
                shared_workshop,
                game_lobby_id,
                chat_messages,
            } => {
                let (expected_host, local_game_id, was_reconnecting) = match &self.active {
                    ActiveSession::Joining {
                        host_addr, game_id, ..
                    } => (Some(*host_addr), Some(game_id.clone()), false),
                    ActiveSession::Reconnecting {
                        host_addr, game_id, ..
                    } => (Some(*host_addr), Some(game_id.clone()), true),
                    _ => (None, None, false),
                };
                if expected_host == Some(from) {
                    let effective_game_id = local_game_id.unwrap_or(game_id);
                    self.active = ActiveSession::Joined {
                        room_id,
                        room_name: room_name.clone(),
                        game_id: effective_game_id,
                        game_name,
                        host_addr: from,
                        max_players,
                        peers,
                        mod_diff: Some(mod_diff),
                        mod_sync_port,
                        mod_sync_token,
                        host_manifest: Some(host_manifest),
                        shared_save,
                        shared_bridges: SharedBridgeSlots {
                            steam: shared_steam_bridge,
                            eos: shared_eos_bridge,
                            bepinex: shared_bepinex_loader,
                        },
                        shared_workshop,
                        game_lobby_id,
                        chat_messages,
                        sync_start_nonce: 0,
                        last_heartbeat_sent: now,
                        last_host_seen: now,
                    };
                    logs.push(if was_reconnecting {
                        format!("Связь с хостом восстановлена! Комната \"{room_name}\" ({from})")
                    } else {
                        format!("Подключено к комнате \"{room_name}\" ({from})")
                    });
                    self.dirty = true;
                }
            }
            LanPacket::JoinReject { reason } => {
                let expected_host = match &self.active {
                    ActiveSession::Joining { host_addr, .. }
                    | ActiveSession::Reconnecting { host_addr, .. } => Some(*host_addr),
                    _ => None,
                };
                if expected_host == Some(from) {
                    logs.push(format!("Отклонено хостом: {reason}"));
                    self.active = ActiveSession::Idle {
                        error_message: Some(reason),
                    };
                    self.dirty = true;
                }
            }
            LanPacket::PeerListSync { room_id, peers } => {
                if let ActiveSession::Joined {
                    room_id: active_room,
                    host_addr,
                    peers: active_peers,
                    last_host_seen,
                    ..
                } = &mut self.active
                {
                    if *host_addr == from && *active_room == room_id {
                        *active_peers = peers;
                        *last_host_seen = now;
                        self.dirty = true;
                    }
                }
            }
            LanPacket::SaveOfferSync { room_id, offer } => {
                if let ActiveSession::Joined {
                    room_id: active_room,
                    host_addr,
                    shared_save,
                    last_host_seen,
                    ..
                } = &mut self.active
                {
                    if *host_addr == from && *active_room == room_id {
                        *shared_save = offer;
                        *last_host_seen = now;
                        logs.push("Хост поделился новым сохранением мира".to_string());
                        self.dirty = true;
                    }
                }
            }
            LanPacket::BridgeOfferSync { room_id, offer } => {
                if let ActiveSession::Joined {
                    room_id: active_room,
                    host_addr,
                    shared_bridges,
                    last_host_seen,
                    ..
                } = &mut self.active
                {
                    if *host_addr == from && *active_room == room_id {
                        if let Some(o) = offer {
                            if let Some(slot) = shared_bridges.slot_mut(&o.kind) {
                                *slot = Some(o);
                            }
                        } else {
                            *shared_bridges = SharedBridgeSlots::default();
                        }
                        *last_host_seen = now;
                        logs.push("Хост раздал LAN-мост/лоадер по P2P".to_string());
                        self.dirty = true;
                    }
                }
            }
            LanPacket::WorkshopOfferSync { room_id, offers } => {
                if let ActiveSession::Joined {
                    room_id: active_room,
                    host_addr,
                    shared_workshop,
                    last_host_seen,
                    ..
                } = &mut self.active
                {
                    if *host_addr == from && *active_room == room_id {
                        let count = offers.len();
                        *shared_workshop = offers;
                        *last_host_seen = now;
                        logs.push(format!("Хост обновил список паков Workshop ({count})"));
                        self.dirty = true;
                    }
                }
            }
            LanPacket::LobbySync { room_id, lobby_id } => {
                if let ActiveSession::Joined {
                    room_id: active_room,
                    host_addr,
                    game_lobby_id,
                    last_host_seen,
                    ..
                } = &mut self.active
                {
                    if *host_addr == from && *active_room == room_id {
                        *game_lobby_id = lobby_id.clone();
                        *last_host_seen = now;
                        if let Some(id) = lobby_id {
                            logs.push(format!("Хост открыл игровое лобби ({id})"));
                        }
                        self.dirty = true;
                    }
                }
            }
            LanPacket::ChatSend {
                room_id,
                peer_id,
                text,
                kind,
            } => {
                if let ActiveSession::Hosting {
                    room_id: active_room,
                    remote_peers,
                    chat_messages,
                    next_chat_id,
                    ..
                } = &mut self.active
                {
                    if *active_room == room_id {
                        let sender_name = remote_peers
                            .iter_mut()
                            .find(|p| p.info.peer_id == peer_id && p.sock_addr.ip() == from.ip())
                            .map(|p| {
                                p.last_seen = now;
                                p.info.player_name.clone()
                            });
                        if let Some(name) = sender_name {
                            let msg = ChatMessage {
                                id: *next_chat_id,
                                sender_name: name,
                                sender_peer_id: peer_id,
                                text,
                                timestamp_display: format_utc_hhmm(),
                                kind,
                            };
                            *next_chat_id = next_chat_id.saturating_add(1);
                            push_chat_bounded(chat_messages, msg.clone());
                            let pkt = LanPacket::ChatBroadcast {
                                room_id: active_room.clone(),
                                message: msg,
                            };
                            for peer in remote_peers.iter() {
                                let _ = self.transport.send_packet(peer.sock_addr, &pkt);
                            }
                            self.dirty = true;
                        }
                    }
                }
            }
            LanPacket::ChatBroadcast { room_id, message } => {
                if let ActiveSession::Joined {
                    room_id: active_room,
                    host_addr,
                    chat_messages,
                    last_host_seen,
                    ..
                } = &mut self.active
                {
                    if *host_addr == from && *active_room == room_id {
                        push_chat_bounded(chat_messages, message);
                        *last_host_seen = now;
                        self.dirty = true;
                    }
                }
            }
            LanPacket::PeerPreflightUpdate {
                room_id,
                peer_id,
                preflight,
            } => {
                let mut broadcast_rid: Option<String> = None;
                if let ActiveSession::Hosting {
                    room_id: active_room,
                    remote_peers,
                    ..
                } = &mut self.active
                {
                    if *active_room == room_id {
                        if let Some(rp) = remote_peers
                            .iter_mut()
                            .find(|p| p.info.peer_id == peer_id && p.sock_addr.ip() == from.ip())
                        {
                            rp.info.preflight = Some(preflight);
                            rp.last_seen = now;
                            broadcast_rid = Some(active_room.clone());
                            self.dirty = true;
                        }
                    }
                }
                if let Some(rid) = broadcast_rid {
                    self.broadcast_peer_list(&rid);
                }
            }
            LanPacket::SyncStartSignal { room_id, nonce } => {
                if let ActiveSession::Joined {
                    room_id: active_room,
                    host_addr,
                    sync_start_nonce,
                    last_host_seen,
                    ..
                } = &mut self.active
                {
                    if *host_addr == from && *active_room == room_id && nonce > *sync_start_nonce {
                        *sync_start_nonce = nonce;
                        *last_host_seen = now;
                        logs.push("Хост запустил синхронный старт комнаты!".to_string());
                        self.dirty = true;
                    }
                }
            }
            LanPacket::Heartbeat {
                room_id,
                peer_id,
                sent_epoch_ms,
            } => match &mut self.active {
                ActiveSession::Hosting {
                    room_id: active_room,
                    remote_peers,
                    ..
                } => {
                    if *active_room == room_id {
                        let mut matched = false;
                        if let Some(p) = remote_peers
                            .iter_mut()
                            .find(|p| p.info.peer_id == peer_id && p.sock_addr.ip() == from.ip())
                        {
                            p.last_seen = now;
                            p.sock_addr = from;
                            p.info.addr = from.to_string();
                            matched = true;
                        }
                        if matched {
                            let ack = LanPacket::HeartbeatAck {
                                room_id: active_room.clone(),
                                peer_id: self.peer_id.clone(),
                                sent_epoch_ms,
                            };
                            let _ = self.transport.send_packet(from, &ack);

                            let host_ping = LanPacket::Heartbeat {
                                room_id: active_room.clone(),
                                peer_id: self.peer_id.clone(),
                                sent_epoch_ms: current_epoch_ms(),
                            };
                            let _ = self.transport.send_packet(from, &host_ping);
                        }
                    } else {
                        let leave = LanPacket::Leave {
                            room_id,
                            peer_id: self.peer_id.clone(),
                        };
                        let _ = self.transport.send_packet(from, &leave);
                    }
                }
                ActiveSession::Joined {
                    room_id: active_room,
                    host_addr,
                    last_host_seen,
                    ..
                } if *host_addr == from && *active_room == room_id => {
                    *last_host_seen = now;
                    let ack = LanPacket::HeartbeatAck {
                        room_id: active_room.clone(),
                        peer_id: self.peer_id.clone(),
                        sent_epoch_ms,
                    };
                    let _ = self.transport.send_packet(from, &ack);
                }
                _ => {}
            },
            LanPacket::HeartbeatAck {
                room_id,
                peer_id,
                sent_epoch_ms,
            } => {
                let rtt_ms = current_epoch_ms().saturating_sub(sent_epoch_ms).min(9999) as u32;
                match &mut self.active {
                    ActiveSession::Hosting {
                        room_id: active_room,
                        remote_peers,
                        ..
                    } => {
                        if *active_room == room_id {
                            let mut changed = false;
                            if let Some(p) = remote_peers.iter_mut().find(|p| {
                                p.info.peer_id == peer_id && p.sock_addr.ip() == from.ip()
                            }) {
                                p.last_seen = now;
                                p.sock_addr = from;
                                p.info.addr = from.to_string();
                                if p.info.ping_ms != Some(rtt_ms) {
                                    p.info.ping_ms = Some(rtt_ms);
                                    changed = true;
                                }
                            }
                            if changed {
                                let cloned_id = active_room.clone();
                                self.broadcast_peer_list(&cloned_id);
                                self.dirty = true;
                            }
                        }
                    }
                    ActiveSession::Joined {
                        room_id: active_room,
                        host_addr,
                        peers,
                        last_host_seen,
                        ..
                    } if *host_addr == from && *active_room == room_id => {
                        *last_host_seen = now;
                        if let Some(host_peer) = peers.iter_mut().find(|p| p.is_host) {
                            if host_peer.ping_ms != Some(rtt_ms) {
                                host_peer.ping_ms = Some(rtt_ms);
                                self.dirty = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            LanPacket::Leave { room_id, peer_id } => match &mut self.active {
                ActiveSession::Hosting {
                    room_id: active_room,
                    remote_peers,
                    ..
                } => {
                    if *active_room == room_id {
                        let before = remote_peers.len();
                        remote_peers.retain(|p| {
                            !(p.info.peer_id == peer_id && p.sock_addr.ip() == from.ip())
                        });
                        if remote_peers.len() != before {
                            let cloned_id = active_room.clone();
                            logs.push("Игрок вышел из комнаты".to_string());
                            self.broadcast_peer_list(&cloned_id);
                            self.dirty = true;
                        }
                    }
                }
                ActiveSession::Joined {
                    room_id: active_room,
                    host_addr,
                    ..
                } if *host_addr == from && *active_room == room_id => {
                    logs.push("Хост закрыл комнату".to_string());
                    self.active = ActiveSession::Idle {
                        error_message: Some("Хост закрыл комнату".to_string()),
                    };
                    self.dirty = true;
                }
                _ => {}
            },
            LanPacket::DiscoveryBeacon { .. } => {}
        }
    }

    fn send_beacon_if_hosting(&self) {
        if let ActiveSession::Hosting {
            room_id,
            room_name,
            game_id,
            game_name,
            max_players,
            host_manifest,
            remote_peers,
            ..
        } = &self.active
        {
            let beacon = LanPacket::DiscoveryBeacon {
                protocol_version: PROTOCOL_VERSION,
                room_id: room_id.clone(),
                room_name: room_name.clone(),
                game_id: game_id.clone(),
                game_name: game_name.clone(),
                host_name: self.player_name.clone(),
                session_port: self.transport.local_session_port(),
                current_players: (1 + remote_peers.len()).min(u8::MAX as usize) as u8,
                max_players: *max_players,
                host_manifest: host_manifest.clone(),
            };
            let _ = self.transport.send_discovery(&beacon);
        }
    }

    fn broadcast_peer_list(&self, room_id: &str) {
        if let ActiveSession::Hosting {
            remote_peers,
            host_preflight,
            ..
        } = &self.active
        {
            let mut all_peers = Vec::with_capacity(1 + remote_peers.len());
            all_peers.push(PeerInfo {
                peer_id: self.peer_id.clone(),
                player_name: self.player_name.clone(),
                addr: format!("{}:{}", self.bind_ip, self.transport.local_session_port()),
                is_host: true,
                mod_diff: None,
                ping_ms: Some(0),
                preflight: Some(host_preflight.clone()),
            });
            for rp in remote_peers {
                all_peers.push(rp.info.clone());
            }
            let sync_pkt = LanPacket::PeerListSync {
                room_id: room_id.to_string(),
                peers: all_peers,
            };
            for rp in remote_peers {
                let _ = self.transport.send_packet(rp.sock_addr, &sync_pkt);
            }
        }
    }

    fn leave_or_close_internal(&mut self) {
        match &self.active {
            ActiveSession::Hosting {
                room_id,
                remote_peers,
                ..
            } => {
                let leave = LanPacket::Leave {
                    room_id: room_id.clone(),
                    peer_id: self.peer_id.clone(),
                };
                for rp in remote_peers {
                    let _ = self.transport.send_packet(rp.sock_addr, &leave);
                }
            }
            ActiveSession::Joined {
                room_id, host_addr, ..
            } => {
                let leave = LanPacket::Leave {
                    room_id: room_id.clone(),
                    peer_id: self.peer_id.clone(),
                };
                let _ = self.transport.send_packet(*host_addr, &leave);
            }
            _ => {}
        }
        self.mod_sync_endpoint_override = None;
        self.active = ActiveSession::Idle {
            error_message: None,
        };
    }

    fn find_local_manifest(&self, game_id: &str, game_name: &str) -> Option<&ModManifest> {
        self.games
            .iter()
            .find(|g| g.id == game_id)
            .or_else(|| {
                self.games
                    .iter()
                    .find(|g| g.inspection.game_name.eq_ignore_ascii_case(game_name))
            })
            .map(|g| &g.inspection.mod_manifest)
    }

    fn recompute_room_mod_diffs(&mut self) {
        for entry in self.discovered_rooms.values_mut() {
            let local = self
                .games
                .iter()
                .find(|g| g.id == entry.summary.game_id)
                .or_else(|| {
                    self.games.iter().find(|g| {
                        g.inspection
                            .game_name
                            .eq_ignore_ascii_case(&entry.summary.game_name)
                    })
                })
                .map(|g| &g.inspection.mod_manifest);
            entry.summary.mod_diff = local.map(|m| compute_mod_diff(&entry.host_manifest, m));
        }
    }

    fn save_config(&self) -> Result<(), String> {
        let cfg = PersistedConfig {
            player_name: self.player_name.clone(),
            bind_ip: self.bind_ip.to_string(),
            broadcast_addrs: self
                .broadcast_addrs
                .iter()
                .map(ToString::to_string)
                .collect(),
            local_loopback_discovery: self.local_loopback_discovery,
            game_dirs: self
                .games
                .iter()
                .map(|g| g.inspection.game_dir.clone())
                .collect(),
            initialized: true,
        };
        self.storage.save(&cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("localmulti_session_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn joining_client_retransmits_request_until_host_is_ready() {
        let root_a = temp_dir("retry_host");
        let root_b = temp_dir("retry_client");
        let game_a = root_a.join("SynthRetryGame");
        let game_b = root_b.join("SynthRetryGame");
        fs::create_dir_all(&game_a).unwrap();
        fs::create_dir_all(&game_b).unwrap();
        fs::write(game_a.join("SynthRetryGame.exe"), b"exe").unwrap();
        fs::write(game_b.join("SynthRetryGame.exe"), b"exe").unwrap();

        let storage_a = ConfigStorage::new(root_a.join("data")).unwrap();
        let storage_b = ConfigStorage::new(root_b.join("data")).unwrap();
        let mut mgr_a = SessionManager::new(storage_a, 48030, 48031).unwrap();
        let mut mgr_b = SessionManager::new(storage_b, 48030, 48032).unwrap();
        mgr_a
            .set_profile("HostPlayer".into(), "127.0.0.1".into(), vec![], false)
            .unwrap();
        mgr_b
            .set_profile("ClientPlayer".into(), "127.0.0.1".into(), vec![], false)
            .unwrap();
        let profile_a = mgr_a.add_game(game_a.to_str().unwrap()).unwrap();
        let profile_b = mgr_b.add_game(game_b.to_str().unwrap()).unwrap();
        let host_port = mgr_a.local_session_port();

        // The first JoinRequest arrives before the room exists (tunnel still warming up)
        // and is ignored; the client must keep retrying instead of timing out.
        mgr_b
            .join_room("127.0.0.1", host_port, &profile_b.id)
            .unwrap();
        mgr_a.tick();
        mgr_b.tick();
        mgr_a
            .host_room(&profile_a.id, "Retry".into(), 4, host_port)
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && mgr_b.snapshot().session.status != "joined" {
            mgr_a.tick();
            mgr_b.tick();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(mgr_b.snapshot().session.status, "joined");
        assert_eq!(mgr_a.local_session_port(), host_port);

        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);
    }

    #[test]
    fn mod_sync_override_redirects_download_target() {
        let root = temp_dir("mod_sync_override");
        let storage = ConfigStorage::new(root.join("data")).unwrap();
        let mut mgr = SessionManager::new(storage, 48110, 48111).unwrap();
        assert!(mgr.set_mod_sync_endpoint(Some("127.0.0.1:61234")).is_ok());
        let (ip, port) = mgr.resolve_mod_sync_target("198.51.100.20", 51008);
        assert_eq!(ip, "127.0.0.1");
        assert_eq!(port, 61234);
        assert!(mgr.set_mod_sync_endpoint(None).is_ok());
        let (ip2, port2) = mgr.resolve_mod_sync_target("198.51.100.20", 51008);
        assert_eq!(ip2, "198.51.100.20");
        assert_eq!(port2, 51008);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn loopback_join_preserves_mod_sync_override_and_lan_join_clears_it() {
        let root = temp_dir("mod_sync_preserve");
        let game_dir = root.join("TunnelGame");
        fs::create_dir_all(&game_dir).unwrap();
        fs::write(game_dir.join("TunnelGame.exe"), b"exe").unwrap();
        let storage = ConfigStorage::new(root.join("data")).unwrap();
        let mut mgr = SessionManager::new(storage, 48120, 48121).unwrap();
        let game = mgr.add_game(&game_dir.to_string_lossy()).unwrap();

        mgr.set_mod_sync_endpoint(Some("127.0.0.1:54321")).unwrap();
        mgr.join_room("127.0.0.1", 47821, &game.id).unwrap();
        assert_eq!(
            mgr.resolve_mod_sync_target("127.0.0.1", 47822),
            ("127.0.0.1".to_string(), 54321)
        );

        mgr.leave_room();
        assert_eq!(
            mgr.resolve_mod_sync_target("127.0.0.1", 47822),
            ("127.0.0.1".to_string(), 47822)
        );

        mgr.set_mod_sync_endpoint(Some("127.0.0.1:54321")).unwrap();
        mgr.join_room("192.0.2.10", 47821, &game.id).unwrap();
        assert_eq!(
            mgr.resolve_mod_sync_target("192.0.2.10", 47822),
            ("192.0.2.10".to_string(), 47822)
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn host_discovery_join_and_mod_diff_over_loopback() {
        let root_a = temp_dir("host");
        let root_b = temp_dir("client");
        let game_a = root_a.join("SynthCoopGame");
        let game_b = root_b.join("SynthCoopGame");
        fs::create_dir_all(game_a.join("BepInEx").join("plugins")).unwrap();
        fs::create_dir_all(game_b.join("BepInEx").join("plugins")).unwrap();
        fs::write(game_a.join("SynthCoopGame.exe"), b"exe").unwrap();
        fs::write(game_b.join("SynthCoopGame.exe"), b"exe").unwrap();
        fs::write(
            game_a.join("BepInEx").join("plugins").join("SharedMod.dll"),
            b"v1",
        )
        .unwrap();
        fs::write(
            game_b.join("BepInEx").join("plugins").join("SharedMod.dll"),
            b"v1",
        )
        .unwrap();
        fs::write(
            game_a.join("BepInEx").join("plugins").join("HostOnly.dll"),
            b"h",
        )
        .unwrap();

        let storage_a = ConfigStorage::new(root_a.join("data")).unwrap();
        let storage_b = ConfigStorage::new(root_b.join("data")).unwrap();

        let discovery_port = 47950;
        let mut mgr_a = SessionManager::new(storage_a, discovery_port, 47951).unwrap();
        let mut mgr_b = SessionManager::new(storage_b, discovery_port, 47952).unwrap();

        mgr_a
            .set_profile("HostPlayer".into(), "127.0.0.1".into(), vec![], true)
            .unwrap();
        mgr_b
            .set_profile("ClientPlayer".into(), "127.0.0.1".into(), vec![], true)
            .unwrap();

        let profile_a = mgr_a.add_game(game_a.to_str().unwrap()).unwrap();
        let profile_b = mgr_b.add_game(game_b.to_str().unwrap()).unwrap();

        mgr_a
            .host_room(&profile_a.id, "Тестовая комната".into(), 4, 47951)
            .unwrap();

        for _ in 0..15 {
            mgr_a.tick();
            mgr_b.tick();
            if !mgr_b.snapshot().discovered_rooms.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let snap_b = mgr_b.snapshot();
        assert_eq!(snap_b.discovered_rooms.len(), 1);
        let room = &snap_b.discovered_rooms[0];
        assert_eq!(room.room_name, "Тестовая комната");
        let diff = room.mod_diff.as_ref().unwrap();
        assert!(!diff.is_compatible);
        assert_eq!(diff.missing_on_client, vec!["HostOnly.dll"]);

        mgr_b
            .join_room("127.0.0.1", room.session_port, &profile_b.id)
            .unwrap();

        for _ in 0..15 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_b.snapshot().session.status == "joined" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let joined_b = mgr_b.snapshot().session;
        assert_eq!(joined_b.status, "joined");
        assert_eq!(joined_b.peers.len(), 2);
        assert_eq!(
            joined_b.mod_diff.as_ref().unwrap().missing_on_client,
            vec!["HostOnly.dll"]
        );
        assert_eq!(mgr_a.snapshot().session.peers.len(), 2);

        // Verify bidirectional heartbeat: client sends Heartbeat and host refreshes + replies
        if let ActiveSession::Joined {
            last_heartbeat_sent,
            last_host_seen,
            ..
        } = &mut mgr_b.active
        {
            *last_heartbeat_sent = Instant::now() - Duration::from_secs(5);
            *last_host_seen = Instant::now() - Duration::from_secs(5);
        }
        let stale_before = match &mgr_b.active {
            ActiveSession::Joined { last_host_seen, .. } => *last_host_seen,
            _ => panic!("expected joined session"),
        };
        for _ in 0..15 {
            mgr_b.tick();
            mgr_a.tick();
            std::thread::sleep(Duration::from_millis(20));
        }
        let refreshed_after = match &mgr_b.active {
            ActiveSession::Joined { last_host_seen, .. } => *last_host_seen,
            _ => panic!("expected joined session"),
        };
        assert!(refreshed_after > stale_before);

        let host_sees_ping = mgr_a
            .snapshot()
            .session
            .peers
            .iter()
            .find(|p| !p.is_host)
            .and_then(|p| p.ping_ms);
        assert!(
            host_sees_ping.is_some(),
            "expected host to measure peer RTT"
        );

        let client_sees_host_ping = mgr_b
            .snapshot()
            .session
            .peers
            .iter()
            .find(|p| p.is_host)
            .and_then(|p| p.ping_ms);
        assert!(
            client_sees_host_ping.is_some(),
            "expected client to measure host RTT"
        );

        mgr_b.leave_room();
        for _ in 0..10 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_a.snapshot().session.peers.len() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(mgr_a.snapshot().session.peers.len(), 1);

        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);
    }

    #[test]
    fn reconnecting_client_recovers_session_over_loopback() {
        let root_a = temp_dir("rec_host");
        let root_b = temp_dir("rec_client");
        let game_a = root_a.join("ReconGame");
        let game_b = root_b.join("ReconGame");
        fs::create_dir_all(&game_a).unwrap();
        fs::create_dir_all(&game_b).unwrap();
        fs::write(game_a.join("ReconGame.exe"), b"exe").unwrap();
        fs::write(game_b.join("ReconGame.exe"), b"exe").unwrap();

        let storage_a = ConfigStorage::new(root_a.join("data")).unwrap();
        let storage_b = ConfigStorage::new(root_b.join("data")).unwrap();

        let mut mgr_a = SessionManager::new(storage_a, 47960, 47961).unwrap();
        let mut mgr_b = SessionManager::new(storage_b, 47960, 47962).unwrap();
        mgr_a
            .set_profile("Host".into(), "127.0.0.1".into(), vec![], true)
            .unwrap();
        mgr_b
            .set_profile("Client".into(), "127.0.0.1".into(), vec![], true)
            .unwrap();

        let prof_a = mgr_a.add_game(game_a.to_str().unwrap()).unwrap();
        let prof_b = mgr_b.add_game(game_b.to_str().unwrap()).unwrap();

        mgr_a
            .host_room(&prof_a.id, "ReconRoom".into(), 4, 47961)
            .unwrap();
        mgr_b.join_room("127.0.0.1", 47961, &prof_b.id).unwrap();

        for _ in 0..15 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_b.snapshot().session.status == "joined" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(mgr_b.snapshot().session.status, "joined");

        // Force timeout on client so it enters ActiveSession::Reconnecting and recovers cleanly
        if let ActiveSession::Joined { last_host_seen, .. } = &mut mgr_b.active {
            *last_host_seen = Instant::now() - Duration::from_secs(30);
        }
        let logs = mgr_b.tick();
        assert!(logs.iter().any(|l| l.contains("переподключение")));
        assert_eq!(mgr_b.snapshot().session.status, "reconnecting");

        for _ in 0..15 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_b.snapshot().session.status == "joined" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(mgr_b.snapshot().session.status, "joined");

        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);
    }

    #[test]
    fn host_publishes_and_client_downloads_shared_save_over_loopback() {
        let root_a = temp_dir("save_host");
        let root_b = temp_dir("save_client");
        let game_a = root_a.join("SaveGame");
        let game_b = root_b.join("SaveGame");
        fs::create_dir_all(&game_a).unwrap();
        fs::create_dir_all(&game_b).unwrap();
        fs::write(game_a.join("SaveGame.exe"), b"exe").unwrap();
        fs::write(game_b.join("SaveGame.exe"), b"exe").unwrap();

        let bundle_path = root_a.join("world.lmsave");
        fs::write(&bundle_path, b"LMSV1\0\0\0sample-world-payload").unwrap();

        let storage_a = ConfigStorage::new(root_a.join("data")).unwrap();
        let storage_b = ConfigStorage::new(root_b.join("data")).unwrap();

        let mut mgr_a = SessionManager::new(storage_a, 47965, 47966).unwrap();
        let mut mgr_b = SessionManager::new(storage_b, 47965, 47967).unwrap();
        mgr_a
            .set_profile("HostSave".into(), "127.0.0.1".into(), vec![], true)
            .unwrap();
        mgr_b
            .set_profile("ClientSave".into(), "127.0.0.1".into(), vec![], true)
            .unwrap();

        let prof_a = mgr_a.add_game(game_a.to_str().unwrap()).unwrap();
        let prof_b = mgr_b.add_game(game_b.to_str().unwrap()).unwrap();
        mgr_a
            .host_room(&prof_a.id, "SaveRoom".into(), 4, 47966)
            .unwrap();
        mgr_b.join_room("127.0.0.1", 47966, &prof_b.id).unwrap();

        for _ in 0..15 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_b.snapshot().session.status == "joined" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(mgr_b.snapshot().session.status, "joined");

        mgr_a
            .publish_shared_save(bundle_path.to_str().unwrap(), "19:45 UTC")
            .unwrap();

        for _ in 0..15 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_b.snapshot().session.shared_save.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let offer = mgr_b.snapshot().session.shared_save.unwrap();
        assert_eq!(offer.created_at_display, "19:45 UTC");

        let downloaded = mgr_b.download_shared_save().unwrap();
        assert_eq!(
            fs::read(&downloaded).unwrap(),
            b"LMSV1\0\0\0sample-world-payload"
        );

        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);
    }

    #[test]
    fn host_publishes_and_client_downloads_shared_bridge_over_loopback() {
        let root_a = std::env::temp_dir().join("lm_bridge_share_a");
        let root_b = std::env::temp_dir().join("lm_bridge_share_b");
        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);
        let game_a = root_a.join("Game");
        let game_b = root_b.join("Game");
        fs::create_dir_all(&game_a).unwrap();
        fs::create_dir_all(&game_b).unwrap();
        fs::write(game_a.join("Game.exe"), b"MZ").unwrap();
        fs::write(game_b.join("Game.exe"), b"MZ").unwrap();

        let bridge_bundle = root_a.join("steam_bridge.lmbridge");
        fs::write(&bridge_bundle, b"LMSV1\0\0\0bridge-dll-bundle").unwrap();

        let storage_a = ConfigStorage::new(root_a.join("data")).unwrap();
        let storage_b = ConfigStorage::new(root_b.join("data")).unwrap();

        let mut mgr_a = SessionManager::new(storage_a, 47971, 47976).unwrap();
        let mut mgr_b = SessionManager::new(storage_b, 47971, 47977).unwrap();
        mgr_a
            .set_profile("HostBridge".into(), "127.0.0.1".into(), vec![], true)
            .unwrap();
        mgr_b
            .set_profile("ClientBridge".into(), "127.0.0.1".into(), vec![], true)
            .unwrap();
        let prof_a = mgr_a.add_game(game_a.to_str().unwrap()).unwrap();
        let prof_b = mgr_b.add_game(game_b.to_str().unwrap()).unwrap();
        mgr_a
            .host_room(&prof_a.id, "BridgeRoom".into(), 4, 47976)
            .unwrap();
        mgr_b.join_room("127.0.0.1", 47976, &prof_b.id).unwrap();

        for _ in 0..15 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_b.snapshot().session.status == "joined" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(mgr_b.snapshot().session.status, "joined");

        mgr_a
            .publish_shared_bridge("steam", bridge_bundle.to_str().unwrap(), "experimental")
            .unwrap();

        for _ in 0..15 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_b.snapshot().session.shared_steam_bridge.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let offer = mgr_b.snapshot().session.shared_steam_bridge.unwrap();
        assert_eq!(offer.kind, "steam");
        assert_eq!(offer.variant, "experimental");

        let downloaded = mgr_b.download_shared_bridge("steam").unwrap();
        assert_eq!(
            fs::read(&downloaded).unwrap(),
            b"LMSV1\0\0\0bridge-dll-bundle"
        );

        let eos_bundle = root_a.join("eos.lmbridge");
        fs::write(&eos_bundle, b"LMSV1\0\0\0eos-dll-bundle").unwrap();
        mgr_a
            .publish_shared_bridge("eos", eos_bundle.to_str().unwrap(), "Nemirtingas")
            .unwrap();

        let bep_bundle = root_a.join("bep.lmbridge");
        fs::write(&bep_bundle, b"LMSV1\0\0\0bepinex-bundle").unwrap();
        mgr_a
            .publish_shared_bridge("bepinex", bep_bundle.to_str().unwrap(), "BepInEx 5")
            .unwrap();

        for _ in 0..15 {
            mgr_a.tick();
            mgr_b.tick();
            let sess = mgr_b.snapshot().session;
            if sess.shared_eos_bridge.is_some() && sess.shared_bepinex_loader.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            mgr_b.snapshot().session.shared_eos_bridge.unwrap().kind,
            "eos"
        );
        assert_eq!(
            mgr_b.snapshot().session.shared_bepinex_loader.unwrap().kind,
            "bepinex"
        );
        assert_eq!(
            fs::read(mgr_b.download_shared_bridge("eos").unwrap()).unwrap(),
            b"LMSV1\0\0\0eos-dll-bundle"
        );
        assert_eq!(
            fs::read(mgr_b.download_shared_bridge("bepinex").unwrap()).unwrap(),
            b"LMSV1\0\0\0bepinex-bundle"
        );

        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);
    }

    #[test]
    fn sync_mods_from_host_works_across_different_game_install_paths() {
        let root_a = std::env::temp_dir().join(format!("lm_modsync_host_{}", std::process::id()));
        let root_b = std::env::temp_dir().join(format!("lm_modsync_cli_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);

        let game_a = root_a.join("SteamA").join("MyCoopGame");
        let plugins_a = game_a.join("BepInEx").join("plugins");
        let game_b = root_b.join("OtherDrive").join("MyCoopGame");
        fs::create_dir_all(&plugins_a).unwrap();
        fs::create_dir_all(&game_b).unwrap();
        fs::write(game_a.join("Game.exe"), b"MZ").unwrap();
        fs::write(game_b.join("Game.exe"), b"MZ").unwrap();
        fs::write(plugins_a.join("CoopPatch.dll"), b"mod-payload-123").unwrap();

        let storage_a = ConfigStorage::new(root_a.join("data")).unwrap();
        let storage_b = ConfigStorage::new(root_b.join("data")).unwrap();

        let mut mgr_a = SessionManager::new(storage_a, 48010, 48011).unwrap();
        let mut mgr_b = SessionManager::new(storage_b, 48010, 48012).unwrap();
        mgr_a
            .set_profile("HostMods".into(), "127.0.0.1".into(), vec![], true)
            .unwrap();
        mgr_b
            .set_profile("ClientMods".into(), "127.0.0.1".into(), vec![], true)
            .unwrap();
        let prof_a = mgr_a.add_game(game_a.to_str().unwrap()).unwrap();
        let prof_b = mgr_b.add_game(game_b.to_str().unwrap()).unwrap();
        assert_ne!(prof_a.id, prof_b.id);

        mgr_a
            .host_room(&prof_a.id, "ModRoom".into(), 4, 48011)
            .unwrap();
        let host_port = mgr_a
            .snapshot()
            .session
            .session_port
            .expect("host session port");
        mgr_b.join_room("127.0.0.1", host_port, &prof_b.id).unwrap();

        for _ in 0..20 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_b.snapshot().session.status == "joined" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(mgr_b.snapshot().session.status, "joined");
        assert_eq!(
            mgr_b.snapshot().session.game_id.as_deref(),
            Some(prof_b.id.as_str())
        );

        let synced = mgr_b.sync_mods_from_host().unwrap();
        assert_eq!(synced, vec!["CoopPatch.dll".to_string()]);
        let client_mod_file = root_b
            .join("data")
            .join("mods")
            .join(&prof_b.id)
            .join("CoopPatch.dll");
        assert_eq!(fs::read(&client_mod_file).unwrap(), b"mod-payload-123");
        let updated_b = mgr_b
            .snapshot()
            .games
            .into_iter()
            .find(|g| g.id == prof_b.id)
            .expect("client game present");
        assert!(updated_b
            .inspection
            .mod_manifest
            .mods
            .iter()
            .any(|e| e.relative_path == "LocalMulti/CoopPatch.dll"));

        // Verify bidirectional mini-chat works and enforces history cap.
        mgr_a.send_chat_message("Привет от хоста!", "chat").unwrap();
        mgr_b.send_chat_message("Привет от друга!", "chat").unwrap();
        for _ in 0..25 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_a.snapshot().session.chat_messages.len() >= 2
                && mgr_b.snapshot().session.chat_messages.len() >= 2
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(mgr_a.snapshot().session.chat_messages.len(), 2);
        assert_eq!(mgr_b.snapshot().session.chat_messages.len(), 2);
        assert_eq!(
            mgr_b.snapshot().session.chat_messages[0].text,
            "Привет от хоста!"
        );
        assert_eq!(
            mgr_a.snapshot().session.chat_messages[1].text,
            "Привет от друга!"
        );

        // Verify preflight Ready Check sync + SyncStartSignal delivery.
        mgr_a
            .set_peer_preflight(PreflightInfo {
                exe_size_bytes: 2048,
                exe_fingerprint: "aabbccdd11223344".to_string(),
                bridge_ready: true,
                ready: true,
                auto_join_lobby: false,
            })
            .unwrap();
        mgr_b
            .set_peer_preflight(PreflightInfo {
                exe_size_bytes: 2048,
                exe_fingerprint: "aabbccdd11223344".to_string(),
                bridge_ready: true,
                ready: true,
                auto_join_lobby: true,
            })
            .unwrap();
        let sync_nonce = mgr_a.trigger_sync_start().unwrap();
        assert_eq!(sync_nonce, 1);
        for _ in 0..25 {
            mgr_a.tick();
            mgr_b.tick();
            let snap_a = mgr_a.snapshot();
            let snap_b = mgr_b.snapshot();
            let client_ready_on_host = snap_a
                .session
                .peers
                .iter()
                .any(|p| !p.is_host && p.preflight.as_ref().is_some_and(|pf| pf.ready));
            if client_ready_on_host && snap_b.session.sync_start_nonce == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let host_snap = mgr_a.snapshot();
        let client_snap = mgr_b.snapshot();
        assert!(host_snap
            .session
            .peers
            .iter()
            .any(|p| !p.is_host && p.preflight.as_ref().is_some_and(|pf| pf.ready)));
        assert_eq!(client_snap.session.sync_start_nonce, 1);

        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);
    }

    #[test]
    fn host_publishes_and_client_downloads_workshop_pack() {
        let root_a = std::env::temp_dir().join(format!(
            "localmulti_ws_a_{}_{}",
            std::process::id(),
            current_epoch_ms()
        ));
        let root_b = std::env::temp_dir().join(format!(
            "localmulti_ws_b_{}_{}",
            std::process::id(),
            current_epoch_ms()
        ));
        let game_dir_a = root_a.join("game");
        let game_dir_b = root_b.join("game");
        fs::create_dir_all(&game_dir_a).unwrap();
        fs::create_dir_all(&game_dir_b).unwrap();
        fs::write(game_dir_a.join("DubTogether.exe"), b"MZ").unwrap();
        fs::write(game_dir_b.join("DubTogether.exe"), b"MZ").unwrap();

        let pack_file = root_a.join("3813990972.lmpack");
        let pack_bytes = b"LMPACK-TEST-PAYLOAD-12345";
        fs::write(&pack_file, pack_bytes).unwrap();

        let mut mgr_a =
            SessionManager::new(ConfigStorage::new(root_a.join("data")).unwrap(), 0, 0).unwrap();
        let mut mgr_b =
            SessionManager::new(ConfigStorage::new(root_b.join("data")).unwrap(), 0, 0).unwrap();

        let game_a = mgr_a.add_game(game_dir_a.to_str().unwrap()).unwrap();
        let game_b = mgr_b.add_game(game_dir_b.to_str().unwrap()).unwrap();

        let host_port = mgr_a.transport.local_session_port();
        mgr_a
            .host_room(&game_a.id, "WorkshopTest".to_string(), 4, host_port)
            .unwrap();
        mgr_b.join_room("127.0.0.1", host_port, &game_b.id).unwrap();

        for _ in 0..30 {
            mgr_a.tick();
            mgr_b.tick();
            if mgr_b.snapshot().session.status == "joined" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(mgr_b.snapshot().session.status, "joined");

        mgr_a
            .publish_shared_workshop_pack(
                "5020310",
                "3813990972",
                "Тестовый пак",
                pack_file.to_str().unwrap(),
            )
            .unwrap();

        for _ in 0..30 {
            mgr_a.tick();
            mgr_b.tick();
            if !mgr_b.snapshot().session.shared_workshop.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        let offers = mgr_b.snapshot().session.shared_workshop;
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].workshop_id, "3813990972");
        assert_eq!(offers[0].app_id, "5020310");
        assert_eq!(offers[0].title, "Тестовый пак");

        let downloaded = mgr_b.download_shared_workshop_pack("3813990972").unwrap();
        assert_eq!(fs::read(&downloaded).unwrap(), pack_bytes);

        let _ = fs::remove_dir_all(&root_a);
        let _ = fs::remove_dir_all(&root_b);
    }
}
