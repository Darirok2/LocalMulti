//! Photon LoadBalancing / PUN2 / PhotonVoice protocol constants and value types.

use std::collections::BTreeMap;

/// Photon wire serialization format negotiated during InitRequest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WireProtocol {
    #[default]
    GpBinaryV16,
    GpBinaryV18,
}

/// Photon message types inside 0xF3-prefixed ENet payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MessageType {
    InitRequest = 0,
    InitResponse = 1,
    OperationRequest = 2,
    OperationResponse = 3,
    EventData = 4,
    InternalOperationRequest = 6,
    InternalOperationResponse = 7,
}

impl MessageType {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::InitRequest),
            1 => Some(Self::InitResponse),
            2 => Some(Self::OperationRequest),
            3 => Some(Self::OperationResponse),
            4 => Some(Self::EventData),
            6 => Some(Self::InternalOperationRequest),
            7 => Some(Self::InternalOperationResponse),
            _ => None,
        }
    }
}

/// Photon LoadBalancing / Realtime operation codes.
pub mod op_code {
    pub const EXCHANGE_KEYS: u8 = 0;
    pub const INTERNAL_PING: u8 = 1;
    pub const GET_GAME_LIST: u8 = 217;
    pub const SERVER_SETTINGS: u8 = 218;
    pub const WEB_RPC: u8 = 219;
    pub const GET_REGIONS: u8 = 220;
    pub const GET_LOBBY_STATS: u8 = 221;
    pub const FIND_FRIENDS: u8 = 222;
    pub const CHANGE_GROUPS: u8 = 248;
    pub const JOIN_LOBBY: u8 = 229;
    pub const LEAVE_LOBBY: u8 = 228;
    pub const CREATE_GAME: u8 = 227;
    pub const JOIN_GAME: u8 = 226;
    pub const JOIN_RANDOM_GAME: u8 = 225;
    pub const LEAVE: u8 = 254;
    pub const RAISE_EVENT: u8 = 253;
    pub const SET_PROPERTIES: u8 = 252;
    pub const GET_PROPERTIES: u8 = 251;
    pub const AUTH_ONCE: u8 = 231;
    pub const AUTHENTICATE: u8 = 230;
}

/// Photon LoadBalancing event codes.
pub mod event_code {
    pub const APP_STATS: u8 = 226;
    pub const LOBBY_STATS: u8 = 224;
    pub const GAME_LIST: u8 = 230;
    pub const GAME_LIST_UPDATE: u8 = 229;
    pub const PROPERTIES_CHANGED: u8 = 253;
    pub const LEAVE: u8 = 254;
    pub const JOIN: u8 = 255;
    pub const AUTH_EVENT: u8 = 223;
}

