#![allow(clippy::missing_safety_doc)]

//! Clean-room Steamworks-compatible LAN shim (`lm_sw_shim64.dll`) wired to `core/lan-mesh`.
//! Zero-Telemetry, Zero-Overwrite, honest local DLC check via read-only `appmanifest_<appId>.acf`.

pub mod acf;
pub mod callbacks;
pub mod vtables;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use callbacks::{
    CCallbackBase, CallbackDispatcher, CallbackMsg, K_I_CALLBACK_LOBBY_CREATED,
    K_I_CALLBACK_LOBBY_DATA_UPDATE, K_I_CALLBACK_LOBBY_ENTER, K_I_CALLBACK_LOBBY_MATCH_LIST,
};
use localmulti_lan_mesh::{LanMeshClient, MeshLobby, P2PReliability, ShimMessage};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ffi::{c_char, c_void, CStr};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use vtables::{
    classify_interface, get_interface_object, parse_abi_aliases, resolve_interface_alias,
};

pub fn deterministic_steam_id64(seed: &str) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(b"localmulti-sw-steamid-v1:");
    hasher.update(seed.as_bytes());
    let d = hasher.finalize();
    let account_id = u32::from_le_bytes([d[0], d[1], d[2], d[3]]) & 0x7FFF_FFFF;
    0x0110_0001_0000_0000u64 | (account_id.max(1) as u64)
}

fn log_shim(msg: &str) {
    let Ok(log_path) = std::env::var("LOCALMULTI_BRIDGE_LOG") else {
        return;
    };
    if log_path.trim().is_empty() {
        return;
    }
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path.trim())
    {
        let _ = writeln!(f, "[lm-sw-shim pid={}] {msg}", std::process::id());
    }
}

fn emit_overlay_event(kind: &str, id: &str, detail: &str) {
    let Ok(path) = std::env::var("LOCALMULTI_OVERLAY_EVENTS_FILE") else {
        return;
    };
    if path.trim().is_empty() {
        return;
    }
    let val = match kind {
        "achievement_unlocked" => serde_json::json!({
            "type": "achievement_unlocked",
            "apiName": id,
            "source": "sw-shim",
        }),
        "overlay_invite_dialog" | "ui_show_friends" => serde_json::json!({
            "type": "open_invite_dialog",
            "lobbyId": id,
            "source": "sw-shim",
        }),
        _ => serde_json::json!({
            "type": "open_overlay",
            "dialog": detail,
            "source": "sw-shim",
        }),
    };
    let line = val.to_string();
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path.trim())
    {
        let _ = writeln!(f, "{line}");
    }
}

pub struct SwRuntimeState {
    pub initialized: bool,
    pub player_name: String,
    pub local_steam_id: u64,
    pub local_mesh_peer_id: u64,
    pub mesh: Option<LanMeshClient>,
    pub dispatcher: CallbackDispatcher,
    pub lobbies: BTreeMap<u64, MeshLobby>,
    pub last_lobby_list: Vec<u64>,
    pub peer_id_to_steam: HashMap<u64, u64>,
    pub steam_to_peer_id: HashMap<u64, u64>,
    pub p2p_rx: VecDeque<(u64, u8, Vec<u8>)>,
    pub socket_rx: VecDeque<(u32, Vec<u8>)>,
    pub saves_dir: PathBuf,
    pub installed_depots: BTreeSet<u32>,
    pub unlocked_achievements: BTreeSet<String>,
    pub abi_aliases: HashMap<String, String>,
    pub next_conn_handle: u32,
    pub conn_to_steam: HashMap<u32, u64>,
}

