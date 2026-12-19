#![cfg(windows)]

pub mod iat;

use std::collections::HashSet;
use std::ffi::{c_void, CStr};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{
    CloseHandle, FreeLibrary, GetLastError, SetLastError, BOOL, HANDLE, HINSTANCE, HMODULE,
    INVALID_HANDLE_VALUE, TRUE,
};
use windows_sys::Win32::Networking::WinSock::{
    WSAGetLastError, WSASetLastError, AF_INET, SOCKADDR, SOCKADDR_IN,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GetModuleHandleW, GetProcAddress, LoadLibraryA,
    LoadLibraryExA, LoadLibraryExW, LoadLibraryW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_DATAFILE_EXCLUSIVE, LOAD_LIBRARY_AS_IMAGE_RESOURCE,
    LOAD_LIBRARY_FLAGS, LOAD_WITH_ALTERED_SEARCH_PATH,
};
use windows_sys::Win32::System::Memory::{
    VirtualProtect, VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_GUARD, PAGE_NOACCESS,
    PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
};
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId, OpenEventW, QueueUserAPC, SetEvent,
    EVENT_MODIFY_STATE,
};

extern "system" {
    fn GetEnvironmentVariableW(lp_name: *const u16, lp_buffer: *mut u16, n_size: u32) -> u32;
}

static INIT_DONE: AtomicBool = AtomicBool::new(false);
static ORIG_LOAD_LIBRARY_A: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOAD_LIBRARY_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOAD_LIBRARY_EX_A: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOAD_LIBRARY_EX_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_SENDTO: AtomicUsize = AtomicUsize::new(0);
static ORIG_WSASENDTO: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_FILE_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_FILE_A: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_MODULE_FILE_NAME_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_MODULE_FILE_NAME_A: AtomicUsize = AtomicUsize::new(0);
static ORIG_K32_GET_MODULE_FILE_NAME_EX_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_K32_GET_MODULE_FILE_NAME_EX_A: AtomicUsize = AtomicUsize::new(0);
static ORIG_PSAPI_GET_MODULE_FILE_NAME_EX_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_PSAPI_GET_MODULE_FILE_NAME_EX_A: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_PROC_ADDRESS: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_INVITE_DIALOG: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_SET_LOBBY_DATA: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_GET_LOBBY_OWNER: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_SET_LOBBY_JOINABLE: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_SET_LOBBY_TYPE: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_GET_NUM_LOBBY_MEMBERS: AtomicUsize = AtomicUsize::new(0);
static ORIG_MANUAL_DISPATCH_GET_NEXT_CALLBACK: AtomicUsize = AtomicUsize::new(0);
static ORIG_MANUAL_DISPATCH_FREE_LAST_CALLBACK: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_REGISTER_CALLBACK: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_UNREGISTER_CALLBACK: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_RUN_CALLBACKS: AtomicUsize = AtomicUsize::new(0);

static STEAM_BRIDGE_HMODULE: AtomicUsize = AtomicUsize::new(0);
static EOS_BRIDGE_HMODULE: AtomicUsize = AtomicUsize::new(0);
static LOGGED_STEAM_REDIRECT: AtomicBool = AtomicBool::new(false);
static LOGGED_EOS_REDIRECT: AtomicBool = AtomicBool::new(false);
static LAST_CAPTURED_LOBBY_ID: AtomicU64 = AtomicU64::new(0);
static LAST_STEAM_USER_HANDLE: AtomicI32 = AtomicI32::new(1);
static SYNTHETIC_CALLBACK_ACTIVE: AtomicBool = AtomicBool::new(false);
static JOIN_POLL_COUNTER: AtomicU32 = AtomicU32::new(0);

/// ABI-compatible layout of Steamworks `GameLobbyJoinRequested_t` (k_iCallback = 333, 16 bytes).
#[repr(C)]
struct JoinLobbyPayloadBuf {
    steam_id_lobby: AtomicU64,
    steam_id_friend: AtomicU64,
}

static JOIN_PAYLOAD_BUF: JoinLobbyPayloadBuf = JoinLobbyPayloadBuf {
    steam_id_lobby: AtomicU64::new(0),
    steam_id_friend: AtomicU64::new(0),
};

/// ABI-compatible layout of Steamworks `CallbackMsg_t` on Windows x64 (24 bytes).
#[repr(C)]
struct SteamCallbackMsg {
    m_h_steam_user: i32,
    m_i_callback: i32,
    m_pub_param: *mut u8,
    m_cub_param: i32,
}

const K_I_CALLBACK_GAME_LOBBY_JOIN_REQUESTED: i32 = 333;
const BRIDGE_LOG_MAX_BYTES: u64 = 1_500_000;
const BRIDGE_LOG_KEEP_BYTES: usize = 512 * 1024;

/// MSVC x64 vtable layout for Steamworks `CCallbackBase`.
/// Note: MSVC places overloaded virtual methods in reverse declaration order,
/// so `Run(pvParam, bIOFailure, hSteamAPICall)` occupies slot 0 and `Run(pvParam)` slot 1.
#[repr(C)]
struct CCallbackBaseVTable {
    run_call_result: unsafe extern "system" fn(*mut CCallbackBase, *mut c_void, u8, u64),
    run: unsafe extern "system" fn(*mut CCallbackBase, *mut c_void),
    get_callback_size_bytes: unsafe extern "system" fn(*mut CCallbackBase) -> i32,
}

#[repr(C)]
struct CCallbackBase {
    vtable: *const CCallbackBaseVTable,
    m_n_callback_flags: u8,
    m_i_callback: i32,
}

static REGISTERED_LOBBY_JOIN_CALLBACKS: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();

type FileRedirectEntry = (String, Vec<u16>);

static PATCHED_MODULES: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();
static IAT_PROTECT_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static STEAM_BRIDGE_PATH_UTF16: OnceLock<Vec<u16>> = OnceLock::new();
static STEAM_BRIDGE_PATH_NORM: OnceLock<String> = OnceLock::new();
static ORIG_STEAM_DLL_PATH: OnceLock<String> = OnceLock::new();
static ORIG_STEAM_DLL_UTF16: OnceLock<Vec<u16>> = OnceLock::new();
static EOS_BRIDGE_PATH_UTF16: OnceLock<Vec<u16>> = OnceLock::new();
static EOS_BRIDGE_PATH_NORM: OnceLock<String> = OnceLock::new();
static ORIG_EOS_DLL_PATH: OnceLock<String> = OnceLock::new();
static ORIG_EOS_DLL_UTF16: OnceLock<Vec<u16>> = OnceLock::new();
static FILE_REDIRECTS: OnceLock<Vec<FileRedirectEntry>> = OnceLock::new();
static LAN_BROADCAST_TARGETS: OnceLock<Vec<u32>> = OnceLock::new();
static BRIDGE_LOG_PATH: OnceLock<Mutex<String>> = OnceLock::new();
static LOBBY_FILE_PATH: OnceLock<String> = OnceLock::new();
static JOIN_CMD_FILE_PATH: OnceLock<String> = OnceLock::new();
static GAME_DIR_PREFIX_NORM: OnceLock<String> = OnceLock::new();
static ALLOWED_EXTRA_MODULE_NORMS: OnceLock<Vec<String>> = OnceLock::new();

/// Restores the calling thread's Win32 `GetLastError()` code on drop so
/// bridge logging, polling, and IAT inspection cannot clobber game error state.
struct LastErrorGuard(u32);

impl LastErrorGuard {
    #[inline]
    unsafe fn new() -> Self {
        Self(GetLastError())
    }
}

impl Drop for LastErrorGuard {
    #[inline]
    fn drop(&mut self) {
        unsafe {
            SetLastError(self.0);
        }
    }
}

type FnLoadLibraryA = unsafe extern "system" fn(*const u8) -> HMODULE;
type FnLoadLibraryW = unsafe extern "system" fn(*const u16) -> HMODULE;
type FnLoadLibraryExA = unsafe extern "system" fn(*const u8, HANDLE, LOAD_LIBRARY_FLAGS) -> HMODULE;
type FnLoadLibraryExW =
    unsafe extern "system" fn(*const u16, HANDLE, LOAD_LIBRARY_FLAGS) -> HMODULE;
type FnSendTo = unsafe extern "system" fn(usize, *const u8, i32, i32, *const SOCKADDR, i32) -> i32;
type FnWsaSendTo = unsafe extern "system" fn(
    usize,
    *const c_void,
    u32,
    *mut u32,
    u32,
    *const SOCKADDR,
    i32,
    *mut c_void,
    *const c_void,
) -> i32;
type FnCreateFileW =
    unsafe extern "system" fn(*const u16, u32, u32, *const c_void, u32, u32, HANDLE) -> HANDLE;
type FnCreateFileA =
    unsafe extern "system" fn(*const u8, u32, u32, *const c_void, u32, u32, HANDLE) -> HANDLE;
type FnGetModuleFileNameW = unsafe extern "system" fn(HMODULE, *mut u16, u32) -> u32;
type FnGetModuleFileNameA = unsafe extern "system" fn(HMODULE, *mut u8, u32) -> u32;
type FnGetModuleFileNameExW = unsafe extern "system" fn(HANDLE, HMODULE, *mut u16, u32) -> u32;
type FnGetModuleFileNameExA = unsafe extern "system" fn(HANDLE, HMODULE, *mut u8, u32) -> u32;
type FnGetProcAddress = unsafe extern "system" fn(HMODULE, *const u8) -> *const c_void;
type FnSteamInviteDialog = unsafe extern "system" fn(*mut c_void, u64);
type FnSteamSetLobbyData = unsafe extern "system" fn(*mut c_void, u64, *const u8, *const u8) -> u8;
type FnSteamGetLobbyOwner = unsafe extern "system" fn(*mut c_void, u64) -> u64;
type FnSteamSetLobbyJoinable = unsafe extern "system" fn(*mut c_void, u64, u8) -> u8;
type FnSteamSetLobbyType = unsafe extern "system" fn(*mut c_void, u64, i32) -> u8;
type FnSteamGetNumLobbyMembers = unsafe extern "system" fn(*mut c_void, u64) -> i32;
type FnManualDispatchGetNextCallback = unsafe extern "system" fn(i32, *mut SteamCallbackMsg) -> u8;
type FnManualDispatchFreeLastCallback = unsafe extern "system" fn(i32);
type FnSteamRegisterCallback = unsafe extern "system" fn(*mut CCallbackBase, i32);
type FnSteamUnregisterCallback = unsafe extern "system" fn(*mut CCallbackBase);
type FnSteamRunCallbacks = unsafe extern "system" fn();

fn poll_pending_join_cmd() -> Option<(u64, u64)> {
    let cmd_path = JOIN_CMD_FILE_PATH.get()?;
    // Poll every ~16 frames (~0.25s at 60 FPS) to avoid per-frame filesystem overhead.
    if (JOIN_POLL_COUNTER.fetch_add(1, Ordering::Relaxed) & 0x0F) != 0 {
        return None;
    }
    let raw = fs::read_to_string(cmd_path).ok()?;
    let _ = fs::remove_file(cmd_path);
    parse_join_cmd_contents(&raw)
}

unsafe fn dispatch_lobby_join_to_callbacks(
    callbacks: &[usize],
    lobby_id: u64,
    friend_id: u64,
) -> usize {
    JOIN_PAYLOAD_BUF
        .steam_id_lobby
        .store(lobby_id, Ordering::Release);
    JOIN_PAYLOAD_BUF
        .steam_id_friend
        .store(friend_id, Ordering::Release);
    let expected_size = std::mem::size_of::<JoinLobbyPayloadBuf>() as i32;
    let payload_ptr = (&JOIN_PAYLOAD_BUF as *const JoinLobbyPayloadBuf) as *mut c_void;
    let mut dispatched = 0usize;
    for &cb_addr in callbacks {
        if cb_addr == 0 || !is_readable_range(cb_addr, std::mem::size_of::<CCallbackBase>()) {
            continue;
        }
        let cb = cb_addr as *mut CCallbackBase;
        let vtable = (*cb).vtable;
        if vtable.is_null()
            || !is_readable_range(vtable as usize, std::mem::size_of::<CCallbackBaseVTable>())
        {
            continue;
        }
        let reported_size = ((*vtable).get_callback_size_bytes)(cb);
        if reported_size != expected_size {
            continue;
        }
        ((*vtable).run)(cb, payload_ptr);
        dispatched += 1;
    }
    dispatched
}