/// Photon LoadBalancing parameter keys.
pub mod param_code {
    pub const ADDRESS: u8 = 230;
    pub const REGION: u8 = 210;
    pub const APP_VERSION: u8 = 220;
    pub const APPLICATION_ID: u8 = 224;
    pub const USER_ID: u8 = 225;
    pub const ROOM_NAME: u8 = 255;
    pub const ACTOR_NR: u8 = 254;
    pub const TARGET_ACTOR_NR: u8 = 253;
    pub const ACTOR_LIST: u8 = 252;
    pub const PROPERTIES: u8 = 251;
    pub const BROADCAST: u8 = 250;
    pub const PLAYER_PROPERTIES: u8 = 249;
    pub const GAME_PROPERTIES: u8 = 248;
    pub const CACHE: u8 = 247;
    pub const RECEIVER_GROUP: u8 = 246;
    pub const DATA: u8 = 245;
    pub const CODE: u8 = 244;
    pub const CHECK_USER_ON_JOIN: u8 = 232;
    pub const CLEANUP_CACHE_ON_LEAVE: u8 = 241;
    pub const PUBLISH_USER_ID: u8 = 239;
    pub const PLAYER_TTL: u8 = 235;
    pub const EMPTY_ROOM_TTL: u8 = 236;
    pub const LOBBY_NAME: u8 = 213;
    pub const LOBBY_TYPE: u8 = 212;
    pub const GAME_LIST: u8 = 222;
    pub const MATCHMAKING_MODE: u8 = 223;
    pub const CLIENT_AUTHENTICATION_TYPE: u8 = 217;
    pub const SECRET: u8 = 221;
    pub const TOKEN: u8 = 221;
    pub const ENCRYPTION_MODE: u8 = 193;
    pub const EXPECTED_PROTOCOL: u8 = 195;
    pub const ROOM_OPTION_FLAGS: u8 = 191;
    pub const GAME_COUNT: u8 = 228;
    pub const PEER_COUNT: u8 = 229;
    pub const MASTER_PEER_COUNT: u8 = 227;
    pub const CUSTOM_DATA: u8 = 245;
    pub const IS_INACTIVE: u8 = 233;
    pub const PING_CLIENT_TIME: u8 = 1;
    pub const PING_SERVER_TIME: u8 = 2;
    pub const REGIONS_ENDPOINTS: u8 = 230;
    pub const MASTER_CLIENT_ID: u8 = 203;
    pub const EXPECTED_USERS: u8 = 238;
    pub const CACHE_SLICE_INDEX: u8 = 205;
    pub const SUPPRESS_ROOM_EVENTS: u8 = 237;
    pub const DELETE_CACHE_ON_LEAVE: u8 = 241;
}

/// Photon LoadBalancing error codes.
pub mod return_code {
    pub const OK: i16 = 0;
    pub const OPERATION_NOT_ALLOWED: i16 = -2;
    pub const INVALID_OPERATION: i16 = -1;
    pub const GAME_ID_ALREADY_EXISTS: i16 = 32766;
    pub const GAME_FULL: i16 = 32765;
    pub const GAME_CLOSED: i16 = 32764;
    pub const GAME_DOES_NOT_EXIST: i16 = 32758;
    pub const NO_RANDOM_MATCH_FOUND: i16 = 32760;
}

/// RaiseEvent receiver group options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ReceiverGroup {
    Others = 0,
    All = 1,
    MasterClient = 2,
}

impl ReceiverGroup {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::All,
            2 => Self::MasterClient,
            _ => Self::Others,
        }
    }
}

/// RaiseEvent caching modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EventCaching {
    DoNotCache = 0,
    MergeCache = 1,
    ReplaceCache = 2,
    RemoveCache = 3,
    AddToRoomCache = 4,
    AddToRoomCacheGlobal = 5,
    RemoveFromRoomCache = 6,
    RemoveFromRoomCacheForActorsLeft = 7,
    SliceIncreaseIndex = 10,
    SliceSetIndex = 11,
    SlicePurgeIndex = 12,
    SlicePurgeUpToIndex = 13,
}

impl EventCaching {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::MergeCache,
            2 => Self::ReplaceCache,
            3 => Self::RemoveCache,
            4 => Self::AddToRoomCache,
            5 => Self::AddToRoomCacheGlobal,
            6 => Self::RemoveFromRoomCache,
            7 => Self::RemoveFromRoomCacheForActorsLeft,
            10 => Self::SliceIncreaseIndex,
            11 => Self::SliceSetIndex,
            12 => Self::SlicePurgeIndex,
            13 => Self::SlicePurgeUpToIndex,
            _ => Self::DoNotCache,
        }
    }
}

/// Well-known string/byte property keys used by Photon LoadBalancing rooms and players.
pub mod game_prop {
    pub const MAX_PLAYERS: u8 = 255;
    pub const IS_VISIBLE: u8 = 254;
    pub const IS_OPEN: u8 = 253;
    pub const PLAYER_COUNT: u8 = 252;
    pub const REMOVED: u8 = 251;
    pub const PROPS_LISTED_IN_LOBBY: u8 = 250;
    pub const CLEANUP_CACHE_ON_LEAVE: u8 = 249;
    pub const MASTER_CLIENT_ID: u8 = 248;
    pub const EXPECTED_USERS: u8 = 247;
    pub const PLAYER_TTL: u8 = 246;
    pub const EMPTY_ROOM_TTL: u8 = 245;
}