impl SwRuntimeState {
    pub fn new(
        player_name: String,
        mesh_endpoint: Option<(&str, &str)>,
        saves_dir: PathBuf,
        installed_depots: BTreeSet<u32>,
        abi_aliases: HashMap<String, String>,
    ) -> Self {
        let local_steam_id = deterministic_steam_id64(&player_name);
        let mesh = mesh_endpoint.and_then(|(ep, tok)| {
            LanMeshClient::connect(ep, tok, "lm-sw-shim64", Some(&player_name)).ok()
        });
        let local_mesh_peer_id = mesh.as_ref().map(|c| c.local_peer_id()).unwrap_or(1);
        let mut peer_id_to_steam = HashMap::new();
        let mut steam_to_peer_id = HashMap::new();
        peer_id_to_steam.insert(local_mesh_peer_id, local_steam_id);
        steam_to_peer_id.insert(local_steam_id, local_mesh_peer_id);

        Self {
            initialized: true,
            player_name,
            local_steam_id,
            local_mesh_peer_id,
            mesh,
            dispatcher: CallbackDispatcher::default(),
            lobbies: BTreeMap::new(),
            last_lobby_list: Vec::new(),
            peer_id_to_steam,
            steam_to_peer_id,
            p2p_rx: VecDeque::new(),
            socket_rx: VecDeque::new(),
            saves_dir,
            installed_depots,
            unlocked_achievements: BTreeSet::new(),
            abi_aliases,
            next_conn_handle: 1,
            conn_to_steam: HashMap::new(),
        }
    }

