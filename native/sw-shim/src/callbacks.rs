//! Dual callback dispatcher supporting classic `CCallbackBase` and `ManualDispatch`.
//! Clean-room MSVC x64 layout: `Run(pvParam, bIOFailure, hCall)` slot 0, `Run(pvParam)` slot 1,
//! `GetCallbackSizeBytes()` slot 2.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;

pub const K_I_CALLBACK_LOBBY_DATA_UPDATE: i32 = 505;
pub const K_I_CALLBACK_LOBBY_ENTER: i32 = 504;
pub const K_I_CALLBACK_LOBBY_CREATED: i32 = 513;
pub const K_I_CALLBACK_LOBBY_MATCH_LIST: i32 = 510;
pub const K_I_CALLBACK_GAME_LOBBY_JOIN_REQUESTED: i32 = 333;
pub const K_I_CALLBACK_P2P_SESSION_REQUEST: i32 = 1202;

#[repr(C)]
pub struct CCallbackBaseVTable {
    pub run_call_result: unsafe extern "system" fn(*mut CCallbackBase, *mut c_void, u8, u64),
    pub run: unsafe extern "system" fn(*mut CCallbackBase, *mut c_void),
    pub get_callback_size_bytes: unsafe extern "system" fn(*mut CCallbackBase) -> i32,
}

#[repr(C)]
pub struct CCallbackBase {
    pub vtable: *const CCallbackBaseVTable,
    pub m_n_callback_flags: u8,
    pub m_i_callback: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CallbackMsg {
    pub m_h_steam_user: i32,
    pub m_i_callback: i32,
    pub m_pub_param: *mut u8,
    pub m_cub_param: i32,
}

#[derive(Clone)]
pub struct QueuedCallback {
    pub callback_id: i32,
    pub api_call: Option<u64>,
    pub payload: Vec<u8>,
}

pub struct PendingDispatch {
    pub call_result_targets: Vec<usize>,
    pub listener_targets: Vec<usize>,
    pub api_call: Option<u64>,
    pub payload: Vec<u8>,
}

impl PendingDispatch {
    /// Executes collected callbacks WITHOUT holding any runtime state mutex.
    pub unsafe fn execute_all(items: Vec<PendingDispatch>) -> usize {
        let mut dispatched = 0usize;
        for mut item in items {
            let payload_ptr = item.payload.as_mut_ptr() as *mut c_void;
            if let Some(call_id) = item.api_call {
                for addr in item.call_result_targets {
                    let cb = addr as *mut CCallbackBase;
                    if !cb.is_null() && !(*cb).vtable.is_null() {
                        ((*(*cb).vtable).run_call_result)(cb, payload_ptr, 0, call_id);
                        dispatched += 1;
                    }
                }
            }
            for addr in item.listener_targets {
                let cb = addr as *mut CCallbackBase;
                if !cb.is_null() && !(*cb).vtable.is_null() {
                    ((*(*cb).vtable).run)(cb, payload_ptr);
                    dispatched += 1;
                }
            }
        }
        dispatched
    }
}

pub struct CallbackDispatcher {
    listeners: HashMap<i32, Vec<usize>>,
    call_results: HashMap<u64, Vec<usize>>,
    queue: VecDeque<QueuedCallback>,
    completed_calls: HashMap<u64, (i32, Vec<u8>)>,
    manual_dispatch_enabled: bool,
    active_manual_buf: Vec<u8>,
    next_api_call: u64,
}

impl Default for CallbackDispatcher {
    fn default() -> Self {
        Self {
            listeners: HashMap::new(),
            call_results: HashMap::new(),
            queue: VecDeque::new(),
            completed_calls: HashMap::new(),
            manual_dispatch_enabled: false,
            active_manual_buf: Vec::new(),
            next_api_call: 1,
        }
    }
}

impl CallbackDispatcher {
    pub fn alloc_api_call(&mut self) -> u64 {
        let id = self.next_api_call;
        self.next_api_call = self.next_api_call.wrapping_add(1).max(1);
        id
    }

    pub fn enable_manual_dispatch(&mut self) {
        self.manual_dispatch_enabled = true;
    }

