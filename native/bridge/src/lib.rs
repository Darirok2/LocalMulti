#![cfg(windows)]

pub mod iat;

use std::collections::{HashMap, HashSet};
use std::ffi::{c_void, CStr};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering,
};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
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
static ORIG_GETADDRINFO: AtomicUsize = AtomicUsize::new(0);
static ORIG_GETADDRINFO_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_CONNECT: AtomicUsize = AtomicUsize::new(0);
static DNS_REDIRECT_RULES: OnceLock<Vec<(String, String)>> = OnceLock::new();
static TCP_PORT_REDIRECTS: OnceLock<HashMap<u16, u16>> = OnceLock::new();
static LOGGED_DNS_REDIRECTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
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
static ORIG_STEAM_ACTIVATE_OVERLAY: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_ACTIVATE_OVERLAY_TO_USER: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_IS_OVERLAY_ENABLED: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_SET_ACHIEVEMENT: AtomicUsize = AtomicUsize::new(0);
static ORIG_STEAM_INDICATE_ACHIEVEMENT_PROGRESS: AtomicUsize = AtomicUsize::new(0);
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
static MANUAL_WORKSHOP_DL_QUEUE: OnceLock<Mutex<std::collections::VecDeque<(u32, u64, i32)>>> =
    OnceLock::new();
static MANUAL_WORKSHOP_INST_QUEUE: OnceLock<Mutex<std::collections::VecDeque<(u32, u64)>>> =
    OnceLock::new();
static MANUAL_WORKSHOP_DL_PAYLOAD: OnceLock<Mutex<[u8; 24]>> = OnceLock::new();
static MANUAL_WORKSHOP_INST_PAYLOAD: OnceLock<Mutex<[u8; 16]>> = OnceLock::new();
static EOS_BRIDGE_HMODULE: AtomicUsize = AtomicUsize::new(0);
static LOGGED_STEAM_REDIRECT: AtomicBool = AtomicBool::new(false);
static LOGGED_EOS_REDIRECT: AtomicBool = AtomicBool::new(false);
static LAST_CAPTURED_LOBBY_ID: AtomicU64 = AtomicU64::new(0);
static LAST_STEAM_USER_HANDLE: AtomicI32 = AtomicI32::new(1);
static SYNTHETIC_CALLBACK_PIPE: AtomicI32 = AtomicI32::new(0);
static JOIN_POLL_COUNTER: AtomicU32 = AtomicU32::new(0);
static OVERLAY_POLL_COUNTER: AtomicU32 = AtomicU32::new(0);
static EXTERNAL_OVERLAY_ENABLED: AtomicBool = AtomicBool::new(false);

/// ABI-compatible layout of Steamworks `GameOverlayActivated_t` (k_iCallback = 331, 1 byte).
#[repr(C)]
struct OverlayActivatedPayloadBuf {
    active: AtomicU8,
}

static OVERLAY_PAYLOAD_BUF: OverlayActivatedPayloadBuf = OverlayActivatedPayloadBuf {
    active: AtomicU8::new(0),
};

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

const K_I_CALLBACK_GAME_OVERLAY_ACTIVATED: i32 = 331;
const K_I_CALLBACK_GAME_LOBBY_JOIN_REQUESTED: i32 = 333;
const K_I_CALLBACK_LOBBY_ENTER: i32 = 504;
const K_I_CALLBACK_LOBBY_DATA_UPDATE: i32 = 505;
const K_I_CALLBACK_ITEM_INSTALLED: i32 = 3405;
const K_I_CALLBACK_DOWNLOAD_ITEM_RESULT: i32 = 3406;
const K_I_CALLBACK_USER_SUBSCRIBED_ITEMS_LIST_CHANGED: i32 = 3418;
const LOBBY_CALLBACK_STRUCT_SIZE: i32 = 24;
const OVERLAY_EVENTS_MAX_BYTES: u64 = 512 * 1024;

/// Empirically verified ABI layout of Steamworks `DownloadItemResult_t` (24 bytes).
#[repr(C)]
struct DownloadItemResultPayload {
    m_un_app_id: u32,
    _pad0: u32,
    m_n_published_file_id: u64,
    m_e_result: i32,
    _pad1: u32,
}

/// Empirically verified ABI layout of Steamworks `ItemInstalled_t` (32 bytes on SDK 1.59+).
#[repr(C)]
struct ItemInstalledPayload {
    m_un_app_id: u32,
    _pad0: u32,
    m_n_published_file_id: u64,
    m_h_legacy_content: u64,
    m_un_manifest_id: u64,
}

/// ABI layout of Steamworks `UserSubscribedItemsListChanged_t` (4 bytes).
#[repr(C)]
struct UserSubscribedItemsListChangedPayload {
    m_n_app_id: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveWorkshopEntry {
    pub workshop_id: u64,
    pub ready: bool,
    pub size_bytes: u64,
    pub time_updated: u32,
    pub downloaded_bytes: u64,
    pub path: String,
}

struct LiveWorkshopCache {
    last_check: Instant,
    last_len: u64,
    last_mtime_secs: u64,
    entries: HashMap<u64, LiveWorkshopEntry>,
}

type FnSteamFindOrCreateUserInterface = unsafe extern "system" fn(i32, *const u8) -> *mut c_void;
type FnUgcGetNumSubscribedItems = unsafe extern "system" fn(*mut c_void, u8) -> u32;
type FnUgcGetSubscribedItems = unsafe extern "system" fn(*mut c_void, *mut u64, u32, u8) -> u32;
type FnUgcGetItemState = unsafe extern "system" fn(*mut c_void, u64) -> u32;
type FnUgcGetItemInstallInfo =
    unsafe extern "system" fn(*mut c_void, u64, *mut u64, *mut u8, u32, *mut u32) -> u8;
type FnUgcGetItemDownloadInfo =
    unsafe extern "system" fn(*mut c_void, u64, *mut u64, *mut u64) -> u8;
type FnUgcDownloadItem = unsafe extern "system" fn(*mut c_void, u64, u8) -> u8;
type FnUgcSubscribeItem = unsafe extern "system" fn(*mut c_void, u64) -> u64;

static WORKSHOP_LIVE_FILE_PATH: OnceLock<String> = OnceLock::new();
static WORKSHOP_PRIORITY_FILE_PATH: OnceLock<String> = OnceLock::new();
static STEAM_APP_ID_U32: AtomicU32 = AtomicU32::new(0);
static ORIG_FIND_OR_CREATE_USER_INTERFACE: AtomicUsize = AtomicUsize::new(0);
static UGC_VTABLE_HOOKED: AtomicBool = AtomicBool::new(false);
static ORIG_UGC_GET_NUM_SUBSCRIBED: AtomicUsize = AtomicUsize::new(0);
static ORIG_UGC_GET_SUBSCRIBED: AtomicUsize = AtomicUsize::new(0);
static ORIG_UGC_GET_ITEM_STATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_UGC_GET_ITEM_INSTALL_INFO: AtomicUsize = AtomicUsize::new(0);
static ORIG_UGC_GET_ITEM_DOWNLOAD_INFO: AtomicUsize = AtomicUsize::new(0);
static ORIG_UGC_DOWNLOAD_ITEM: AtomicUsize = AtomicUsize::new(0);
static ORIG_UGC_SUBSCRIBE_ITEM: AtomicUsize = AtomicUsize::new(0);
static REGISTERED_DOWNLOAD_ITEM_CALLBACKS: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
static REGISTERED_ITEM_INSTALLED_CALLBACKS: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
static REGISTERED_SUBSCRIBED_LIST_CHANGED_CALLBACKS: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
static LOGGED_DOWNLOAD_ITEM_LISTENER: AtomicBool = AtomicBool::new(false);
static LOGGED_ITEM_INSTALLED_LISTENER: AtomicBool = AtomicBool::new(false);
static LOGGED_SUBSCRIBED_LIST_CHANGED_LISTENER: AtomicBool = AtomicBool::new(false);
static LOGGED_UGC_FIRST_SUBSCRIBED: AtomicBool = AtomicBool::new(false);
static LOGGED_UGC_FIRST_INSTALL_INFO: AtomicBool = AtomicBool::new(false);
static KNOWN_READY_WORKSHOP_IDS: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();
static KNOWN_READY_INITIALIZED: AtomicBool = AtomicBool::new(false);
static LIVE_WORKSHOP_CACHE: OnceLock<Mutex<LiveWorkshopCache>> = OnceLock::new();
static PENDING_LIVE_DOWNLOADS: OnceLock<Mutex<HashMap<u64, Instant>>> = OnceLock::new();
static READY_DOWNLOAD_RESULTS: OnceLock<Mutex<Vec<(u64, i32)>>> = OnceLock::new();
static READY_ITEM_INSTALLED_QUEUE: OnceLock<Mutex<Vec<u64>>> = OnceLock::new();

pub fn parse_live_workshop_tsv(raw: &str) -> HashMap<u64, LiveWorkshopEntry> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let mut parts = line.splitn(6, '\t');
        let Some(id_s) = parts.next() else {
            continue;
        };
        let Some(state_s) = parts.next() else {
            continue;
        };
        let Some(size_s) = parts.next() else {
            continue;
        };
        let Some(ts_s) = parts.next() else {
            continue;
        };
        let Some(dl_s) = parts.next() else {
            continue;
        };
        let path_s = parts.next().unwrap_or("").trim();
        let Ok(workshop_id) = id_s.trim().parse::<u64>() else {
            continue;
        };
        if workshop_id == 0 {
            continue;
        }
        let ready = state_s.trim() == "ready" && !path_s.is_empty();
        let size_bytes = size_s.trim().parse::<u64>().unwrap_or(0);
        let time_updated = ts_s.trim().parse::<u64>().unwrap_or(0) as u32;
        let downloaded_bytes = dl_s.trim().parse::<u64>().unwrap_or(0);
        map.insert(
            workshop_id,
            LiveWorkshopEntry {
                workshop_id,
                ready,
                size_bytes,
                time_updated,
                downloaded_bytes,
                path: path_s.to_string(),
            },
        );
    }
    map
}

fn with_live_workshop_entries<R>(
    force: bool,
    f: impl FnOnce(&HashMap<u64, LiveWorkshopEntry>) -> R,
) -> R {
    let lock = LIVE_WORKSHOP_CACHE.get_or_init(|| {
        Mutex::new(LiveWorkshopCache {
            last_check: Instant::now() - Duration::from_secs(10),
            last_len: u64::MAX,
            last_mtime_secs: u64::MAX,
            entries: HashMap::new(),
        })
    });
    let mut cache = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(live_path) = WORKSHOP_LIVE_FILE_PATH.get() {
        let should_check = force || cache.last_check.elapsed() >= Duration::from_millis(250);
        if should_check {
            cache.last_check = Instant::now();
            if let Ok(meta) = fs::metadata(live_path) {
                let len = meta.len();
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                if force || len != cache.last_len || mtime != cache.last_mtime_secs {
                    if let Ok(text) = fs::read_to_string(live_path) {
                        cache.entries = parse_live_workshop_tsv(&text);
                        cache.last_len = len;
                        cache.last_mtime_secs = mtime;
                    }
                }
            }
        }
    }
    f(&cache.entries)
}

fn write_priority_workshop_request(item_id: u64) {
    if let Some(prio_path) = WORKSHOP_PRIORITY_FILE_PATH.get() {
        let _ = fs::write(prio_path, format!("{item_id}\n"));
    }
}

fn windows_short_path_ascii(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    if raw.is_ascii() {
        return Some(raw.to_string());
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let wide: Vec<u16> = std::ffi::OsStr::new(raw)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let needed = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u16; needed as usize];
        let written =
            unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if written == 0 || (written as usize) >= buf.len() {
            return None;
        }
        let short = String::from_utf16_lossy(&buf[..written as usize]);
        if !short.is_empty() && short.is_ascii() {
            return Some(short);
        }
    }
    None
}

