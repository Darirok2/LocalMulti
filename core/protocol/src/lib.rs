#![forbid(unsafe_code)]

pub mod ipc;
pub mod net;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PROTOCOL_VERSION: u16 = 1;
pub const DEFAULT_DISCOVERY_PORT: u16 = 47820;
pub const DEFAULT_SESSION_PORT: u16 = 47821;
pub const MAX_UDP_PACKET_SIZE: usize = 65_536;

pub const MAX_PLAYER_NAME_LEN: usize = 32;
pub const MAX_ROOM_NAME_LEN: usize = 48;
pub const MAX_GAME_NAME_LEN: usize = 64;
pub const MAX_CHAT_TEXT_LEN: usize = 300;
pub const MAX_CHAT_HISTORY: usize = 50;
pub const MAX_MOD_COUNT: usize = 500;
pub const MAX_WORKSHOP_OFFERS: usize = 32;
pub const MIN_PLAYERS: u8 = 2;
pub const MAX_PLAYERS: u8 = 16;

/// Removes control characters, trims surrounding whitespace, and truncates to `max_chars`.
pub fn sanitize_text(input: &str, max_chars: usize) -> String {
    let cleaned: String = input.chars().filter(|c| !c.is_control()).collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        trimmed.chars().take(max_chars).collect()
    }
}

pub fn validate_player_name(name: &str) -> Result<String, String> {
    let sanitized = sanitize_text(name, MAX_PLAYER_NAME_LEN);
    if sanitized.is_empty() {
        return Err("Имя игрока не может быть пустым".to_string());
    }
    Ok(sanitized)
}

pub fn validate_room_name(name: &str) -> Result<String, String> {
    let sanitized = sanitize_text(name, MAX_ROOM_NAME_LEN);
    if sanitized.is_empty() {
        return Err("Название комнаты не может быть пустым".to_string());
    }
    Ok(sanitized)
}

pub fn validate_max_players(max_players: u8) -> Result<u8, String> {
    if !(MIN_PLAYERS..=MAX_PLAYERS).contains(&max_players) {
        return Err(format!(
            "Максимум игроков должен быть от {MIN_PLAYERS} до {MAX_PLAYERS}"
        ));
    }
    Ok(max_players)
}