pub mod player_prop {
    pub const NICKNAME: u8 = 255;
    pub const IS_INACTIVE: u8 = 254;
    pub const USER_ID: u8 = 253;
}

/// Photon dynamically-typed value supporting GpBinaryV16 and GpBinaryV18 round-tripping.
#[derive(Debug, Clone, PartialEq)]
pub enum PhotonValue {
    Null,
    Bool(bool),
    Byte(u8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    String(String),
    ByteArray(Vec<u8>),
    IntArray(Vec<i32>),
    LongArray(Vec<i64>),
    ShortArray(Vec<i16>),
    FloatArray(Vec<f32>),
    DoubleArray(Vec<f64>),
    BoolArray(Vec<bool>),
    StringArray(Vec<String>),
    ObjectArray(Vec<PhotonValue>),
    Array(u8, Vec<PhotonValue>),
    Hashtable(Vec<(PhotonValue, PhotonValue)>),
    Dictionary(u8, u8, Vec<(PhotonValue, PhotonValue)>),
    Custom(u8, Vec<u8>),
    OperationRequest(OperationRequest),
    OperationResponse(OperationResponse),
    EventData(EventData),
}

impl PhotonValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Self::Byte(v) => Some(i32::from(*v)),
            Self::Short(v) => Some(i32::from(*v)),
            Self::Int(v) => Some(*v),
            Self::Long(v) => i32::try_from(*v).ok(),
            _ => None,
        }
    }

    pub fn as_u8(&self) -> Option<u8> {
        match self {
            Self::Byte(v) => Some(*v),
            Self::Short(v) => u8::try_from(*v).ok(),
            Self::Int(v) => u8::try_from(*v).ok(),
            Self::Long(v) => u8::try_from(*v).ok(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_hashtable(&self) -> Option<&[(PhotonValue, PhotonValue)]> {
        match self {
            Self::Hashtable(entries) | Self::Dictionary(_, _, entries) => Some(entries),
            _ => None,
        }
    }

    pub fn as_string_array(&self) -> Option<Vec<String>> {
        match self {
            Self::StringArray(items) => Some(items.clone()),
            Self::ObjectArray(items) | Self::Array(_, items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    if let Some(s) = item.as_str() {
                        out.push(s.to_string());
                    }
                }
                Some(out)
            }
            _ => None,
        }
    }

    pub fn as_i32_array(&self) -> Option<Vec<i32>> {
        match self {
            Self::IntArray(items) => Some(items.clone()),
            Self::ObjectArray(items) | Self::Array(_, items) => {
                Some(items.iter().filter_map(Self::as_i32).collect())
            }
            _ => None,
        }
    }
}

pub type ParamMap = BTreeMap<u8, PhotonValue>;

#[derive(Debug, Clone, PartialEq)]
pub struct OperationRequest {
    pub op_code: u8,
    pub params: ParamMap,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OperationResponse {
    pub op_code: u8,
    pub return_code: i16,
    pub debug_message: Option<String>,
    pub params: ParamMap,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EventData {
    pub code: u8,
    pub params: ParamMap,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PhotonMessage {
    InitRequest {
        protocol_major: u8,
        protocol_minor: u8,
        raw: Vec<u8>,
    },
    InitResponse,
    OperationRequest(OperationRequest),
    OperationResponse(OperationResponse),
    EventData(EventData),
    InternalOperationRequest(OperationRequest),
    InternalOperationResponse(OperationResponse),
    RawPing {
        server_time: i32,
        client_time: i32,
    },
}