unsafe fn dispatch_item_installed_to_callbacks(
    callbacks: &[usize],
    app_id: u32,
    file_id: u64,
) -> usize {
    let mut payload = ItemInstalledPayload {
        m_un_app_id: app_id,
        _pad0: 0,
        m_n_published_file_id: file_id,
        m_h_legacy_content: 0,
        m_un_manifest_id: 0,
    };
    let payload_ptr = (&mut payload as *mut ItemInstalledPayload) as *mut c_void;
    let mut dispatched = 0usize;
    for &addr in callbacks {
        let still_registered = REGISTERED_ITEM_INSTALLED_CALLBACKS
            .get()
            .and_then(|l| l.lock().ok())
            .is_some_and(|v| v.contains(&addr));
        if !still_registered
            || addr == 0
            || !is_readable_range(addr, std::mem::size_of::<CCallbackBase>())
        {
            continue;
        }
        let cb = addr as *mut CCallbackBase;
        if (*cb).m_i_callback != K_I_CALLBACK_ITEM_INSTALLED {
            continue;
        }
        let vtable = (*cb).vtable;
        if vtable.is_null()
            || !is_readable_range(vtable as usize, std::mem::size_of::<CCallbackBaseVTable>())
        {
            continue;
        }
        let size_fn = (*vtable).get_callback_size_bytes as usize;
        let run_fn = (*vtable).run as usize;
        if !is_readable_range(size_fn, 1) || !is_readable_range(run_fn, 1) {
            continue;
        }
        let reported = ((*vtable).get_callback_size_bytes)(cb);
        if reported != 16 && reported != std::mem::size_of::<ItemInstalledPayload>() as i32 {
            continue;
        }
        ((*vtable).run)(cb, payload_ptr);
        dispatched += 1;
    }
    dispatched
}

unsafe fn dispatch_subscribed_list_changed_to_callbacks(callbacks: &[usize], app_id: u32) -> usize {
    let mut payload = UserSubscribedItemsListChangedPayload { m_n_app_id: app_id };
    let expected_size = std::mem::size_of::<UserSubscribedItemsListChangedPayload>() as i32;
    let payload_ptr = (&mut payload as *mut UserSubscribedItemsListChangedPayload) as *mut c_void;
    let mut dispatched = 0usize;
    for &addr in callbacks {
        let still_registered = REGISTERED_SUBSCRIBED_LIST_CHANGED_CALLBACKS
            .get()
            .and_then(|l| l.lock().ok())
            .is_some_and(|v| v.contains(&addr));
        if !still_registered
            || addr == 0
            || !is_readable_range(addr, std::mem::size_of::<CCallbackBase>())
        {
            continue;
        }
        let cb = addr as *mut CCallbackBase;
        if (*cb).m_i_callback != K_I_CALLBACK_USER_SUBSCRIBED_ITEMS_LIST_CHANGED {
            continue;
        }
        let vtable = (*cb).vtable;
        if vtable.is_null()
            || !is_readable_range(vtable as usize, std::mem::size_of::<CCallbackBaseVTable>())
        {
            continue;
        }
        let size_fn = (*vtable).get_callback_size_bytes as usize;
        let run_fn = (*vtable).run as usize;
        if !is_readable_range(size_fn, 1) || !is_readable_range(run_fn, 1) {
            continue;
        }
        if ((*vtable).get_callback_size_bytes)(cb) != expected_size {
            continue;
        }
        ((*vtable).run)(cb, payload_ptr);
        dispatched += 1;
    }
    dispatched
}

unsafe fn dispatch_download_item_result_to_callbacks(
    callbacks: &[usize],
    app_id: u32,
    file_id: u64,
    e_result: i32,
) -> usize {
    let mut payload = DownloadItemResultPayload {
        m_un_app_id: app_id,
        _pad0: 0,
        m_n_published_file_id: file_id,
        m_e_result: e_result,
        _pad1: 0,
    };
    let expected_size = std::mem::size_of::<DownloadItemResultPayload>() as i32;
    let payload_ptr = (&mut payload as *mut DownloadItemResultPayload) as *mut c_void;
    let mut dispatched = 0usize;
    for &addr in callbacks {
        let still_registered = REGISTERED_DOWNLOAD_ITEM_CALLBACKS
            .get()
            .and_then(|l| l.lock().ok())
            .is_some_and(|v| v.contains(&addr));
        if !still_registered
            || addr == 0
            || !is_readable_range(addr, std::mem::size_of::<CCallbackBase>())
        {
            continue;
        }
        let cb = addr as *mut CCallbackBase;
        if (*cb).m_i_callback != K_I_CALLBACK_DOWNLOAD_ITEM_RESULT {
            continue;
        }
        let vtable = (*cb).vtable;
        if vtable.is_null()
            || !is_readable_range(vtable as usize, std::mem::size_of::<CCallbackBaseVTable>())
        {
            continue;
        }
        let size_fn = (*vtable).get_callback_size_bytes as usize;
        let run_fn = (*vtable).run as usize;
        if !is_readable_range(size_fn, 1) || !is_readable_range(run_fn, 1) {
            continue;
        }
        if ((*vtable).get_callback_size_bytes)(cb) != expected_size {
            continue;
        }
        ((*vtable).run)(cb, payload_ptr);
        dispatched += 1;
    }
    dispatched
}

unsafe extern "system" fn hooked_ugc_get_num_subscribed_items(
    this: *mut c_void,
    include_disabled: u8,
) -> u32 {
    let orig_num = ORIG_UGC_GET_NUM_SUBSCRIBED.load(Ordering::Acquire);
    let orig_sub = ORIG_UGC_GET_SUBSCRIBED.load(Ordering::Acquire);
    if orig_num == 0 {
        return 0;
    }
    let f_num: FnUgcGetNumSubscribedItems = std::mem::transmute(orig_num);
    let base_count = f_num(this, include_disabled);
    let _gle = LastErrorGuard::new();
    if WORKSHOP_LIVE_FILE_PATH.get().is_none() {
        return base_count;
    }
    let mut ids = HashSet::with_capacity(base_count as usize + 16);
    if base_count > 0 && orig_sub != 0 {
        let cap = base_count.min(256) as usize;
        let mut buf = vec![0u64; cap];
        let f_sub: FnUgcGetSubscribedItems = std::mem::transmute(orig_sub);
        let got = f_sub(this, buf.as_mut_ptr(), cap as u32, include_disabled) as usize;
        for &id in &buf[..got.min(cap)] {
            if id != 0 {
                ids.insert(id);
            }
        }
    }
    with_live_workshop_entries(false, |entries| {
        for e in entries.values() {
            if e.ready {
                ids.insert(e.workshop_id);
            }
        }
    });
    ids.len() as u32
}

unsafe extern "system" fn hooked_ugc_get_subscribed_items(
    this: *mut c_void,
    out_ptr: *mut u64,
    max_entries: u32,
    include_disabled: u8,
) -> u32 {
    let orig_sub = ORIG_UGC_GET_SUBSCRIBED.load(Ordering::Acquire);
    if orig_sub == 0 {
        return 0;
    }
    let f_sub: FnUgcGetSubscribedItems = std::mem::transmute(orig_sub);
    let base_got = f_sub(this, out_ptr, max_entries, include_disabled);
    let _gle = LastErrorGuard::new();
    if out_ptr.is_null() || max_entries == 0 || WORKSHOP_LIVE_FILE_PATH.get().is_none() {
        return base_got;
    }
    let mut written = (base_got as usize).min(max_entries as usize);
    let slice = std::slice::from_raw_parts_mut(out_ptr, max_entries as usize);
    let mut seen: HashSet<u64> = slice[..written].iter().copied().collect();
    with_live_workshop_entries(false, |entries| {
        let mut extra: Vec<u64> = entries
            .values()
            .filter(|e| e.ready && !seen.contains(&e.workshop_id))
            .map(|e| e.workshop_id)
            .collect();
        extra.sort_unstable();
        for id in extra {
            if written >= slice.len() {
                break;
            }
            if seen.insert(id) {
                slice[written] = id;
                written += 1;
            }
        }
    });
    if written > 0 && !LOGGED_UGC_FIRST_SUBSCRIBED.swap(true, Ordering::AcqRel) {
        log_bridge(&format!(
            "ISteamUGC::GetSubscribedItems returning {written} item(s)"
        ));
    }
    written as u32
}

unsafe extern "system" fn hooked_ugc_get_item_state(this: *mut c_void, item_id: u64) -> u32 {
    if WORKSHOP_LIVE_FILE_PATH.get().is_some() {
        let _gle = LastErrorGuard::new();
        let live_state = with_live_workshop_entries(false, |entries| {
            entries
                .get(&item_id)
                .map(|e| if e.ready { 5u32 } else { 17u32 })
        });
        if let Some(st) = live_state {
            return st;
        }
        let is_pending = PENDING_LIVE_DOWNLOADS
            .get()
            .and_then(|l| l.lock().ok())
            .is_some_and(|m| m.contains_key(&item_id));
        if is_pending {
            return 17u32; // Subscribed | Downloading
        }
    }
    let orig = ORIG_UGC_GET_ITEM_STATE.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnUgcGetItemState = std::mem::transmute(orig);
        f(this, item_id)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_ugc_get_item_install_info(
    this: *mut c_void,
    item_id: u64,
    pun_size_on_disk: *mut u64,
    pch_folder: *mut u8,
    cch_folder_size: u32,
    pun_time_stamp: *mut u32,
) -> u8 {
    if WORKSHOP_LIVE_FILE_PATH.get().is_some() {
        let _gle = LastErrorGuard::new();
        let ready_entry = with_live_workshop_entries(false, |entries| {
            entries.get(&item_id).filter(|e| e.ready).cloned()
        });
        if let Some(entry) = ready_entry {
            if !pun_size_on_disk.is_null() {
                *pun_size_on_disk = entry.size_bytes;
            }
            if !pun_time_stamp.is_null() {
                *pun_time_stamp = entry.time_updated;
            }
            if !pch_folder.is_null() && cch_folder_size > 0 {
                let effective_path = if entry.path.is_ascii() {
                    entry.path.clone()
                } else {
                    windows_short_path_ascii(&entry.path).unwrap_or_else(|| entry.path.clone())
                };
                if !LOGGED_UGC_FIRST_INSTALL_INFO.swap(true, Ordering::AcqRel) {
                    log_bridge(&format!(
                        "ISteamUGC::GetItemInstallInfo serving item {item_id} -> '{effective_path}' (ascii={})",
                        effective_path.is_ascii()
                    ));
                }
                let bytes = effective_path.as_bytes();
                if bytes.len() + 1 > cch_folder_size as usize {
                    return 0;
                }
                let copy_len = bytes.len();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), pch_folder, copy_len);
                *pch_folder.add(copy_len) = 0;
            }
            return 1;
        }
    }
    let orig = ORIG_UGC_GET_ITEM_INSTALL_INFO.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnUgcGetItemInstallInfo = std::mem::transmute(orig);
        f(
            this,
            item_id,
            pun_size_on_disk,
            pch_folder,
            cch_folder_size,
            pun_time_stamp,
        )
    } else {
        0
    }
}

