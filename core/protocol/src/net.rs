use crate::{
    sanitize_game_lobby_id, sanitize_text, validate_max_players, validate_player_name,
    validate_port, validate_room_name, ModDiff, ModEntry, ModManifest, PeerInfo, SharedBridgeOffer,
    SharedSaveOffer, MAX_GAME_NAME_LEN, MAX_MOD_COUNT, MAX_PLAYER_NAME_LEN, MAX_ROOM_NAME_LEN,
    MAX_UDP_PACKET_SIZE, PROTOCOL_VERSION,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
#[allow(clippy::large_enum_variant)]
pub enum LanPacket {
    #[serde(rename_all = "camelCase")]
    DiscoveryBeacon {
        protocol_version: u16,
        room_id: String,
        room_name: String,
        game_id: String,
        game_name: String,
        host_name: String,
        session_port: u16,
        current_players: u8,
        max_players: u8,
        host_manifest: ModManifest,
    },
    #[serde(rename_all = "camelCase")]
    JoinRequest {
        protocol_version: u16,
        peer_id: String,
        player_name: String,
        game_id: String,
        game_name: String,
        steam_app_id: Option<String>,
        client_manifest: ModManifest,
    },
    #[serde(rename_all = "camelCase")]
    JoinAccept {
        room_id: String,
        room_name: String,
        game_id: String,
        game_name: String,
        max_players: u8,
        mod_diff: ModDiff,
        peers: Vec<PeerInfo>,
        #[serde(default)]
        mod_sync_port: Option<u16>,
        #[serde(default)]
        host_manifest: ModManifest,
        #[serde(default)]
        shared_save: Option<SharedSaveOffer>,
        #[serde(default)]
        shared_steam_bridge: Option<SharedBridgeOffer>,
        #[serde(default)]
        shared_eos_bridge: Option<SharedBridgeOffer>,
        #[serde(default)]
        shared_bepinex_loader: Option<SharedBridgeOffer>,
        #[serde(default)]
        game_lobby_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    JoinReject { reason: String },
    #[serde(rename_all = "camelCase")]
    PeerListSync {
        room_id: String,
        peers: Vec<PeerInfo>,
    },
    #[serde(rename_all = "camelCase")]
    SaveOfferSync {
        room_id: String,
        offer: Option<SharedSaveOffer>,
    },
    #[serde(rename_all = "camelCase")]
    BridgeOfferSync {
        room_id: String,
        offer: Option<SharedBridgeOffer>,
    },
    #[serde(rename_all = "camelCase")]
    LobbySync {
        room_id: String,
        lobby_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Heartbeat {
        room_id: String,
        peer_id: String,
        #[serde(default)]
        sent_epoch_ms: u64,
    },
    #[serde(rename_all = "camelCase")]
    HeartbeatAck {
        room_id: String,
        peer_id: String,
        #[serde(default)]
        sent_epoch_ms: u64,
    },
    #[serde(rename_all = "camelCase")]
    Leave { room_id: String, peer_id: String },
}

fn sanitize_manifest(manifest: &mut ModManifest) {
    manifest.loader = sanitize_text(&manifest.loader, 32);
    manifest.manifest_hash = sanitize_text(&manifest.manifest_hash, 64);
    if manifest.mods.len() > MAX_MOD_COUNT {
        manifest.mods.truncate(MAX_MOD_COUNT);
    }
    for entry in &mut manifest.mods {
        sanitize_mod_entry(entry);
    }
}

fn sanitize_mod_entry(entry: &mut ModEntry) {
    entry.name = sanitize_text(&entry.name, 128);
    entry.relative_path = sanitize_text(&entry.relative_path, 256);
    entry.version_hint = entry.version_hint.as_ref().map(|v| sanitize_text(v, 32));
    entry.sha256 = sanitize_text(&entry.sha256, 64);
    entry.source = sanitize_text(&entry.source, 24);
}

fn sanitize_shared_save_offer(offer: &mut SharedSaveOffer) {
    offer.file_name = sanitize_text(&offer.file_name, 128);
    offer.sha256 = sanitize_text(&offer.sha256, 64);
    offer.created_at_display = sanitize_text(&offer.created_at_display, 32);
    offer.host_name = sanitize_text(&offer.host_name, MAX_PLAYER_NAME_LEN);
}

fn sanitize_shared_bridge_offer(offer: &mut SharedBridgeOffer) {
    offer.kind = sanitize_text(&offer.kind, 24);
    offer.file_name = sanitize_text(&offer.file_name, 128);
    offer.sha256 = sanitize_text(&offer.sha256, 64);
    offer.variant = sanitize_text(&offer.variant, 64);
}

impl LanPacket {
    pub fn decode_and_validate(bytes: &[u8]) -> Result<Self, String> {
        if bytes.is_empty() || bytes.len() > MAX_UDP_PACKET_SIZE {
            return Err("Некорректный размер UDP-пакета".to_string());
        }
        let mut packet: LanPacket =
            serde_json::from_slice(bytes).map_err(|e| format!("Ошибка разбора пакета: {e}"))?;

        match &mut packet {
            LanPacket::DiscoveryBeacon {
                protocol_version,
                room_id,
                room_name,
                game_id,
                game_name,
                host_name,
                session_port,
                current_players,
                max_players,
                host_manifest,
            } => {
                if *protocol_version != PROTOCOL_VERSION {
                    return Err("Несовместимая версия протокола маяка".to_string());
                }
                *room_id = sanitize_text(room_id, 64);
                *room_name = validate_room_name(room_name)?;
                *game_id = sanitize_text(game_id, 64);
                *game_name = sanitize_text(game_name, MAX_GAME_NAME_LEN);
                *host_name = validate_player_name(host_name)?;
                validate_port(*session_port)?;
                validate_max_players(*max_players)?;
                if *current_players == 0 || *current_players > *max_players {
                    return Err("Некорректное число игроков в маяке".to_string());
                }
                sanitize_manifest(host_manifest);
            }
            LanPacket::JoinRequest {
                protocol_version,
                peer_id,
                player_name,
                game_id,
                game_name,
                steam_app_id,
                client_manifest,
            } => {
                if *protocol_version != PROTOCOL_VERSION {
                    return Err("Несовместимая версия протокола клиента".to_string());
                }
                *peer_id = sanitize_text(peer_id, 64);
                *player_name = validate_player_name(player_name)?;
                *game_id = sanitize_text(game_id, 64);
                *game_name = sanitize_text(game_name, MAX_GAME_NAME_LEN);
                *steam_app_id = steam_app_id.as_ref().map(|s| sanitize_text(s, 32));
                sanitize_manifest(client_manifest);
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
                host_manifest,
                shared_save,
                shared_steam_bridge,
                shared_eos_bridge,
                shared_bepinex_loader,
                game_lobby_id,
            } => {
                *room_id = sanitize_text(room_id, 64);
                *room_name = sanitize_text(room_name, MAX_ROOM_NAME_LEN);
                *game_id = sanitize_text(game_id, 64);
                *game_name = sanitize_text(game_name, MAX_GAME_NAME_LEN);
                validate_max_players(*max_players)?;
                if let Some(p) = *mod_sync_port {
                    validate_port(p)?;
                }
                sanitize_manifest(host_manifest);
                if let Some(offer) = shared_save {
                    sanitize_shared_save_offer(offer);
                }
                if let Some(bridge) = shared_steam_bridge {
                    sanitize_shared_bridge_offer(bridge);
                }
                if let Some(bridge) = shared_eos_bridge {
                    sanitize_shared_bridge_offer(bridge);
                }
                if let Some(bridge) = shared_bepinex_loader {
                    sanitize_shared_bridge_offer(bridge);
                }
                *game_lobby_id = game_lobby_id.as_deref().and_then(sanitize_game_lobby_id);
                for s in &mut mod_diff.missing_on_client {
                    *s = sanitize_text(s, 128);
                }
                for s in &mut mod_diff.extra_on_client {
                    *s = sanitize_text(s, 128);
                }
                for s in &mut mod_diff.version_mismatch {
                    *s = sanitize_text(s, 128);
                }
                for p in peers.iter_mut() {
                    p.peer_id = sanitize_text(&p.peer_id, 64);
                    p.player_name = sanitize_text(&p.player_name, MAX_PLAYER_NAME_LEN);
                    p.addr = sanitize_text(&p.addr, 64);
                }
            }
            LanPacket::JoinReject { reason } => {
                *reason = sanitize_text(reason, 200);
            }
            LanPacket::PeerListSync { room_id, peers } => {
                *room_id = sanitize_text(room_id, 64);
                for p in peers.iter_mut() {
                    p.peer_id = sanitize_text(&p.peer_id, 64);
                    p.player_name = sanitize_text(&p.player_name, MAX_PLAYER_NAME_LEN);
                    p.addr = sanitize_text(&p.addr, 64);
                }
            }
            LanPacket::SaveOfferSync { room_id, offer } => {
                *room_id = sanitize_text(room_id, 64);
                if let Some(o) = offer {
                    sanitize_shared_save_offer(o);
                }
            }
            LanPacket::BridgeOfferSync { room_id, offer } => {
                *room_id = sanitize_text(room_id, 64);
                if let Some(o) = offer {
                    sanitize_shared_bridge_offer(o);
                }
            }
            LanPacket::LobbySync { room_id, lobby_id } => {
                *room_id = sanitize_text(room_id, 64);
                *lobby_id = lobby_id.as_deref().and_then(sanitize_game_lobby_id);
            }
            LanPacket::Heartbeat {
                room_id, peer_id, ..
            }
            | LanPacket::HeartbeatAck {
                room_id, peer_id, ..
            }
            | LanPacket::Leave { room_id, peer_id } => {
                *room_id = sanitize_text(room_id, 64);
                *peer_id = sanitize_text(peer_id, 64);
            }
        }

        Ok(packet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_oversized_packet() {
        let big = vec![b'a'; MAX_UDP_PACKET_SIZE + 1];
        assert!(LanPacket::decode_and_validate(&big).is_err());
    }

    #[test]
    fn reject_invalid_port_and_control_chars_sanitized() {
        let pkt = LanPacket::DiscoveryBeacon {
            protocol_version: PROTOCOL_VERSION,
            room_id: "r1".to_string(),
            room_name: "Test\x1b[31m Room".to_string(),
            game_id: "love_locks".to_string(),
            game_name: "Love Locks".to_string(),
            host_name: "Host\nName".to_string(),
            session_port: 47821,
            current_players: 1,
            max_players: 4,
            host_manifest: ModManifest::default(),
        };
        let bytes = serde_json::to_vec(&pkt).unwrap();
        let decoded = LanPacket::decode_and_validate(&bytes).unwrap();
        match decoded {
            LanPacket::DiscoveryBeacon {
                room_name,
                host_name,
                ..
            } => {
                assert_eq!(room_name, "Test[31m Room");
                assert_eq!(host_name, "HostName");
            }
            _ => panic!("unexpected variant"),
        }
    }
}
