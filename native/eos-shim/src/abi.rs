//! Clean-room C ABI types and result codes for EOS interoperability.
//! No third-party SDK headers or code are included.

use std::ffi::{c_char, c_void, CStr};

pub type EosBool = i32;
pub const EOS_TRUE: EosBool = 1;
pub const EOS_FALSE: EosBool = 0;

pub type EosResult = i32;
pub const EOS_SUCCESS: EosResult = 0;
pub const EOS_INVALID_PARAMETERS: EosResult = 3;
pub const EOS_NOT_FOUND: EosResult = 5;
pub const EOS_NOT_IMPLEMENTED: EosResult = 19;
pub const EOS_INVALID_AUTH: EosResult = 20;
pub const EOS_INVALID_USER: EosResult = 25;

pub type EosNotificationId = u64;
pub const EOS_INVALID_NOTIFICATION_ID: EosNotificationId = 0;

pub type EosHandle = *mut c_void;

/// Safely inspects the leading `api_version: i32` field common to options structs.
#[macro_export]
macro_rules! read_api_version {
    ($ptr:expr, $api_name:expr, $known_max:expr) => {{
        let _ptr = $ptr;
        if _ptr.is_null() {
            None
        } else {
            let ver = unsafe { *(_ptr as *const i32) };
            if !(1..=$known_max).contains(&ver) {
                $crate::state::log_shim(&format!(
                    "EOS unknown ApiVersion {ver} for {} (known 1..={})",
                    $api_name, $known_max
                ));
            }
            Some(ver)
        }
    }};
}

#[repr(C)]
pub struct EosInitializeOptions {
    pub api_version: i32,
    pub allocate_memory_function: *const c_void,
    pub reallocate_memory_function: *const c_void,
    pub release_memory_function: *const c_void,
    pub product_name: *const c_char,
    pub product_version: *const c_char,
}

#[repr(C)]
pub struct EosPlatformOptions {
    pub api_version: i32,
    pub reserved: *mut c_void,
    pub product_id: *const c_char,
    pub sandbox_id: *const c_char,
    pub client_id: *const c_char,
    pub client_secret: *const c_char,
    pub is_server: EosBool,
    pub encryption_key: *const c_char,
    pub override_country_code: *const c_char,
    pub override_locale_code: *const c_char,
    pub deployment_id: *const c_char,
}

#[repr(C)]
pub struct EosAuthLoginCallbackInfo {
    pub result_code: EosResult,
    pub client_data: *mut c_void,
    pub local_user_id: EosHandle,
}

pub type EosAuthOnLoginCallback = unsafe extern "system" fn(*const EosAuthLoginCallbackInfo);

#[repr(C)]
pub struct EosConnectLoginCallbackInfo {
    pub result_code: EosResult,
    pub client_data: *mut c_void,
    pub local_user_id: EosHandle,
    pub continuance_token: EosHandle,
}

pub type EosConnectOnLoginCallback = unsafe extern "system" fn(*const EosConnectLoginCallbackInfo);

#[repr(C)]
pub struct EosLobbyCreateCallbackInfo {
    pub result_code: EosResult,
    pub client_data: *mut c_void,
    pub lobby_id: *const c_char,
}

pub type EosLobbyOnCreateCallback = unsafe extern "system" fn(*const EosLobbyCreateCallbackInfo);

#[repr(C)]
pub struct EosLobbyJoinCallbackInfo {
    pub result_code: EosResult,
    pub client_data: *mut c_void,
    pub lobby_id: *const c_char,
}

pub type EosLobbyOnJoinCallback = unsafe extern "system" fn(*const EosLobbyJoinCallbackInfo);

#[repr(C)]
pub struct EosLobbySearchFindCallbackInfo {
    pub result_code: EosResult,
    pub client_data: *mut c_void,
}

pub type EosLobbySearchOnFindCallback =
    unsafe extern "system" fn(*const EosLobbySearchFindCallbackInfo);

#[repr(C)]
pub struct EosP2PQueryNatTypeCallbackInfo {
    pub result_code: EosResult,
    pub client_data: *mut c_void,
    pub nat_type: i32,
}

pub type EosP2POnQueryNatTypeCallback =
    unsafe extern "system" fn(*const EosP2PQueryNatTypeCallbackInfo);

#[repr(C)]
pub struct EosAchievementsUnlockCallbackInfo {
    pub result_code: EosResult,
    pub client_data: *mut c_void,
    pub user_id: EosHandle,
    pub achievements_count: u32,
}

pub type EosAchievementsOnUnlockCallback =
    unsafe extern "system" fn(*const EosAchievementsUnlockCallbackInfo);

pub unsafe fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    CStr::from_ptr(ptr).to_str().ok().map(|s| s.to_string())
}

pub fn result_to_cstr(code: EosResult) -> *const c_char {
    match code {
        EOS_SUCCESS => c"EOS_Success".as_ptr(),
        EOS_INVALID_PARAMETERS => c"EOS_InvalidParameters".as_ptr(),
        EOS_NOT_FOUND => c"EOS_NotFound".as_ptr(),
        EOS_NOT_IMPLEMENTED => c"EOS_NotImplemented".as_ptr(),
        EOS_INVALID_AUTH => c"EOS_InvalidAuth".as_ptr(),
        EOS_INVALID_USER => c"EOS_InvalidUser".as_ptr(),
        _ => c"EOS_UnexpectedError".as_ptr(),
    }
}