unsafe extern "system" fn hooked_steam_register_callback(
    p_callback: *mut CCallbackBase,
    i_callback: i32,
) {
    if i_callback == K_I_CALLBACK_GAME_LOBBY_JOIN_REQUESTED && !p_callback.is_null() {
        let _gle = LastErrorGuard::new();
        let lock = REGISTERED_LOBBY_JOIN_CALLBACKS.get_or_init(|| Mutex::new(Vec::new()));
        if let Ok(mut list) = lock.lock() {
            let addr = p_callback as usize;
            if !list.contains(&addr) {
                list.push(addr);
            }
        }
    }
    let orig = ORIG_STEAM_REGISTER_CALLBACK.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamRegisterCallback = std::mem::transmute(orig);
        f(p_callback, i_callback);
    }
}

unsafe extern "system" fn hooked_steam_unregister_callback(p_callback: *mut CCallbackBase) {
    if !p_callback.is_null() {
        let _gle = LastErrorGuard::new();
        if let Some(lock) = REGISTERED_LOBBY_JOIN_CALLBACKS.get() {
            if let Ok(mut list) = lock.lock() {
                let addr = p_callback as usize;
                list.retain(|&x| x != addr);
            }
        }
    }
    let orig = ORIG_STEAM_UNREGISTER_CALLBACK.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamUnregisterCallback = std::mem::transmute(orig);
        f(p_callback);
    }
}

unsafe extern "system" fn hooked_steam_run_callbacks() {
    let orig = ORIG_STEAM_RUN_CALLBACKS.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamRunCallbacks = std::mem::transmute(orig);
        f();
    }
    if JOIN_CMD_FILE_PATH.get().is_none() {
        return;
    }
    let has_callbacks = REGISTERED_LOBBY_JOIN_CALLBACKS
        .get()
        .and_then(|l| l.lock().ok())
        .is_some_and(|v| !v.is_empty());
    if !has_callbacks {
        return;
    }
    let _gle = LastErrorGuard::new();
    let Some((lobby_id, friend_id)) = poll_pending_join_cmd() else {
        return;
    };
    let snapshot = REGISTERED_LOBBY_JOIN_CALLBACKS
        .get()
        .and_then(|l| l.lock().ok())
        .map(|v| v.clone())
        .unwrap_or_default();
    if snapshot.is_empty() {
        return;
    }
    let dispatched = dispatch_lobby_join_to_callbacks(&snapshot, lobby_id, friend_id);
    if dispatched > 0 {
        log_bridge(&format!(
            "Injected GameLobbyJoinRequested_t for lobby {lobby_id} via SteamAPI_RunCallbacks ({dispatched} listener(s))"
        ));
    }
}

/// Parses a join command payload (`<lobby_id>` or `<lobby_id>,<friend_id>`).
pub fn parse_join_cmd_contents(raw: &str) -> Option<(u64, u64)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (lobby_str, friend_str) = match trimmed.split_once(',') {
        Some((l, f)) => (l.trim(), f.trim()),
        None => (trimmed, ""),
    };
    let lobby_id = lobby_str.parse::<u64>().ok()?;
    if !is_valid_steam_lobby_id(lobby_id) {
        return None;
    }
    let friend_id = friend_str.parse::<u64>().unwrap_or(0);
    Some((lobby_id, friend_id))
}

unsafe extern "system" fn hooked_manual_dispatch_get_next_callback(
    h_steam_pipe: i32,
    p_callback_msg: *mut SteamCallbackMsg,
) -> u8 {
    let orig = ORIG_MANUAL_DISPATCH_GET_NEXT_CALLBACK.load(Ordering::Acquire);
    let real_res = if orig != 0 {
        let f: FnManualDispatchGetNextCallback = std::mem::transmute(orig);
        f(h_steam_pipe, p_callback_msg)
    } else {
        0
    };
    if real_res != 0 {
        if !p_callback_msg.is_null() {
            let user = (*p_callback_msg).m_h_steam_user;
            if user != 0 {
                LAST_STEAM_USER_HANDLE.store(user, Ordering::Release);
            }
        }
        return real_res;
    }

    if h_steam_pipe == 0
        || p_callback_msg.is_null()
        || SYNTHETIC_CALLBACK_ACTIVE.load(Ordering::Acquire)
    {
        return 0;
    }

    let _gle = LastErrorGuard::new();
    if !is_readable_range(
        p_callback_msg as usize,
        std::mem::size_of::<SteamCallbackMsg>(),
    ) {
        return 0;
    }

    let Some((lobby_id, friend_id)) = poll_pending_join_cmd() else {
        return 0;
    };

    JOIN_PAYLOAD_BUF
        .steam_id_lobby
        .store(lobby_id, Ordering::Release);
    JOIN_PAYLOAD_BUF
        .steam_id_friend
        .store(friend_id, Ordering::Release);
    SYNTHETIC_CALLBACK_ACTIVE.store(true, Ordering::Release);

    (*p_callback_msg).m_h_steam_user = LAST_STEAM_USER_HANDLE.load(Ordering::Acquire);
    (*p_callback_msg).m_i_callback = K_I_CALLBACK_GAME_LOBBY_JOIN_REQUESTED;
    (*p_callback_msg).m_pub_param =
        (&JOIN_PAYLOAD_BUF as *const JoinLobbyPayloadBuf) as *const u8 as *mut u8;
    (*p_callback_msg).m_cub_param = std::mem::size_of::<JoinLobbyPayloadBuf>() as i32;

    log_bridge(&format!(
        "Injected GameLobbyJoinRequested_t for lobby {lobby_id} via ManualDispatch"
    ));
    1
}

unsafe extern "system" fn hooked_manual_dispatch_free_last_callback(h_steam_pipe: i32) {
    if SYNTHETIC_CALLBACK_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    let orig = ORIG_MANUAL_DISPATCH_FREE_LAST_CALLBACK.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnManualDispatchFreeLastCallback = std::mem::transmute(orig);
        f(h_steam_pipe);
    }
}

/// Returns true when `steam_id` matches a Steamworks Lobby `CSteamID`
/// (Universe=Public(1), AccountType=Chat(8), non-zero account ID — accepts any
/// instance flag combination used by Valve or `gbe_fork`, e.g. Lobby / MMSLobby / 0).
pub fn is_valid_steam_lobby_id(steam_id: u64) -> bool {
    let universe_and_type = steam_id >> 52;
    universe_and_type == 0x018 && (steam_id as u32) != 0
}

fn record_captured_steam_lobby(steam_id_lobby: u64) {
    if !is_valid_steam_lobby_id(steam_id_lobby) {
        return;
    }
    let prev = LAST_CAPTURED_LOBBY_ID.swap(steam_id_lobby, Ordering::AcqRel);
    if prev == steam_id_lobby {
        return;
    }
    log_bridge(&format!("Captured active Steam lobby ID: {steam_id_lobby}"));
    if let Some(path) = LOBBY_FILE_PATH.get() {
        let _ = fs::write(path, steam_id_lobby.to_string());
    }
}

unsafe extern "system" fn hooked_steam_invite_dialog(this: *mut c_void, steam_id_lobby: u64) {
    record_captured_steam_lobby(steam_id_lobby);
    let orig = ORIG_STEAM_INVITE_DIALOG.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamInviteDialog = std::mem::transmute(orig);
        f(this, steam_id_lobby);
    }
}

unsafe extern "system" fn hooked_steam_set_lobby_data(
    this: *mut c_void,
    steam_id_lobby: u64,
    pch_key: *const u8,
    pch_value: *const u8,
) -> u8 {
    record_captured_steam_lobby(steam_id_lobby);
    let orig = ORIG_STEAM_SET_LOBBY_DATA.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamSetLobbyData = std::mem::transmute(orig);
        f(this, steam_id_lobby, pch_key, pch_value)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_steam_get_lobby_owner(
    this: *mut c_void,
    steam_id_lobby: u64,
) -> u64 {
    record_captured_steam_lobby(steam_id_lobby);
    let orig = ORIG_STEAM_GET_LOBBY_OWNER.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamGetLobbyOwner = std::mem::transmute(orig);
        f(this, steam_id_lobby)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_steam_set_lobby_joinable(
    this: *mut c_void,
    steam_id_lobby: u64,
    b_joinable: u8,
) -> u8 {
    record_captured_steam_lobby(steam_id_lobby);
    let orig = ORIG_STEAM_SET_LOBBY_JOINABLE.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamSetLobbyJoinable = std::mem::transmute(orig);
        f(this, steam_id_lobby, b_joinable)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_steam_set_lobby_type(
    this: *mut c_void,
    steam_id_lobby: u64,
    e_lobby_type: i32,
) -> u8 {
    record_captured_steam_lobby(steam_id_lobby);
    let orig = ORIG_STEAM_SET_LOBBY_TYPE.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamSetLobbyType = std::mem::transmute(orig);
        f(this, steam_id_lobby, e_lobby_type)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_steam_get_num_lobby_members(
    this: *mut c_void,
    steam_id_lobby: u64,
) -> i32 {
    record_captured_steam_lobby(steam_id_lobby);
    let orig = ORIG_STEAM_GET_NUM_LOBBY_MEMBERS.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamGetNumLobbyMembers = std::mem::transmute(orig);
        f(this, steam_id_lobby)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_get_proc_address(
    h_module: HMODULE,
    lp_proc_name: *const u8,
) -> *const c_void {
    let orig = ORIG_GET_PROC_ADDRESS.load(Ordering::Acquire);
    let real_ptr = if orig != 0 {
        let f: FnGetProcAddress = std::mem::transmute(orig);
        f(h_module, lp_proc_name)
    } else {
        std::ptr::null()
    };
    let _gle = LastErrorGuard::new();
    if real_ptr.is_null() || (LOBBY_FILE_PATH.get().is_none() && JOIN_CMD_FILE_PATH.get().is_none())
    {
        return real_ptr;
    }
    let steam_h = STEAM_BRIDGE_HMODULE.load(Ordering::Acquire);
    if steam_h == 0 || (h_module as usize) != steam_h {
        return real_ptr;
    }
    if (lp_proc_name as usize) <= 0xFFFF {
        return real_ptr;
    }
    if let Some(name) = ansi_ptr_to_string(lp_proc_name) {
        match name.as_str() {
            "SteamAPI_ManualDispatch_GetNextCallback" if JOIN_CMD_FILE_PATH.get().is_some() => {
                if ORIG_MANUAL_DISPATCH_GET_NEXT_CALLBACK.swap(real_ptr as usize, Ordering::AcqRel)
                    == 0
                {
                    log_bridge(&format!("Hooked Steam dispatch export: {name}"));
                }
                return hooked_manual_dispatch_get_next_callback as *const () as *const c_void;
            }
            "SteamAPI_ManualDispatch_FreeLastCallback" if JOIN_CMD_FILE_PATH.get().is_some() => {
                if ORIG_MANUAL_DISPATCH_FREE_LAST_CALLBACK.swap(real_ptr as usize, Ordering::AcqRel)
                    == 0
                {
                    log_bridge(&format!("Hooked Steam dispatch export: {name}"));
                }
                return hooked_manual_dispatch_free_last_callback as *const () as *const c_void;
            }
            "SteamAPI_RegisterCallback" if JOIN_CMD_FILE_PATH.get().is_some() => {
                if ORIG_STEAM_REGISTER_CALLBACK.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                    log_bridge(&format!("Hooked Steam callback export: {name}"));
                }
                return hooked_steam_register_callback as *const () as *const c_void;
            }
            "SteamAPI_UnregisterCallback" if JOIN_CMD_FILE_PATH.get().is_some() => {
                if ORIG_STEAM_UNREGISTER_CALLBACK.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                    log_bridge(&format!("Hooked Steam callback export: {name}"));
                }
                return hooked_steam_unregister_callback as *const () as *const c_void;
            }
            "SteamAPI_RunCallbacks" if JOIN_CMD_FILE_PATH.get().is_some() => {
                if ORIG_STEAM_RUN_CALLBACKS.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                    log_bridge(&format!("Hooked Steam callback export: {name}"));
                }
                return hooked_steam_run_callbacks as *const () as *const c_void;
            }
            "SteamAPI_ISteamFriends_ActivateGameOverlayInviteDialog"
                if LOBBY_FILE_PATH.get().is_some() =>
            {
                if ORIG_STEAM_INVITE_DIALOG.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                    log_bridge(&format!("Hooked Steam lobby export: {name}"));
                }
                return hooked_steam_invite_dialog as *const () as *const c_void;
            }
            "SteamAPI_ISteamMatchmaking_SetLobbyData" if LOBBY_FILE_PATH.get().is_some() => {
                if ORIG_STEAM_SET_LOBBY_DATA.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                    log_bridge(&format!("Hooked Steam lobby export: {name}"));
                }
                return hooked_steam_set_lobby_data as *const () as *const c_void;
            }
            "SteamAPI_ISteamMatchmaking_GetLobbyOwner" if LOBBY_FILE_PATH.get().is_some() => {
                if ORIG_STEAM_GET_LOBBY_OWNER.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                    log_bridge(&format!("Hooked Steam lobby export: {name}"));
                }
                return hooked_steam_get_lobby_owner as *const () as *const c_void;
            }
            "SteamAPI_ISteamMatchmaking_SetLobbyJoinable" if LOBBY_FILE_PATH.get().is_some() => {
                if ORIG_STEAM_SET_LOBBY_JOINABLE.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                    log_bridge(&format!("Hooked Steam lobby export: {name}"));
                }
                return hooked_steam_set_lobby_joinable as *const () as *const c_void;
            }
            "SteamAPI_ISteamMatchmaking_SetLobbyType" if LOBBY_FILE_PATH.get().is_some() => {
                if ORIG_STEAM_SET_LOBBY_TYPE.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                    log_bridge(&format!("Hooked Steam lobby export: {name}"));
                }
                return hooked_steam_set_lobby_type as *const () as *const c_void;
            }
            "SteamAPI_ISteamMatchmaking_GetNumLobbyMembers" if LOBBY_FILE_PATH.get().is_some() => {
                if ORIG_STEAM_GET_NUM_LOBBY_MEMBERS.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                    log_bridge(&format!("Hooked Steam lobby export: {name}"));
                }
                return hooked_steam_get_num_lobby_members as *const () as *const c_void;
            }
            _ => {}
        }
    }
    real_ptr
}