unsafe extern "system" fn hooked_ugc_get_item_download_info(
    this: *mut c_void,
    item_id: u64,
    pun_bytes_downloaded: *mut u64,
    pun_bytes_total: *mut u64,
) -> u8 {
    if WORKSHOP_LIVE_FILE_PATH.get().is_some() {
        let _gle = LastErrorGuard::new();
        let dl_info = with_live_workshop_entries(false, |entries| {
            entries.get(&item_id).map(|e| {
                if e.ready {
                    (e.size_bytes, e.size_bytes)
                } else {
                    let tot = e.size_bytes.max(1);
                    let dl = e.downloaded_bytes.min(tot.saturating_sub(1));
                    (dl, tot)
                }
            })
        });
        if let Some((dl, tot)) = dl_info {
            if !pun_bytes_downloaded.is_null() {
                *pun_bytes_downloaded = dl;
            }
            if !pun_bytes_total.is_null() {
                *pun_bytes_total = tot;
            }
            return 1;
        }
    }
    let orig = ORIG_UGC_GET_ITEM_DOWNLOAD_INFO.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnUgcGetItemDownloadInfo = std::mem::transmute(orig);
        f(this, item_id, pun_bytes_downloaded, pun_bytes_total)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_ugc_download_item(
    _this: *mut c_void,
    item_id: u64,
    _b_high_priority: u8,
) -> u8 {
    if WORKSHOP_LIVE_FILE_PATH.get().is_none() || item_id == 0 {
        let orig = ORIG_UGC_DOWNLOAD_ITEM.load(Ordering::Acquire);
        if orig != 0 {
            let f: FnUgcDownloadItem = std::mem::transmute(orig);
            return f(_this, item_id, _b_high_priority);
        }
        return 0;
    }
    let _gle = LastErrorGuard::new();
    let is_ready = with_live_workshop_entries(true, |entries| {
        entries.get(&item_id).is_some_and(|e| e.ready)
    });
    if is_ready {
        let lock = READY_DOWNLOAD_RESULTS.get_or_init(|| Mutex::new(Vec::new()));
        if let Ok(mut q) = lock.lock() {
            q.push((item_id, 1));
        }
        return 1;
    }
    write_priority_workshop_request(item_id);
    let pend_lock = PENDING_LIVE_DOWNLOADS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut m) = pend_lock.lock() {
        m.entry(item_id).or_insert_with(Instant::now);
    }
    log_bridge(&format!(
        "Queued real-time Workshop download request for item {item_id}"
    ));
    1
}

unsafe extern "system" fn hooked_ugc_subscribe_item(this: *mut c_void, item_id: u64) -> u64 {
    if WORKSHOP_LIVE_FILE_PATH.get().is_some() && item_id != 0 {
        let _gle = LastErrorGuard::new();
        let is_ready = with_live_workshop_entries(true, |entries| {
            entries.get(&item_id).is_some_and(|e| e.ready)
        });
        if is_ready {
            let dl_lock = READY_DOWNLOAD_RESULTS.get_or_init(|| Mutex::new(Vec::new()));
            if let Ok(mut q) = dl_lock.lock() {
                q.push((item_id, 1));
            }
            let inst_lock = READY_ITEM_INSTALLED_QUEUE.get_or_init(|| Mutex::new(Vec::new()));
            if let Ok(mut q) = inst_lock.lock() {
                q.push(item_id);
            }
        } else {
            write_priority_workshop_request(item_id);
            let pend_lock = PENDING_LIVE_DOWNLOADS.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(mut m) = pend_lock.lock() {
                m.entry(item_id).or_insert_with(Instant::now);
            }
            log_bridge(&format!(
                "Queued real-time Workshop subscribe request for item {item_id}"
            ));
        }
    }
    let orig = ORIG_UGC_SUBSCRIBE_ITEM.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnUgcSubscribeItem = std::mem::transmute(orig);
        f(this, item_id)
    } else {
        0
    }
}

unsafe fn install_steam_ugc_v021_hooks(iface_ptr: *mut c_void) {
    if iface_ptr.is_null() || UGC_VTABLE_HOOKED.load(Ordering::Acquire) {
        return;
    }
    let vtbl_addr = *(iface_ptr as *const usize);
    if vtbl_addr == 0 || !is_readable_range(vtbl_addr, 93 * std::mem::size_of::<usize>()) {
        return;
    }
    if UGC_VTABLE_HOOKED.swap(true, Ordering::AcqRel) {
        return;
    }
    let slot_addr = |idx: usize| vtbl_addr + idx * std::mem::size_of::<usize>();
    let lock = IAT_PROTECT_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());

    let hooks: [(usize, &AtomicUsize, usize); 7] = [
        (
            74,
            &ORIG_UGC_GET_NUM_SUBSCRIBED,
            hooked_ugc_get_num_subscribed_items as *const () as usize,
        ),
        (
            75,
            &ORIG_UGC_GET_SUBSCRIBED,
            hooked_ugc_get_subscribed_items as *const () as usize,
        ),
        (
            76,
            &ORIG_UGC_GET_ITEM_STATE,
            hooked_ugc_get_item_state as *const () as usize,
        ),
        (
            77,
            &ORIG_UGC_GET_ITEM_INSTALL_INFO,
            hooked_ugc_get_item_install_info as *const () as usize,
        ),
        (
            78,
            &ORIG_UGC_GET_ITEM_DOWNLOAD_INFO,
            hooked_ugc_get_item_download_info as *const () as usize,
        ),
        (
            79,
            &ORIG_UGC_DOWNLOAD_ITEM,
            hooked_ugc_download_item as *const () as usize,
        ),
        (
            92,
            &ORIG_UGC_SUBSCRIBE_ITEM,
            hooked_ugc_subscribe_item as *const () as usize,
        ),
    ];
    let mut patched = 0usize;
    for (idx, save_slot, hook_fn) in hooks {
        let addr = slot_addr(idx);
        let orig_fn = *(addr as *const usize);
        if orig_fn != 0 {
            save_slot.store(orig_fn, Ordering::Release);
            if write_iat_slot(addr, hook_fn) {
                patched += 1;
            }
        }
    }
    log_bridge(&format!(
        "Hooked ISteamUGC v021 vtable ({patched}/7 slots: 74..79, 92) for real-time Workshop hot-load"
    ));
}

unsafe extern "system" fn hooked_find_or_create_user_interface(
    h_steam_user: i32,
    psz_version: *const u8,
) -> *mut c_void {
    let orig = ORIG_FIND_OR_CREATE_USER_INTERFACE.load(Ordering::Acquire);
    if orig == 0 {
        return std::ptr::null_mut();
    }
    let f: FnSteamFindOrCreateUserInterface = std::mem::transmute(orig);
    let mut aliased_cstr: Option<std::ffi::CString> = None;
    let mut effective_ver_ptr = psz_version;
    let requested_ver = if !psz_version.is_null() {
        let _gle = LastErrorGuard::new();
        ansi_ptr_to_string(psz_version)
    } else {
        None
    };
    let mut effective_ver = requested_ver.clone();
    if let (Some(ver), Some(aliases)) = (requested_ver.as_deref(), ABI_ALIASES.get()) {
        if let Some(target) = aliases.get(ver) {
            if let Ok(c) = std::ffi::CString::new(target.as_str()) {
                effective_ver_ptr = c.as_ptr() as *const u8;
                aliased_cstr = Some(c);
                effective_ver = Some(target.clone());
                log_bridge(&format!("ABI alias remapped '{ver}' -> '{target}'"));
            }
        }
    }
    let iface = f(h_steam_user, effective_ver_ptr);
    drop(aliased_cstr);
    if !iface.is_null() && WORKSHOP_LIVE_FILE_PATH.get().is_some() {
        let _gle = LastErrorGuard::new();
        if effective_ver.as_deref() == Some("STEAMUGC_INTERFACE_VERSION021") {
            install_steam_ugc_v021_hooks(iface);
        }
    }
    iface
}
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
static REGISTERED_OVERLAY_CALLBACKS: OnceLock<Mutex<Vec<usize>>> = OnceLock::new();
static UNLOCKED_ACHIEVEMENTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static LOBBY_WATCHERS_REGISTERED: AtomicBool = AtomicBool::new(false);
static LOGGED_LOBBY_JOIN_LISTENER: AtomicBool = AtomicBool::new(false);

unsafe fn handle_bridge_lobby_watcher_payload(pv_param: *mut c_void) {
    let _gle = LastErrorGuard::new();
    if pv_param.is_null() || !is_readable_range(pv_param as usize, std::mem::size_of::<u64>()) {
        return;
    }
    let lobby_id = *(pv_param as *const u64);
    if is_valid_steam_lobby_id(lobby_id) {
        record_captured_steam_lobby(lobby_id);
    }
}

unsafe extern "system" fn lobby_watcher_run_call_result(
    _this: *mut CCallbackBase,
    pv_param: *mut c_void,
    io_failure: u8,
    _h_call: u64,
) {
    if io_failure == 0 {
        handle_bridge_lobby_watcher_payload(pv_param);
    }
}

unsafe extern "system" fn lobby_watcher_run(_this: *mut CCallbackBase, pv_param: *mut c_void) {
    handle_bridge_lobby_watcher_payload(pv_param);
}

unsafe extern "system" fn lobby_watcher_get_size(_this: *mut CCallbackBase) -> i32 {
    LOBBY_CALLBACK_STRUCT_SIZE
}

static BRIDGE_LOBBY_WATCHER_VTABLE: CCallbackBaseVTable = CCallbackBaseVTable {
    run_call_result: lobby_watcher_run_call_result,
    run: lobby_watcher_run,
    get_callback_size_bytes: lobby_watcher_get_size,
};

// SAFETY: `gbe_fork` writes `m_n_callback_flags` and `m_i_callback` during registration,
// so these watchers must live in writable `.data` memory and are registered at most once.
static mut LOBBY_ENTER_WATCHER: CCallbackBase = CCallbackBase {
    vtable: &BRIDGE_LOBBY_WATCHER_VTABLE,
    m_n_callback_flags: 0,
    m_i_callback: K_I_CALLBACK_LOBBY_ENTER,
};

static mut LOBBY_DATA_WATCHER: CCallbackBase = CCallbackBase {
    vtable: &BRIDGE_LOBBY_WATCHER_VTABLE,
    m_n_callback_flags: 0,
    m_i_callback: K_I_CALLBACK_LOBBY_DATA_UPDATE,
};

unsafe fn ensure_lobby_watchers_registered() {
    if LOBBY_FILE_PATH.get().is_none() {
        return;
    }
    let reg_ptr = ORIG_STEAM_REGISTER_CALLBACK.load(Ordering::Acquire);
    if reg_ptr == 0 {
        return;
    }
    if LOBBY_WATCHERS_REGISTERED.swap(true, Ordering::AcqRel) {
        return;
    }
    let _gle = LastErrorGuard::new();
    let register: FnSteamRegisterCallback = std::mem::transmute(reg_ptr);
    register(&raw mut LOBBY_ENTER_WATCHER, K_I_CALLBACK_LOBBY_ENTER);
    register(&raw mut LOBBY_DATA_WATCHER, K_I_CALLBACK_LOBBY_DATA_UPDATE);
    log_bridge("Registered native Steam lobby watchers (LobbyEnter_t/LobbyDataUpdate_t)");
}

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
static OVERLAY_EVENTS_FILE_PATH: OnceLock<String> = OnceLock::new();
static OVERLAY_CMD_FILE_PATH: OnceLock<String> = OnceLock::new();
static GAME_DIR_PREFIX_NORM: OnceLock<String> = OnceLock::new();
static ALLOWED_EXTRA_MODULE_NORMS: OnceLock<Vec<String>> = OnceLock::new();
static EXTRA_SKIP_IAT_MODULES: OnceLock<Vec<String>> = OnceLock::new();
static ABI_ALIASES: OnceLock<HashMap<String, String>> = OnceLock::new();

pub fn parse_skip_iat_modules(raw: &str) -> Vec<String> {
    raw.split([',', ';'])
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty() && !s.contains(['/', '\\', ':']) && !s.contains(".."))
        .collect()
}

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
type FnGetAddrInfo =
    unsafe extern "system" fn(*const u8, *const u8, *const c_void, *mut *mut c_void) -> i32;
type FnGetAddrInfoW =
    unsafe extern "system" fn(*const u16, *const u16, *const c_void, *mut *mut c_void) -> i32;
type FnConnect = unsafe extern "system" fn(usize, *const SOCKADDR, i32) -> i32;

pub fn parse_dns_redirects(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for pair in raw.split([',', ';']) {
        if let Some((pat, target)) = pair.split_once('=') {
            let p = pat.trim().to_ascii_lowercase();
            let t = target.trim();
            if !p.is_empty() && t.parse::<std::net::Ipv4Addr>().is_ok() {
                out.push((p, t.to_string()));
            }
        }
    }
    out
}

