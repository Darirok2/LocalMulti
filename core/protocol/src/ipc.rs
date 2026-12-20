use crate::{DaemonStateSnapshot, GameInspection, GameProfile, PreflightInfo};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IpcEnvelope {
    pub id: u64,
    pub token: String,
    pub command: IpcCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum IpcCommand {
    Ping,
    GetState,
    #[serde(rename_all = "camelCase")]
    InspectGame {
        game_dir: String,
    },
    #[serde(rename_all = "camelCase")]
    AddGame {
        game_dir: String,
    },
    #[serde(rename_all = "camelCase")]
    ScanDirectory {
        root_dir: String,
        max_depth: u8,
    },
    AutoDiscoverStoreGames,
    #[serde(rename_all = "camelCase")]
    ImportMod {
        game_id: String,
        file_path: String,
    },
    SyncModsFromHost,
    #[serde(rename_all = "camelCase")]
    GetModLibraryDir {
        game_id: String,
    },
    #[serde(rename_all = "camelCase")]
    RemoveGame {
        game_id: String,
    },
    #[serde(rename_all = "camelCase")]
    SetProfile {
        player_name: String,
        bind_ip: String,
        broadcast_addrs: Vec<String>,
        local_loopback_discovery: bool,
    },
    #[serde(rename_all = "camelCase")]
    HostRoom {
        game_id: String,
        room_name: String,
        max_players: u8,
        session_port: u16,
    },
    CloseRoom,
    #[serde(rename_all = "camelCase")]
    JoinRoom {
        host_ip: String,
        session_port: u16,
        game_id: String,
    },
    LeaveRoom,
    #[serde(rename_all = "camelCase")]
    PublishSharedSave {
        bundle_path: String,
        created_at_display: String,
    },
    DownloadSharedSave,
    #[serde(rename_all = "camelCase")]
    PublishSharedBridge {
        kind: String,
        bundle_path: String,
        variant: String,
    },
    #[serde(rename_all = "camelCase")]
    DownloadSharedBridge {
        kind: String,
    },
    #[serde(rename_all = "camelCase")]
    PublishSharedWorkshopPack {
        app_id: String,
        workshop_id: String,
        title: String,
        bundle_path: String,
    },
    #[serde(rename_all = "camelCase")]
    DownloadSharedWorkshopPack {
        workshop_id: String,
    },
    /// Optional TCP endpoint for mod/world/bridge downloads when the peer is
    /// reached through a tunnel whose local port differs from the host port.
    #[serde(rename_all = "camelCase")]
    SetModSyncEndpoint {
        endpoint: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    SetGameLobbyId {
        lobby_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    SendChatMessage {
        text: String,
        #[serde(default)]
        kind: String,
    },
    #[serde(rename_all = "camelCase")]
    SetPeerPreflight {
        preflight: PreflightInfo,
    },
    TriggerSyncStart,
    RefreshDiscovery,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IpcResponse {
    pub id: u64,
    pub ok: bool,
    pub error: Option<String>,
    pub payload: Option<IpcPayload>,
}

impl IpcResponse {
    pub fn success(id: u64, payload: Option<IpcPayload>) -> Self {
        Self {
            id,
            ok: true,
            error: None,
            payload,
        }
    }

    pub fn failure(id: u64, error: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            error: Some(error.into()),
            payload: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "camelCase")]
#[allow(clippy::large_enum_variant)]
pub enum IpcPayload {
    Pong {
        version: u16,
    },
    State {
        state: DaemonStateSnapshot,
    },
    Inspection {
        inspection: GameInspection,
    },
    GameAdded {
        game: GameProfile,
    },
    #[serde(rename_all = "camelCase")]
    ScanResult {
        added_count: usize,
        state: Box<DaemonStateSnapshot>,
    },
    #[serde(rename_all = "camelCase")]
    ModSyncResult {
        synced_files: Vec<String>,
        state: Box<DaemonStateSnapshot>,
    },
    PathValue {
        path: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum IpcEvent {
    StateChanged { state: Box<DaemonStateSnapshot> },
    Log { level: String, message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum IpcWireMessage {
    Response(Box<IpcResponse>),
    Event(IpcEvent),
}
