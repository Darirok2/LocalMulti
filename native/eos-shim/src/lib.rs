#![allow(clippy::missing_safety_doc)]

//! Clean-room EOS-compatible LAN shim (`lm_eos_shim64.dll`) wired to `core/lan-mesh`.
//! Zero-Telemetry & Zero-Overwrite: never touches game folders or sends external traffic.

#[macro_use]
pub mod abi;
pub mod state;

use abi::*;
use localmulti_lan_mesh::P2PReliability;
use state::{emit_overlay_event, is_initialized, log_shim, set_initialized, EosPlatformState};
use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::sync::Mutex;

macro_rules! ffi_guard {
    ($default:expr, $body:block) => {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $body)).unwrap_or($default)
    };
}

pub struct PlatformBox {
    inner: Mutex<EosPlatformState>,
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Initialize(options: *const EosInitializeOptions) -> EosResult {
    let _ = read_api_version!(options, "EOS_Initialize", 4);
    set_initialized(true);
    log_shim("EOS_Initialize OK (clean-room LM-SHIM-IPC v1)");
    EOS_SUCCESS
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Shutdown() -> EosResult {
    set_initialized(false);
    EOS_SUCCESS
}

#[no_mangle]
pub unsafe extern "system" fn EOS_EResult_ToString(code: EosResult) -> *const c_char {
    result_to_cstr(code)
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Logging_SetCallback(_callback: *const c_void) -> EosResult {
    EOS_SUCCESS
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Platform_Create(options: *const EosPlatformOptions) -> EosHandle {
    if !is_initialized() {
        return std::ptr::null_mut();
    }
    let _ = read_api_version!(options, "EOS_Platform_Create", 14);
    let display_name = std::env::var("LOCALMULTI_PLAYER_NAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Player".to_string());
    let ep = std::env::var("LOCALMULTI_SHIM_ENDPOINT").ok();
    let tok = std::env::var("LOCALMULTI_SHIM_TOKEN").ok();
    let mesh_pair = match (ep.as_deref(), tok.as_deref()) {
        (Some(e), Some(t)) if !e.is_empty() && !t.is_empty() => Some((e, t)),
        _ => None,
    };
    let saves_dir = std::env::var("LOCALMULTI_EOS_SAVES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("localmulti_eos_saves"));
    let boxed = Box::new(PlatformBox {
        inner: Mutex::new(EosPlatformState::new(display_name, mesh_pair, saves_dir)),
    });
    Box::into_raw(boxed) as EosHandle
}

/// Rust helper for integration tests to construct a platform bound to a specific mesh hub.
pub fn create_platform_for_test(
    display_name: &str,
    mesh_endpoint: Option<(&str, &str)>,
    saves_dir: PathBuf,
) -> EosHandle {
    let boxed = Box::new(PlatformBox {
        inner: Mutex::new(EosPlatformState::new(
            display_name.to_string(),
            mesh_endpoint,
            saves_dir,
        )),
    });
    Box::into_raw(boxed) as EosHandle
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Platform_Release(handle: EosHandle) {
    if !handle.is_null() {
        drop(Box::from_raw(handle as *mut PlatformBox));
    }
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Platform_Tick(handle: EosHandle) {
    ffi_guard!((), {
        if handle.is_null() {
            return;
        }
        let plat = &*(handle as *const PlatformBox);
        let callbacks: Vec<state::PendingCallback> = {
            let Ok(mut st) = plat.inner.lock() else {
                return;
            };
            st.poll_mesh();
            st.callbacks.drain(..).collect()
        };
        for cb in callbacks {
            cb();
        }
    });
}

// --- Interface Getters (E1) ---

macro_rules! iface_getter {
    ($fn_name:ident) => {
        #[no_mangle]
        pub unsafe extern "system" fn $fn_name(handle: EosHandle) -> EosHandle {
            if handle.is_null() {
                std::ptr::null_mut()
            } else {
                handle
            }
        }
    };
}

iface_getter!(EOS_Platform_GetAuthInterface);
iface_getter!(EOS_Platform_GetConnectInterface);
iface_getter!(EOS_Platform_GetLobbyInterface);
iface_getter!(EOS_Platform_GetSessionsInterface);
iface_getter!(EOS_Platform_GetP2PInterface);
iface_getter!(EOS_Platform_GetFriendsInterface);
iface_getter!(EOS_Platform_GetUserInfoInterface);
iface_getter!(EOS_Platform_GetPresenceInterface);
iface_getter!(EOS_Platform_GetPlayerDataStorageInterface);
iface_getter!(EOS_Platform_GetAchievementsInterface);
iface_getter!(EOS_Platform_GetStatsInterface);
iface_getter!(EOS_Platform_GetUIInterface);
iface_getter!(EOS_Platform_GetMetricsInterface);
iface_getter!(EOS_Platform_GetAntiCheatClientInterface);

// --- ID Helpers (E1) ---

#[no_mangle]
pub unsafe extern "system" fn EOS_EpicAccountId_IsValid(id: EosHandle) -> EosBool {
    if id.is_null() {
        EOS_FALSE
    } else {
        EOS_TRUE
    }
}

#[no_mangle]
pub unsafe extern "system" fn EOS_ProductUserId_IsValid(id: EosHandle) -> EosBool {
    if id.is_null() {
        EOS_FALSE
    } else {
        EOS_TRUE
    }
}

#[no_mangle]
pub unsafe extern "system" fn EOS_ProductUserId_ToString(
    id: EosHandle,
    out_buf: *mut c_char,
    in_out_len: *mut i32,
) -> EosResult {
    if id.is_null() || out_buf.is_null() || in_out_len.is_null() {
        return EOS_INVALID_PARAMETERS;
    }
    let s = cstr_to_string(id as *const c_char).unwrap_or_default();
    let needed = (s.len() + 1) as i32;
    if *in_out_len < needed {
        *in_out_len = needed;
        return EOS_INVALID_PARAMETERS;
    }
    std::ptr::copy_nonoverlapping(s.as_ptr(), out_buf as *mut u8, s.len());
    *out_buf.add(s.len()) = 0;
    *in_out_len = needed;
    EOS_SUCCESS
}

// --- Auth & Connect (E2) ---

#[no_mangle]
pub unsafe extern "system" fn EOS_Auth_Login(
    handle: EosHandle,
    options: *const c_void,
    client_data: *mut c_void,
    cb: Option<EosAuthOnLoginCallback>,
) {
    ffi_guard!((), {
        if handle.is_null() {
            return;
        }
        let _ = read_api_version!(options, "EOS_Auth_Login", 3);
        let plat = &*(handle as *const PlatformBox);
        if let Ok(mut st) = plat.inner.lock() {
            st.auth_logged_in = true;
            let id_ptr = st.local_epic_id_c.as_ptr() as usize;
            let cd = client_data as usize;
            if let Some(callback) = cb {
                st.callbacks.push_back(Box::new(move || {
                    let info = EosAuthLoginCallbackInfo {
                        result_code: EOS_SUCCESS,
                        client_data: cd as *mut c_void,
                        local_user_id: id_ptr as EosHandle,
                    };
                    callback(&info);
                }));
            }
        }
    });
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Auth_GetLoggedInAccountsCount(handle: EosHandle) -> i32 {
    if handle.is_null() {
        return 0;
    }
    let plat = &*(handle as *const PlatformBox);
    plat.inner
        .lock()
        .map(|st| i32::from(st.auth_logged_in))
        .unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Connect_Login(
    handle: EosHandle,
    options: *const c_void,
    client_data: *mut c_void,
    cb: Option<EosConnectOnLoginCallback>,
) {
    ffi_guard!((), {
        if handle.is_null() {
            return;
        }
        let _ = read_api_version!(options, "EOS_Connect_Login", 2);
        let plat = &*(handle as *const PlatformBox);
        if let Ok(mut st) = plat.inner.lock() {
            st.connect_logged_in = true;
            let id_ptr = st.local_puid_c.as_ptr() as usize;
            let cd = client_data as usize;
            if let Some(callback) = cb {
                st.callbacks.push_back(Box::new(move || {
                    let info = EosConnectLoginCallbackInfo {
                        result_code: EOS_SUCCESS,
                        client_data: cd as *mut c_void,
                        local_user_id: id_ptr as EosHandle,
                        continuance_token: std::ptr::null_mut(),
                    };
                    callback(&info);
                }));
            }
        }
    });
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Connect_GetLoggedInUsersCount(handle: EosHandle) -> i32 {
    if handle.is_null() {
        return 0;
    }
    let plat = &*(handle as *const PlatformBox);
    plat.inner
        .lock()
        .map(|st| i32::from(st.connect_logged_in))
        .unwrap_or(0)
}

// --- Lobbies & Sessions (E3) ---

#[no_mangle]
pub unsafe extern "system" fn EOS_Lobby_CreateLobby(
    handle: EosHandle,
    max_members: u32,
    client_data: *mut c_void,
    cb: Option<EosLobbyOnCreateCallback>,
) {
    ffi_guard!((), {
        if handle.is_null() {
            return;
        }
        let plat = &*(handle as *const PlatformBox);
        if let Ok(mut st) = plat.inner.lock() {
            let lobby_id = st.create_lobby(max_members.max(1), true);
            let id_ptr = st.persistent_lobby_id_ptr(lobby_id) as usize;
            let cd = client_data as usize;
            if let Some(callback) = cb {
                st.callbacks.push_back(Box::new(move || {
                    let info = EosLobbyCreateCallbackInfo {
                        result_code: EOS_SUCCESS,
                        client_data: cd as *mut c_void,
                        lobby_id: id_ptr as *const c_char,
                    };
                    callback(&info);
                }));
            }
        }
    });
}

#[no_mangle]
pub unsafe extern "system" fn EOS_LobbySearch_Find(
    handle: EosHandle,
    client_data: *mut c_void,
    cb: Option<EosLobbySearchOnFindCallback>,
) {
    if handle.is_null() {
        return;
    }
    let plat = &*(handle as *const PlatformBox);
    if let Ok(mut st) = plat.inner.lock() {
        let _ = st.search_lobbies();
        let cd = client_data as usize;
        if let Some(callback) = cb {
            st.callbacks.push_back(Box::new(move || {
                let info = EosLobbySearchFindCallbackInfo {
                    result_code: EOS_SUCCESS,
                    client_data: cd as *mut c_void,
                };
                callback(&info);
            }));
        }
    }
}

#[no_mangle]
pub unsafe extern "system" fn EOS_LobbySearch_GetSearchResultCount(handle: EosHandle) -> u32 {
    if handle.is_null() {
        return 0;
    }
    let plat = &*(handle as *const PlatformBox);
    plat.inner
        .lock()
        .map(|st| st.last_search_results.len() as u32)
        .unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Lobby_JoinLobby(
    handle: EosHandle,
    lobby_id_c: *const c_char,
    client_data: *mut c_void,
    cb: Option<EosLobbyOnJoinCallback>,
) {
    ffi_guard!((), {
        if handle.is_null() {
            return;
        }
        let parsed = cstr_to_string(lobby_id_c)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let plat = &*(handle as *const PlatformBox);
        if let Ok(mut st) = plat.inner.lock() {
            let ok = st.join_lobby(parsed);
            let id_ptr = st.persistent_lobby_id_ptr(parsed) as usize;
            let cd = client_data as usize;
            if let Some(callback) = cb {
                st.callbacks.push_back(Box::new(move || {
                    let info = EosLobbyJoinCallbackInfo {
                        result_code: if ok { EOS_SUCCESS } else { EOS_NOT_FOUND },
                        client_data: cd as *mut c_void,
                        lobby_id: id_ptr as *const c_char,
                    };
                    callback(&info);
                }));
            }
        }
    });
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Sessions_CreateSessionModification(
    handle: EosHandle,
    session_name: *const c_char,
) -> EosResult {
    if handle.is_null() {
        return EOS_INVALID_PARAMETERS;
    }
    let Some(name) = cstr_to_string(session_name) else {
        return EOS_INVALID_PARAMETERS;
    };
    let plat = &*(handle as *const PlatformBox);
    if let Ok(mut st) = plat.inner.lock() {
        st.active_sessions.entry(name).or_default();
    }
    EOS_SUCCESS
}

// --- P2P (E4) ---

#[no_mangle]
pub unsafe extern "system" fn EOS_P2P_SendPacket(
    handle: EosHandle,
    remote_puid: *const c_char,
    channel: u8,
    data: *const u8,
    data_len: u32,
    reliability: i32,
) -> EosResult {
    if handle.is_null() || remote_puid.is_null() || (data.is_null() && data_len > 0) {
        return EOS_INVALID_PARAMETERS;
    }
    let Some(target) = cstr_to_string(remote_puid) else {
        return EOS_INVALID_PARAMETERS;
    };
    let slice = if data_len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(data, data_len as usize)
    };
    let rel = match reliability {
        0 => P2PReliability::Unreliable,
        1 => P2PReliability::ReliableUnordered,
        _ => P2PReliability::ReliableOrdered,
    };
    let plat = &*(handle as *const PlatformBox);
    match plat.inner.lock() {
        Ok(mut st) => {
            if st.send_p2p(&target, channel, slice, rel) {
                EOS_SUCCESS
            } else {
                EOS_NOT_FOUND
            }
        }
        Err(_) => EOS_NOT_FOUND,
    }
}

#[no_mangle]
pub unsafe extern "system" fn EOS_P2P_GetNextReceivedPacketSize(
    handle: EosHandle,
    out_size: *mut u32,
) -> EosResult {
    if handle.is_null() || out_size.is_null() {
        return EOS_INVALID_PARAMETERS;
    }
    let plat = &*(handle as *const PlatformBox);
    if let Ok(mut st) = plat.inner.lock() {
        st.poll_mesh();
        if let Some(pkt) = st.p2p_rx.front() {
            *out_size = pkt.data.len() as u32;
            return EOS_SUCCESS;
        }
    }
    EOS_NOT_FOUND
}

#[no_mangle]
pub unsafe extern "system" fn EOS_P2P_ReceivePacket(
    handle: EosHandle,
    out_data: *mut u8,
    max_data_len: u32,
    out_channel: *mut u8,
    out_bytes_written: *mut u32,
) -> EosResult {
    if handle.is_null() || out_data.is_null() || out_bytes_written.is_null() {
        return EOS_INVALID_PARAMETERS;
    }
    let plat = &*(handle as *const PlatformBox);
    if let Ok(mut st) = plat.inner.lock() {
        st.poll_mesh();
        let Some(pkt) = st.p2p_rx.pop_front() else {
            return EOS_NOT_FOUND;
        };
        let copy_len = pkt.data.len().min(max_data_len as usize);
        std::ptr::copy_nonoverlapping(pkt.data.as_ptr(), out_data, copy_len);
        *out_bytes_written = copy_len as u32;
        if !out_channel.is_null() {
            *out_channel = pkt.channel;
        }
        return EOS_SUCCESS;
    }
    EOS_NOT_FOUND
}

#[no_mangle]
pub unsafe extern "system" fn EOS_P2P_AcceptConnection(
    handle: EosHandle,
    remote_puid: *const c_char,
) -> EosResult {
    if handle.is_null() || remote_puid.is_null() {
        return EOS_INVALID_PARAMETERS;
    }
    let plat = &*(handle as *const PlatformBox);
    if let (Ok(mut st), Some(id)) = (plat.inner.lock(), cstr_to_string(remote_puid)) {
        if !st.accepted_peers.contains(&id) {
            st.accepted_peers.push(id);
        }
        return EOS_SUCCESS;
    }
    EOS_INVALID_PARAMETERS
}

#[no_mangle]
pub unsafe extern "system" fn EOS_P2P_QueryNATType(
    handle: EosHandle,
    client_data: *mut c_void,
    cb: Option<EosP2POnQueryNatTypeCallback>,
) {
    if handle.is_null() {
        return;
    }
    let plat = &*(handle as *const PlatformBox);
    if let Ok(mut st) = plat.inner.lock() {
        let cd = client_data as usize;
        if let Some(callback) = cb {
            st.callbacks.push_back(Box::new(move || {
                let info = EosP2PQueryNatTypeCallbackInfo {
                    result_code: EOS_SUCCESS,
                    client_data: cd as *mut c_void,
                    nat_type: 1, // Open
                };
                callback(&info);
            }));
        }
    }
}

#[no_mangle]
pub unsafe extern "system" fn EOS_P2P_GetNATType(
    handle: EosHandle,
    out_nat: *mut i32,
) -> EosResult {
    if handle.is_null() || out_nat.is_null() {
        return EOS_INVALID_PARAMETERS;
    }
    *out_nat = 1; // Open
    EOS_SUCCESS
}

// --- Service APIs (E5) ---

#[no_mangle]
pub unsafe extern "system" fn EOS_PlayerDataStorage_WriteFile(
    handle: EosHandle,
    filename: *const c_char,
    data: *const u8,
    data_len: u32,
) -> EosResult {
    if handle.is_null() || filename.is_null() || (data.is_null() && data_len > 0) {
        return EOS_INVALID_PARAMETERS;
    }
    let Some(name) = cstr_to_string(filename) else {
        return EOS_INVALID_PARAMETERS;
    };
    let slice = if data_len == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(data, data_len as usize)
    };
    let plat = &*(handle as *const PlatformBox);
    match plat.inner.lock() {
        Ok(st) if st.storage_write(&name, slice).is_ok() => EOS_SUCCESS,
        _ => EOS_INVALID_PARAMETERS,
    }
}

#[no_mangle]
pub unsafe extern "system" fn EOS_PlayerDataStorage_ReadFile(
    handle: EosHandle,
    filename: *const c_char,
    out_buf: *mut u8,
    max_len: u32,
    out_written: *mut u32,
) -> EosResult {
    if handle.is_null() || filename.is_null() || out_buf.is_null() || out_written.is_null() {
        return EOS_INVALID_PARAMETERS;
    }
    let Some(name) = cstr_to_string(filename) else {
        return EOS_INVALID_PARAMETERS;
    };
    let plat = &*(handle as *const PlatformBox);
    if let Ok(st) = plat.inner.lock() {
        if let Ok(bytes) = st.storage_read(&name) {
            let n = bytes.len().min(max_len as usize);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, n);
            *out_written = n as u32;
            return EOS_SUCCESS;
        }
    }
    EOS_NOT_FOUND
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Achievements_UnlockAchievements(
    handle: EosHandle,
    achievement_ids: *const *const c_char,
    count: u32,
    client_data: *mut c_void,
    cb: Option<EosAchievementsOnUnlockCallback>,
) {
    if handle.is_null() || (achievement_ids.is_null() && count > 0) {
        return;
    }
    let plat = &*(handle as *const PlatformBox);
    if let Ok(mut st) = plat.inner.lock() {
        for i in 0..count as usize {
            if let Some(id) = cstr_to_string(*achievement_ids.add(i)) {
                if !st.unlocked_achievements.contains(&id) {
                    st.unlocked_achievements.push(id.clone());
                }
                emit_overlay_event("achievement_unlocked", &id, "");
            }
        }
        let cd = client_data as usize;
        if let Some(callback) = cb {
            st.callbacks.push_back(Box::new(move || {
                let info = EosAchievementsUnlockCallbackInfo {
                    result_code: EOS_SUCCESS,
                    client_data: cd as *mut c_void,
                    user_id: std::ptr::null_mut(),
                    achievements_count: count,
                };
                callback(&info);
            }));
        }
    }
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Stats_IngestStat(
    handle: EosHandle,
    stat_name: *const c_char,
    amount: i32,
) -> EosResult {
    if handle.is_null() || stat_name.is_null() {
        return EOS_INVALID_PARAMETERS;
    }
    let Some(name) = cstr_to_string(stat_name) else {
        return EOS_INVALID_PARAMETERS;
    };
    let plat = &*(handle as *const PlatformBox);
    if let Ok(mut st) = plat.inner.lock() {
        *st.stats.entry(name).or_insert(0) += amount;
        return EOS_SUCCESS;
    }
    EOS_INVALID_PARAMETERS
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Presence_SetStatus(
    handle: EosHandle,
    text: *const c_char,
) -> EosResult {
    if handle.is_null() {
        return EOS_INVALID_PARAMETERS;
    }
    let plat = &*(handle as *const PlatformBox);
    if let Ok(mut st) = plat.inner.lock() {
        st.presence_text = cstr_to_string(text).unwrap_or_default();
        return EOS_SUCCESS;
    }
    EOS_INVALID_PARAMETERS
}

#[no_mangle]
pub unsafe extern "system" fn EOS_UI_ShowFriends(handle: EosHandle) -> EosResult {
    if handle.is_null() {
        return EOS_INVALID_PARAMETERS;
    }
    emit_overlay_event("ui_show_friends", "eos", "");
    EOS_SUCCESS
}

/// Zero-Telemetry invariant: Metrics sessions are intentional no-ops.
#[no_mangle]
pub unsafe extern "system" fn EOS_Metrics_BeginPlayerSession(
    handle: EosHandle,
    _options: *const c_void,
) -> EosResult {
    if !handle.is_null() {
        let plat = &*(handle as *const PlatformBox);
        if let Ok(mut st) = plat.inner.lock() {
            st.metrics_calls_ignored += 1;
        }
    }
    EOS_SUCCESS
}

#[no_mangle]
pub unsafe extern "system" fn EOS_Metrics_EndPlayerSession(
    handle: EosHandle,
    _options: *const c_void,
) -> EosResult {
    if !handle.is_null() {
        let plat = &*(handle as *const PlatformBox);
        if let Ok(mut st) = plat.inner.lock() {
            st.metrics_calls_ignored += 1;
        }
    }
    EOS_SUCCESS
}

/// Honest AntiCheat status: unsupported in offline LAN mode (never bypassed).
#[no_mangle]
pub unsafe extern "system" fn EOS_AntiCheatClient_BeginSession(
    _handle: EosHandle,
    _options: *const c_void,
) -> EosResult {
    EOS_NOT_IMPLEMENTED
}

#[cfg(test)]
mod tests {
    use super::*;
    use localmulti_lan_mesh::LanMeshServer;
    use std::ffi::CString;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static AUTH_CB_FIRED: AtomicBool = AtomicBool::new(false);
    static CONNECT_CB_FIRED: AtomicBool = AtomicBool::new(false);
    static ACH_CB_COUNT: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn on_auth(info: *const EosAuthLoginCallbackInfo) {
        if (*info).result_code == EOS_SUCCESS
            && EOS_EpicAccountId_IsValid((*info).local_user_id) == EOS_TRUE
        {
            AUTH_CB_FIRED.store(true, Ordering::Release);
        }
    }

    unsafe extern "system" fn on_connect(info: *const EosConnectLoginCallbackInfo) {
        if (*info).result_code == EOS_SUCCESS
            && EOS_ProductUserId_IsValid((*info).local_user_id) == EOS_TRUE
        {
            CONNECT_CB_FIRED.store(true, Ordering::Release);
        }
    }

    unsafe extern "system" fn on_ach(info: *const EosAchievementsUnlockCallbackInfo) {
        if (*info).result_code == EOS_SUCCESS {
            ACH_CB_COUNT.store((*info).achievements_count as usize, Ordering::Release);
        }
    }

    #[test]
    fn two_eos_platforms_communicate_via_lan_mesh_end_to_end() {
        let tmp = std::env::temp_dir().join(format!("lm_eos_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let events_file = tmp.join("overlay_events.jsonl");
        std::env::set_var("LOCALMULTI_OVERLAY_EVENTS_FILE", &events_file);

        let mut hub_a = LanMeshServer::start("127.0.0.1:0", "HostEOS".to_string()).unwrap();
        let mut hub_b = LanMeshServer::start("127.0.0.1:0", "ClientEOS".to_string()).unwrap();
        hub_a.update_remote_peers(vec![hub_b.mesh_addr()]);
        hub_b.update_remote_peers(vec![hub_a.mesh_addr()]);

        unsafe {
            assert_eq!(EOS_Initialize(std::ptr::null()), EOS_SUCCESS);
            let pa = create_platform_for_test(
                "HostEOS",
                Some((hub_a.ipc_endpoint(), hub_a.ipc_token())),
                tmp.join("saves_a"),
            );
            let pb = create_platform_for_test(
                "ClientEOS",
                Some((hub_b.ipc_endpoint(), hub_b.ipc_token())),
                tmp.join("saves_b"),
            );

            let auth_a = EOS_Platform_GetAuthInterface(pa);
            let connect_a = EOS_Platform_GetConnectInterface(pa);
            let lobby_a = EOS_Platform_GetLobbyInterface(pa);
            let p2p_a = EOS_Platform_GetP2PInterface(pa);
            let storage_a = EOS_Platform_GetPlayerDataStorageInterface(pa);
            let ach_a = EOS_Platform_GetAchievementsInterface(pa);
            let metrics_a = EOS_Platform_GetMetricsInterface(pa);
            let ac_a = EOS_Platform_GetAntiCheatClientInterface(pa);
            let auth_b = EOS_Platform_GetAuthInterface(pb);
            let connect_b = EOS_Platform_GetConnectInterface(pb);
            let lobby_b = EOS_Platform_GetLobbyInterface(pb);
            let p2p_b = EOS_Platform_GetP2PInterface(pb);
            for h in [
                auth_a, connect_a, lobby_a, p2p_a, storage_a, ach_a, metrics_a, ac_a, auth_b,
                connect_b, lobby_b, p2p_b,
            ] {
                assert!(!h.is_null());
            }

            AUTH_CB_FIRED.store(false, Ordering::Release);
            CONNECT_CB_FIRED.store(false, Ordering::Release);
            EOS_Auth_Login(
                auth_a,
                std::ptr::null(),
                std::ptr::null_mut(),
                Some(on_auth),
            );
            EOS_Connect_Login(
                connect_a,
                std::ptr::null(),
                std::ptr::null_mut(),
                Some(on_connect),
            );
            EOS_Auth_Login(auth_b, std::ptr::null(), std::ptr::null_mut(), None);
            EOS_Connect_Login(connect_b, std::ptr::null(), std::ptr::null_mut(), None);
            EOS_Platform_Tick(pa);
            EOS_Platform_Tick(pb);
            assert!(AUTH_CB_FIRED.load(Ordering::Acquire));
            assert!(CONNECT_CB_FIRED.load(Ordering::Acquire));
            assert_eq!(EOS_Auth_GetLoggedInAccountsCount(auth_a), 1);
            assert_eq!(EOS_Connect_GetLoggedInUsersCount(connect_b), 1);

            // Create lobby on A, search & join on B
            EOS_Lobby_CreateLobby(lobby_a, 4, std::ptr::null_mut(), None);
            EOS_Platform_Tick(pa);
            let mut found_count = 0u32;
            for _ in 0..40 {
                EOS_LobbySearch_Find(lobby_b, std::ptr::null_mut(), None);
                EOS_Platform_Tick(pb);
                found_count = EOS_LobbySearch_GetSearchResultCount(lobby_b);
                if found_count > 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            assert!(found_count >= 1);
            let lobby_id = {
                let st = (*(pa as *const PlatformBox)).inner.lock().unwrap();
                *st.lobbies.keys().next().unwrap()
            };
            let lobby_c = CString::new(lobby_id.to_string()).unwrap();
            EOS_Lobby_JoinLobby(lobby_b, lobby_c.as_ptr(), std::ptr::null_mut(), None);
            EOS_Platform_Tick(pb);

            // Wait for host A to see client B join via mesh sync
            for _ in 0..40 {
                EOS_Platform_Tick(pa);
                let members = {
                    let st = (*(pa as *const PlatformBox)).inner.lock().unwrap();
                    st.lobbies
                        .get(&lobby_id)
                        .map(|l| l.members.len())
                        .unwrap_or(0)
                };
                if members >= 2 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }

            // P2P send from A -> B
            let b_puid = {
                let st = (*(pb as *const PlatformBox)).inner.lock().unwrap();
                st.local_puid.clone()
            };
            let b_puid_c = CString::new(b_puid).unwrap();
            let payload = b"hello-eos-lan-mesh";
            assert_eq!(
                EOS_P2P_SendPacket(
                    p2p_a,
                    b_puid_c.as_ptr(),
                    2,
                    payload.as_ptr(),
                    payload.len() as u32,
                    2
                ),
                EOS_SUCCESS
            );
            let mut received = Vec::new();
            for _ in 0..40 {
                let mut sz = 0u32;
                if EOS_P2P_GetNextReceivedPacketSize(p2p_b, &mut sz) == EOS_SUCCESS {
                    let mut buf = vec![0u8; sz as usize];
                    let mut ch = 0u8;
                    let mut written = 0u32;
                    assert_eq!(
                        EOS_P2P_ReceivePacket(p2p_b, buf.as_mut_ptr(), sz, &mut ch, &mut written),
                        EOS_SUCCESS
                    );
                    assert_eq!(ch, 2);
                    received = buf[..written as usize].to_vec();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            assert_eq!(received.as_slice(), payload);

            // Isolated PlayerDataStorage
            let fname = c"slot1.sav";
            let sav = b"world-state-123";
            assert_eq!(
                EOS_PlayerDataStorage_WriteFile(
                    storage_a,
                    fname.as_ptr(),
                    sav.as_ptr(),
                    sav.len() as u32
                ),
                EOS_SUCCESS
            );
            let mut rbuf = [0u8; 64];
            let mut rlen = 0u32;
            assert_eq!(
                EOS_PlayerDataStorage_ReadFile(
                    storage_a,
                    fname.as_ptr(),
                    rbuf.as_mut_ptr(),
                    64,
                    &mut rlen
                ),
                EOS_SUCCESS
            );
            assert_eq!(&rbuf[..rlen as usize], sav);

            // Achievements -> overlay_events.jsonl
            let ach = [c"ACH_FIRST_COOP".as_ptr()];
            EOS_Achievements_UnlockAchievements(
                ach_a,
                ach.as_ptr(),
                1,
                std::ptr::null_mut(),
                Some(on_ach),
            );
            EOS_Platform_Tick(pa);
            assert_eq!(ACH_CB_COUNT.load(Ordering::Acquire), 1);
            let ev_text = std::fs::read_to_string(&events_file).unwrap();
            assert!(ev_text.contains("ACH_FIRST_COOP"));

            // Zero-Telemetry Metrics no-op & honest AntiCheat unsupported
            assert_eq!(
                EOS_Metrics_BeginPlayerSession(metrics_a, std::ptr::null()),
                EOS_SUCCESS
            );
            assert_eq!(
                EOS_Metrics_EndPlayerSession(metrics_a, std::ptr::null()),
                EOS_SUCCESS
            );
            assert_eq!(
                EOS_AntiCheatClient_BeginSession(ac_a, std::ptr::null()),
                EOS_NOT_IMPLEMENTED
            );

            EOS_Platform_Release(pb);
            EOS_Platform_Release(pa);
            assert_eq!(EOS_Shutdown(), EOS_SUCCESS);
        }

        hub_a.stop();
        hub_b.stop();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