pub fn match_dns_redirect<'a>(host: &str, rules: &'a [(String, String)]) -> Option<&'a str> {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() {
        return None;
    }
    for (pat, target) in rules {
        if let Some(suffix) = pat.strip_prefix("*.") {
            if h == suffix || h.ends_with(&format!(".{suffix}")) {
                return Some(target.as_str());
            }
        } else if h == *pat {
            return Some(target.as_str());
        }
    }
    None
}

pub fn parse_tcp_port_redirects(raw: &str) -> HashMap<u16, u16> {
    let mut map = HashMap::new();
    for pair in raw.split([',', ';']) {
        if let Some((from_s, to_s)) = pair.split_once('=') {
            if let (Ok(from_p), Ok(to_p)) =
                (from_s.trim().parse::<u16>(), to_s.trim().parse::<u16>())
            {
                if from_p > 0 && to_p > 0 {
                    map.insert(from_p, to_p);
                }
            }
        }
    }
    map
}

fn log_dns_redirect_once(host: &str, target: &str) {
    let lock = LOGGED_DNS_REDIRECTS.get_or_init(|| Mutex::new(HashSet::new()));
    if let Ok(mut seen) = lock.lock() {
        if seen.insert(host.to_ascii_lowercase()) {
            log_bridge(&format!("DNS redirect '{host}' -> '{target}' (WinSock)"));
        }
    }
}

unsafe extern "system" fn hooked_getaddrinfo(
    p_node_name: *const u8,
    p_service_name: *const u8,
    p_hints: *const c_void,
    pp_result: *mut *mut c_void,
) -> i32 {
    let orig = ORIG_GETADDRINFO.load(Ordering::Acquire);
    if orig == 0 {
        return -1;
    }
    let f: FnGetAddrInfo = std::mem::transmute(orig);
    if !p_node_name.is_null() {
        if let Some(rules) = DNS_REDIRECT_RULES.get() {
            let redirect_c = {
                let _gle = LastErrorGuard::new();
                ansi_ptr_to_string(p_node_name).and_then(|host| {
                    match_dns_redirect(&host, rules).and_then(|target_ip| {
                        let c_ip = std::ffi::CString::new(target_ip).ok()?;
                        log_dns_redirect_once(&host, target_ip);
                        Some(c_ip)
                    })
                })
            };
            if let Some(c_ip) = redirect_c {
                return f(
                    c_ip.as_ptr() as *const u8,
                    p_service_name,
                    p_hints,
                    pp_result,
                );
            }
        }
    }
    f(p_node_name, p_service_name, p_hints, pp_result)
}

unsafe extern "system" fn hooked_getaddrinfo_w(
    p_node_name: *const u16,
    p_service_name: *const u16,
    p_hints: *const c_void,
    pp_result: *mut *mut c_void,
) -> i32 {
    let orig = ORIG_GETADDRINFO_W.load(Ordering::Acquire);
    if orig == 0 {
        return -1;
    }
    let f: FnGetAddrInfoW = std::mem::transmute(orig);
    if !p_node_name.is_null() {
        if let Some(rules) = DNS_REDIRECT_RULES.get() {
            let redirect_w = {
                let _gle = LastErrorGuard::new();
                utf16_ptr_to_string(p_node_name).and_then(|host| {
                    match_dns_redirect(&host, rules).map(|target_ip| {
                        let w_ip = to_utf16_nul(target_ip);
                        log_dns_redirect_once(&host, target_ip);
                        w_ip
                    })
                })
            };
            if let Some(w_ip) = redirect_w {
                return f(w_ip.as_ptr(), p_service_name, p_hints, pp_result);
            }
        }
    }
    f(p_node_name, p_service_name, p_hints, pp_result)
}