/// Rotates `path` in-place when its size exceeds `max_bytes`, keeping at most the
/// last `keep_bytes` aligned to the next newline boundary so lines remain valid.
pub fn rotate_log_if_oversized(path: &Path, max_bytes: u64, keep_bytes: usize) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() <= max_bytes {
        return;
    }
    let Ok(data) = fs::read(path) else {
        return;
    };
    if (data.len() as u64) <= max_bytes {
        return;
    }
    let raw_start = data.len().saturating_sub(keep_bytes);
    let aligned_start = if raw_start > 0 {
        match data[raw_start..].iter().position(|&b| b == b'\n') {
            Some(off) if raw_start + off + 1 < data.len() => raw_start + off + 1,
            _ => raw_start,
        }
    } else {
        0
    };
    let mut trimmed = data[aligned_start..].to_vec();
    while !trimmed.is_empty() && std::str::from_utf8(&trimmed).is_err() {
        trimmed.remove(0);
    }
    let _ = fs::write(path, &trimmed);
}

fn log_bridge(msg: &str) {
    if let Some(lock) = BRIDGE_LOG_PATH.get() {
        let _gle = unsafe { LastErrorGuard::new() };
        if let Ok(path) = lock.lock() {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&*path) {
                let _ = writeln!(f, "[localmulti-bridge pid={}] {msg}", std::process::id());
            }
        }
    }
}

/// # Safety
/// Caller must pass either a null pointer or a valid NUL-terminated ANSI string pointer.
unsafe fn ansi_ptr_to_string(ptr: *const u8) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    // SAFETY: Caller guarantees NUL-terminated readable C string within 1024 bytes.
    while len < 1024 && *ptr.add(len) != 0 {
        len += 1;
    }
    // SAFETY: `len` stops before the NUL terminator inside the valid buffer.
    let slice = std::slice::from_raw_parts(ptr, len);
    Some(String::from_utf8_lossy(slice).into_owned())
}

/// # Safety
/// Caller must pass either a null pointer or a valid NUL-terminated UTF-16 string pointer.
unsafe fn utf16_ptr_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    // SAFETY: Caller guarantees NUL-terminated readable UTF-16 string within 1024 code units.
    while len < 1024 && *ptr.add(len) != 0 {
        len += 1;
    }
    // SAFETY: `len` stops before the NUL terminator inside the valid buffer.
    let slice = std::slice::from_raw_parts(ptr, len);
    String::from_utf16(slice).ok()
}

pub fn should_redirect_steam_dll(path_str: &str) -> bool {
    let file_name = Path::new(path_str)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path_str);
    file_name.eq_ignore_ascii_case("steam_api64.dll")
        || file_name.eq_ignore_ascii_case("steam_api.dll")
}

pub fn should_redirect_eos_dll(path_str: &str) -> bool {
    let file_name = Path::new(path_str)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path_str);
    file_name.eq_ignore_ascii_case("eossdk-win64-shipping.dll")
        || file_name.eq_ignore_ascii_case("eossdk-win32-shipping.dll")
}

