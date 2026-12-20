use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SHIM_IPC_VERSION: u32 = 1;
pub const MAX_SHIM_LINE_BYTES: usize = 512 * 1024;
pub const MAX_P2P_PAYLOAD_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum P2PReliability {
    Unreliable,
    ReliableUnordered,
    #[default]
    ReliableOrdered,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MeshPeer {
    pub peer_id: u64,
    pub display_name: String,
    #[serde(default)]
    pub addr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MeshLobby {
    pub lobby_id: u64,
    pub owner_peer_id: u64,
    pub max_members: u32,
    #[serde(default)]
    pub is_public: bool,
    #[serde(default)]
    pub members: Vec<u64>,
    #[serde(default)]
    pub data: BTreeMap<String, String>,
    #[serde(default)]
    pub member_data: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ShimRequest {
    Hello {
        protocol_version: u32,
        token: String,
        shim_name: String,
        #[serde(default)]
        display_name: Option<String>,
        #[serde(default)]
        preferred_peer_id: Option<u64>,
    },
    Ping,
    LobbyCreate {
        max_members: u32,
        is_public: bool,
        #[serde(default)]
        initial_data: BTreeMap<String, String>,
    },
    LobbyJoin {
        lobby_id: u64,
    },
    LobbyLeave {
        lobby_id: u64,
    },
    LobbySearch,
    LobbySetData {
        lobby_id: u64,
        key: String,
        value: String,
    },
    LobbySetMemberData {
        lobby_id: u64,
        key: String,
        value: String,
    },
    LobbyInvite {
        lobby_id: u64,
        target_peer_id: u64,
    },
    SendP2P {
        target_peer_id: u64,
        channel: u8,
        reliability: P2PReliability,
        /// Base64-encoded raw game packet bytes.
        payload_b64: String,
    },
    OverlayNotify {
        kind: String,
        title: String,
        #[serde(default)]
        body: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ShimMessage {
    Welcome {
        protocol_version: u32,
        local_peer_id: u64,
        display_name: String,
        peers: Vec<MeshPeer>,
    },
    Pong,
    LobbyCreated {
        lobby: MeshLobby,
    },
    LobbyJoined {
        lobby: MeshLobby,
    },
    LobbyList {
        lobbies: Vec<MeshLobby>,
    },
    LobbyUpdated {
        lobby: MeshLobby,
    },
    LobbyJoinRequested {
        lobby_id: u64,
        from_peer_id: u64,
    },
    PeerJoined {
        peer: MeshPeer,
    },
    PeerLeft {
        peer_id: u64,
    },
    P2PPacket {
        from_peer_id: u64,
        channel: u8,
        payload_b64: String,
    },
    Error {
        message: String,
    },
}