unsafe extern "system" fn hooked_connect(s: usize, name: *const SOCKADDR, namelen: i32) -> i32 {
    let orig = ORIG_CONNECT.load(Ordering::Acquire);
    if orig == 0 {
        return -1;
    }
    let f: FnConnect = std::mem::transmute(orig);
    let sockaddr_in_len = std::mem::size_of::<SOCKADDR_IN>() as i32;
    if !name.is_null() && namelen >= sockaddr_in_len {
        if let Some(ports) = TCP_PORT_REDIRECTS.get() {
            let sin = std::ptr::read_unaligned(name as *const SOCKADDR_IN);
            if sin.sin_family == AF_INET {
                let dst_ip = sin.sin_addr.S_un.S_addr.to_ne_bytes();
                let dst_port = u16::from_be(sin.sin_port);
                if dst_ip[0] == 127 {
                    if let Some(&new_port) = ports.get(&dst_port) {
                        let mut cloned = sin;
                        cloned.sin_port = new_port.to_be();
                        return f(
                            s,
                            (&cloned as *const SOCKADDR_IN) as *const SOCKADDR,
                            sockaddr_in_len,
                        );
                    }
                }
            }
        }
    }
    f(s, name, namelen)
}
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
type FnSteamActivateOverlay = unsafe extern "system" fn(*mut c_void, *const u8);
type FnSteamActivateOverlayToUser = unsafe extern "system" fn(*mut c_void, *const u8, u64);
type FnSteamIsOverlayEnabled = unsafe extern "system" fn(*mut c_void) -> u8;
type FnSteamSetAchievement = unsafe extern "system" fn(*mut c_void, *const u8) -> u8;
type FnSteamIndicateAchievementProgress =
    unsafe extern "system" fn(*mut c_void, *const u8, u32, u32) -> u8;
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
        // Re-check registration before every call to prevent UAF if an earlier
        // listener unregistered a subsequent callback re-entrantly.
        let still_registered = REGISTERED_LOBBY_JOIN_CALLBACKS
            .get()
            .and_then(|l| l.lock().ok())
            .is_some_and(|v| v.contains(&cb_addr));
        if !still_registered {
            continue;
        }
        if cb_addr == 0 || !is_readable_range(cb_addr, std::mem::size_of::<CCallbackBase>()) {
            continue;
        }
        let cb = cb_addr as *mut CCallbackBase;
        if (*cb).m_i_callback != K_I_CALLBACK_GAME_LOBBY_JOIN_REQUESTED {
            continue;
        }
        let vtable = (*cb).vtable;
        if vtable.is_null()
            || !is_readable_range(vtable as usize, std::mem::size_of::<CCallbackBaseVTable>())
        {
            continue;
        }
        let size_fn = (*vtable).get_callback_size_bytes as usize;
        let run_fn = (*vtable).run as usize;
        if !is_readable_range(size_fn, 1) || !is_readable_range(run_fn, 1) {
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

/// Escapes a string safely for inclusion inside a JSON string literal.
pub fn escape_json_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Parses an overlay activation command file payload (`"1"` active, `"0"` inactive).
pub fn parse_overlay_cmd_contents(raw: &str) -> Option<u8> {
    match raw.trim() {
        "1" => Some(1),
        "0" => Some(0),
        _ => None,
    }
}

fn emit_overlay_event_json(line: &str) {
    let Some(path) = OVERLAY_EVENTS_FILE_PATH.get() else {
        return;
    };
    let _gle = unsafe { LastErrorGuard::new() };
    let p = Path::new(path);
    if let Ok(meta) = fs::metadata(p) {
        if meta.len() >= OVERLAY_EVENTS_MAX_BYTES {
            return;
        }
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(p) {
        let _ = f.write_all(line.as_bytes());
        let _ = f.write_all(b"\n");
    }
}

fn poll_pending_overlay_cmd() -> Option<u8> {
    let path = OVERLAY_CMD_FILE_PATH.get()?;
    let tick = OVERLAY_POLL_COUNTER.fetch_add(1, Ordering::Relaxed);
    if !tick.is_multiple_of(4) {
        return None;
    }
    let p = Path::new(path);
    if !p.is_file() {
        return None;
    }
    let raw = fs::read_to_string(p).ok()?;
    let _ = fs::remove_file(p);
    parse_overlay_cmd_contents(&raw)
}

unsafe fn dispatch_overlay_activated_to_callbacks(callbacks: &[usize], active: u8) -> usize {
    OVERLAY_PAYLOAD_BUF.active.store(active, Ordering::Release);
    let payload_ptr = (&OVERLAY_PAYLOAD_BUF as *const OverlayActivatedPayloadBuf) as *mut c_void;
    let expected_size = std::mem::size_of::<OverlayActivatedPayloadBuf>() as i32;
    let mut dispatched = 0usize;
    for &addr in callbacks {
        let still_registered = REGISTERED_OVERLAY_CALLBACKS
            .get()
            .and_then(|l| l.lock().ok())
            .is_some_and(|v| v.contains(&addr));
        if !still_registered {
            continue;
        }
        if addr == 0 || !is_readable_range(addr, std::mem::size_of::<CCallbackBase>()) {
            continue;
        }
        let cb = addr as *mut CCallbackBase;
        if (*cb).m_i_callback != K_I_CALLBACK_GAME_OVERLAY_ACTIVATED {
            continue;
        }
        let vtable = (*cb).vtable;
        if vtable.is_null()
            || !is_readable_range(vtable as usize, std::mem::size_of::<CCallbackBaseVTable>())
        {
            continue;
        }
        let size_fn = (*vtable).get_callback_size_bytes as usize;
        let run_fn = (*vtable).run as usize;
        if !is_readable_range(size_fn, 1) || !is_readable_range(run_fn, 1) {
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
    if !p_callback.is_null() {
        let _gle = LastErrorGuard::new();
        if i_callback == K_I_CALLBACK_GAME_LOBBY_JOIN_REQUESTED {
            let lock = REGISTERED_LOBBY_JOIN_CALLBACKS.get_or_init(|| Mutex::new(Vec::new()));
            if let Ok(mut list) = lock.lock() {
                let addr = p_callback as usize;
                if !list.contains(&addr) {
                    list.push(addr);
                }
            }
            if !LOGGED_LOBBY_JOIN_LISTENER.swap(true, Ordering::AcqRel) {
                log_bridge("Captured GameLobbyJoinRequested_t listener");
            }
        } else if i_callback == K_I_CALLBACK_GAME_OVERLAY_ACTIVATED {
            let lock = REGISTERED_OVERLAY_CALLBACKS.get_or_init(|| Mutex::new(Vec::new()));
            if let Ok(mut list) = lock.lock() {
                let addr = p_callback as usize;
                if !list.contains(&addr) {
                    list.push(addr);
                }
            }
        } else if i_callback == K_I_CALLBACK_DOWNLOAD_ITEM_RESULT {
            let lock = REGISTERED_DOWNLOAD_ITEM_CALLBACKS.get_or_init(|| Mutex::new(Vec::new()));
            if let Ok(mut list) = lock.lock() {
                let addr = p_callback as usize;
                if !list.contains(&addr) {
                    list.push(addr);
                }
            }
            if !LOGGED_DOWNLOAD_ITEM_LISTENER.swap(true, Ordering::AcqRel) {
                log_bridge("Captured DownloadItemResult_t listener");
            }
        } else if i_callback == K_I_CALLBACK_ITEM_INSTALLED {
            let lock = REGISTERED_ITEM_INSTALLED_CALLBACKS.get_or_init(|| Mutex::new(Vec::new()));
            if let Ok(mut list) = lock.lock() {
                let addr = p_callback as usize;
                if !list.contains(&addr) {
                    list.push(addr);
                }
            }
            if !LOGGED_ITEM_INSTALLED_LISTENER.swap(true, Ordering::AcqRel) {
                log_bridge("Captured ItemInstalled_t listener");
            }
        } else if i_callback == K_I_CALLBACK_USER_SUBSCRIBED_ITEMS_LIST_CHANGED {
            let lock =
                REGISTERED_SUBSCRIBED_LIST_CHANGED_CALLBACKS.get_or_init(|| Mutex::new(Vec::new()));
            if let Ok(mut list) = lock.lock() {
                let addr = p_callback as usize;
                if !list.contains(&addr) {
                    list.push(addr);
                }
            }
            if !LOGGED_SUBSCRIBED_LIST_CHANGED_LISTENER.swap(true, Ordering::AcqRel) {
                log_bridge("Captured UserSubscribedItemsListChanged_t listener");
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
        let addr = p_callback as usize;
        if let Some(lock) = REGISTERED_LOBBY_JOIN_CALLBACKS.get() {
            if let Ok(mut list) = lock.lock() {
                list.retain(|&x| x != addr);
            }
        }
        if let Some(lock) = REGISTERED_OVERLAY_CALLBACKS.get() {
            if let Ok(mut list) = lock.lock() {
                list.retain(|&x| x != addr);
            }
        }
        if let Some(lock) = REGISTERED_DOWNLOAD_ITEM_CALLBACKS.get() {
            if let Ok(mut list) = lock.lock() {
                list.retain(|&x| x != addr);
            }
        }
        if let Some(lock) = REGISTERED_ITEM_INSTALLED_CALLBACKS.get() {
            if let Ok(mut list) = lock.lock() {
                list.retain(|&x| x != addr);
            }
        }
        if let Some(lock) = REGISTERED_SUBSCRIBED_LIST_CHANGED_CALLBACKS.get() {
            if let Ok(mut list) = lock.lock() {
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
    ensure_lobby_watchers_registered();
    let orig = ORIG_STEAM_RUN_CALLBACKS.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamRunCallbacks = std::mem::transmute(orig);
        f();
    }
    if JOIN_CMD_FILE_PATH.get().is_some() {
        let has_callbacks = REGISTERED_LOBBY_JOIN_CALLBACKS
            .get()
            .and_then(|l| l.lock().ok())
            .is_some_and(|v| !v.is_empty());
        if has_callbacks {
            let _gle = LastErrorGuard::new();
            if let Some((lobby_id, friend_id)) = poll_pending_join_cmd() {
                let snapshot = REGISTERED_LOBBY_JOIN_CALLBACKS
                    .get()
                    .and_then(|l| l.lock().ok())
                    .map(|v| v.clone())
                    .unwrap_or_default();
                if !snapshot.is_empty() {
                    let dispatched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        dispatch_lobby_join_to_callbacks(&snapshot, lobby_id, friend_id)
                    }))
                    .unwrap_or_default();
                    if dispatched > 0 {
                        log_bridge(&format!(
                            "Injected GameLobbyJoinRequested_t for lobby {lobby_id} via SteamAPI_RunCallbacks ({dispatched} listener(s))"
                        ));
                    }
                }
            }
        }
    }
    if OVERLAY_CMD_FILE_PATH.get().is_some() {
        let has_overlay_cbs = REGISTERED_OVERLAY_CALLBACKS
            .get()
            .and_then(|l| l.lock().ok())
            .is_some_and(|v| !v.is_empty());
        if has_overlay_cbs {
            let _gle = LastErrorGuard::new();
            if let Some(active) = poll_pending_overlay_cmd() {
                let snapshot = REGISTERED_OVERLAY_CALLBACKS
                    .get()
                    .and_then(|l| l.lock().ok())
                    .map(|v| v.clone())
                    .unwrap_or_default();
                if !snapshot.is_empty() {
                    let dispatched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        dispatch_overlay_activated_to_callbacks(&snapshot, active)
                    }))
                    .unwrap_or_default();
                    if dispatched > 0 {
                        log_bridge(&format!(
                            "Injected GameOverlayActivated_t (active={active}) via SteamAPI_RunCallbacks ({dispatched} listener(s))"
                        ));
                    }
                }
            }
        }
    }
    if WORKSHOP_LIVE_FILE_PATH.get().is_some() {
        let _gle = LastErrorGuard::new();
        let mut completed: Vec<(u64, i32)> = Vec::new();
        let mut newly_installed: Vec<u64> = Vec::new();
        with_live_workshop_entries(false, |entries| {
            let known_lock = KNOWN_READY_WORKSHOP_IDS.get_or_init(|| Mutex::new(HashSet::new()));
            if !KNOWN_READY_INITIALIZED.swap(true, Ordering::AcqRel) {
                if let Ok(mut known) = known_lock.lock() {
                    for e in entries.values() {
                        if e.ready {
                            known.insert(e.workshop_id);
                        }
                    }
                }
            } else if let Ok(mut known) = known_lock.lock() {
                for e in entries.values() {
                    if e.ready && known.insert(e.workshop_id) {
                        newly_installed.push(e.workshop_id);
                        log_bridge(&format!(
                            "Hot-loaded Workshop pack {} in real time",
                            e.workshop_id
                        ));
                    }
                }
            }
            if let Some(lock) = PENDING_LIVE_DOWNLOADS.get() {
                if let Ok(mut pend) = lock.lock() {
                    pend.retain(|&id, started_at| {
                        if let Some(e) = entries.get(&id) {
                            if e.ready {
                                completed.push((id, 1));
                                if !newly_installed.contains(&id) {
                                    newly_installed.push(id);
                                }
                                log_bridge(&format!(
                                    "Hot-loaded Workshop pack {id} in real time -> firing callbacks (OK)"
                                ));
                                return false;
                            }
                            return true;
                        }
                        if started_at.elapsed() >= Duration::from_secs(15) {
                            completed.push((id, 2));
                            return false;
                        }
                        true
                    });
                }
            }
        });
        if let Some(lock) = READY_DOWNLOAD_RESULTS.get() {
            if let Ok(mut q) = lock.lock() {
                if !q.is_empty() {
                    completed.extend(q.drain(..));
                }
            }
        }
        if let Some(lock) = READY_ITEM_INSTALLED_QUEUE.get() {
            if let Ok(mut q) = lock.lock() {
                for id in q.drain(..) {
                    if !newly_installed.contains(&id) {
                        newly_installed.push(id);
                    }
                }
            }
        }
        let app_id = STEAM_APP_ID_U32.load(Ordering::Acquire);
        if !newly_installed.is_empty() {
            if let Ok(mut q) = MANUAL_WORKSHOP_INST_QUEUE
                .get_or_init(|| Mutex::new(std::collections::VecDeque::new()))
                .lock()
            {
                for &item_id in &newly_installed {
                    q.push_back((app_id, item_id));
                }
            }
            let inst_cbs = REGISTERED_ITEM_INSTALLED_CALLBACKS
                .get()
                .and_then(|l| l.lock().ok())
                .map(|v| v.clone())
                .unwrap_or_default();
            if !inst_cbs.is_empty() {
                for item_id in &newly_installed {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        dispatch_item_installed_to_callbacks(&inst_cbs, app_id, *item_id)
                    }));
                }
            }
            let sub_cbs = REGISTERED_SUBSCRIBED_LIST_CHANGED_CALLBACKS
                .get()
                .and_then(|l| l.lock().ok())
                .map(|v| v.clone())
                .unwrap_or_default();
            if !sub_cbs.is_empty() {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    dispatch_subscribed_list_changed_to_callbacks(&sub_cbs, app_id)
                }));
            }
        }
        if !completed.is_empty() {
            if let Ok(mut q) = MANUAL_WORKSHOP_DL_QUEUE
                .get_or_init(|| Mutex::new(std::collections::VecDeque::new()))
                .lock()
            {
                for &(item_id, e_result) in &completed {
                    q.push_back((app_id, item_id, e_result));
                }
            }
            let cbs = REGISTERED_DOWNLOAD_ITEM_CALLBACKS
                .get()
                .and_then(|l| l.lock().ok())
                .map(|v| v.clone())
                .unwrap_or_default();
            if !cbs.is_empty() {
                for (item_id, e_result) in completed {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        dispatch_download_item_result_to_callbacks(&cbs, app_id, item_id, e_result)
                    }));
                }
            }
        }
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
        || SYNTHETIC_CALLBACK_PIPE.load(Ordering::Acquire) != 0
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

    if let Some((lobby_id, friend_id)) = poll_pending_join_cmd() {
        if SYNTHETIC_CALLBACK_PIPE
            .compare_exchange(0, h_steam_pipe, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return 0;
        }
        JOIN_PAYLOAD_BUF
            .steam_id_lobby
            .store(lobby_id, Ordering::Release);
        JOIN_PAYLOAD_BUF
            .steam_id_friend
            .store(friend_id, Ordering::Release);

        (*p_callback_msg).m_h_steam_user = LAST_STEAM_USER_HANDLE.load(Ordering::Acquire);
        (*p_callback_msg).m_i_callback = K_I_CALLBACK_GAME_LOBBY_JOIN_REQUESTED;
        (*p_callback_msg).m_pub_param =
            (&JOIN_PAYLOAD_BUF as *const JoinLobbyPayloadBuf) as *const u8 as *mut u8;
        (*p_callback_msg).m_cub_param = std::mem::size_of::<JoinLobbyPayloadBuf>() as i32;

        log_bridge(&format!(
            "Injected GameLobbyJoinRequested_t for lobby {lobby_id} via ManualDispatch"
        ));
        return 1;
    }

    if let Some(active) = poll_pending_overlay_cmd() {
        if SYNTHETIC_CALLBACK_PIPE
            .compare_exchange(0, h_steam_pipe, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return 0;
        }
        OVERLAY_PAYLOAD_BUF.active.store(active, Ordering::Release);
        (*p_callback_msg).m_h_steam_user = LAST_STEAM_USER_HANDLE.load(Ordering::Acquire);
        (*p_callback_msg).m_i_callback = K_I_CALLBACK_GAME_OVERLAY_ACTIVATED;
        (*p_callback_msg).m_pub_param =
            (&OVERLAY_PAYLOAD_BUF as *const OverlayActivatedPayloadBuf) as *const u8 as *mut u8;
        (*p_callback_msg).m_cub_param = std::mem::size_of::<OverlayActivatedPayloadBuf>() as i32;

        log_bridge(&format!(
            "Injected GameOverlayActivated_t (active={active}) via ManualDispatch"
        ));
        return 1;
    }

    if let Some((app_id, item_id, e_result)) = MANUAL_WORKSHOP_DL_QUEUE
        .get()
        .and_then(|l| l.lock().ok())
        .and_then(|mut q| q.pop_front())
    {
        if SYNTHETIC_CALLBACK_PIPE
            .compare_exchange(0, h_steam_pipe, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return 0;
        }
        let mut buf = MANUAL_WORKSHOP_DL_PAYLOAD
            .get_or_init(|| Mutex::new([0u8; 24]))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        buf[0..4].copy_from_slice(&app_id.to_le_bytes());
        buf[4..8].fill(0);
        buf[8..16].copy_from_slice(&item_id.to_le_bytes());
        buf[16..20].copy_from_slice(&e_result.to_le_bytes());
        buf[20..24].fill(0);
        (*p_callback_msg).m_h_steam_user = LAST_STEAM_USER_HANDLE.load(Ordering::Acquire);
        (*p_callback_msg).m_i_callback = 3406; // DownloadItemResult_t
        (*p_callback_msg).m_pub_param = buf.as_mut_ptr();
        (*p_callback_msg).m_cub_param = 24;
        return 1;
    }

    if let Some((app_id, item_id)) = MANUAL_WORKSHOP_INST_QUEUE
        .get()
        .and_then(|l| l.lock().ok())
        .and_then(|mut q| q.pop_front())
    {
        if SYNTHETIC_CALLBACK_PIPE
            .compare_exchange(0, h_steam_pipe, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return 0;
        }
        let mut buf = MANUAL_WORKSHOP_INST_PAYLOAD
            .get_or_init(|| Mutex::new([0u8; 16]))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        buf[0..4].copy_from_slice(&app_id.to_le_bytes());
        buf[4..8].fill(0);
        buf[8..16].copy_from_slice(&item_id.to_le_bytes());
        (*p_callback_msg).m_h_steam_user = LAST_STEAM_USER_HANDLE.load(Ordering::Acquire);
        (*p_callback_msg).m_i_callback = 3405; // ItemInstalled_t
        (*p_callback_msg).m_pub_param = buf.as_mut_ptr();
        (*p_callback_msg).m_cub_param = 16;
        return 1;
    }

    0
}

