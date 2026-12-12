#![cfg(windows)]

pub mod iat;

use crate::iat::find_iat_slot_rva;
use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{BOOL, FALSE, HANDLE, HINSTANCE, HMODULE, TRUE};
use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR, SOCKADDR_IN};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, LoadLibraryExW, LoadLibraryW, LOAD_LIBRARY_FLAGS,
};
use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_PROTECTION_FLAGS, PAGE_READWRITE};
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::System::Threading::CreateThread;

static ORIG_LOAD_LIBRARY_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_LOAD_LIBRARY_EX_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_SENDTO: AtomicUsize = AtomicUsize::new(0);

static STEAM_BRIDGE_PATH_UTF16: OnceLock<Vec<u16>> = OnceLock::new();
static LAN_HOST_IP_BE: OnceLock<u32> = OnceLock::new();
static BRIDGE_LOG_PATH: OnceLock<String> = OnceLock::new();

type FnLoadLibraryW = unsafe extern "system" fn(*const u16) -> HMODULE;
type FnLoadLibraryExW =
    unsafe extern "system" fn(*const u16, HANDLE, LOAD_LIBRARY_FLAGS) -> HMODULE;
type FnSendTo = unsafe extern "system" fn(usize, *const u8, i32, i32, *const SOCKADDR, i32) -> i32;

fn log_bridge(msg: &str) {
    if let Some(path) = BRIDGE_LOG_PATH.get() {
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "[localmulti-bridge pid={}] {msg}", std::process::id());
        }
    }
}

unsafe fn utf16_ptr_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    while len < 1024 && *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    String::from_utf16(slice).ok()
}

fn should_redirect_steam_dll(path_str: &str) -> bool {
    let file_name = Path::new(path_str)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path_str);
    file_name.eq_ignore_ascii_case("steam_api64.dll")
        || file_name.eq_ignore_ascii_case("steam_api.dll")
}

unsafe extern "system" fn hooked_load_library_w(lp_lib_file_name: *const u16) -> HMODULE {
    if let Some(path) = utf16_ptr_to_string(lp_lib_file_name) {
        if should_redirect_steam_dll(&path) {
            if let Some(redirect) = STEAM_BRIDGE_PATH_UTF16.get() {
                log_bridge(&format!(
                    "Redirecting LoadLibraryW({path}) to Steam LAN bridge"
                ));
                let orig = ORIG_LOAD_LIBRARY_W.load(Ordering::Acquire);
                if orig != 0 {
                    let f: FnLoadLibraryW = std::mem::transmute(orig);
                    return f(redirect.as_ptr());
                }
                return LoadLibraryW(redirect.as_ptr());
            }
        }
    }
    let orig = ORIG_LOAD_LIBRARY_W.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnLoadLibraryW = std::mem::transmute(orig);
        f(lp_lib_file_name)
    } else {
        LoadLibraryW(lp_lib_file_name)
    }
}

unsafe extern "system" fn hooked_load_library_ex_w(
    lp_lib_file_name: *const u16,
    h_file: HANDLE,
    dw_flags: LOAD_LIBRARY_FLAGS,
) -> HMODULE {
    if let Some(path) = utf16_ptr_to_string(lp_lib_file_name) {
        if should_redirect_steam_dll(&path) {
            if let Some(redirect) = STEAM_BRIDGE_PATH_UTF16.get() {
                log_bridge(&format!(
                    "Redirecting LoadLibraryExW({path}) to Steam LAN bridge"
                ));
                let orig = ORIG_LOAD_LIBRARY_EX_W.load(Ordering::Acquire);
                if orig != 0 {
                    let f: FnLoadLibraryExW = std::mem::transmute(orig);
                    return f(redirect.as_ptr(), h_file, dw_flags);
                }
                return LoadLibraryExW(redirect.as_ptr(), h_file, dw_flags);
            }
        }
    }
    let orig = ORIG_LOAD_LIBRARY_EX_W.load(Ordering::Acquire);
    if orig != 0 {
        let f: FnLoadLibraryExW = std::mem::transmute(orig);
        f(lp_lib_file_name, h_file, dw_flags)
    } else {
        LoadLibraryExW(lp_lib_file_name, h_file, dw_flags)
    }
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
    let orig_fn: FnSendTo = std::mem::transmute(orig);
    let res = orig_fn(s, buf, len, flags, to, tolen);

    if !to.is_null() && tolen >= std::mem::size_of::<SOCKADDR_IN>() as i32 {
        let sin = &*(to as *const SOCKADDR_IN);
        if sin.sin_family == AF_INET {
            let dest_ip = u32::from_be(sin.sin_addr.S_un.S_addr);
            if dest_ip == 0xFFFF_FFFF {
                if let Some(&host_ip_be) = LAN_HOST_IP_BE.get() {
                    let mut cloned = *sin;
                    cloned.sin_addr.S_un.S_addr = host_ip_be;
                    let _ = orig_fn(
                        s,
                        buf,
                        len,
                        flags,
                        (&cloned as *const SOCKADDR_IN) as *const SOCKADDR,
                        tolen,
                    );
                }
            }
        }
    }

    res
}

