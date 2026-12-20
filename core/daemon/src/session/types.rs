use crate::mod_sync::{
    ModSyncServer, SHARED_BEPINEX_LOADER_SYNC_KEY, SHARED_EOS_BRIDGE_SYNC_KEY,
    SHARED_STEAM_BRIDGE_SYNC_KEY,
};
use localmulti_protocol::{
    ChatMessage, ModDiff, ModManifest, PeerInfo, PreflightInfo, RoomSummary, SharedBridgeOffer,
    SharedSaveOffer, SharedWorkshopOffer,
};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub(super) struct RemotePeer {
    pub(super) info: PeerInfo,
    pub(super) sock_addr: SocketAddr,
    pub(super) last_seen: Instant,
}

pub(super) fn current_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(super) fn format_utc_hhmm() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let day_secs = secs % 86_400;
    let hours = day_secs / 3_600;
    let mins = (day_secs % 3_600) / 60;
    format!("{hours:02}:{mins:02}")
}

pub(super) fn push_chat_bounded(list: &mut Vec<ChatMessage>, msg: ChatMessage) {
    if list.iter().any(|existing| existing.id == msg.id) {
        return;
    }
    list.push(msg);
    if list.len() > localmulti_protocol::MAX_CHAT_HISTORY {
        let drop_count = list.len() - localmulti_protocol::MAX_CHAT_HISTORY;
        list.drain(0..drop_count);
    }
}

#[derive(Debug, Clone)]
pub(super) struct DiscoveredRoomEntry {
    pub(super) summary: RoomSummary,
    pub(super) host_manifest: ModManifest,
    pub(super) last_seen: Instant,
}

#[derive(Debug, Clone, Default)]
pub(super) struct SharedBridgeSlots {
    pub(super) steam: Option<SharedBridgeOffer>,
    pub(super) eos: Option<SharedBridgeOffer>,
    pub(super) bepinex: Option<SharedBridgeOffer>,
}

impl SharedBridgeSlots {
    pub(super) fn slot(&self, kind: &str) -> Option<&Option<SharedBridgeOffer>> {
        match kind.to_ascii_lowercase().as_str() {
            "steam" => Some(&self.steam),
            "eos" => Some(&self.eos),
            "bepinex" => Some(&self.bepinex),
            _ => None,
        }
    }

    pub(super) fn slot_mut(&mut self, kind: &str) -> Option<&mut Option<SharedBridgeOffer>> {
        match kind.to_ascii_lowercase().as_str() {
            "steam" => Some(&mut self.steam),
            "eos" => Some(&mut self.eos),
            "bepinex" => Some(&mut self.bepinex),
            _ => None,
        }
    }
}

pub(super) fn bridge_sync_meta(
    kind: &str,
) -> Result<
    (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    ),
    String,
> {
    match kind.to_ascii_lowercase().as_str() {
        "steam" => Ok((
            "steam",
            SHARED_STEAM_BRIDGE_SYNC_KEY,
            "steam_bridge.lmbridge",
            "Steam-моста",
            "incoming_steam_bridge.lmbridge",
        )),
        "eos" => Ok((
            "eos",
            SHARED_EOS_BRIDGE_SYNC_KEY,
            "eos_bridge.lmbridge",
            "EOS-моста",
            "incoming_eos_bridge.lmbridge",
        )),
        "bepinex" => Ok((
            "bepinex",
            SHARED_BEPINEX_LOADER_SYNC_KEY,
            "bepinex_loader.lmbridge",
            "загрузчика BepInEx",
            "incoming_bepinex_loader.lmbridge",
        )),
        other => Err(format!("Неподдерживаемый тип P2P-моста: {other}")),
    }
}

pub(super) enum ActiveSession {
    Idle {
        error_message: Option<String>,
    },
    Hosting {
        room_id: String,
        room_name: String,
        game_id: String,
        game_name: String,
        steam_app_id: Option<String>,
        max_players: u8,
        host_manifest: ModManifest,
        mod_sync_server: Option<ModSyncServer>,
        shared_save: Option<SharedSaveOffer>,
        shared_bridges: SharedBridgeSlots,
        shared_workshop: Vec<SharedWorkshopOffer>,
        game_lobby_id: Option<String>,
        chat_messages: Vec<ChatMessage>,
        next_chat_id: u64,
        host_preflight: PreflightInfo,
        sync_start_nonce: u64,
        remote_peers: Vec<RemotePeer>,
        last_beacon_at: Option<Instant>,
    },
    Joining {
        host_addr: SocketAddr,
        game_id: String,
        game_name: String,
        started_at: Instant,
        last_request_at: Instant,
    },
    Reconnecting {
        room_id: String,
        room_name: String,
        game_id: String,
        game_name: String,
        host_addr: SocketAddr,
        max_players: u8,
        shared_save: Option<SharedSaveOffer>,
        shared_bridges: SharedBridgeSlots,
        shared_workshop: Vec<SharedWorkshopOffer>,
        game_lobby_id: Option<String>,
        chat_messages: Vec<ChatMessage>,
        sync_start_nonce: u64,
        last_attempt_at: Instant,
        attempts: u8,
    },
    Joined {
        room_id: String,
        room_name: String,
        game_id: String,
        game_name: String,
        host_addr: SocketAddr,
        max_players: u8,
        peers: Vec<PeerInfo>,
        mod_diff: Option<ModDiff>,
        mod_sync_port: Option<u16>,
        mod_sync_token: Option<String>,
        host_manifest: Option<ModManifest>,
        shared_save: Option<SharedSaveOffer>,
        shared_bridges: SharedBridgeSlots,
        shared_workshop: Vec<SharedWorkshopOffer>,
        game_lobby_id: Option<String>,
        chat_messages: Vec<ChatMessage>,
        sync_start_nonce: u64,
        last_heartbeat_sent: Instant,
        last_host_seen: Instant,
    },
}

pub(super) fn fs_safe_game_id(dir: &Path) -> Option<String> {
    let raw = dir.to_string_lossy();
    if raw.trim().is_empty() {
        return None;
    }
    let canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    Some(crate::inspector::make_game_id(&canon))
}

pub(super) fn parse_ipv4_list(raw: &[String]) -> Vec<Ipv4Addr> {
    raw.iter()
        .filter_map(|s| s.trim().parse::<Ipv4Addr>().ok())
        .collect()
}