unsafe extern "system" fn hooked_manual_dispatch_free_last_callback(h_steam_pipe: i32) {
    if h_steam_pipe != 0
        && SYNTHETIC_CALLBACK_PIPE
            .compare_exchange(h_steam_pipe, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    {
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
    let _gle = unsafe { LastErrorGuard::new() };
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
    if EXTERNAL_OVERLAY_ENABLED.load(Ordering::Acquire) {
        let _gle = LastErrorGuard::new();
        emit_overlay_event_json(&format!(
            "{{\"type\":\"open_invite_dialog\",\"lobbyId\":\"{steam_id_lobby}\"}}"
        ));
        return;
    }
    let orig = ORIG_STEAM_INVITE_DIALOG.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamInviteDialog = std::mem::transmute(orig);
        f(this, steam_id_lobby);
    }
}

unsafe extern "system" fn hooked_steam_activate_overlay(this: *mut c_void, pch_dialog: *const u8) {
    if EXTERNAL_OVERLAY_ENABLED.load(Ordering::Acquire) {
        let _gle = LastErrorGuard::new();
        let dialog = ansi_ptr_to_string(pch_dialog).unwrap_or_default();
        emit_overlay_event_json(&format!(
            "{{\"type\":\"open_overlay\",\"dialog\":\"{}\"}}",
            escape_json_str(&dialog)
        ));
        return;
    }
    let orig = ORIG_STEAM_ACTIVATE_OVERLAY.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamActivateOverlay = std::mem::transmute(orig);
        f(this, pch_dialog);
    }
}

unsafe extern "system" fn hooked_steam_activate_overlay_to_user(
    this: *mut c_void,
    pch_dialog: *const u8,
    steam_id_user: u64,
) {
    if EXTERNAL_OVERLAY_ENABLED.load(Ordering::Acquire) {
        let _gle = LastErrorGuard::new();
        let dialog = ansi_ptr_to_string(pch_dialog).unwrap_or_default();
        emit_overlay_event_json(&format!(
            "{{\"type\":\"open_overlay\",\"dialog\":\"{}\",\"steamId\":\"{steam_id_user}\"}}",
            escape_json_str(&dialog)
        ));
        return;
    }
    let orig = ORIG_STEAM_ACTIVATE_OVERLAY_TO_USER.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamActivateOverlayToUser = std::mem::transmute(orig);
        f(this, pch_dialog, steam_id_user);
    }
}

unsafe extern "system" fn hooked_steam_is_overlay_enabled(this: *mut c_void) -> u8 {
    if EXTERNAL_OVERLAY_ENABLED.load(Ordering::Acquire) {
        return 1;
    }
    let orig = ORIG_STEAM_IS_OVERLAY_ENABLED.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnSteamIsOverlayEnabled = std::mem::transmute(orig);
        f(this)
    } else {
        0
    }
}

unsafe extern "system" fn hooked_steam_set_achievement(
    this: *mut c_void,
    pch_name: *const u8,
) -> u8 {
    let orig = ORIG_STEAM_SET_ACHIEVEMENT.load(Ordering::Acquire);
    let ok = if orig != 0 {
        let f: FnSteamSetAchievement = std::mem::transmute(orig);
        f(this, pch_name)
    } else {
        0
    };
    if ok != 0 {
        let _gle = LastErrorGuard::new();
        if let Some(name) = ansi_ptr_to_string(pch_name).filter(|s| !s.is_empty()) {
            let lock = UNLOCKED_ACHIEVEMENTS.get_or_init(|| Mutex::new(HashSet::new()));
            let newly = lock
                .lock()
                .map(|mut s| s.insert(name.clone()))
                .unwrap_or(false);
            if newly {
                emit_overlay_event_json(&format!(
                    "{{\"type\":\"achievement_unlocked\",\"apiName\":\"{}\"}}",
                    escape_json_str(&name)
                ));
                log_bridge(&format!("Captured achievement unlock: {name}"));
            }
        }
    }
    ok
}

unsafe extern "system" fn hooked_steam_indicate_achievement_progress(
    this: *mut c_void,
    pch_name: *const u8,
    cur_progress: u32,
    max_progress: u32,
) -> u8 {
    let orig = ORIG_STEAM_INDICATE_ACHIEVEMENT_PROGRESS.load(Ordering::Acquire);
    let ok = if orig != 0 {
        let f: FnSteamIndicateAchievementProgress = std::mem::transmute(orig);
        f(this, pch_name, cur_progress, max_progress)
    } else {
        0
    };
    if ok != 0 {
        let _gle = LastErrorGuard::new();
        if let Some(name) = ansi_ptr_to_string(pch_name).filter(|s| !s.is_empty()) {
            emit_overlay_event_json(&format!(
                "{{\"type\":\"achievement_progress\",\"apiName\":\"{}\",\"cur\":{cur_progress},\"max\":{max_progress}}}",
                escape_json_str(&name)
            ));
        }
    }
    ok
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

unsafe fn wrap_steam_export_if_needed(name: &str, real_ptr: *const c_void) -> *const c_void {
    match name {
        "SteamAPI_ManualDispatch_GetNextCallback"
            if JOIN_CMD_FILE_PATH.get().is_some()
                || OVERLAY_CMD_FILE_PATH.get().is_some()
                || WORKSHOP_LIVE_FILE_PATH.get().is_some() =>
        {
            if ORIG_MANUAL_DISPATCH_GET_NEXT_CALLBACK.swap(real_ptr as usize, Ordering::AcqRel) == 0
            {
                log_bridge(&format!("Hooked Steam dispatch export: {name}"));
            }
            hooked_manual_dispatch_get_next_callback as *const () as *const c_void
        }
        "SteamAPI_ManualDispatch_FreeLastCallback"
            if JOIN_CMD_FILE_PATH.get().is_some()
                || OVERLAY_CMD_FILE_PATH.get().is_some()
                || WORKSHOP_LIVE_FILE_PATH.get().is_some() =>
        {
            if ORIG_MANUAL_DISPATCH_FREE_LAST_CALLBACK.swap(real_ptr as usize, Ordering::AcqRel)
                == 0
            {
                log_bridge(&format!("Hooked Steam dispatch export: {name}"));
            }
            hooked_manual_dispatch_free_last_callback as *const () as *const c_void
        }
        "SteamInternal_FindOrCreateUserInterface"
            if WORKSHOP_LIVE_FILE_PATH.get().is_some() || ABI_ALIASES.get().is_some() =>
        {
            if ORIG_FIND_OR_CREATE_USER_INTERFACE.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam interface factory: {name}"));
            }
            hooked_find_or_create_user_interface as *const () as *const c_void
        }
        "SteamAPI_RegisterCallback"
            if LOBBY_FILE_PATH.get().is_some()
                || JOIN_CMD_FILE_PATH.get().is_some()
                || OVERLAY_CMD_FILE_PATH.get().is_some()
                || WORKSHOP_LIVE_FILE_PATH.get().is_some() =>
        {
            if ORIG_STEAM_REGISTER_CALLBACK.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam callback export: {name}"));
            }
            hooked_steam_register_callback as *const () as *const c_void
        }
        "SteamAPI_UnregisterCallback"
            if LOBBY_FILE_PATH.get().is_some()
                || JOIN_CMD_FILE_PATH.get().is_some()
                || OVERLAY_CMD_FILE_PATH.get().is_some()
                || WORKSHOP_LIVE_FILE_PATH.get().is_some() =>
        {
            if ORIG_STEAM_UNREGISTER_CALLBACK.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam callback export: {name}"));
            }
            hooked_steam_unregister_callback as *const () as *const c_void
        }
        "SteamAPI_RunCallbacks"
            if LOBBY_FILE_PATH.get().is_some()
                || JOIN_CMD_FILE_PATH.get().is_some()
                || OVERLAY_CMD_FILE_PATH.get().is_some()
                || WORKSHOP_LIVE_FILE_PATH.get().is_some() =>
        {
            if ORIG_STEAM_RUN_CALLBACKS.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam callback export: {name}"));
            }
            hooked_steam_run_callbacks as *const () as *const c_void
        }
        "SteamAPI_ISteamFriends_ActivateGameOverlayInviteDialog"
            if LOBBY_FILE_PATH.get().is_some()
                || EXTERNAL_OVERLAY_ENABLED.load(Ordering::Acquire) =>
        {
            if ORIG_STEAM_INVITE_DIALOG.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam lobby export: {name}"));
            }
            hooked_steam_invite_dialog as *const () as *const c_void
        }
        "SteamAPI_ISteamFriends_ActivateGameOverlay"
            if EXTERNAL_OVERLAY_ENABLED.load(Ordering::Acquire) =>
        {
            if ORIG_STEAM_ACTIVATE_OVERLAY.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam overlay export: {name}"));
            }
            hooked_steam_activate_overlay as *const () as *const c_void
        }
        "SteamAPI_ISteamFriends_ActivateGameOverlayToUser"
            if EXTERNAL_OVERLAY_ENABLED.load(Ordering::Acquire) =>
        {
            if ORIG_STEAM_ACTIVATE_OVERLAY_TO_USER.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam overlay export: {name}"));
            }
            hooked_steam_activate_overlay_to_user as *const () as *const c_void
        }
        "SteamAPI_ISteamUtils_IsOverlayEnabled"
            if EXTERNAL_OVERLAY_ENABLED.load(Ordering::Acquire) =>
        {
            if ORIG_STEAM_IS_OVERLAY_ENABLED.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam overlay export: {name}"));
            }
            hooked_steam_is_overlay_enabled as *const () as *const c_void
        }
        "SteamAPI_ISteamUserStats_SetAchievement" if OVERLAY_EVENTS_FILE_PATH.get().is_some() => {
            if ORIG_STEAM_SET_ACHIEVEMENT.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam achievement export: {name}"));
            }
            hooked_steam_set_achievement as *const () as *const c_void
        }
        "SteamAPI_ISteamUserStats_IndicateAchievementProgress"
            if OVERLAY_EVENTS_FILE_PATH.get().is_some() =>
        {
            if ORIG_STEAM_INDICATE_ACHIEVEMENT_PROGRESS.swap(real_ptr as usize, Ordering::AcqRel)
                == 0
            {
                log_bridge(&format!("Hooked Steam achievement export: {name}"));
            }
            hooked_steam_indicate_achievement_progress as *const () as *const c_void
        }
        "SteamAPI_ISteamMatchmaking_SetLobbyData" if LOBBY_FILE_PATH.get().is_some() => {
            if ORIG_STEAM_SET_LOBBY_DATA.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam lobby export: {name}"));
            }
            hooked_steam_set_lobby_data as *const () as *const c_void
        }
        "SteamAPI_ISteamMatchmaking_GetLobbyOwner" if LOBBY_FILE_PATH.get().is_some() => {
            if ORIG_STEAM_GET_LOBBY_OWNER.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam lobby export: {name}"));
            }
            hooked_steam_get_lobby_owner as *const () as *const c_void
        }
        "SteamAPI_ISteamMatchmaking_SetLobbyJoinable" if LOBBY_FILE_PATH.get().is_some() => {
            if ORIG_STEAM_SET_LOBBY_JOINABLE.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam lobby export: {name}"));
            }
            hooked_steam_set_lobby_joinable as *const () as *const c_void
        }
        "SteamAPI_ISteamMatchmaking_SetLobbyType" if LOBBY_FILE_PATH.get().is_some() => {
            if ORIG_STEAM_SET_LOBBY_TYPE.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam lobby export: {name}"));
            }
            hooked_steam_set_lobby_type as *const () as *const c_void
        }
        "SteamAPI_ISteamMatchmaking_GetNumLobbyMembers" if LOBBY_FILE_PATH.get().is_some() => {
            if ORIG_STEAM_GET_NUM_LOBBY_MEMBERS.swap(real_ptr as usize, Ordering::AcqRel) == 0 {
                log_bridge(&format!("Hooked Steam lobby export: {name}"));
            }
            hooked_steam_get_num_lobby_members as *const () as *const c_void
        }
        _ => real_ptr,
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
    if real_ptr.is_null()
        || (LOBBY_FILE_PATH.get().is_none()
            && JOIN_CMD_FILE_PATH.get().is_none()
            && OVERLAY_CMD_FILE_PATH.get().is_none()
            && OVERLAY_EVENTS_FILE_PATH.get().is_none()
            && WORKSHOP_LIVE_FILE_PATH.get().is_none()
            && !EXTERNAL_OVERLAY_ENABLED.load(Ordering::Acquire))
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
        return wrap_steam_export_if_needed(&name, real_ptr);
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
    let mut aligned_start = if raw_start > 0 {
        match data[raw_start..].iter().position(|&b| b == b'\n') {
            Some(off) if raw_start + off + 1 < data.len() => raw_start + off + 1,
            _ => raw_start,
        }
    } else {
        0
    };
    // O(1) UTF-8 boundary alignment: skip up to 3 leading continuation bytes.
    let mut skipped = 0usize;
    while aligned_start < data.len() && skipped < 3 && (data[aligned_start] & 0xC0) == 0x80 {
        aligned_start += 1;
        skipped += 1;
    }
    let clean = String::from_utf8_lossy(&data[aligned_start..]);
    let tmp_path = path.with_extension(format!("log.tmp.{}", std::process::id()));
    if fs::write(&tmp_path, clean.as_bytes()).is_ok() {
        if fs::rename(&tmp_path, path).is_err() {
            let _ = fs::remove_file(&tmp_path);
            let _ = fs::write(path, clean.as_bytes());
        }
    } else {
        let _ = fs::write(path, clean.as_bytes());
    }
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
    if EXTRA_SKIP_IAT_MODULES
        .get()
        .is_some_and(|list| list.iter().any(|skip| skip == file_name))
    {
        return true;
    }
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
    let _gle = LastErrorGuard::new();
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

    const WRITE_INTENT_FLAGS: u32 =
        0x4000_0000 | 0x1000_0000 | 0x0002 | 0x0004 | 0x0001_0000 | 0x0004_0000 | 0x0008_0000;
    const OPEN_EXISTING_DISP: u32 = 3;
    if (dw_desired_access & WRITE_INTENT_FLAGS) == 0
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

    const WRITE_INTENT_FLAGS: u32 =
        0x4000_0000 | 0x1000_0000 | 0x0002 | 0x0004 | 0x0001_0000 | 0x0004_0000 | 0x0008_0000;
    const OPEN_EXISTING_DISP: u32 = 3;
    if (dw_desired_access & WRITE_INTENT_FLAGS) == 0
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
        const READABLE_MASK: u32 = 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80;
        if (mbi.Protect & READABLE_MASK) == 0 {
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
    let Some(size_of_image) = opt
        .checked_add(56)
        .and_then(|a| read_mapped_u32(a))
        .map(|v| v as usize)
    else {
        return slots;
    };
    if size_of_image < 0x100 {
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
        import_dir_addr
            .checked_add(4)
            .and_then(|a| read_mapped_u32(a))
            .map(|v| v as usize),
    ) else {
        return slots;
    };
    if import_rva == 0 || import_size < 20 || import_rva >= size_of_image {
        return slots;
    }

    for idx_desc in 0..256usize {
        let Some(desc_rel) = idx_desc.checked_mul(20) else {
            break;
        };
        if desc_rel.saturating_add(20) > import_size
            || import_rva.saturating_add(desc_rel).saturating_add(20) > size_of_image
        {
            break;
        }
        let Some(desc_addr) = module_base
            .checked_add(import_rva)
            .and_then(|base| base.checked_add(desc_rel))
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

unsafe fn find_mapped_pe64_all_iat_slots_for_dll<F: Fn(&str) -> bool>(
    module_base: usize,
    dll_matcher: F,
) -> Vec<(String, usize)> {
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
    let Some(size_of_image) = opt
        .checked_add(56)
        .and_then(|a| read_mapped_u32(a))
        .map(|v| v as usize)
    else {
        return slots;
    };
    if size_of_image < 0x100 {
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
        import_dir_addr
            .checked_add(4)
            .and_then(|a| read_mapped_u32(a))
            .map(|v| v as usize),
    ) else {
        return slots;
    };
    if import_rva == 0 || import_size < 20 || import_rva >= size_of_image {
        return slots;
    }

    for idx_desc in 0..256usize {
        let Some(desc_rel) = idx_desc.checked_mul(20) else {
            break;
        };
        if desc_rel.saturating_add(20) > import_size
            || import_rva.saturating_add(desc_rel).saturating_add(20) > size_of_image
        {
            break;
        }
        let Some(desc_addr) = module_base
            .checked_add(import_rva)
            .and_then(|base| base.checked_add(desc_rel))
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
                if let Some(slot_addr) = module_base
                    .checked_add(first_thunk)
                    .and_then(|a| a.checked_add(idx * 8))
                {
                    if is_readable_range(slot_addr, std::mem::size_of::<usize>()) {
                        slots.push((func_name, slot_addr));
                    }
                }
            }
        }
    }
    slots
}