pub fn validate_port(port: u16) -> Result<u16, String> {
    if port < 1024 {
        return Err("Порт должен быть в диапазоне 1024..=65535".to_string());
    }
    Ok(port)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModEntry {
    pub name: String,
    pub relative_path: String,
    pub version_hint: Option<String>,
    pub sha256: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct GameArtwork {
    pub capsule_path: Option<String>,
    pub header_path: Option<String>,
    pub hero_path: Option<String>,
    pub logo_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct ModManifest {
    pub loader: String,
    pub mods: Vec<ModEntry>,
    pub manifest_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModDiff {
    pub is_compatible: bool,
    pub missing_on_client: Vec<String>,
    pub extra_on_client: Vec<String>,
    pub version_mismatch: Vec<String>,
}

/// Computes differences between host and client mod manifests by normalized relative path,
/// falling back to filename matching when a mod comes from LocalMulti's isolated mod library.
pub fn compute_mod_diff(host: &ModManifest, client: &ModManifest) -> ModDiff {
    let mut client_by_rel: BTreeMap<String, usize> = BTreeMap::new();
    let mut client_local_by_name: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, m) in client.mods.iter().enumerate() {
        client_by_rel.insert(m.relative_path.to_ascii_lowercase(), idx);
        if m.source == "localmulti" {
            client_local_by_name.insert(m.name.to_ascii_lowercase(), idx);
        }
    }

    let mut host_local_by_name: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, m) in host.mods.iter().enumerate() {
        if m.source == "localmulti" {
            host_local_by_name.insert(m.name.to_ascii_lowercase(), idx);
        }
    }

    let mut matched_client = vec![false; client.mods.len()];
    let mut missing_on_client = Vec::new();
    let mut extra_on_client = Vec::new();
    let mut version_mismatch = Vec::new();

    for h_entry in &host.mods {
        let rel_key = h_entry.relative_path.to_ascii_lowercase();
        let name_key = h_entry.name.to_ascii_lowercase();

        let matched_idx = client_by_rel
            .get(&rel_key)
            .copied()
            .or_else(|| client_local_by_name.get(&name_key).copied())
            .or_else(|| {
                if h_entry.source == "localmulti" {
                    client
                        .mods
                        .iter()
                        .position(|c| c.name.to_ascii_lowercase() == name_key)
                } else {
                    None
                }
            });

        match matched_idx {
            None => missing_on_client.push(h_entry.name.clone()),
            Some(idx) => {
                matched_client[idx] = true;
                if h_entry.sha256 != client.mods[idx].sha256 {
                    version_mismatch.push(h_entry.name.clone());
                }
            }
        }
    }

    for (idx, c_entry) in client.mods.iter().enumerate() {
        if !matched_client[idx] {
            let _ = &host_local_by_name;
            extra_on_client.push(c_entry.name.clone());
        }
    }

    let is_compatible =
        missing_on_client.is_empty() && extra_on_client.is_empty() && version_mismatch.is_empty();

    ModDiff {
        is_compatible,
        missing_on_client,
        extra_on_client,
        version_mismatch,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GameInspection {
    pub game_name: String,
    pub game_dir: String,
    pub executable_path: String,
    pub engine: String,
    pub steam_app_id: Option<String>,
    pub networking_stack: Vec<String>,
    pub recommended_mode: String,
    pub mod_manifest: ModManifest,
    #[serde(default)]
    pub artwork: GameArtwork,
    #[serde(default)]
    pub has_anti_cheat: bool,
    #[serde(default)]
    pub uses_dx12_agility: bool,
    #[serde(default)]
    pub arch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PreflightInfo {
    pub exe_size_bytes: u64,
    pub exe_fingerprint: String,
    pub bridge_ready: bool,
    pub ready: bool,
    #[serde(default)]
    pub auto_join_lobby: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GameProfile {
    pub id: String,
    pub inspection: GameInspection,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PeerInfo {
    pub peer_id: String,
    pub player_name: String,
    pub addr: String,
    pub is_host: bool,
    pub mod_diff: Option<ModDiff>,
    #[serde(default)]
    pub ping_ms: Option<u32>,
    #[serde(default)]
    pub preflight: Option<PreflightInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RoomSummary {
    pub room_id: String,
    pub room_name: String,
    pub game_id: String,
    pub game_name: String,
    pub host_name: String,
    pub host_ip: String,
    pub session_port: u16,
    pub current_players: u8,
    pub max_players: u8,
    pub host_manifest_hash: String,
    pub mod_diff: Option<ModDiff>,
    pub last_seen_epoch_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SharedSaveOffer {
    pub file_name: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub created_at_display: String,
    pub host_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SharedBridgeOffer {
    pub kind: String,
    pub file_name: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub variant: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SharedWorkshopOffer {
    pub app_id: String,
    pub workshop_id: String,
    pub title: String,
    pub sha256: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub id: u64,
    pub sender_name: String,
    pub sender_peer_id: String,
    pub text: String,
    pub timestamp_display: String,
    #[serde(default)]
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionStateSnapshot {
    pub status: String,
    pub room_id: Option<String>,
    pub room_name: Option<String>,
    pub game_id: Option<String>,
    pub game_name: Option<String>,
    pub host_addr: Option<String>,
    pub session_port: Option<u16>,
    pub max_players: u8,
    pub peers: Vec<PeerInfo>,
    pub mod_diff: Option<ModDiff>,
    pub error_message: Option<String>,
    #[serde(default)]
    pub mod_sync_port: Option<u16>,
    #[serde(default)]
    pub host_manifest: Option<ModManifest>,
    #[serde(default)]
    pub shared_save: Option<SharedSaveOffer>,
    #[serde(default)]
    pub shared_steam_bridge: Option<SharedBridgeOffer>,
    #[serde(default)]
    pub shared_eos_bridge: Option<SharedBridgeOffer>,
    #[serde(default)]
    pub shared_bepinex_loader: Option<SharedBridgeOffer>,
    #[serde(default)]
    pub shared_workshop: Vec<SharedWorkshopOffer>,
    #[serde(default)]
    pub game_lobby_id: Option<String>,
    #[serde(default)]
    pub chat_messages: Vec<ChatMessage>,
    #[serde(default)]
    pub sync_start_nonce: u64,
}

impl Default for SessionStateSnapshot {
    fn default() -> Self {
        Self {
            status: "idle".to_string(),
            room_id: None,
            room_name: None,
            game_id: None,
            game_name: None,
            host_addr: None,
            session_port: None,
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
        }
    }
}

/// Validates and normalizes an in-game Steamworks Lobby ID (10..=24 ASCII digits).
pub fn sanitize_game_lobby_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if (10..=24).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DaemonStateSnapshot {
    pub player_name: String,
    pub bind_ip: String,
    pub broadcast_addrs: Vec<String>,
    pub local_loopback_discovery: bool,
    pub discovery_port: u16,
    pub games: Vec<GameProfile>,
    pub discovered_rooms: Vec<RoomSummary>,
    pub session: SessionStateSnapshot,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mod_entry(name: &str, path: &str, sha: &str) -> ModEntry {
        ModEntry {
            name: name.to_string(),
            relative_path: path.to_string(),
            version_hint: None,
            sha256: sha.to_string(),
            size_bytes: 1024,
            source: "game".to_string(),
        }
    }

    #[test]
    fn sanitize_strips_controls_and_truncates() {
        let raw = "  \x1b[31mPlayer\n\r\tOne  ";
        let out = sanitize_text(raw, 10);
        assert_eq!(out, "[31mPlayer");
        assert!(!out.chars().any(char::is_control));
    }

    #[test]
    fn mod_diff_identical_is_compatible() {
        let host = ModManifest {
            loader: "BepInEx".to_string(),
            mods: vec![mod_entry("Core.dll", "BepInEx/plugins/Core.dll", "aaa")],
            manifest_hash: "h1".to_string(),
        };
        let client = ModManifest {
            loader: "BepInEx".to_string(),
            mods: vec![mod_entry("Core.dll", "bepinex/plugins/core.dll", "aaa")],
            manifest_hash: "h1".to_string(),
        };
        let diff = compute_mod_diff(&host, &client);
        assert!(diff.is_compatible);
        assert!(diff.missing_on_client.is_empty());
        assert!(diff.extra_on_client.is_empty());
        assert!(diff.version_mismatch.is_empty());
    }

    #[test]
    fn mod_diff_detects_missing_extra_and_mismatch() {
        let host = ModManifest {
            loader: "BepInEx".to_string(),
            mods: vec![
                mod_entry("A.dll", "A.dll", "111"),
                mod_entry("B.dll", "B.dll", "222"),
            ],
            manifest_hash: "h1".to_string(),
        };
        let client = ModManifest {
            loader: "BepInEx".to_string(),
            mods: vec![
                mod_entry("B.dll", "B.dll", "999"),
                mod_entry("C.dll", "C.dll", "333"),
            ],
            manifest_hash: "h2".to_string(),
        };
        let diff = compute_mod_diff(&host, &client);
        assert!(!diff.is_compatible);
        assert_eq!(diff.missing_on_client, vec!["A.dll"]);
        assert_eq!(diff.extra_on_client, vec!["C.dll"]);
        assert_eq!(diff.version_mismatch, vec!["B.dll"]);
    }
}