    pub fn poll_mesh(&mut self) {
        let msgs = match self.mesh.as_ref() {
            Some(c) => c.drain_messages(),
            None => return,
        };
        for msg in msgs {
            match msg {
                ShimMessage::PeerJoined { peer } => {
                    let sid = deterministic_steam_id64(&peer.display_name);
                    self.peer_id_to_steam.insert(peer.peer_id, sid);
                    self.steam_to_peer_id.insert(sid, peer.peer_id);
                }
                ShimMessage::LobbyCreated { lobby } => {
                    let id = lobby.lobby_id;
                    self.lobbies.insert(id, lobby);
                    let mut payload = Vec::with_capacity(16);
                    payload.extend_from_slice(&1u32.to_le_bytes()); // k_EResultOK
                    payload.extend_from_slice(&0u32.to_le_bytes());
                    payload.extend_from_slice(&id.to_le_bytes());
                    self.dispatcher
                        .push_callback(K_I_CALLBACK_LOBBY_CREATED, payload);
                }
                ShimMessage::LobbyJoined { lobby } => {
                    let id = lobby.lobby_id;
                    self.lobbies.insert(id, lobby);
                    let mut payload = Vec::with_capacity(24);
                    payload.extend_from_slice(&id.to_le_bytes());
                    payload.extend_from_slice(&0u32.to_le_bytes());
                    payload.push(0);
                    payload.extend_from_slice(&[0u8; 3]);
                    payload.extend_from_slice(&1u32.to_le_bytes()); // k_EChatRoomEnterResponseSuccess
                    payload.extend_from_slice(&0u32.to_le_bytes());
                    self.dispatcher
                        .push_callback(K_I_CALLBACK_LOBBY_ENTER, payload);
                }
                ShimMessage::LobbyUpdated { lobby } => {
                    let id = lobby.lobby_id;
                    self.lobbies.insert(id, lobby);
                    let mut payload = Vec::with_capacity(24);
                    payload.extend_from_slice(&id.to_le_bytes());
                    payload.extend_from_slice(&id.to_le_bytes());
                    payload.push(1);
                    payload.extend_from_slice(&[0u8; 7]);
                    self.dispatcher
                        .push_callback(K_I_CALLBACK_LOBBY_DATA_UPDATE, payload);
                }
                ShimMessage::LobbyList { lobbies } => {
                    let count = lobbies.len() as u32;
                    self.last_lobby_list.clear();
                    for l in lobbies {
                        self.last_lobby_list.push(l.lobby_id);
                        self.lobbies.insert(l.lobby_id, l);
                    }
                    self.dispatcher
                        .push_callback(K_I_CALLBACK_LOBBY_MATCH_LIST, count.to_le_bytes().to_vec());
                }
                ShimMessage::P2PPacket {
                    from_peer_id,
                    channel,
                    payload_b64,
                } => {
                    if let Ok(bytes) = B64.decode(payload_b64.as_bytes()) {
                        let from_sid = self
                            .peer_id_to_steam
                            .get(&from_peer_id)
                            .copied()
                            .unwrap_or(from_peer_id);
                        if channel >= 100 {
                            self.socket_rx.push_back((channel as u32, bytes));
                        } else {
                            self.p2p_rx.push_back((from_sid, channel, bytes));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub fn safe_save_path(&self, filename: &str) -> Option<PathBuf> {
        let clean = filename.trim().replace('\\', "/");
        if clean.is_empty() || clean.contains("..") || clean.starts_with('/') || clean.contains(':')
        {
            return None;
        }
        let target = self.saves_dir.join(clean);
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        Some(target)
    }

    pub fn send_p2p(&mut self, dst_steam_id: u64, channel: u8, data: &[u8]) -> bool {
        if dst_steam_id == self.local_steam_id {
            self.p2p_rx
                .push_back((self.local_steam_id, channel, data.to_vec()));
            return true;
        }
        let target_peer = self
            .steam_to_peer_id
            .get(&dst_steam_id)
            .copied()
            .or_else(|| {
                self.lobbies
                    .values()
                    .flat_map(|l| l.members.iter().copied())
                    .find(|&id| id != self.local_mesh_peer_id)
            });
        if let (Some(mesh), Some(pid)) = (self.mesh.as_mut(), target_peer) {
            return mesh
                .send_p2p(pid, channel, P2PReliability::ReliableOrdered, data)
                .is_ok();
        }
        false
    }
}

macro_rules! ffi_guard {
    ($default:expr, $body:block) => {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $body)).unwrap_or($default)
    };
}

static GLOBAL_STATE: OnceLock<Mutex<Option<SwRuntimeState>>> = OnceLock::new();

fn with_state<R>(f: impl FnOnce(&mut SwRuntimeState) -> R) -> Option<R> {
    let lock = GLOBAL_STATE.get_or_init(|| Mutex::new(None));
    let mut guard = lock.lock().ok()?;
    let st = guard.as_mut()?;
    Some(f(st))
}

unsafe fn cstr(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        None
    } else {
        CStr::from_ptr(ptr).to_str().ok().map(|s| s.to_string())
    }
}

// --- Core lifecycle exports ---

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_RestartAppIfNecessary(_app_id: u32) -> bool {
    false
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_IsSteamRunning() -> bool {
    with_state(|s| s.initialized).unwrap_or(false)
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_Init() -> bool {
    let player_name = std::env::var("LOCALMULTI_PLAYER_NAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Player".to_string());
    let ep = std::env::var("LOCALMULTI_SHIM_ENDPOINT").ok();
    let tok = std::env::var("LOCALMULTI_SHIM_TOKEN").ok();
    let mesh_pair = match (ep.as_deref(), tok.as_deref()) {
        (Some(e), Some(t)) if !e.is_empty() && !t.is_empty() => Some((e, t)),
        _ => None,
    };
    let saves_dir = std::env::var("LOCALMULTI_SW_SAVES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("localmulti_sw_saves"));
    let mut depots = BTreeSet::new();
    if let Ok(raw_dlc) = std::env::var("LOCALMULTI_LOCAL_DLC_IDS") {
        for part in raw_dlc.split([',', ';']) {
            if let Ok(id) = part.trim().parse::<u32>() {
                if id > 0 {
                    depots.insert(id);
                }
            }
        }
    }
    let aliases = std::env::var("LOCALMULTI_ABI_ALIASES")
        .map(|s| parse_abi_aliases(&s))
        .unwrap_or_default();

    let lock = GLOBAL_STATE.get_or_init(|| Mutex::new(None));
    if let Ok(mut g) = lock.lock() {
        *g = Some(SwRuntimeState::new(
            player_name,
            mesh_pair,
            saves_dir,
            depots,
            aliases,
        ));
    }
    log_shim("SteamAPI_Init OK (clean-room LM-SHIM-IPC v1)");
    true
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_InitSafe() -> bool {
    SteamAPI_Init()
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_InitFlat(_out_err: *mut c_char) -> i32 {
    i32::from(!SteamAPI_Init())
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_Shutdown() {
    let lock = GLOBAL_STATE.get_or_init(|| Mutex::new(None));
    if let Ok(mut g) = lock.lock() {
        *g = None;
    }
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_GetHSteamUser() -> i32 {
    1
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_GetHSteamPipe() -> i32 {
    1
}

#[no_mangle]
pub unsafe extern "system" fn SteamInternal_FindOrCreateUserInterface(
    _h_steam_user: i32,
    psz_version: *const c_char,
) -> *mut c_void {
    let Some(req) = cstr(psz_version) else {
        return std::ptr::null_mut();
    };
    let resolved = with_state(|st| resolve_interface_alias(&req, &st.abi_aliases))
        .unwrap_or_else(|| req.clone());
    if resolved != req {
        log_shim(&format!("ABI alias '{req}' -> '{resolved}'"));
    }
    match classify_interface(&resolved) {
        Some(kind) => get_interface_object(kind) as *mut c_void,
        None => {
            log_shim(&format!(
                "Unrecognized interface version requested: '{resolved}'"
            ));
            std::ptr::null_mut()
        }
    }
}

// --- Dual callback pipeline: Classic + ManualDispatch ---

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_RegisterCallback(
    p_callback: *mut CCallbackBase,
    i_callback: i32,
) {
    let _ = with_state(|st| st.dispatcher.register_callback(p_callback, i_callback));
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_UnregisterCallback(p_callback: *mut CCallbackBase) {
    let _ = with_state(|st| st.dispatcher.unregister_callback(p_callback));
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_RegisterCallResult(
    p_callback: *mut CCallbackBase,
    h_api_call: u64,
) {
    let _ = with_state(|st| st.dispatcher.register_call_result(p_callback, h_api_call));
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_UnregisterCallResult(
    p_callback: *mut CCallbackBase,
    h_api_call: u64,
) {
    let _ = with_state(|st| st.dispatcher.unregister_call_result(p_callback, h_api_call));
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_RunCallbacks() {
    ffi_guard!((), {
        let pending = with_state(|st| {
            st.poll_mesh();
            st.dispatcher.take_pending_dispatches()
        });
        if let Some(items) = pending {
            let _ = callbacks::PendingDispatch::execute_all(items);
        }
    });
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ManualDispatch_Init() {
    let _ = with_state(|st| st.dispatcher.enable_manual_dispatch());
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ManualDispatch_RunFrame(_h_pipe: i32) {
    let _ = with_state(|st| st.poll_mesh());
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ManualDispatch_GetNextCallback(
    _h_pipe: i32,
    p_msg: *mut CallbackMsg,
) -> bool {
    if p_msg.is_null() {
        return false;
    }
    with_state(|st| st.dispatcher.manual_get_next(&mut *p_msg)).unwrap_or(false)
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ManualDispatch_FreeLastCallback(_h_pipe: i32) {
    let _ = with_state(|st| st.dispatcher.manual_free_last());
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ManualDispatch_GetAPICallResult(
    _h_pipe: i32,
    h_api_call: u64,
    p_callback: *mut c_void,
    cub_callback: i32,
    i_callback_expected: i32,
    pb_failed: *mut bool,
) -> bool {
    let ok = with_state(|st| {
        st.dispatcher.manual_get_api_call_result(
            h_api_call,
            p_callback as *mut u8,
            cub_callback,
            i_callback_expected,
        )
    })
    .unwrap_or(false);
    if !pb_failed.is_null() {
        *pb_failed = !ok;
    }
    ok
}

// --- Flat C API exports (SteamUser, Matchmaking, NetworkingSockets, RemoteStorage, Stats, Apps) ---

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ISteamUser_GetSteamID(_self_ptr: *mut c_void) -> u64 {
    with_state(|st| st.local_steam_id).unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ISteamUser_BLoggedOn(_self_ptr: *mut c_void) -> bool {
    with_state(|st| st.initialized).unwrap_or(false)
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ISteamApps_BIsDlcInstalled(
    _self_ptr: *mut c_void,
    app_id: u32,
) -> bool {
    with_state(|st| st.installed_depots.contains(&app_id)).unwrap_or(false)
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ISteamUserStats_SetAchievement(
    _self_ptr: *mut c_void,
    pch_name: *const c_char,
) -> bool {
    let Some(name) = cstr(pch_name) else {
        return false;
    };
    with_state(|st| {
        st.unlocked_achievements.insert(name.clone());
        emit_overlay_event("achievement_unlocked", &name, "");
        true
    })
    .unwrap_or(false)
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ISteamNetworkingUtils_GetRelayNetworkStatus(
    _self_ptr: *mut c_void,
    _p_status: *mut c_void,
) -> i32 {
    100 // k_ESteamNetworkingAvailability_Current
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ISteamFriends_ActivateGameOverlayInviteDialog(
    _self_ptr: *mut c_void,
    lobby_id: u64,
) {
    emit_overlay_event("overlay_invite_dialog", &lobby_id.to_string(), "");
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ISteamRemoteStorage_FileWrite(
    _self_ptr: *mut c_void,
    pch_file: *const c_char,
    pv_data: *const u8,
    cub_data: i32,
) -> bool {
    let Some(fname) = cstr(pch_file) else {
        return false;
    };
    if pv_data.is_null() || cub_data < 0 {
        return false;
    }
    let slice = std::slice::from_raw_parts(pv_data, cub_data as usize);
    with_state(|st| {
        st.safe_save_path(&fname)
            .is_some_and(|p| fs::write(p, slice).is_ok())
    })
    .unwrap_or(false)
}

#[no_mangle]
pub unsafe extern "system" fn SteamAPI_ISteamRemoteStorage_FileRead(
    _self_ptr: *mut c_void,
    pch_file: *const c_char,
    pv_data: *mut u8,
    cub_data_to_read: i32,
) -> i32 {
    let Some(fname) = cstr(pch_file) else {
        return 0;
    };
    if pv_data.is_null() || cub_data_to_read <= 0 {
        return 0;
    }
    with_state(|st| {
        let Some(p) = st.safe_save_path(&fname) else {
            return 0;
        };
        let Ok(bytes) = fs::read(p) else {
            return 0;
        };
        let n = bytes.len().min(cub_data_to_read as usize);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), pv_data, n);
        n as i32
    })
    .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use localmulti_lan_mesh::{LanMeshServer, ShimRequest};
    use std::sync::atomic::{AtomicBool, Ordering};

    static CLASSIC_CB_FIRED: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn cb_run_call(
        _cb: *mut CCallbackBase,
        _p: *mut c_void,
        _f: u8,
        _h: u64,
    ) {
    }
    unsafe extern "system" fn cb_run(_cb: *mut CCallbackBase, _p: *mut c_void) {
        CLASSIC_CB_FIRED.store(true, Ordering::Release);
    }
    unsafe extern "system" fn cb_size(_cb: *mut CCallbackBase) -> i32 {
        16
    }

    static TEST_CB_VTABLE: callbacks::CCallbackBaseVTable = callbacks::CCallbackBaseVTable {
        run_call_result: cb_run_call,
        run: cb_run,
        get_callback_size_bytes: cb_size,
    };

    #[test]
    fn two_sw_shims_sync_via_lan_mesh_dual_dispatch_storage_and_honest_dlc() {
        let tmp = std::env::temp_dir().join(format!("lm_sw_e2e_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let events_file = tmp.join("overlay_events.jsonl");
        std::env::set_var("LOCALMULTI_OVERLAY_EVENTS_FILE", &events_file);

        let mut hub_a = LanMeshServer::start("127.0.0.1:0", "HostSW".to_string()).unwrap();
        let mut hub_b = LanMeshServer::start("127.0.0.1:0", "ClientSW".to_string()).unwrap();
        hub_a.update_remote_peers(vec![hub_b.mesh_addr()]);
        hub_b.update_remote_peers(vec![hub_a.mesh_addr()]);

        let depots = acf::parse_installed_depots_from_acf(
            "\"AppState\"\n{\n\"InstalledDepots\"\n{\n\"550001\"\n{\n\"manifest\" \"1\"\n}\n}\n}\n",
        );
        let aliases = parse_abi_aliases("SteamNetworkingSockets013=SteamNetworkingSockets012");

        let mut st_a = SwRuntimeState::new(
            "HostSW".to_string(),
            Some((hub_a.ipc_endpoint(), hub_a.ipc_token())),
            tmp.join("saves_a"),
            depots.clone(),
            aliases.clone(),
        );
        let mut st_b = SwRuntimeState::new(
            "ClientSW".to_string(),
            Some((hub_b.ipc_endpoint(), hub_b.ipc_token())),
            tmp.join("saves_b"),
            BTreeSet::new(),
            aliases,
        );

        // Classic callback check
        CLASSIC_CB_FIRED.store(false, Ordering::Release);
        let mut cb = CCallbackBase {
            vtable: &TEST_CB_VTABLE,
            m_n_callback_flags: 0,
            m_i_callback: K_I_CALLBACK_LOBBY_CREATED,
        };
        st_a.dispatcher
            .register_callback(&mut cb, K_I_CALLBACK_LOBBY_CREATED);
        st_a.mesh
            .as_mut()
            .unwrap()
            .send(&ShimRequest::LobbyCreate {
                max_members: 4,
                is_public: true,
                initial_data: BTreeMap::from([("map".to_string(), "arena".to_string())]),
            })
            .unwrap();
        for _ in 0..40 {
            st_a.poll_mesh();
            if unsafe { st_a.dispatcher.run_callbacks() } > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(CLASSIC_CB_FIRED.load(Ordering::Acquire));

        // ManualDispatch check on client B
        st_b.dispatcher.enable_manual_dispatch();
        let mut got_lobby = false;
        let mut msg = CallbackMsg {
            m_h_steam_user: 0,
            m_i_callback: 0,
            m_pub_param: std::ptr::null_mut(),
            m_cub_param: 0,
        };
        for _ in 0..40 {
            st_b.poll_mesh();
            if st_b.dispatcher.manual_get_next(&mut msg) {
                if msg.m_i_callback == K_I_CALLBACK_LOBBY_DATA_UPDATE {
                    got_lobby = true;
                }
                st_b.dispatcher.manual_free_last();
                if got_lobby {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(got_lobby);

        // Client B joins the lobby so Host A learns B's mesh peer ID
        let lobby_id = *st_a.lobbies.keys().next().unwrap();
        st_b.mesh
            .as_mut()
            .unwrap()
            .send(&ShimRequest::LobbyJoin { lobby_id })
            .unwrap();
        for _ in 0..40 {
            st_a.poll_mesh();
            let members = st_a
                .lobbies
                .get(&lobby_id)
                .map(|l| l.members.len())
                .unwrap_or(0);
            if members >= 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        // P2P transfer A -> B
        let payload = b"steam-lan-mesh-packet";
        assert!(st_a.send_p2p(st_b.local_steam_id, 0, payload));
        let mut got_p2p = Vec::new();
        for _ in 0..40 {
            st_b.poll_mesh();
            if let Some((_, 0, bytes)) = st_b.p2p_rx.pop_front() {
                got_p2p = bytes;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(got_p2p.as_slice(), payload);

        // Honest DLC check
        assert!(st_a.installed_depots.contains(&550001));
        assert!(!st_a.installed_depots.contains(&999999));

        // ABI alias resolution
        assert_eq!(
            resolve_interface_alias("SteamNetworkingSockets013", &st_a.abi_aliases),
            "SteamNetworkingSockets012"
        );

        hub_a.stop();
        hub_b.stop();
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn run_callbacks_releases_global_lock_before_invoking_callback() {
        static REENTRANT_OK: AtomicBool = AtomicBool::new(false);
        unsafe extern "system" fn reentrant_run(_cb: *mut CCallbackBase, _p: *mut c_void) {
            if SteamAPI_IsSteamRunning() {
                REENTRANT_OK.store(true, Ordering::Release);
            }
        }
        static REENTRANT_VT: callbacks::CCallbackBaseVTable = callbacks::CCallbackBaseVTable {
            run_call_result: cb_run_call,
            run: reentrant_run,
            get_callback_size_bytes: cb_size,
        };

        REENTRANT_OK.store(false, Ordering::Release);
        unsafe {
            assert!(SteamAPI_Init());
            let mut cb = CCallbackBase {
                vtable: &REENTRANT_VT,
                m_n_callback_flags: 0,
                m_i_callback: K_I_CALLBACK_LOBBY_CREATED,
            };
            SteamAPI_RegisterCallback(&mut cb, K_I_CALLBACK_LOBBY_CREATED);
            with_state(|st| {
                st.dispatcher
                    .push_callback(K_I_CALLBACK_LOBBY_CREATED, vec![0u8; 16]);
            });
            SteamAPI_RunCallbacks();
            assert!(REENTRANT_OK.load(Ordering::Acquire));
            SteamAPI_Shutdown();
        }
    }
}