unsafe fn write_iat_slot(slot_addr: usize, hook_fn: usize) -> bool {
    if !slot_addr.is_multiple_of(std::mem::align_of::<AtomicUsize>()) {
        return false;
    }
    let mut mbi: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
    let queried = VirtualQuery(
        slot_addr as *const c_void,
        &mut mbi,
        std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
    );
    if queried == 0 || mbi.State != MEM_COMMIT {
        return false;
    }
    const WRITABLE_MASK: u32 = 0x04 | 0x08 | 0x40 | 0x80;
    const EXEC_MASK: u32 = 0x10 | 0x20 | 0x40 | 0x80;
    let already_writable = (mbi.Protect & WRITABLE_MASK) != 0;
    let is_exec = (mbi.Protect & EXEC_MASK) != 0;
    let target_prot: PAGE_PROTECTION_FLAGS = if is_exec {
        0x40 /* PAGE_EXECUTE_READWRITE */
    } else {
        PAGE_READWRITE
    };

    let mut old_prot: PAGE_PROTECTION_FLAGS = 0;
    if !already_writable
        && VirtualProtect(
            slot_addr as *const c_void,
            std::mem::size_of::<usize>(),
            target_prot,
            &mut old_prot,
        ) == 0
    {
        return false;
    }

    let atomic_slot = &*(slot_addr as *const AtomicUsize);
    if atomic_slot.load(Ordering::Acquire) != hook_fn {
        atomic_slot.store(hook_fn, Ordering::Release);
    }

    if !already_writable {
        let mut tmp_prot: PAGE_PROTECTION_FLAGS = 0;
        let _ = VirtualProtect(
            slot_addr as *const c_void,
            std::mem::size_of::<usize>(),
            old_prot,
            &mut tmp_prot,
        );
    }
    true
}

unsafe fn ensure_steam_bridge_loaded_for_static_import() -> Option<HMODULE> {
    let existing = STEAM_BRIDGE_HMODULE.load(Ordering::Acquire);
    if existing != 0 {
        return Some(existing as HMODULE);
    }
    let redirect = STEAM_BRIDGE_PATH_UTF16.get()?;
    let hmod = load_dll_bridge_redirect(
        "steam_api64.dll (static import)",
        "IAT",
        "Steam LAN bridge",
        redirect,
        &LOGGED_STEAM_REDIRECT,
    );
    if hmod != 0 {
        STEAM_BRIDGE_HMODULE.store(hmod as usize, Ordering::Release);
        Some(hmod)
    } else {
        log_bridge("Failed to load Steam LAN bridge for static import redirection");
        None
    }
}

unsafe fn redirect_static_steam_imports(module_base: usize, label: &str) -> usize {
    if STEAM_BRIDGE_PATH_UTF16.get().is_none() {
        return 0;
    }
    let slots = find_mapped_pe64_all_iat_slots_for_dll(module_base, |dll_name| {
        should_redirect_steam_dll(dll_name)
    });
    if slots.is_empty() {
        return 0;
    }
    let Some(bridge_hmod) = ensure_steam_bridge_loaded_for_static_import() else {
        return 0;
    };
    let orig_gpa = ORIG_GET_PROC_ADDRESS.load(Ordering::Acquire);
    let lock = IAT_PROTECT_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut redirected = 0usize;
    for (func_name, slot_addr) in slots {
        let Ok(c_name) = std::ffi::CString::new(func_name.as_str()) else {
            continue;
        };
        let real_ptr = if orig_gpa != 0 {
            let f: FnGetProcAddress = std::mem::transmute(orig_gpa);
            f(bridge_hmod, c_name.as_ptr() as *const u8)
        } else {
            match GetProcAddress(bridge_hmod, c_name.as_ptr() as *const u8) {
                Some(f) => f as *const c_void,
                None => std::ptr::null(),
            }
        };
        if real_ptr.is_null() {
            continue;
        }
        let target_ptr = wrap_steam_export_if_needed(&func_name, real_ptr);
        if write_iat_slot(slot_addr, target_ptr as usize) {
            redirected += 1;
        }
    }
    if redirected > 0 {
        log_bridge(&format!(
            "Redirected {redirected} static steam_api import(s) in '{label}' -> Steam LAN bridge"
        ));
    }
    redirected
}

unsafe fn ensure_eos_bridge_loaded_for_static_import() -> Option<HMODULE> {
    let existing = EOS_BRIDGE_HMODULE.load(Ordering::Acquire);
    if existing != 0 {
        return Some(existing as HMODULE);
    }
    let path_utf16 = EOS_BRIDGE_PATH_UTF16.get()?;
    let orig_llw = ORIG_LOAD_LIBRARY_W.load(Ordering::Acquire);
    let hmod = if orig_llw != 0 {
        let f: FnLoadLibraryW = std::mem::transmute(orig_llw);
        f(path_utf16.as_ptr())
    } else {
        LoadLibraryW(path_utf16.as_ptr())
    };
    if hmod != 0 {
        EOS_BRIDGE_HMODULE.store(hmod as usize, Ordering::Release);
        Some(hmod)
    } else {
        log_bridge("Failed to load EOS LAN bridge for static import redirection");
        None
    }
}