pub fn is_system_module_path(path_lower: &str) -> bool {
    path_lower.contains(r"\windows\system32\")
        || path_lower.contains(r"\windows\syswow64\")
        || path_lower.contains(r"\windows\winsxs\")
        || path_lower.ends_with("localmulti_bridge.dll")
}

/// Returns true when a loaded module should never have its IAT patched
/// (OS/AV/GPU/graphics drivers/overlays, or modules outside the game directory).
pub fn should_skip_module_for_patching(path_lower: &str, game_dir_prefix: Option<&str>) -> bool {
    if is_system_module_path(path_lower) {
        return true;
    }
    if path_lower.contains(r"\windows\")
        || path_lower.contains(r"\programdata\microsoft\windows defender\")
        || path_lower.contains(r"\program files\windowsapps\")
        || path_lower.contains(r"\common files\steam\")
        || path_lower.contains(r"\steam\gameoverlayrenderer")
        || path_lower.contains(r"\steam\steamclient")
    {
        return true;
    }
    let file_name = path_lower.rsplit(['\\', '/']).next().unwrap_or(path_lower);
    if matches!(
        file_name,
        "d3d12core.dll"
            | "d3d12.dll"
            | "d3d11.dll"
            | "dxgi.dll"
            | "d3dcompiler_47.dll"
            | "dstorage.dll"
            | "dstoragecore.dll"
            | "amdxc64.dll"
            | "atio6axx.dll"
            | "nvapi64.dll"
            | "nvcuda.dll"
            | "nvldumdx.dll"
            | "nvwgf2umx.dll"
            | "igc64.dll"
            | "igd12umd64.dll"
            | "vulkan-1.dll"
            | "opengl32.dll"
            | "xinput1_3.dll"
            | "xinput1_4.dll"
            | "xaudio2_9.dll"
    ) {
        return true;
    }
    if let Some(prefix) = game_dir_prefix {
        if !prefix.is_empty() && !path_lower.starts_with(prefix) {
            return true;
        }
    }
    false
}

fn should_patch_module_path(norm_path: &str) -> bool {
    if ALLOWED_EXTRA_MODULE_NORMS
        .get()
        .is_some_and(|list| list.iter().any(|p| p == norm_path))
    {
        return true;
    }
    !should_skip_module_for_patching(norm_path, GAME_DIR_PREFIX_NORM.get().map(String::as_str))
}

pub fn is_loader_dll(dll_name: &str) -> bool {
    let lower = dll_name.to_ascii_lowercase();
    lower == "kernel32.dll"
        || lower == "kernelbase.dll"
        || lower.starts_with("api-ms-win-core-libraryloader-")
}

pub fn is_file_api_dll(dll_name: &str) -> bool {
    let lower = dll_name.to_ascii_lowercase();
    lower == "kernel32.dll"
        || lower == "kernelbase.dll"
        || lower.starts_with("api-ms-win-core-file-")
}

pub fn is_psapi_dll(dll_name: &str) -> bool {
    let lower = dll_name.to_ascii_lowercase();
    lower == "kernel32.dll"
        || lower == "kernelbase.dll"
        || lower == "psapi.dll"
        || lower.starts_with("api-ms-win-core-psapi-")
}

pub fn normalize_windows_path(path_str: &str) -> String {
    let trimmed = path_str.trim();
    let stripped = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix("//?/"))
        .unwrap_or(trimmed);
    stripped.replace('/', "\\").to_ascii_lowercase()
}

pub fn match_normalized_path(req_path: &str, target_norm: &str) -> bool {
    !target_norm.is_empty() && normalize_windows_path(req_path) == target_norm
}

/// Copies a NUL-terminated UTF-16 path into `dst` following Win32 `GetModuleFileNameW` semantics.
///
/// # Safety
/// `dst` must be writable for `n_size` UTF-16 code units when `n_size > 0` and `!dst.is_null()`.
pub unsafe fn copy_utf16_path_to_buf(src_with_nul: &[u16], dst: *mut u16, n_size: u32) -> u32 {
    if dst.is_null() || n_size == 0 {
        return 0;
    }
    let src_len = src_with_nul
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(src_with_nul.len());
    let cap = n_size as usize;
    let copy_len = src_len.min(cap.saturating_sub(1));
    std::ptr::copy_nonoverlapping(src_with_nul.as_ptr(), dst, copy_len);
    *dst.add(copy_len) = 0;
    if src_len >= cap {
        n_size
    } else {
        copy_len as u32
    }
}

/// Copies an ASCII/UTF-8 path into `dst` following Win32 `GetModuleFileNameA` semantics.
///
/// # Safety
/// `dst` must be writable for `n_size` bytes when `n_size > 0` and `!dst.is_null()`.
pub unsafe fn copy_ansi_path_to_buf(src: &str, dst: *mut u8, n_size: u32) -> u32 {
    if dst.is_null() || n_size == 0 {
        return 0;
    }
    let bytes = src.as_bytes();
    let cap = n_size as usize;
    let copy_len = bytes.len().min(cap.saturating_sub(1));
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, copy_len);
    *dst.add(copy_len) = 0;
    if bytes.len() >= cap {
        n_size
    } else {
        copy_len as u32
    }
}

pub fn parse_file_redirects(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for item in raw.split(';') {
        let trimmed = item.trim();
        if let Some((name, target)) = trimmed.split_once('=') {
            let clean_name = name.trim().to_ascii_lowercase();
            let clean_target = target.trim().to_string();
            if !clean_name.is_empty() && !clean_target.is_empty() {
                out.push((clean_name, clean_target));
            }
        }
    }
    out
}

pub fn parse_native_mods_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw.split(';') {
        let trimmed = item.trim();
        if !trimmed.is_empty()
            && !out
                .iter()
                .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
        {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub fn match_file_redirect_name(path_str: &str, target_filename_lower: &str) -> bool {
    let file_name = Path::new(path_str)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path_str);
    file_name.to_ascii_lowercase() == target_filename_lower
}

pub fn parse_broadcast_targets(raw: &str) -> Vec<u32> {
    let mut targets = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(ip) = trimmed.parse::<Ipv4Addr>() {
            if ip.is_unspecified() || ip.is_broadcast() {
                continue;
            }
            let ip_be = u32::from(ip).to_be();
            if !targets.contains(&ip_be) {
                targets.push(ip_be);
            }
        }
    }
    targets
}

fn to_utf16_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn load_dll_bridge_redirect(
    requested_path: &str,
    via: &str,
    label: &str,
    redirect: &[u16],
    logged_once: &AtomicBool,
) -> HMODULE {
    if !logged_once.swap(true, Ordering::AcqRel) {
        log_bridge(&format!(
            "Redirecting {via}({requested_path}) -> {label} (further redirects suppressed)"
        ));
    }
    let orig_ex_w = ORIG_LOAD_LIBRARY_EX_W.load(Ordering::Acquire);
    if orig_ex_w != 0 {
        // SAFETY: `ORIG_LOAD_LIBRARY_EX_W` holds kernel32!LoadLibraryExW.
        let f: FnLoadLibraryExW = std::mem::transmute(orig_ex_w);
        f(redirect.as_ptr(), 0, LOAD_WITH_ALTERED_SEARCH_PATH)
    } else {
        LoadLibraryExW(redirect.as_ptr(), 0, LOAD_WITH_ALTERED_SEARCH_PATH)
    }
}

fn record_orig_dll_if_absent(
    requested_path: &str,
    bridge_norm: Option<&String>,
    path_slot: &OnceLock<String>,
    utf16_slot: &OnceLock<Vec<u16>>,
) {
    if path_slot.get().is_some() {
        return;
    }
    let p = Path::new(requested_path);
    if !p.is_absolute() || !p.is_file() {
        return;
    }
    let norm = normalize_windows_path(requested_path);
    if bridge_norm.is_some_and(|b| b == &norm) {
        return;
    }
    let clean = requested_path.replace('/', "\\");
    let _ = path_slot.set(clean.clone());
    let _ = utf16_slot.set(to_utf16_nul(&clean));
}

unsafe fn load_steam_bridge_redirect(requested_path: &str, via: &str) -> Option<HMODULE> {
    if should_redirect_steam_dll(requested_path) {
        if let Some(redirect) = STEAM_BRIDGE_PATH_UTF16.get() {
            record_orig_dll_if_absent(
                requested_path,
                STEAM_BRIDGE_PATH_NORM.get(),
                &ORIG_STEAM_DLL_PATH,
                &ORIG_STEAM_DLL_UTF16,
            );
            let hmod = load_dll_bridge_redirect(
                requested_path,
                via,
                "Steam LAN bridge",
                redirect,
                &LOGGED_STEAM_REDIRECT,
            );
            if hmod != 0 {
                STEAM_BRIDGE_HMODULE.store(hmod as usize, Ordering::Release);
            }
            return Some(hmod);
        }
    }
    if should_redirect_eos_dll(requested_path) {
        if let Some(redirect) = EOS_BRIDGE_PATH_UTF16.get() {
            record_orig_dll_if_absent(
                requested_path,
                EOS_BRIDGE_PATH_NORM.get(),
                &ORIG_EOS_DLL_PATH,
                &ORIG_EOS_DLL_UTF16,
            );
            let hmod = load_dll_bridge_redirect(
                requested_path,
                via,
                "EOS LAN bridge",
                redirect,
                &LOGGED_EOS_REDIRECT,
            );
            if hmod != 0 {
                EOS_BRIDGE_HMODULE.store(hmod as usize, Ordering::Release);
            }
            return Some(hmod);
        }
    }
    None
}

fn virtualized_module_path_w(h_module: HMODULE) -> Option<&'static [u16]> {
    let raw = h_module as usize;
    if raw == 0 {
        return None;
    }
    let steam_h = STEAM_BRIDGE_HMODULE.load(Ordering::Acquire);
    if steam_h != 0 && raw == steam_h {
        return ORIG_STEAM_DLL_UTF16.get().map(|v| v.as_slice());
    }
    let eos_h = EOS_BRIDGE_HMODULE.load(Ordering::Acquire);
    if eos_h != 0 && raw == eos_h {
        return ORIG_EOS_DLL_UTF16.get().map(|v| v.as_slice());
    }
    None
}

fn virtualized_module_path_a(h_module: HMODULE) -> Option<&'static str> {
    let raw = h_module as usize;
    if raw == 0 {
        return None;
    }
    let steam_h = STEAM_BRIDGE_HMODULE.load(Ordering::Acquire);
    if steam_h != 0 && raw == steam_h {
        return ORIG_STEAM_DLL_PATH.get().map(|s| s.as_str());
    }
    let eos_h = EOS_BRIDGE_HMODULE.load(Ordering::Acquire);
    if eos_h != 0 && raw == eos_h {
        return ORIG_EOS_DLL_PATH.get().map(|s| s.as_str());
    }
    None
}

fn resolve_original_bridge_read_w(req_path: &str) -> Option<(&'static str, *const u16)> {
    if let (Some(bridge_norm), Some(orig_w)) =
        (STEAM_BRIDGE_PATH_NORM.get(), ORIG_STEAM_DLL_UTF16.get())
    {
        if match_normalized_path(req_path, bridge_norm) {
            return Some(("original steam_api DLL", orig_w.as_ptr()));
        }
    }
    if let (Some(bridge_norm), Some(orig_w)) =
        (EOS_BRIDGE_PATH_NORM.get(), ORIG_EOS_DLL_UTF16.get())
    {
        if match_normalized_path(req_path, bridge_norm) {
            return Some(("original EOSSDK DLL", orig_w.as_ptr()));
        }
    }
    None
}

unsafe fn find_file_redirect_w(requested_path: &str) -> Option<(&'static str, *const u16)> {
    let redirects = FILE_REDIRECTS.get()?;
    for (target_name, redir_w) in redirects {
        if match_file_redirect_name(requested_path, target_name) {
            return Some((target_name.as_str(), redir_w.as_ptr()));
        }
    }
    None
}

unsafe fn patch_newly_loaded_module(hmod: HMODULE) {
    if hmod == 0 || ((hmod as usize) & 3) != 0 {
        return;
    }
    let base = hmod as usize;
    if base == STEAM_BRIDGE_HMODULE.load(Ordering::Acquire)
        || base == EOS_BRIDGE_HMODULE.load(Ordering::Acquire)
    {
        return;
    }
    if let Some(lock) = PATCHED_MODULES.get() {
        if let Ok(set) = lock.lock() {
            if set.contains(&base) {
                return;
            }
        }
    }
    let mut buf = [0u16; 512];
    let n = GetModuleFileNameW(hmod, buf.as_mut_ptr(), buf.len() as u32) as usize;
    if n == 0 || n >= buf.len() {
        return;
    }
    let mod_path = String::from_utf16_lossy(&buf[..n]);
    let norm = normalize_windows_path(&mod_path);
    if !should_patch_module_path(&norm) {
        return;
    }
    if patch_module_if_needed(base, &mod_path) {
        // Also patch static DLL dependencies brought in by `hmod` (e.g. Unity IL2CPP `baselib.dll`).
        patch_all_loaded_modules();
    }
}

unsafe fn is_datafile_flags(dw_flags: LOAD_LIBRARY_FLAGS) -> bool {
    (dw_flags
        & (LOAD_LIBRARY_AS_DATAFILE
            | LOAD_LIBRARY_AS_DATAFILE_EXCLUSIVE
            | LOAD_LIBRARY_AS_IMAGE_RESOURCE))
        != 0
}

unsafe extern "system" fn hooked_load_library_a(lp_lib_file_name: *const u8) -> HMODULE {
    if let Some(path) = ansi_ptr_to_string(lp_lib_file_name) {
        if let Some(hmod) = load_steam_bridge_redirect(&path, "LoadLibraryA") {
            return hmod;
        }
        if let Some((target_name, redir_w)) = find_file_redirect_w(&path) {
            log_bridge(&format!(
                "Redirecting LoadLibraryA({path}) -> Zero-Overwrite runtime file ({target_name})"
            ));
            let orig_w = ORIG_LOAD_LIBRARY_W.load(Ordering::Acquire);
            if orig_w != 0 {
                // SAFETY: `ORIG_LOAD_LIBRARY_W` holds kernel32!LoadLibraryW.
                let f: FnLoadLibraryW = std::mem::transmute(orig_w);
                return f(redir_w);
            }
            return LoadLibraryW(redir_w);
        }
    }
    let orig = ORIG_LOAD_LIBRARY_A.load(Ordering::Acquire);
    let hmod = if orig != 0 {
        // SAFETY: `ORIG_LOAD_LIBRARY_A` holds kernel32!LoadLibraryA.
        let f: FnLoadLibraryA = std::mem::transmute(orig);
        f(lp_lib_file_name)
    } else {
        LoadLibraryA(lp_lib_file_name)
    };
    patch_newly_loaded_module(hmod);
    hmod
}

unsafe extern "system" fn hooked_load_library_w(lp_lib_file_name: *const u16) -> HMODULE {
    let mut active_ptr = lp_lib_file_name;
    let mut redirected_file = false;
    if let Some(path) = utf16_ptr_to_string(lp_lib_file_name) {
        if let Some(hmod) = load_steam_bridge_redirect(&path, "LoadLibraryW") {
            return hmod;
        }
        if let Some((target_name, redir_w)) = find_file_redirect_w(&path) {
            log_bridge(&format!(
                "Redirecting LoadLibraryW({path}) -> Zero-Overwrite runtime file ({target_name})"
            ));
            active_ptr = redir_w;
            redirected_file = true;
        }
    }
    let orig = ORIG_LOAD_LIBRARY_W.load(Ordering::Acquire);
    let hmod = if orig != 0 {
        // SAFETY: `ORIG_LOAD_LIBRARY_W` holds kernel32!LoadLibraryW.
        let f: FnLoadLibraryW = std::mem::transmute(orig);
        f(active_ptr)
    } else {
        LoadLibraryW(active_ptr)
    };
    if !redirected_file {
        patch_newly_loaded_module(hmod);
    }
    hmod
}

unsafe extern "system" fn hooked_load_library_ex_a(
    lp_lib_file_name: *const u8,
    h_file: HANDLE,
    dw_flags: LOAD_LIBRARY_FLAGS,
) -> HMODULE {
    if !is_datafile_flags(dw_flags) {
        if let Some(path) = ansi_ptr_to_string(lp_lib_file_name) {
            if let Some(hmod) = load_steam_bridge_redirect(&path, "LoadLibraryExA") {
                return hmod;
            }
            if let Some((target_name, redir_w)) = find_file_redirect_w(&path) {
                log_bridge(&format!(
                    "Redirecting LoadLibraryExA({path}) -> Zero-Overwrite runtime file ({target_name})"
                ));
                let orig_ex_w = ORIG_LOAD_LIBRARY_EX_W.load(Ordering::Acquire);
                if orig_ex_w != 0 {
                    // SAFETY: `ORIG_LOAD_LIBRARY_EX_W` holds kernel32!LoadLibraryExW.
                    let f: FnLoadLibraryExW = std::mem::transmute(orig_ex_w);
                    return f(redir_w, h_file, dw_flags);
                }
                return LoadLibraryExW(redir_w, h_file, dw_flags);
            }
        }
    }
    let orig = ORIG_LOAD_LIBRARY_EX_A.load(Ordering::Acquire);
    let hmod = if orig != 0 {
        // SAFETY: `ORIG_LOAD_LIBRARY_EX_A` holds kernel32!LoadLibraryExA.
        let f: FnLoadLibraryExA = std::mem::transmute(orig);
        f(lp_lib_file_name, h_file, dw_flags)
    } else {
        LoadLibraryExA(lp_lib_file_name, h_file, dw_flags)
    };
    if !is_datafile_flags(dw_flags) {
        patch_newly_loaded_module(hmod);
    }
    hmod
}

unsafe extern "system" fn hooked_load_library_ex_w(
    lp_lib_file_name: *const u16,
    h_file: HANDLE,
    dw_flags: LOAD_LIBRARY_FLAGS,
) -> HMODULE {
    let mut active_ptr = lp_lib_file_name;
    let mut redirected_file = false;
    if !is_datafile_flags(dw_flags) {
        if let Some(path) = utf16_ptr_to_string(lp_lib_file_name) {
            if let Some(hmod) = load_steam_bridge_redirect(&path, "LoadLibraryExW") {
                return hmod;
            }
            if let Some((target_name, redir_w)) = find_file_redirect_w(&path) {
                log_bridge(&format!(
                    "Redirecting LoadLibraryExW({path}) -> Zero-Overwrite runtime file ({target_name})"
                ));
                active_ptr = redir_w;
                redirected_file = true;
            }
        }
    }
    let orig = ORIG_LOAD_LIBRARY_EX_W.load(Ordering::Acquire);
    let hmod = if orig != 0 {
        // SAFETY: `ORIG_LOAD_LIBRARY_EX_W` holds kernel32!LoadLibraryExW.
        let f: FnLoadLibraryExW = std::mem::transmute(orig);
        f(active_ptr, h_file, dw_flags)
    } else {
        LoadLibraryExW(active_ptr, h_file, dw_flags)
    };
    if !redirected_file && !is_datafile_flags(dw_flags) {
        patch_newly_loaded_module(hmod);
    }
    hmod
}

unsafe extern "system" fn hooked_sendto(
    s: usize,
    buf: *const u8,
    len: i32,
    flags: i32,
    to: *const SOCKADDR,
    tolen: i32,
) -> i32 {
    let orig = ORIG_SENDTO.load(Ordering::Acquire);
    if orig == 0 {
        return -1;
    }
    // SAFETY: `ORIG_SENDTO` holds ws2_32!sendto.
    let orig_fn: FnSendTo = std::mem::transmute(orig);
    let res = orig_fn(s, buf, len, flags, to, tolen);
    let orig_err = WSAGetLastError();

    let sockaddr_in_len = std::mem::size_of::<SOCKADDR_IN>() as i32;
    if !to.is_null() && tolen >= sockaddr_in_len {
        // SAFETY: `tolen` guarantees readable `SOCKADDR_IN`.
        let sin = std::ptr::read_unaligned(to as *const SOCKADDR_IN);
        if sin.sin_family == AF_INET {
            let dest_ip = u32::from_be(sin.sin_addr.S_un.S_addr);
            if dest_ip == 0xFFFF_FFFF {
                if let Some(targets) = LAN_BROADCAST_TARGETS.get() {
                    for &host_ip_be in targets {
                        let mut cloned = sin;
                        cloned.sin_addr.S_un.S_addr = host_ip_be;
                        let _ = orig_fn(
                            s,
                            buf,
                            len,
                            flags,
                            (&cloned as *const SOCKADDR_IN) as *const SOCKADDR,
                            sockaddr_in_len,
                        );
                    }
                    WSASetLastError(orig_err);
                }
            }
        }
    }

    res
}

unsafe extern "system" fn hooked_wsasendto(
    s: usize,
    lp_buffers: *const c_void,
    dw_buffer_count: u32,
    lp_number_of_bytes_sent: *mut u32,
    dw_flags: u32,
    lp_to: *const SOCKADDR,
    i_tolen: i32,
    lp_overlapped: *mut c_void,
    lp_completion_routine: *const c_void,
) -> i32 {
    let orig = ORIG_WSASENDTO.load(Ordering::Acquire);
    if orig == 0 {
        return -1;
    }
    // SAFETY: `ORIG_WSASENDTO` holds ws2_32!WSASendTo.
    let orig_fn: FnWsaSendTo = std::mem::transmute(orig);
    let res = orig_fn(
        s,
        lp_buffers,
        dw_buffer_count,
        lp_number_of_bytes_sent,
        dw_flags,
        lp_to,
        i_tolen,
        lp_overlapped,
        lp_completion_routine,
    );
    let orig_err = WSAGetLastError();

    let sockaddr_in_len = std::mem::size_of::<SOCKADDR_IN>() as i32;
    if lp_overlapped.is_null() && !lp_to.is_null() && i_tolen >= sockaddr_in_len {
        // SAFETY: `i_tolen` guarantees readable `SOCKADDR_IN`.
        let sin = std::ptr::read_unaligned(lp_to as *const SOCKADDR_IN);
        if sin.sin_family == AF_INET {
            let dest_ip = u32::from_be(sin.sin_addr.S_un.S_addr);
            if dest_ip == 0xFFFF_FFFF {
                if let Some(targets) = LAN_BROADCAST_TARGETS.get() {
                    for &host_ip_be in targets {
                        let mut cloned = sin;
                        cloned.sin_addr.S_un.S_addr = host_ip_be;
                        let mut sent = 0u32;
                        let _ = orig_fn(
                            s,
                            lp_buffers,
                            dw_buffer_count,
                            &mut sent,
                            dw_flags,
                            (&cloned as *const SOCKADDR_IN) as *const SOCKADDR,
                            sockaddr_in_len,
                            std::ptr::null_mut(),
                            std::ptr::null(),
                        );
                    }
                    WSASetLastError(orig_err);
                }
            }
        }
    }

    res
}

unsafe extern "system" fn hooked_create_file_w(
    lp_file_name: *const u16,
    dw_desired_access: u32,
    dw_share_mode: u32,
    lp_security_attributes: *const c_void,
    dw_creation_disposition: u32,
    dw_flags_and_attributes: u32,
    h_template_file: HANDLE,
) -> HANDLE {
    let orig = ORIG_CREATE_FILE_W.load(Ordering::Acquire);
    if orig == 0 {
        return INVALID_HANDLE_VALUE;
    }
    // SAFETY: `ORIG_CREATE_FILE_W` holds kernel32!CreateFileW.
    let orig_fn: FnCreateFileW = std::mem::transmute(orig);

    const GENERIC_WRITE_FLAG: u32 = 0x4000_0000;
    const OPEN_EXISTING_DISP: u32 = 3;
    if (dw_desired_access & GENERIC_WRITE_FLAG) == 0
        && dw_creation_disposition == OPEN_EXISTING_DISP
    {
        if let Some(req_path) = utf16_ptr_to_string(lp_file_name) {
            if let Some((label, orig_w)) = resolve_original_bridge_read_w(&req_path) {
                log_bridge(&format!("Virtualizing CreateFileW({req_path}) -> {label}"));
                return orig_fn(
                    orig_w,
                    dw_desired_access,
                    dw_share_mode,
                    lp_security_attributes,
                    dw_creation_disposition,
                    dw_flags_and_attributes,
                    h_template_file,
                );
            }
            if let Some(redirects) = FILE_REDIRECTS.get() {
                for (target_name, redir_w) in redirects {
                    if match_file_redirect_name(&req_path, target_name) {
                        log_bridge(&format!(
                            "Redirecting CreateFileW({req_path}) -> Zero-Overwrite runtime file ({target_name})"
                        ));
                        return orig_fn(
                            redir_w.as_ptr(),
                            dw_desired_access,
                            dw_share_mode,
                            lp_security_attributes,
                            dw_creation_disposition,
                            dw_flags_and_attributes,
                            h_template_file,
                        );
                    }
                }
            }
        }
    }

    orig_fn(
        lp_file_name,
        dw_desired_access,
        dw_share_mode,
        lp_security_attributes,
        dw_creation_disposition,
        dw_flags_and_attributes,
        h_template_file,
    )
}

unsafe extern "system" fn hooked_create_file_a(
    lp_file_name: *const u8,
    dw_desired_access: u32,
    dw_share_mode: u32,
    lp_security_attributes: *const c_void,
    dw_creation_disposition: u32,
    dw_flags_and_attributes: u32,
    h_template_file: HANDLE,
) -> HANDLE {
    let orig = ORIG_CREATE_FILE_A.load(Ordering::Acquire);
    if orig == 0 {
        return INVALID_HANDLE_VALUE;
    }
    // SAFETY: `ORIG_CREATE_FILE_A` holds kernel32!CreateFileA.
    let orig_fn: FnCreateFileA = std::mem::transmute(orig);

    const GENERIC_WRITE_FLAG: u32 = 0x4000_0000;
    const OPEN_EXISTING_DISP: u32 = 3;
    if (dw_desired_access & GENERIC_WRITE_FLAG) == 0
        && dw_creation_disposition == OPEN_EXISTING_DISP
    {
        if let Some(req_path) = ansi_ptr_to_string(lp_file_name) {
            if let Some((label, orig_w)) = resolve_original_bridge_read_w(&req_path) {
                log_bridge(&format!("Virtualizing CreateFileA({req_path}) -> {label}"));
                let orig_cf_w = ORIG_CREATE_FILE_W.load(Ordering::Acquire);
                if orig_cf_w != 0 {
                    // SAFETY: `ORIG_CREATE_FILE_W` holds kernel32!CreateFileW.
                    let f_w: FnCreateFileW = std::mem::transmute(orig_cf_w);
                    return f_w(
                        orig_w,
                        dw_desired_access,
                        dw_share_mode,
                        lp_security_attributes,
                        dw_creation_disposition,
                        dw_flags_and_attributes,
                        h_template_file,
                    );
                }
            }
            if let Some(redirects) = FILE_REDIRECTS.get() {
                for (target_name, redir_w) in redirects {
                    if match_file_redirect_name(&req_path, target_name) {
                        log_bridge(&format!(
                            "Redirecting CreateFileA({req_path}) -> Zero-Overwrite runtime file ({target_name})"
                        ));
                        let orig_w = ORIG_CREATE_FILE_W.load(Ordering::Acquire);
                        if orig_w != 0 {
                            // SAFETY: `ORIG_CREATE_FILE_W` holds kernel32!CreateFileW.
                            let f_w: FnCreateFileW = std::mem::transmute(orig_w);
                            return f_w(
                                redir_w.as_ptr(),
                                dw_desired_access,
                                dw_share_mode,
                                lp_security_attributes,
                                dw_creation_disposition,
                                dw_flags_and_attributes,
                                h_template_file,
                            );
                        }
                    }
                }
            }
        }
    }

    orig_fn(
        lp_file_name,
        dw_desired_access,
        dw_share_mode,
        lp_security_attributes,
        dw_creation_disposition,
        dw_flags_and_attributes,
        h_template_file,
    )
}

unsafe extern "system" fn hooked_get_module_file_name_w(
    h_module: HMODULE,
    lp_filename: *mut u16,
    n_size: u32,
) -> u32 {
    if let Some(orig_w) = virtualized_module_path_w(h_module) {
        return copy_utf16_path_to_buf(orig_w, lp_filename, n_size);
    }
    let orig = ORIG_GET_MODULE_FILE_NAME_W.load(Ordering::Acquire);
    if orig != 0 {
        // SAFETY: `ORIG_GET_MODULE_FILE_NAME_W` holds kernel32!GetModuleFileNameW.
        let orig_fn: FnGetModuleFileNameW = std::mem::transmute(orig);
        orig_fn(h_module, lp_filename, n_size)
    } else {
        GetModuleFileNameW(h_module, lp_filename, n_size)
    }
}

unsafe extern "system" fn hooked_get_module_file_name_a(
    h_module: HMODULE,
    lp_filename: *mut u8,
    n_size: u32,
) -> u32 {
    if let Some(orig_a) = virtualized_module_path_a(h_module) {
        return copy_ansi_path_to_buf(orig_a, lp_filename, n_size);
    }
    let orig = ORIG_GET_MODULE_FILE_NAME_A.load(Ordering::Acquire);
    if orig != 0 {
        // SAFETY: `ORIG_GET_MODULE_FILE_NAME_A` holds kernel32!GetModuleFileNameA.
        let orig_fn: FnGetModuleFileNameA = std::mem::transmute(orig);
        orig_fn(h_module, lp_filename, n_size)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_k32_get_module_file_name_ex_w(
    h_process: HANDLE,
    h_module: HMODULE,
    lp_filename: *mut u16,
    n_size: u32,
) -> u32 {
    if let Some(orig_w) = virtualized_module_path_w(h_module) {
        return copy_utf16_path_to_buf(orig_w, lp_filename, n_size);
    }
    let orig = ORIG_K32_GET_MODULE_FILE_NAME_EX_W.load(Ordering::Acquire);
    if orig != 0 {
        // SAFETY: `ORIG_K32_GET_MODULE_FILE_NAME_EX_W` holds kernel32!K32GetModuleFileNameExW.
        let orig_fn: FnGetModuleFileNameExW = std::mem::transmute(orig);
        orig_fn(h_process, h_module, lp_filename, n_size)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_k32_get_module_file_name_ex_a(
    h_process: HANDLE,
    h_module: HMODULE,
    lp_filename: *mut u8,
    n_size: u32,
) -> u32 {
    if let Some(orig_a) = virtualized_module_path_a(h_module) {
        return copy_ansi_path_to_buf(orig_a, lp_filename, n_size);
    }
    let orig = ORIG_K32_GET_MODULE_FILE_NAME_EX_A.load(Ordering::Acquire);
    if orig != 0 {
        // SAFETY: `ORIG_K32_GET_MODULE_FILE_NAME_EX_A` holds kernel32!K32GetModuleFileNameExA.
        let orig_fn: FnGetModuleFileNameExA = std::mem::transmute(orig);
        orig_fn(h_process, h_module, lp_filename, n_size)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_psapi_get_module_file_name_ex_w(
    h_process: HANDLE,
    h_module: HMODULE,
    lp_filename: *mut u16,
    n_size: u32,
) -> u32 {
    if let Some(orig_w) = virtualized_module_path_w(h_module) {
        return copy_utf16_path_to_buf(orig_w, lp_filename, n_size);
    }
    let orig = match ORIG_PSAPI_GET_MODULE_FILE_NAME_EX_W.load(Ordering::Acquire) {
        0 => ORIG_K32_GET_MODULE_FILE_NAME_EX_W.load(Ordering::Acquire),
        v => v,
    };
    if orig != 0 {
        // SAFETY: `orig` holds psapi!GetModuleFileNameExW or kernel32!K32GetModuleFileNameExW.
        let orig_fn: FnGetModuleFileNameExW = std::mem::transmute(orig);
        orig_fn(h_process, h_module, lp_filename, n_size)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_psapi_get_module_file_name_ex_a(
    h_process: HANDLE,
    h_module: HMODULE,
    lp_filename: *mut u8,
    n_size: u32,
) -> u32 {
    if let Some(orig_a) = virtualized_module_path_a(h_module) {
        return copy_ansi_path_to_buf(orig_a, lp_filename, n_size);
    }
    let orig = match ORIG_PSAPI_GET_MODULE_FILE_NAME_EX_A.load(Ordering::Acquire) {
        0 => ORIG_K32_GET_MODULE_FILE_NAME_EX_A.load(Ordering::Acquire),
        v => v,
    };
    if orig != 0 {
        // SAFETY: `orig` holds psapi!GetModuleFileNameExA or kernel32!K32GetModuleFileNameExA.
        let orig_fn: FnGetModuleFileNameExA = std::mem::transmute(orig);
        orig_fn(h_process, h_module, lp_filename, n_size)
    } else {
        0
    }
}

unsafe fn is_readable_range(addr: usize, len: usize) -> bool {
    if addr == 0 || len == 0 {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    let mut cur = addr;
    while cur < end {
        let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        let queried = VirtualQuery(
            cur as *const c_void,
            &mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        );
        if queried == 0 || mbi.State != MEM_COMMIT {
            return false;
        }
        if (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) != 0 {
            return false;
        }
        let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
        if region_end <= cur {
            return false;
        }
        cur = region_end;
    }
    true
}

unsafe fn read_mapped_u16(addr: usize) -> Option<u16> {
    is_readable_range(addr, 2).then(|| std::ptr::read_unaligned(addr as *const u16))
}

unsafe fn read_mapped_u32(addr: usize) -> Option<u32> {
    is_readable_range(addr, 4).then(|| std::ptr::read_unaligned(addr as *const u32))
}

unsafe fn read_mapped_u64(addr: usize) -> Option<u64> {
    is_readable_range(addr, 8).then(|| std::ptr::read_unaligned(addr as *const u64))
}

unsafe fn read_mapped_cstr(addr: usize, max_len: usize) -> Option<String> {
    let mut bytes = Vec::with_capacity(64);
    for i in 0..max_len {
        let ptr = addr.checked_add(i)?;
        if !is_readable_range(ptr, 1) {
            return None;
        }
        let b = std::ptr::read(ptr as *const u8);
        if b == 0 {
            bytes.push(0);
            return CStr::from_bytes_with_nul(&bytes)
                .ok()
                .and_then(|c| c.to_str().ok())
                .map(|s| s.to_string());
        }
        bytes.push(b);
    }
    None
}

unsafe fn find_mapped_pe64_iat_slots<F: Fn(&str) -> bool>(
    module_base: usize,
    dll_matcher: F,
    target_func: &str,
) -> Vec<usize> {
    let mut slots = Vec::new();
    if module_base == 0 || (module_base & 3) != 0 {
        return slots;
    }
    if read_mapped_u16(module_base) != Some(0x5A4D) {
        return slots;
    }
    let Some(e_lfanew_u32) = module_base
        .checked_add(0x3C)
        .and_then(|a| read_mapped_u32(a))
    else {
        return slots;
    };
    let e_lfanew = e_lfanew_u32 as usize;
    if !(0x40..=0x1000).contains(&e_lfanew) {
        return slots;
    }
    let Some(nt_addr) = module_base.checked_add(e_lfanew) else {
        return slots;
    };
    if read_mapped_u32(nt_addr) != Some(0x0000_4550) {
        return slots;
    }
    let Some(opt) = nt_addr.checked_add(24) else {
        return slots;
    };
    if read_mapped_u16(opt) != Some(0x020B) {
        return slots;
    }
    let Some(num_rva_and_sizes) = opt.checked_add(108).and_then(|a| read_mapped_u32(a)) else {
        return slots;
    };
    if num_rva_and_sizes <= 1 {
        return slots;
    }
    let Some(import_dir_addr) = opt.checked_add(120) else {
        return slots;
    };
    let (Some(import_rva), Some(import_size)) = (
        read_mapped_u32(import_dir_addr).map(|v| v as usize),
        read_mapped_u32(import_dir_addr + 4).map(|v| v as usize),
    ) else {
        return slots;
    };
    if import_rva == 0 || import_size < 20 {
        return slots;
    }

    for idx_desc in 0..256usize {
        let Some(desc_addr) = module_base
            .checked_add(import_rva)
            .and_then(|base| base.checked_add(idx_desc * 20))
        else {
            break;
        };
        let (Some(orig_first_thunk), Some(name_rva), Some(first_thunk)) = (
            read_mapped_u32(desc_addr).map(|v| v as usize),
            desc_addr
                .checked_add(12)
                .and_then(|a| read_mapped_u32(a))
                .map(|v| v as usize),
            desc_addr
                .checked_add(16)
                .and_then(|a| read_mapped_u32(a))
                .map(|v| v as usize),
        ) else {
            break;
        };
        if name_rva == 0 || first_thunk == 0 {
            break;
        }
        // In mapped runtime images, `FirstThunk` holds resolved 64-bit pointers, so skip
        // descriptors lacking an OriginalFirstThunk INT instead of treating pointers as RVAs.
        if orig_first_thunk == 0 {
            continue;
        }
        let Some(dll_name_addr) = module_base.checked_add(name_rva) else {
            continue;
        };
        let Some(dll_name) = read_mapped_cstr(dll_name_addr, 256) else {
            continue;
        };
        if !dll_matcher(&dll_name) {
            continue;
        }

        for idx in 0..4096usize {
            let Some(thunk_addr) = module_base
                .checked_add(orig_first_thunk)
                .and_then(|base| base.checked_add(idx * 8))
            else {
                break;
            };
            let Some(thunk_val) = read_mapped_u64(thunk_addr) else {
                break;
            };
            if thunk_val == 0 {
                break;
            }
            if (thunk_val & 0x8000_0000_0000_0000) != 0 {
                continue;
            }
            let hint_name_rva = (thunk_val & 0x7FFF_FFFF) as usize;
            let Some(func_name_addr) = module_base
                .checked_add(hint_name_rva)
                .and_then(|a| a.checked_add(2))
            else {
                continue;
            };
            if let Some(func_name) = read_mapped_cstr(func_name_addr, 256) {
                if func_name == target_func {
                    if let Some(slot_addr) = module_base
                        .checked_add(first_thunk)
                        .and_then(|a| a.checked_add(idx * 8))
                    {
                        if is_readable_range(slot_addr, std::mem::size_of::<usize>()) {
                            slots.push(slot_addr);
                            break;
                        }
                    }
                }
            }
        }
    }
    slots
}

unsafe fn patch_iat_slot<F: Fn(&str) -> bool>(
    module_base: usize,
    dll_matcher: F,
    target_func: &str,
    hook_fn: usize,
) -> bool {
    let slot_addrs = find_mapped_pe64_iat_slots(module_base, dll_matcher, target_func);
    if slot_addrs.is_empty() {
        return false;
    }

    let lock = IAT_PROTECT_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut patched_any = false;
    for slot_addr in slot_addrs {
        let mut old_prot: PAGE_PROTECTION_FLAGS = 0;
        if VirtualProtect(
            slot_addr as *const c_void,
            std::mem::size_of::<usize>(),
            PAGE_READWRITE,
            &mut old_prot,
        ) == 0
        {
            continue;
        }

        let atomic_slot = &*(slot_addr as *const AtomicUsize);
        if atomic_slot.load(Ordering::Acquire) != hook_fn {
            atomic_slot.store(hook_fn, Ordering::Release);
        }

        let mut tmp_prot: PAGE_PROTECTION_FLAGS = 0;
        let _ = VirtualProtect(
            slot_addr as *const c_void,
            std::mem::size_of::<usize>(),
            old_prot,
            &mut tmp_prot,
        );
        patched_any = true;
    }
    patched_any
}

unsafe fn patch_module_if_needed(module_base: usize, label: &str) -> bool {
    if module_base == 0 || (module_base & 3) != 0 {
        return false;
    }
    if module_base == STEAM_BRIDGE_HMODULE.load(Ordering::Acquire)
        || module_base == EOS_BRIDGE_HMODULE.load(Ordering::Acquire)
    {
        return false;
    }
    let mut pinned: HMODULE = 0;
    if GetModuleHandleExW(
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
        module_base as *const u16,
        &mut pinned,
    ) == 0
        || pinned == 0
    {
        return false;
    }

    struct ModulePinGuard(HMODULE);
    impl Drop for ModulePinGuard {
        fn drop(&mut self) {
            if self.0 != 0 {
                // SAFETY: `self.0` was incremented by `GetModuleHandleExW`.
                unsafe {
                    let _ = FreeLibrary(self.0);
                }
            }
        }
    }
    let _pin_guard = ModulePinGuard(pinned);

    let lock = PATCHED_MODULES.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut set) = lock.lock() {
        if !set.insert(module_base) {
            return false;
        }
    } else {
        return false;
    }

    let need_loader_hooks = STEAM_BRIDGE_PATH_UTF16.get().is_some()
        || EOS_BRIDGE_PATH_UTF16.get().is_some()
        || FILE_REDIRECTS.get().is_some_and(|v| !v.is_empty());

    let mut loader_hits = 0usize;
    if need_loader_hooks {
        if patch_iat_slot(
            module_base,
            is_loader_dll,
            "LoadLibraryA",
            hooked_load_library_a as *const () as usize,
        ) {
            loader_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_loader_dll,
            "LoadLibraryW",
            hooked_load_library_w as *const () as usize,
        ) {
            loader_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_loader_dll,
            "LoadLibraryExA",
            hooked_load_library_ex_a as *const () as usize,
        ) {
            loader_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_loader_dll,
            "LoadLibraryExW",
            hooked_load_library_ex_w as *const () as usize,
        ) {
            loader_hits += 1;
        }
    }

    let need_bridge_integrity_hooks =
        STEAM_BRIDGE_PATH_UTF16.get().is_some() || EOS_BRIDGE_PATH_UTF16.get().is_some();

    let mut file_hits = 0usize;
    if FILE_REDIRECTS.get().is_some_and(|v| !v.is_empty()) || need_bridge_integrity_hooks {
        if patch_iat_slot(
            module_base,
            is_file_api_dll,
            "CreateFileW",
            hooked_create_file_w as *const () as usize,
        ) {
            file_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_file_api_dll,
            "CreateFileA",
            hooked_create_file_a as *const () as usize,
        ) {
            file_hits += 1;
        }
    }

    if need_bridge_integrity_hooks {
        if patch_iat_slot(
            module_base,
            is_loader_dll,
            "GetModuleFileNameW",
            hooked_get_module_file_name_w as *const () as usize,
        ) {
            loader_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_loader_dll,
            "GetModuleFileNameA",
            hooked_get_module_file_name_a as *const () as usize,
        ) {
            loader_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_psapi_dll,
            "K32GetModuleFileNameExW",
            hooked_k32_get_module_file_name_ex_w as *const () as usize,
        ) {
            loader_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_psapi_dll,
            "K32GetModuleFileNameExA",
            hooked_k32_get_module_file_name_ex_a as *const () as usize,
        ) {
            loader_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_psapi_dll,
            "GetModuleFileNameExW",
            hooked_psapi_get_module_file_name_ex_w as *const () as usize,
        ) {
            loader_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_psapi_dll,
            "GetModuleFileNameExA",
            hooked_psapi_get_module_file_name_ex_a as *const () as usize,
        ) {
            loader_hits += 1;
        }
        if (LOBBY_FILE_PATH.get().is_some() || JOIN_CMD_FILE_PATH.get().is_some())
            && patch_iat_slot(
                module_base,
                is_loader_dll,
                "GetProcAddress",
                hooked_get_proc_address as *const () as usize,
            )
        {
            loader_hits += 1;
        }
    }

    let mut sock_hits = 0usize;
    if LAN_BROADCAST_TARGETS.get().is_some_and(|v| !v.is_empty()) {
        let is_winsock = |d: &str| d.eq_ignore_ascii_case("ws2_32.dll");
        if patch_iat_slot(
            module_base,
            is_winsock,
            "sendto",
            hooked_sendto as *const () as usize,
        ) {
            sock_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_winsock,
            "WSASendTo",
            hooked_wsasendto as *const () as usize,
        ) {
            sock_hits += 1;
        }
    }

    if loader_hits > 0 || file_hits > 0 || sock_hits > 0 {
        log_bridge(&format!(
            "Patched module '{label}' (base=0x{module_base:x}): loader_hooks={loader_hits}, file_hooks={file_hits}, winsock_hooks={sock_hits}"
        ));
    }
    true
}

unsafe fn resolve_real_apis() {
    let k32_w = to_utf16_nul("kernel32.dll");
    let k32 = GetModuleHandleW(k32_w.as_ptr());
    if k32 != 0 {
        if let Some(f) = GetProcAddress(k32, c"LoadLibraryA".as_ptr() as *const u8) {
            ORIG_LOAD_LIBRARY_A.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(k32, c"LoadLibraryW".as_ptr() as *const u8) {
            ORIG_LOAD_LIBRARY_W.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(k32, c"LoadLibraryExA".as_ptr() as *const u8) {
            ORIG_LOAD_LIBRARY_EX_A.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(k32, c"LoadLibraryExW".as_ptr() as *const u8) {
            ORIG_LOAD_LIBRARY_EX_W.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(k32, c"CreateFileW".as_ptr() as *const u8) {
            ORIG_CREATE_FILE_W.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(k32, c"CreateFileA".as_ptr() as *const u8) {
            ORIG_CREATE_FILE_A.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(k32, c"GetModuleFileNameW".as_ptr() as *const u8) {
            ORIG_GET_MODULE_FILE_NAME_W.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(k32, c"GetModuleFileNameA".as_ptr() as *const u8) {
            ORIG_GET_MODULE_FILE_NAME_A.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(k32, c"K32GetModuleFileNameExW".as_ptr() as *const u8) {
            ORIG_K32_GET_MODULE_FILE_NAME_EX_W.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(k32, c"K32GetModuleFileNameExA".as_ptr() as *const u8) {
            ORIG_K32_GET_MODULE_FILE_NAME_EX_A.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(k32, c"GetProcAddress".as_ptr() as *const u8) {
            ORIG_GET_PROC_ADDRESS.store(f as usize, Ordering::Release);
        }
    }

    let psapi_w = to_utf16_nul("psapi.dll");
    let mut psapi = GetModuleHandleW(psapi_w.as_ptr());
    if psapi == 0 {
        psapi = LoadLibraryW(psapi_w.as_ptr());
    }
    if psapi != 0 {
        if let Some(f) = GetProcAddress(psapi, c"GetModuleFileNameExW".as_ptr() as *const u8) {
            ORIG_PSAPI_GET_MODULE_FILE_NAME_EX_W.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(psapi, c"GetModuleFileNameExA".as_ptr() as *const u8) {
            ORIG_PSAPI_GET_MODULE_FILE_NAME_EX_A.store(f as usize, Ordering::Release);
        }
    }

    let ws2_w = to_utf16_nul("ws2_32.dll");
    let mut ws2 = GetModuleHandleW(ws2_w.as_ptr());
    if ws2 == 0 {
        ws2 = LoadLibraryW(ws2_w.as_ptr());
    }
    if ws2 != 0 {
        if let Some(f) = GetProcAddress(ws2, c"sendto".as_ptr() as *const u8) {
            ORIG_SENDTO.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(ws2, c"WSASendTo".as_ptr() as *const u8) {
            ORIG_WSASENDTO.store(f as usize, Ordering::Release);
        }
    }
}

unsafe fn patch_all_loaded_modules() {
    let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, GetCurrentProcessId());
    if snap == INVALID_HANDLE_VALUE || snap == 0 {
        let exe_base = GetModuleHandleW(std::ptr::null()) as usize;
        if exe_base != 0 {
            patch_module_if_needed(exe_base, "main_exe");
        }
        return;
    }

    let mut entry: MODULEENTRY32W = std::mem::zeroed();
    entry.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
    let mut ok = Module32FirstW(snap, &mut entry);
    while ok != 0 {
        let end = entry
            .szExePath
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(entry.szExePath.len());
        let mod_path = String::from_utf16_lossy(&entry.szExePath[..end]);
        let norm = normalize_windows_path(&mod_path);
        if should_patch_module_path(&norm) && !entry.modBaseAddr.is_null() {
            patch_module_if_needed(entry.modBaseAddr as usize, &mod_path);
        }
        ok = Module32NextW(snap, &mut entry);
    }
    CloseHandle(snap);
}

/// Synchronously initializes IAT hooks across all non-system loaded modules.
/// Called by the launcher injector before resuming the main thread so Unity/Unreal
/// runtimes loaded later inherit Steamworks redirection and LAN broadcast fixes.
///
unsafe fn signal_init_event() {
    let Ok(event_name) = std::env::var("LOCALMULTI_INIT_EVENT") else {
        return;
    };
    let trimmed = event_name.trim();
    if trimmed.is_empty() {
        return;
    }
    let name_w = to_utf16_nul(trimmed);
    let handle = OpenEventW(EVENT_MODIFY_STATE, 0, name_w.as_ptr());
    if handle != 0 && handle != INVALID_HANDLE_VALUE {
        let _ = SetEvent(handle);
        let _ = CloseHandle(handle);
    }
}

struct InitEventGuard;
impl Drop for InitEventGuard {
    fn drop(&mut self) {
        // SAFETY: Best-effort signaling of the launcher's named Win32 event handle.
        unsafe {
            signal_init_event();
        }
    }
}

/// # Safety
/// Must be invoked inside the target Windows process outside the OS loader lock.
#[no_mangle]
pub unsafe extern "system" fn localmulti_bridge_init(_param: *mut c_void) -> u32 {
    let _event_guard = InitEventGuard;
    if INIT_DONE.swap(true, Ordering::AcqRel) {
        return 0;
    }

    if let Ok(log_path) = std::env::var("LOCALMULTI_BRIDGE_LOG") {
        rotate_log_if_oversized(
            Path::new(&log_path),
            BRIDGE_LOG_MAX_BYTES,
            BRIDGE_LOG_KEEP_BYTES,
        );
        let _ = BRIDGE_LOG_PATH.set(Mutex::new(log_path));
    }
    if let Ok(lobby_file) = std::env::var("LOCALMULTI_LOBBY_FILE") {
        let trimmed = lobby_file.trim();
        if !trimmed.is_empty() {
            let _ = LOBBY_FILE_PATH.set(trimmed.to_string());
        }
    }
    if let Ok(join_cmd_file) = std::env::var("LOCALMULTI_JOIN_CMD_FILE") {
        let trimmed = join_cmd_file.trim();
        if !trimmed.is_empty() {
            let _ = JOIN_CMD_FILE_PATH.set(trimmed.to_string());
        }
    }
    if let Ok(game_dir) = std::env::var("LOCALMULTI_GAME_DIR") {
        let mut norm = normalize_windows_path(&game_dir);
        if !norm.is_empty() {
            if !norm.ends_with('\\') {
                norm.push('\\');
            }
            let _ = GAME_DIR_PREFIX_NORM.set(norm);
        }
    }
    let mut allowed_extra = Vec::new();
    if let Ok(loader_dll) = std::env::var("LOCALMULTI_LOADER_DLL") {
        let norm = normalize_windows_path(&loader_dll);
        if !norm.is_empty() {
            allowed_extra.push(norm);
        }
    }
    if let Ok(native_mods) = std::env::var("LOCALMULTI_NATIVE_MODS") {
        for mod_path in parse_native_mods_list(&native_mods) {
            let norm = normalize_windows_path(&mod_path);
            if !norm.is_empty() {
                allowed_extra.push(norm);
            }
        }
    }
    if !allowed_extra.is_empty() {
        let _ = ALLOWED_EXTRA_MODULE_NORMS.set(allowed_extra);
    }
    log_bridge("Bridge synchronous init started (Zero-Overwrite)");

    resolve_real_apis();

    if let Ok(steam_bridge) = std::env::var("LOCALMULTI_STEAM_BRIDGE_DLL") {
        let p = Path::new(&steam_bridge);
        if p.is_file()
            && fs::symlink_metadata(p)
                .map(|m| !m.file_type().is_symlink())
                .unwrap_or(false)
        {
            let _ = STEAM_BRIDGE_PATH_UTF16.set(to_utf16_nul(&steam_bridge));
            let _ = STEAM_BRIDGE_PATH_NORM.set(normalize_windows_path(&steam_bridge));
            log_bridge(&format!("Steam bridge DLL configured: {steam_bridge}"));
        } else {
            log_bridge(&format!(
                "Steam bridge DLL path invalid or missing: {steam_bridge}"
            ));
        }
    }

    if let Ok(orig_steam) = std::env::var("LOCALMULTI_ORIG_STEAM_DLL") {
        let p = Path::new(&orig_steam);
        if p.is_file() {
            let clean = orig_steam.replace('/', "\\");
            let _ = ORIG_STEAM_DLL_PATH.set(clean.clone());
            let _ = ORIG_STEAM_DLL_UTF16.set(to_utf16_nul(&clean));
            log_bridge(&format!(
                "Original Steam DLL virtualized path configured: {clean}"
            ));
        }
    }

    if let Ok(eos_bridge) = std::env::var("LOCALMULTI_EOS_BRIDGE_DLL") {
        let p = Path::new(&eos_bridge);
        if p.is_file()
            && fs::symlink_metadata(p)
                .map(|m| !m.file_type().is_symlink())
                .unwrap_or(false)
        {
            let _ = EOS_BRIDGE_PATH_UTF16.set(to_utf16_nul(&eos_bridge));
            let _ = EOS_BRIDGE_PATH_NORM.set(normalize_windows_path(&eos_bridge));
            log_bridge(&format!("EOS bridge DLL configured: {eos_bridge}"));
        } else {
            log_bridge(&format!(
                "EOS bridge DLL path invalid or missing: {eos_bridge}"
            ));
        }
    }

    if let Ok(orig_eos) = std::env::var("LOCALMULTI_ORIG_EOS_DLL") {
        let p = Path::new(&orig_eos);
        if p.is_file() {
            let clean = orig_eos.replace('/', "\\");
            let _ = ORIG_EOS_DLL_PATH.set(clean.clone());
            let _ = ORIG_EOS_DLL_UTF16.set(to_utf16_nul(&clean));
            log_bridge(&format!(
                "Original EOS DLL virtualized path configured: {clean}"
            ));
        }
    }

    let targets = std::env::var("LOCALMULTI_LAN_BROADCAST_TARGETS")
        .ok()
        .map(|raw| parse_broadcast_targets(&raw))
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var("LOCALMULTI_LAN_HOST_IP")
                .ok()
                .map(|raw| parse_broadcast_targets(&raw))
                .filter(|v| !v.is_empty())
        })
        .unwrap_or_default();

    if !targets.is_empty() {
        log_bridge(&format!(
            "Configured {} LAN broadcast redirect target(s)",
            targets.len()
        ));
        let _ = LAN_BROADCAST_TARGETS.set(targets);
    }

    if let Ok(raw_redirects) = std::env::var("LOCALMULTI_FILE_REDIRECTS") {
        let mut validated = Vec::new();
        for (name_lower, target_path) in parse_file_redirects(&raw_redirects) {
            let p = Path::new(&target_path);
            if p.is_file()
                && fs::symlink_metadata(p)
                    .map(|m| !m.file_type().is_symlink())
                    .unwrap_or(false)
            {
                log_bridge(&format!(
                    "Configured file redirect: {name_lower} -> {target_path}"
                ));
                validated.push((name_lower, to_utf16_nul(&target_path)));
            }
        }
        if !validated.is_empty() {
            let _ = FILE_REDIRECTS.set(validated);
        }
    }

    patch_all_loaded_modules();

    if let Ok(loader_dll) = std::env::var("LOCALMULTI_LOADER_DLL") {
        let p = Path::new(&loader_dll);
        if p.is_file()
            && fs::symlink_metadata(p)
                .map(|m| !m.file_type().is_symlink())
                .unwrap_or(false)
        {
            log_bridge(&format!(
                "Loading isolated Zero-Overwrite mod loader: {loader_dll}"
            ));
            let w = to_utf16_nul(&loader_dll);
            let hmod = LoadLibraryExW(w.as_ptr(), 0, LOAD_WITH_ALTERED_SEARCH_PATH);
            if hmod == 0 {
                log_bridge(&format!("Failed to load isolated mod loader: {loader_dll}"));
            } else {
                patch_newly_loaded_module(hmod);
            }
        }
    }

    if let Ok(native_mods) = std::env::var("LOCALMULTI_NATIVE_MODS") {
        for mod_path in parse_native_mods_list(&native_mods) {
            let p = Path::new(&mod_path);
            if p.is_file()
                && fs::symlink_metadata(p)
                    .map(|m| !m.file_type().is_symlink())
                    .unwrap_or(false)
            {
                log_bridge(&format!("Loading Zero-Overwrite native mod: {mod_path}"));
                let w = to_utf16_nul(&mod_path);
                let hmod = LoadLibraryExW(w.as_ptr(), 0, LOAD_WITH_ALTERED_SEARCH_PATH);
                if hmod == 0 {
                    log_bridge(&format!("Failed to load native mod: {mod_path}"));
                } else {
                    patch_newly_loaded_module(hmod);
                }
            }
        }
    }

    log_bridge(&format!(
        "Bridge synchronous init finished on tid={}",
        GetCurrentThreadId()
    ));

    0
}

/// Early Bird APC entry point executed on the game's real main thread before `WinMain`.
///
/// # Safety
/// Invoked by Windows APC delivery outside the loader lock on the target process main thread.
#[no_mangle]
pub unsafe extern "system" fn localmulti_bridge_init_apc(param: usize) {
    let _ = localmulti_bridge_init(param as *mut c_void);
}

const APC_ENV_NAME_UTF16: [u16; 20] = [
    b'L' as u16,
    b'O' as u16,
    b'C' as u16,
    b'A' as u16,
    b'L' as u16,
    b'M' as u16,
    b'U' as u16,
    b'L' as u16,
    b'T' as u16,
    b'I' as u16,
    b'_' as u16,
    b'A' as u16,
    b'P' as u16,
    b'C' as u16,
    b'_' as u16,
    b'I' as u16,
    b'N' as u16,
    b'I' as u16,
    b'T' as u16,
    0,
];

/// # Safety
/// Standard Windows DLL entry point invoked by the OS loader; when Early Bird APC mode
/// is requested (`LOCALMULTI_APC_INIT=1`), queues `localmulti_bridge_init_apc` on the
/// current (main) thread and returns immediately without allocating or acquiring locks.
#[no_mangle]
pub unsafe extern "system" fn DllMain(
    _hinst_dll: HINSTANCE,
    fdw_reason: u32,
    _lpv_reserved: *mut c_void,
) -> BOOL {
    if fdw_reason == DLL_PROCESS_ATTACH {
        let mut buf = [0u16; 8];
        let len = GetEnvironmentVariableW(
            APC_ENV_NAME_UTF16.as_ptr(),
            buf.as_mut_ptr(),
            buf.len() as u32,
        );
        if len > 0 && buf[0] == b'1' as u16 {
            let _ = QueueUserAPC(Some(localmulti_bridge_init_apc), GetCurrentThread(), 0);
        }
    }
    TRUE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_steam_redirect_and_system_paths() {
        assert!(should_redirect_steam_dll(
            r"Love Locks_Data\Plugins\x86_64\steam_api64.dll"
        ));
        assert!(should_redirect_steam_dll("STEAM_API.DLL"));
        assert!(!should_redirect_steam_dll("UnityPlayer.dll"));

        assert!(should_redirect_eos_dll(
            r"Solarpunk\Binaries\Win64\RedpointEOS\EOSSDK-Win64-Shipping.dll"
        ));
        assert!(should_redirect_eos_dll("EOSSDK-Win32-Shipping.dll"));
        assert!(!should_redirect_eos_dll("steam_api64.dll"));

        assert!(is_system_module_path(r"c:\windows\system32\kernel32.dll"));
        assert!(is_system_module_path(r"c:\tools\localmulti_bridge.dll"));
        assert!(!is_system_module_path(r"c:\games\game\unityplayer.dll"));

        let prefix = Some(r"c:\games\carrot planet\");
        assert!(!should_skip_module_for_patching(
            r"c:\games\carrot planet\gameassembly.dll",
            prefix
        ));
        assert!(should_skip_module_for_patching(
            r"c:\games\carrot planet\d3d12\d3d12core.dll",
            prefix
        ));
        assert!(should_skip_module_for_patching(
            r"c:\games\carrot planet\dstorage.dll",
            prefix
        ));
        assert!(should_skip_module_for_patching(
            r"c:\programdata\microsoft\windows defender\platform\1.0\mpoav.dll",
            prefix
        ));
        assert!(should_skip_module_for_patching(
            r"c:\program files (x86)\steam\gameoverlayrenderer64.dll",
            prefix
        ));
    }

    #[test]
    fn parses_broadcast_targets_with_dedup_and_filtering() {
        let targets =
            parse_broadcast_targets("127.0.0.1, 0.0.0.0, 255.255.255.255, 10.10.0.2, 127.0.0.1");
        assert_eq!(targets.len(), 2);
        assert_eq!(targets[0], u32::from(Ipv4Addr::new(127, 0, 0, 1)).to_be());
        assert_eq!(targets[1], u32::from(Ipv4Addr::new(10, 10, 0, 2)).to_be());
    }

    #[test]
    fn parses_and_matches_file_redirects() {
        let parsed =
            parse_file_redirects("Assembly-CSharp.dll=C:\\Data\\Assembly-CSharp.dll; ; bad_entry");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, "assembly-csharp.dll");
        assert_eq!(parsed[0].1, r"C:\Data\Assembly-CSharp.dll");

        assert!(match_file_redirect_name(
            r"Love Locks_Data\Managed\Assembly-CSharp.dll",
            "assembly-csharp.dll"
        ));
        assert!(!match_file_redirect_name(
            r"Love Locks_Data\Managed\UnityEngine.dll",
            "assembly-csharp.dll"
        ));
    }

    #[test]
    fn parses_native_mods_list_safely() {
        let list =
            parse_native_mods_list(r"C:\Data\ModA.dll; ; C:\Data\ModB.asi; c:\data\moda.dll");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0], r"C:\Data\ModA.dll");
        assert_eq!(list[1], r"C:\Data\ModB.asi");
    }

    #[test]
    fn normalizes_and_matches_windows_paths_for_integrity_virtualization() {
        let norm = normalize_windows_path(
            r"\\?\C:/Users/Public/AppData/Local/LocalMulti/runtime/abc/steam_api64.dll",
        );
        assert_eq!(
            norm,
            r"c:\users\public\appdata\local\localmulti\runtime\abc\steam_api64.dll"
        );
        assert!(match_normalized_path(
            r"C:\Users\Public\AppData\Local\LocalMulti\runtime\abc\STEAM_API64.DLL",
            &norm
        ));
        assert!(!match_normalized_path(
            r"C:\Games\Echo Mates\Echo Mates_Data\Plugins\x86_64\steam_api64.dll",
            &norm
        ));
        assert!(is_psapi_dll("psapi.dll"));
        assert!(is_psapi_dll("api-ms-win-core-psapi-l1-1-0.dll"));
        assert!(is_psapi_dll("KERNEL32.DLL"));
        assert!(!is_psapi_dll("ws2_32.dll"));
    }

    #[test]
    fn copies_virtualized_module_filenames_with_truncation_semantics() {
        let path_str = r"C:\Games\Echo Mates\steam_api64.dll";
        let utf16 = to_utf16_nul(path_str);

        let mut wide_full = vec![0u16; 64];
        let written = unsafe {
            copy_utf16_path_to_buf(&utf16, wide_full.as_mut_ptr(), wide_full.len() as u32)
        };
        assert_eq!(written as usize, path_str.len());
        assert_eq!(
            String::from_utf16_lossy(&wide_full[..written as usize]),
            path_str
        );
        assert_eq!(wide_full[written as usize], 0);

        let mut wide_small = vec![0u16; 8];
        let trunc = unsafe {
            copy_utf16_path_to_buf(&utf16, wide_small.as_mut_ptr(), wide_small.len() as u32)
        };
        assert_eq!(trunc, 8);
        assert_eq!(wide_small[7], 0);

        let mut ansi_full = vec![0u8; 64];
        let ansi_written = unsafe {
            copy_ansi_path_to_buf(path_str, ansi_full.as_mut_ptr(), ansi_full.len() as u32)
        };
        assert_eq!(ansi_written as usize, path_str.len());
        assert_eq!(&ansi_full[..ansi_written as usize], path_str.as_bytes());
        assert_eq!(ansi_full[ansi_written as usize], 0);
    }

    #[test]
    fn validates_steam_lobby_ids_by_csteamid_bit_layout() {
        // Standard Steamworks lobby CSteamID: Universe=1, Type=Chat(8), Instance=Lobby(0x00040000)
        let valid_lobby: u64 = 0x0186_0000_0001_2345; // 109775240967234373
        let valid_lobby_2: u64 = 0x0184_0000_0000_0001;
        let user_steam_id: u64 = 76561198000000000; // Universe=1, Type=Individual(1)
        assert!(is_valid_steam_lobby_id(valid_lobby));
        assert!(is_valid_steam_lobby_id(valid_lobby_2));
        assert!(!is_valid_steam_lobby_id(user_steam_id));
        assert!(!is_valid_steam_lobby_id(0));
        assert!(!is_valid_steam_lobby_id(0x0186_0000_0000_0000));
    }

    #[test]
    fn validates_manual_dispatch_join_payload_abi_and_parser() {
        assert_eq!(std::mem::size_of::<SteamCallbackMsg>(), 24);
        assert_eq!(std::mem::size_of::<JoinLobbyPayloadBuf>(), 16);
        assert_eq!(
            parse_join_cmd_contents("109775240967234373"),
            Some((109775240967234373, 0))
        );
        assert_eq!(
            parse_join_cmd_contents("109775240967234373,76561198000000001\n"),
            Some((109775240967234373, 76561198000000001))
        );
        assert_eq!(parse_join_cmd_contents("76561198000000000"), None);
        assert_eq!(parse_join_cmd_contents(""), None);
    }

    #[test]
    fn rotates_oversized_bridge_log_at_line_boundary() {
        let dir = std::env::temp_dir().join(format!("localmulti_logrot_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bridge.log");

        // Small file untouched
        fs::write(&path, "line1\nline2\n").unwrap();
        rotate_log_if_oversized(&path, 1024, 256);
        assert_eq!(fs::read_to_string(&path).unwrap(), "line1\nline2\n");

        // Oversized file trimmed cleanly to line boundary <= keep_bytes
        let mut big = String::new();
        for i in 0..200 {
            big.push_str(&format!("[pid=1] entry-{i:04}-payload\n"));
        }
        fs::write(&path, &big).unwrap();
        rotate_log_if_oversized(&path, 500, 200);
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.len() <= 200);
        assert!(after.starts_with("[pid=1] entry-"));
        assert!(after.ends_with("entry-0199-payload\n"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatches_lobby_join_to_classic_ccallback_base() {
        static CALL_COUNT: AtomicU32 = AtomicU32::new(0);
        static GOT_LOBBY: AtomicU64 = AtomicU64::new(0);
        static GOT_FRIEND: AtomicU64 = AtomicU64::new(0);

        unsafe extern "system" fn stub_run_call_result(
            _this: *mut CCallbackBase,
            _param: *mut c_void,
            _io_fail: u8,
            _api_call: u64,
        ) {
        }
        unsafe extern "system" fn stub_run(_this: *mut CCallbackBase, param: *mut c_void) {
            let p = &*(param as *const JoinLobbyPayloadBuf);
            GOT_LOBBY.store(p.steam_id_lobby.load(Ordering::Acquire), Ordering::Release);
            GOT_FRIEND.store(p.steam_id_friend.load(Ordering::Acquire), Ordering::Release);
            CALL_COUNT.fetch_add(1, Ordering::AcqRel);
        }
        unsafe extern "system" fn stub_size(_this: *mut CCallbackBase) -> i32 {
            16
        }
        unsafe extern "system" fn stub_wrong_size(_this: *mut CCallbackBase) -> i32 {
            8
        }

        let vtable_ok = CCallbackBaseVTable {
            run_call_result: stub_run_call_result,
            run: stub_run,
            get_callback_size_bytes: stub_size,
        };
        let vtable_bad = CCallbackBaseVTable {
            run_call_result: stub_run_call_result,
            run: stub_run,
            get_callback_size_bytes: stub_wrong_size,
        };
        let cb_ok = CCallbackBase {
            vtable: &vtable_ok,
            m_n_callback_flags: 0,
            m_i_callback: K_I_CALLBACK_GAME_LOBBY_JOIN_REQUESTED,
        };
        let cb_bad = CCallbackBase {
            vtable: &vtable_bad,
            m_n_callback_flags: 0,
            m_i_callback: K_I_CALLBACK_GAME_LOBBY_JOIN_REQUESTED,
        };

        assert_eq!(std::mem::size_of::<CCallbackBaseVTable>(), 24);
        assert_eq!(std::mem::size_of::<CCallbackBase>(), 16);

        let count = unsafe {
            dispatch_lobby_join_to_callbacks(
                &[
                    (&cb_bad as *const CCallbackBase) as usize,
                    (&cb_ok as *const CCallbackBase) as usize,
                ],
                109775240967234373,
                76561198000000001,
            )
        };
        assert_eq!(count, 1);
        assert_eq!(CALL_COUNT.load(Ordering::Acquire), 1);
        assert_eq!(GOT_LOBBY.load(Ordering::Acquire), 109775240967234373);
        assert_eq!(GOT_FRIEND.load(Ordering::Acquire), 76561198000000001);
    }
}
