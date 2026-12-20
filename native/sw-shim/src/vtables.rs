//! Clean-room MSVC x64 interface version registry, `abi_aliases` resolution,
//! and minimal virtual table stubs for Steamworks-compatible interoperability.

use std::collections::HashMap;

pub fn parse_abi_aliases(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in raw.split([',', ';']) {
        if let Some((from, to)) = pair.split_once('=') {
            let f = from.trim();
            let t = to.trim();
            if !f.is_empty() && !t.is_empty() {
                map.insert(f.to_string(), t.to_string());
            }
        }
    }
    map
}

pub fn resolve_interface_alias(requested: &str, aliases: &HashMap<String, String>) -> String {
    if let Some(mapped) = aliases.get(requested) {
        return mapped.clone();
    }
    requested.to_string()
}

/// Canonical family names supported by `lm_sw_shim64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterfaceKind {
    SteamClient,
    SteamUser,
    SteamFriends,
    SteamMatchmaking,
    SteamNetworking,
    SteamNetworkingSockets,
    SteamNetworkingUtils,
    SteamRemoteStorage,
    SteamUserStats,
    SteamApps,
    SteamUtils,
    SteamUgc,
    SteamInput,
}

pub fn classify_interface(ver: &str) -> Option<InterfaceKind> {
    if ver.starts_with("SteamClient") {
        Some(InterfaceKind::SteamClient)
    } else if ver.starts_with("SteamUser") && !ver.starts_with("SteamUserStats") {
        Some(InterfaceKind::SteamUser)
    } else if ver.starts_with("SteamFriends") {
        Some(InterfaceKind::SteamFriends)
    } else if ver.starts_with("SteamMatchMaking") || ver.starts_with("SteamMatchmaking") {
        Some(InterfaceKind::SteamMatchmaking)
    } else if ver.starts_with("SteamNetworkingSockets") {
        Some(InterfaceKind::SteamNetworkingSockets)
    } else if ver.starts_with("SteamNetworkingUtils") {
        Some(InterfaceKind::SteamNetworkingUtils)
    } else if ver.starts_with("SteamNetworking") {
        Some(InterfaceKind::SteamNetworking)
    } else if ver.starts_with("STEAMREMOTESTORAGE_INTERFACE_VERSION") {
        Some(InterfaceKind::SteamRemoteStorage)
    } else if ver.starts_with("STEAMUSERSTATS_INTERFACE_VERSION") {
        Some(InterfaceKind::SteamUserStats)
    } else if ver.starts_with("STEAMAPPS_INTERFACE_VERSION") {
        Some(InterfaceKind::SteamApps)
    } else if ver.starts_with("SteamUtils") {
        Some(InterfaceKind::SteamUtils)
    } else if ver.starts_with("STEAMUGC_INTERFACE_VERSION") {
        Some(InterfaceKind::SteamUgc)
    } else if ver.starts_with("SteamInput") {
        Some(InterfaceKind::SteamInput)
    } else {
        None
    }
}

#[repr(C)]
pub struct SteamInterfaceObj {
    pub vtable: *const usize,
    pub kind: u32,
}

unsafe impl Sync for SteamInterfaceObj {}

static DUMMY_VTABLE: [usize; 16] = [0usize; 16];

macro_rules! iface_obj {
    ($name:ident, $tag:expr) => {
        pub static $name: SteamInterfaceObj = SteamInterfaceObj {
            vtable: DUMMY_VTABLE.as_ptr(),
            kind: $tag,
        };
    };
}

iface_obj!(OBJ_CLIENT, 1);
iface_obj!(OBJ_USER, 2);
iface_obj!(OBJ_FRIENDS, 3);
iface_obj!(OBJ_MATCHMAKING, 4);
iface_obj!(OBJ_NETWORKING, 5);
iface_obj!(OBJ_SOCKETS, 6);
iface_obj!(OBJ_NET_UTILS, 7);
iface_obj!(OBJ_REMOTE_STORAGE, 8);
iface_obj!(OBJ_USER_STATS, 9);
iface_obj!(OBJ_APPS, 10);
iface_obj!(OBJ_UTILS, 11);
iface_obj!(OBJ_UGC, 12);
iface_obj!(OBJ_INPUT, 13);

pub fn get_interface_object(kind: InterfaceKind) -> *const SteamInterfaceObj {
    match kind {
        InterfaceKind::SteamClient => &OBJ_CLIENT,
        InterfaceKind::SteamUser => &OBJ_USER,
        InterfaceKind::SteamFriends => &OBJ_FRIENDS,
        InterfaceKind::SteamMatchmaking => &OBJ_MATCHMAKING,
        InterfaceKind::SteamNetworking => &OBJ_NETWORKING,
        InterfaceKind::SteamNetworkingSockets => &OBJ_SOCKETS,
        InterfaceKind::SteamNetworkingUtils => &OBJ_NET_UTILS,
        InterfaceKind::SteamRemoteStorage => &OBJ_REMOTE_STORAGE,
        InterfaceKind::SteamUserStats => &OBJ_USER_STATS,
        InterfaceKind::SteamApps => &OBJ_APPS,
        InterfaceKind::SteamUtils => &OBJ_UTILS,
        InterfaceKind::SteamUgc => &OBJ_UGC,
        InterfaceKind::SteamInput => &OBJ_INPUT,
    }
}