unsafe fn redirect_static_eos_imports(module_base: usize, label: &str) -> usize {
    if EOS_BRIDGE_PATH_UTF16.get().is_none() {
        return 0;
    }
    let slots = find_mapped_pe64_all_iat_slots_for_dll(module_base, should_redirect_eos_dll);
    if slots.is_empty() {
        return 0;
    }
    let Some(bridge_hmod) = ensure_eos_bridge_loaded_for_static_import() else {
        return 0;
    };
    let orig_gpa = ORIG_GET_PROC_ADDRESS.load(Ordering::Acquire);
    let lock = IAT_PROTECT_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    let mut redirected = 0usize;
    for (func_name, slot_addr) in slots {
        let Ok(c_name) = std::ffi::CString::new(func_name.as_str()) else {
            continue;
        };
        let real_ptr = if orig_gpa != 0 {
            let f: FnGetProcAddress = std::mem::transmute(orig_gpa);
            f(bridge_hmod, c_name.as_ptr() as *const u8)
        } else {
            match GetProcAddress(bridge_hmod, c_name.as_ptr() as *const u8) {
                Some(f) => f as *const c_void,
                None => std::ptr::null(),
            }
        };
        if real_ptr.is_null() {
            continue;
        }
        if write_iat_slot(slot_addr, real_ptr as usize) {
            redirected += 1;
        }
    }
    if redirected > 0 {
        log_bridge(&format!(
            "Redirected {redirected} static EOS import(s) in '{label}' -> EOS LAN bridge"
        ));
    }
    redirected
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
        if write_iat_slot(slot_addr, hook_fn) {
            patched_any = true;
        }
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
        if (LOBBY_FILE_PATH.get().is_some()
            || JOIN_CMD_FILE_PATH.get().is_some()
            || OVERLAY_CMD_FILE_PATH.get().is_some()
            || OVERLAY_EVENTS_FILE_PATH.get().is_some()
            || WORKSHOP_LIVE_FILE_PATH.get().is_some()
            || ABI_ALIASES.get().is_some()
            || EXTERNAL_OVERLAY_ENABLED.load(Ordering::Acquire))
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
    let is_winsock = |d: &str| d.eq_ignore_ascii_case("ws2_32.dll");
    if LAN_BROADCAST_TARGETS.get().is_some_and(|v| !v.is_empty()) {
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
    if DNS_REDIRECT_RULES.get().is_some_and(|v| !v.is_empty()) {
        if patch_iat_slot(
            module_base,
            is_winsock,
            "getaddrinfo",
            hooked_getaddrinfo as *const () as usize,
        ) {
            sock_hits += 1;
        }
        if patch_iat_slot(
            module_base,
            is_winsock,
            "GetAddrInfoW",
            hooked_getaddrinfo_w as *const () as usize,
        ) {
            sock_hits += 1;
        }
    }
    if TCP_PORT_REDIRECTS.get().is_some_and(|m| !m.is_empty())
        && patch_iat_slot(
            module_base,
            is_winsock,
            "connect",
            hooked_connect as *const () as usize,
        )
    {
        sock_hits += 1;
    }

    let static_steam_hits = redirect_static_steam_imports(module_base, label);
    let static_eos_hits = redirect_static_eos_imports(module_base, label);

    if loader_hits > 0
        || file_hits > 0
        || sock_hits > 0
        || static_steam_hits > 0
        || static_eos_hits > 0
    {
        log_bridge(&format!(
            "Patched module '{label}' (base=0x{module_base:x}): loader_hooks={loader_hits}, file_hooks={file_hits}, winsock_hooks={sock_hits}, static_steam_hooks={static_steam_hits}, static_eos_hooks={static_eos_hits}"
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
        if let Some(f) = GetProcAddress(ws2, c"getaddrinfo".as_ptr() as *const u8) {
            ORIG_GETADDRINFO.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(ws2, c"GetAddrInfoW".as_ptr() as *const u8) {
            ORIG_GETADDRINFO_W.store(f as usize, Ordering::Release);
        }
        if let Some(f) = GetProcAddress(ws2, c"connect".as_ptr() as *const u8) {
            ORIG_CONNECT.store(f as usize, Ordering::Release);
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
    if let Ok(ws_live_file) = std::env::var("LOCALMULTI_WORKSHOP_LIVE_FILE") {
        let trimmed = ws_live_file.trim();
        if !trimmed.is_empty() {
            let _ = WORKSHOP_LIVE_FILE_PATH.set(trimmed.to_string());
            log_bridge(&format!(
                "Real-time Workshop manifest configured: {trimmed}"
            ));
        }
    }
    if let Ok(ws_prio_file) = std::env::var("LOCALMULTI_WORKSHOP_PRIORITY_FILE") {
        let trimmed = ws_prio_file.trim();
        if !trimmed.is_empty() {
            let _ = WORKSHOP_PRIORITY_FILE_PATH.set(trimmed.to_string());
        }
    }
    if let Ok(app_id_raw) = std::env::var("LOCALMULTI_STEAM_APP_ID") {
        if let Ok(app_id) = app_id_raw.trim().parse::<u32>() {
            STEAM_APP_ID_U32.store(app_id, Ordering::Release);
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
    if let Ok(raw_skip) = std::env::var("LOCALMULTI_SKIP_IAT_MODULES") {
        let parsed = parse_skip_iat_modules(&raw_skip);
        if !parsed.is_empty() {
            log_bridge(&format!(
                "Configured {} extra skip IAT module(s) from recipe",
                parsed.len()
            ));
            let _ = EXTRA_SKIP_IAT_MODULES.set(parsed);
        }
    }
    if let Ok(raw_aliases) = std::env::var("LOCALMULTI_ABI_ALIASES") {
        let parsed = parse_abi_aliases(&raw_aliases);
        if !parsed.is_empty() {
            log_bridge(&format!(
                "Configured {} ABI interface alias(es) from recipe",
                parsed.len()
            ));
            let _ = ABI_ALIASES.set(parsed);
        }
    }
    if let Ok(raw_dns) = std::env::var("LOCALMULTI_DNS_REDIRECTS") {
        let parsed = parse_dns_redirects(&raw_dns);
        if !parsed.is_empty() {
            log_bridge(&format!(
                "Configured {} WinSock DNS redirect rule(s)",
                parsed.len()
            ));
            let _ = DNS_REDIRECT_RULES.set(parsed);
        }
    }
    if let Ok(raw_ports) = std::env::var("LOCALMULTI_TCP_PORT_REDIRECTS") {
        let parsed = parse_tcp_port_redirects(&raw_ports);
        if !parsed.is_empty() {
            log_bridge(&format!(
                "Configured {} WinSock TCP port redirect rule(s)",
                parsed.len()
            ));
            let _ = TCP_PORT_REDIRECTS.set(parsed);
        }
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

    if let Ok(ext_ov) = std::env::var("LOCALMULTI_EXTERNAL_OVERLAY") {
        if ext_ov.trim() == "1" {
            EXTERNAL_OVERLAY_ENABLED.store(true, Ordering::Release);
            log_bridge("External Rust overlay mode enabled (gbe_fork GPU overlay replaced)");
        }
    }
    if let Ok(ov_events) = std::env::var("LOCALMULTI_OVERLAY_EVENTS_FILE") {
        let trimmed = ov_events.trim();
        if !trimmed.is_empty() {
            let _ = OVERLAY_EVENTS_FILE_PATH.set(trimmed.to_string());
            log_bridge(&format!("Overlay events file configured: {trimmed}"));
        }
    }
    if let Ok(ov_cmd) = std::env::var("LOCALMULTI_OVERLAY_CMD_FILE") {
        let trimmed = ov_cmd.trim();
        if !trimmed.is_empty() {
            let _ = OVERLAY_CMD_FILE_PATH.set(trimmed.to_string());
            log_bridge(&format!("Overlay cmd file configured: {trimmed}"));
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

        let ok_addr = (&cb_ok as *const CCallbackBase) as usize;
        let bad_addr = (&cb_bad as *const CCallbackBase) as usize;
        {
            let lock = REGISTERED_LOBBY_JOIN_CALLBACKS.get_or_init(|| Mutex::new(Vec::new()));
            let mut reg = lock.lock().unwrap();
            reg.push(ok_addr);
            reg.push(bad_addr);
        }
        let count = unsafe {
            dispatch_lobby_join_to_callbacks(
                &[bad_addr, ok_addr],
                109775240967234373,
                76561198000000001,
            )
        };
        assert_eq!(count, 1);
        assert_eq!(CALL_COUNT.load(Ordering::Acquire), 1);
        assert_eq!(GOT_LOBBY.load(Ordering::Acquire), 109775240967234373);
        assert_eq!(GOT_FRIEND.load(Ordering::Acquire), 76561198000000001);
    }

    #[test]
    fn rotate_log_handles_broken_utf8_in_linear_time() {
        let dir = std::env::temp_dir().join(format!("lm_bridge_rot_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("bridge.log");
        let mut data = vec![b'A'; 650 * 1024];
        data[100 * 1024] = b'\n';
        // Inject invalid UTF-8 byte near the tail to ensure O(1) alignment.
        let last = data.len() - 5;
        data[last] = 0xFF;
        fs::write(&log_path, &data).unwrap();

        let started = std::time::Instant::now();
        rotate_log_if_oversized(&log_path, 256 * 1024, 128 * 1024);
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        let rotated = fs::read(&log_path).unwrap();
        assert!(rotated.len() <= 132 * 1024);
        assert!(std::str::from_utf8(&rotated).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn overlay_helpers_and_payload_abi_match() {
        assert_eq!(std::mem::size_of::<OverlayActivatedPayloadBuf>(), 1);
        assert_eq!(parse_overlay_cmd_contents("1\n"), Some(1));
        assert_eq!(parse_overlay_cmd_contents(" 0 "), Some(0));
        assert_eq!(parse_overlay_cmd_contents("invalid"), None);
        assert_eq!(
            escape_json_str("ACH_\"1\"\\test\n"),
            "ACH_\\\"1\\\"\\\\test\\n"
        );
    }

    #[test]
    fn lobby_watcher_vtable_extracts_lobby_id_from_payload() {
        let lobby_id: u64 = 109_775_241_764_605_329;
        let payload = [lobby_id, 0u64, 1u64];
        let mut cb = CCallbackBase {
            vtable: &BRIDGE_LOBBY_WATCHER_VTABLE,
            m_n_callback_flags: 0,
            m_i_callback: K_I_CALLBACK_LOBBY_ENTER,
        };
        unsafe {
            assert_eq!(
                ((*cb.vtable).get_callback_size_bytes)(&mut cb),
                LOBBY_CALLBACK_STRUCT_SIZE
            );
            LAST_CAPTURED_LOBBY_ID.store(0, Ordering::Release);
            ((*cb.vtable).run)(&mut cb, payload.as_ptr() as *mut c_void);
            assert_eq!(LAST_CAPTURED_LOBBY_ID.load(Ordering::Acquire), lobby_id);
        }
    }

    #[test]
    fn download_item_result_abi_and_live_tsv_parser() {
        assert_eq!(std::mem::size_of::<DownloadItemResultPayload>(), 24);
        let sample =
            "3813990972\tready\t24239463\t1797697771\t24239463\tC:\\Users\\Test\\Мы один человек\n\
                      3819891789\tdownloading\t317140658\t0\t79285164\t\n\
                      invalid\tline\n";
        let map = parse_live_workshop_tsv(sample);
        assert_eq!(map.len(), 2);
        let r = map.get(&3813990972).unwrap();
        assert!(r.ready);
        assert_eq!(r.size_bytes, 24_239_463);
        assert!(r.path.contains("Мы один человек"));
        let d = map.get(&3819891789).unwrap();
        assert!(!d.ready);
        assert_eq!(d.downloaded_bytes, 79_285_164);
    }

    #[test]
    fn item_installed_and_subscribed_list_changed_abi_match() {
        assert_eq!(std::mem::size_of::<ItemInstalledPayload>(), 32);
        assert_eq!(
            std::mem::size_of::<UserSubscribedItemsListChangedPayload>(),
            4
        );
        assert_eq!(
            windows_short_path_ascii(r"C:\Games\Workshop\3813990972").as_deref(),
            Some(r"C:\Games\Workshop\3813990972")
        );
        assert_eq!(windows_short_path_ascii(""), None);
    }

    #[test]
    fn parses_skip_iat_and_abi_aliases() {
        assert_eq!(
            parse_skip_iat_modules("Foo.dll, bar.DLL; ../evil.dll; C:\\bad.dll"),
            vec!["foo.dll".to_string(), "bar.dll".to_string()]
        );
        let aliases =
            parse_abi_aliases("ISteamNetworkingSockets013=ISteamNetworkingSockets012; badpair");
        assert_eq!(
            aliases
                .get("ISteamNetworkingSockets013")
                .map(String::as_str),
            Some("ISteamNetworkingSockets012")
        );
        assert_eq!(aliases.len(), 1);
    }

    #[test]
    fn matches_dns_wildcard_and_tcp_port_redirects() {
        let rules = parse_dns_redirects(
            "ns.photonengine.io=127.0.0.1; *.exitgames.com=127.0.0.1; bad=not_an_ip",
        );
        assert_eq!(rules.len(), 2);
        assert_eq!(
            match_dns_redirect("NS.PHOTONENGINE.IO.", &rules),
            Some("127.0.0.1")
        );
        assert_eq!(
            match_dns_redirect("eu.ns.exitgames.com", &rules),
            Some("127.0.0.1")
        );
        assert_eq!(match_dns_redirect("example.org", &rules), None);

        let ports = parse_tcp_port_redirects("4530=14530; 4531=14531; bad=0");
        assert_eq!(ports.get(&4530).copied(), Some(14530));
        assert_eq!(ports.get(&4531).copied(), Some(14531));
        assert_eq!(ports.len(), 2);
    }
}