unsafe fn patch_iat_in_module(
    module_base: usize,
    target_dll: &str,
    target_func: &str,
    hook_fn: usize,
    orig_slot: &AtomicUsize,
) -> bool {
    if module_base == 0 {
        return false;
    }
    // View up to 64 MiB max of mapped PE image header + IAT safely via bounds-checked parser
    let max_view = 64 * 1024 * 1024;
    let image = std::slice::from_raw_parts(module_base as *const u8, max_view);
    let Some(hit) = find_iat_slot_rva(image, target_dll, target_func) else {
        return false;
    };

    let slot_ptr = (module_base + hit.iat_entry_rva) as *mut usize;
    let mut old_prot: PAGE_PROTECTION_FLAGS = 0;
    if VirtualProtect(
        slot_ptr as *const c_void,
        std::mem::size_of::<usize>(),
        PAGE_READWRITE,
        &mut old_prot,
    ) == 0
    {
        return false;
    }

    let current = *slot_ptr;
    if current != hook_fn {
        let _ = orig_slot.compare_exchange(0, current, Ordering::AcqRel, Ordering::Acquire);
        *slot_ptr = hook_fn;
    }
    let mut tmp_prot: PAGE_PROTECTION_FLAGS = 0;
    let _ = VirtualProtect(
        slot_ptr as *const c_void,
        std::mem::size_of::<usize>(),
        old_prot,
        &mut tmp_prot,
    );
    true
}

fn to_utf16_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn init_worker(_param: *mut c_void) -> u32 {
    if let Ok(log_path) = std::env::var("LOCALMULTI_BRIDGE_LOG") {
        let _ = BRIDGE_LOG_PATH.set(log_path);
    }
    log_bridge("Bridge thread started (Zero-Overwrite)");

    let exe_base = GetModuleHandleW(std::ptr::null()) as usize;
    let unity_name = to_utf16_nul("UnityPlayer.dll");
    let unity_base = GetModuleHandleW(unity_name.as_ptr()) as usize;

    if let Ok(steam_bridge) = std::env::var("LOCALMULTI_STEAM_BRIDGE_DLL") {
        let p = Path::new(&steam_bridge);
        if p.is_file()
            && fs::symlink_metadata(p)
                .map(|m| !m.file_type().is_symlink())
                .unwrap_or(false)
        {
            let _ = STEAM_BRIDGE_PATH_UTF16.set(to_utf16_nul(&steam_bridge));
            for base in [exe_base, unity_base] {
                if base != 0 {
                    let h1 = patch_iat_in_module(
                        base,
                        "kernel32.dll",
                        "LoadLibraryW",
                        hooked_load_library_w as *const () as usize,
                        &ORIG_LOAD_LIBRARY_W,
                    );
                    let h2 = patch_iat_in_module(
                        base,
                        "kernel32.dll",
                        "LoadLibraryExW",
                        hooked_load_library_ex_w as *const () as usize,
                        &ORIG_LOAD_LIBRARY_EX_W,
                    );
                    log_bridge(&format!("Steam IAT hooks on base=0x{base:x}: LoadLibraryW={h1}, LoadLibraryExW={h2}"));
                }
            }
        }
    }

    if let Ok(host_ip_str) = std::env::var("LOCALMULTI_LAN_HOST_IP") {
        if let Ok(ip) = host_ip_str.trim().parse::<Ipv4Addr>() {
            let ip_be = u32::from(ip).to_be();
            let _ = LAN_HOST_IP_BE.set(ip_be);
            for base in [exe_base, unity_base] {
                if base != 0 {
                    let hs = patch_iat_in_module(
                        base,
                        "ws2_32.dll",
                        "sendto",
                        hooked_sendto as *const () as usize,
                        &ORIG_SENDTO,
                    );
                    log_bridge(&format!("WinSock sendto hook on base=0x{base:x}: {hs}"));
                }
            }
        }
    }

    0
}

/// # Safety
/// Standard Windows DLL entry point invoked by the OS loader; spawns a worker thread
/// on `DLL_PROCESS_ATTACH` to avoid performing IAT patching under the loader lock.
#[no_mangle]
pub unsafe extern "system" fn DllMain(
    _hinst_dll: HINSTANCE,
    fdw_reason: u32,
    _lpv_reserved: *mut c_void,
) -> BOOL {
    if fdw_reason == DLL_PROCESS_ATTACH {
        let handle = CreateThread(
            std::ptr::null(),
            0,
            Some(init_worker),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
        );
        if handle != 0 {
            windows_sys::Win32::Foundation::CloseHandle(handle);
        } else {
            return FALSE;
        }
    }
    TRUE
}