    pub fn is_manual_dispatch(&self) -> bool {
        self.manual_dispatch_enabled
    }

    pub fn register_callback(&mut self, cb_ptr: *mut CCallbackBase, callback_id: i32) {
        if cb_ptr.is_null() {
            return;
        }
        let addr = cb_ptr as usize;
        let list = self.listeners.entry(callback_id).or_default();
        if !list.contains(&addr) {
            list.push(addr);
        }
    }

    pub fn unregister_callback(&mut self, cb_ptr: *mut CCallbackBase) {
        let addr = cb_ptr as usize;
        for list in self.listeners.values_mut() {
            list.retain(|&x| x != addr);
        }
    }

    pub fn register_call_result(&mut self, cb_ptr: *mut CCallbackBase, api_call: u64) {
        if cb_ptr.is_null() || api_call == 0 {
            return;
        }
        let addr = cb_ptr as usize;
        let list = self.call_results.entry(api_call).or_default();
        if !list.contains(&addr) {
            list.push(addr);
        }
    }

    pub fn unregister_call_result(&mut self, cb_ptr: *mut CCallbackBase, api_call: u64) {
        let addr = cb_ptr as usize;
        if let Some(list) = self.call_results.get_mut(&api_call) {
            list.retain(|&x| x != addr);
        }
    }

    pub fn push_callback(&mut self, callback_id: i32, payload: Vec<u8>) {
        self.queue.push_back(QueuedCallback {
            callback_id,
            api_call: None,
            payload,
        });
    }

    pub fn push_call_result(&mut self, api_call: u64, callback_id: i32, payload: Vec<u8>) {
        self.completed_calls
            .insert(api_call, (callback_id, payload.clone()));
        self.queue.push_back(QueuedCallback {
            callback_id,
            api_call: Some(api_call),
            payload,
        });
    }

    /// Collects pending callbacks while holding the dispatcher lock so callers can
    /// drop their mutex before invoking game code (prevents re-entrancy deadlocks).
    pub fn take_pending_dispatches(&mut self) -> Vec<PendingDispatch> {
        let items: Vec<QueuedCallback> = self.queue.drain(..).collect();
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let call_result_targets = item
                .api_call
                .and_then(|id| self.call_results.remove(&id))
                .unwrap_or_default();
            let listener_targets = self
                .listeners
                .get(&item.callback_id)
                .cloned()
                .unwrap_or_default();
            out.push(PendingDispatch {
                call_result_targets,
                listener_targets,
                api_call: item.api_call,
                payload: item.payload,
            });
        }
        out
    }

    /// Classic `SteamAPI_RunCallbacks()` dispatch.
    pub unsafe fn run_callbacks(&mut self) -> usize {
        let pending = self.take_pending_dispatches();
        PendingDispatch::execute_all(pending)
    }

    /// `SteamAPI_ManualDispatch_GetNextCallback()`
    pub fn manual_get_next(&mut self, out_msg: &mut CallbackMsg) -> bool {
        let Some(next) = self.queue.pop_front() else {
            return false;
        };
        self.active_manual_buf = next.payload;
        out_msg.m_h_steam_user = 1;
        out_msg.m_i_callback = next.callback_id;
        out_msg.m_pub_param = self.active_manual_buf.as_mut_ptr();
        out_msg.m_cub_param = self.active_manual_buf.len() as i32;
        true
    }

    /// `SteamAPI_ManualDispatch_FreeLastCallback()`
    pub fn manual_free_last(&mut self) {
        self.active_manual_buf.clear();
    }

    /// `SteamAPI_ManualDispatch_GetAPICallResult()`
    pub unsafe fn manual_get_api_call_result(
        &mut self,
        api_call: u64,
        out_buf: *mut u8,
        cub_callback: i32,
        callback_expected: i32,
    ) -> bool {
        let Some((cid, bytes)) = self.completed_calls.remove(&api_call) else {
            return false;
        };
        if cid != callback_expected || out_buf.is_null() || cub_callback <= 0 {
            return false;
        }
        let n = bytes.len().min(cub_callback as usize);
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, n);
        }
        true
    }
}
