use crate::achievements;
use crate::settings;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindowBuilder,
};

const OVERLAY_WINDOW_LABEL: &str = "overlay";
const TOAST_TTL: Duration = Duration::from_secs(5);
const FOCUS_LOSS_GRACE: Duration = Duration::from_millis(350);
const WATCH_TICK: Duration = Duration::from_millis(35);
const EVENTS_POLL_EVERY_TICKS: u32 = 6; // ~210 ms
const ACH_FILE_POLL_EVERY_TICKS: u32 = 43; // ~1.5 s
const MAX_NOTES_COUNT: usize = 16;
const MAX_NOTE_TITLE_CHARS: usize = 64;
const MAX_NOTE_CONTENT_CHARS: usize = 8192;
const MAX_NOTES_FILE_BYTES: u64 = 128 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GameNote {
    pub id: String,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default = "default_note_opacity")]
    pub opacity: u8,
}

fn default_note_opacity() -> u8 {
    75
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn notes_file_path(data_root: &Path, game_id: &str) -> PathBuf {
    let slug = crate::steam_bridge::sanitize_game_slug(game_id);
    data_root.join("notes").join(format!("{slug}.json"))
}

pub fn load_game_notes(data_root: &Path, game_id: &str) -> Vec<GameNote> {
    let path = notes_file_path(data_root, game_id);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_NOTES_FILE_BYTES {
        return Vec::new();
    }
    let Ok(file) = fs::File::open(&path) else {
        return Vec::new();
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_NOTES_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_NOTES_FILE_BYTES
    {
        return Vec::new();
    }
    let Ok(mut notes) = serde_json::from_slice::<Vec<GameNote>>(&bytes) else {
        return Vec::new();
    };
    notes.truncate(MAX_NOTES_COUNT);
    for note in &mut notes {
        note.opacity = note.opacity.clamp(35, 100);
    }
    notes
}

pub fn save_game_notes(
    data_root: &Path,
    game_id: &str,
    notes: Vec<GameNote>,
) -> Result<Vec<GameNote>, String> {
    let mut cleaned: Vec<GameNote> = Vec::with_capacity(notes.len().min(MAX_NOTES_COUNT));
    for (idx, n) in notes.into_iter().take(MAX_NOTES_COUNT).enumerate() {
        let id = localmulti_protocol::sanitize_text(&n.id, 48);
        let id = if id.is_empty() {
            format!("note_{}", idx + 1)
        } else {
            id
        };
        let title = localmulti_protocol::sanitize_text(&n.title, MAX_NOTE_TITLE_CHARS);
        let title = if title.is_empty() {
            "Заметка".to_string()
        } else {
            title
        };
        let content: String = n
            .content
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
            .take(MAX_NOTE_CONTENT_CHARS)
            .collect();
        cleaned.push(GameNote {
            id,
            title,
            content,
            pinned: n.pinned,
            opacity: n.opacity.clamp(35, 100),
        });
    }

    let path = notes_file_path(data_root, game_id);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Не удалось создать папку заметок: {e}"))?;
    }
    let json = serde_json::to_vec_pretty(&cleaned)
        .map_err(|e| format!("Ошибка сериализации заметок: {e}"))?;
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&tmp, &json).map_err(|e| format!("Ошибка записи заметок: {e}"))?;
    fs::rename(&tmp, &path).or_else(|_| {
        let _ = fs::remove_file(&tmp);
        fs::write(&path, &json).map_err(|e| format!("Ошибка сохранения заметок: {e}"))
    })?;
    Ok(cleaned)
}

#[derive(Debug, Clone)]
pub struct OverlayAttachedGame {
    pub pid: u32,
    pub game_id: String,
    pub game_name: String,
    pub steam_app_id: Option<String>,
    pub rt_dir: PathBuf,
    pub saves_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayStatePayload {
    pub interactive: bool,
    pub active_tab: String,
    pub attached_game_id: Option<String>,
    pub attached_game_name: Option<String>,
    pub steam_app_id: Option<String>,
    pub attached_since_epoch_ms: Option<u64>,
    pub has_pinned_note: bool,
    pub exclusive_fullscreen_hint: bool,
    pub hotkey: String,
    pub toast_corner: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlayToastPayload {
    pub id: u64,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub icon_data_url: Option<String>,
    pub progress_cur: Option<u32>,
    pub progress_max: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BridgeOverlayEvent {
    OpenOverlay {
        #[serde(default)]
        dialog: String,
    },
    OpenInviteDialog {
        #[serde(rename = "lobbyId", default)]
        lobby_id: String,
    },
    AchievementUnlocked {
        #[serde(rename = "apiName")]
        api_name: String,
    },
    AchievementProgress {
        #[serde(rename = "apiName")]
        api_name: String,
        cur: u32,
        max: u32,
    },
}

pub fn parse_bridge_overlay_event_line(line: &str) -> Option<BridgeOverlayEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return None;
    }
    serde_json::from_str::<BridgeOverlayEvent>(trimmed).ok()
}

pub fn clamp_overlay_rect(x: i32, y: i32, w: i32, h: i32) -> (i32, i32, u32, u32) {
    let cw = w.clamp(640, 7680) as u32;
    let ch = h.clamp(420, 4320) as u32;
    (x.clamp(-16_000, 16_000), y.clamp(-16_000, 16_000), cw, ch)
}

#[derive(Default)]
struct OverlayInner {
    generation: u64,
    interactive: bool,
    interactive_opened_at: Option<Instant>,
    active_tab: String,
    attached: Option<OverlayAttachedGame>,
    attached_since_epoch_ms: Option<u64>,
    has_pinned_note: bool,
    game_hwnd: isize,
    last_rect: Option<(i32, i32, u32, u32)>,
    exclusive_fullscreen_hint: bool,
    toast_visible_until: Option<Instant>,
    hotkey: String,
    toast_corner: String,
}

#[derive(Clone, Default)]
pub struct OverlayManager {
    inner: Arc<Mutex<OverlayInner>>,
    next_toast_id: Arc<AtomicU64>,
}

#[cfg(windows)]
mod win32 {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Rect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct MonitorInfo {
        pub cb_size: u32,
        pub rc_monitor: Rect,
        pub rc_work: Rect,
        pub dw_flags: u32,
    }

    pub const GWL_STYLE: i32 = -16;
    pub const GWL_EXSTYLE: i32 = -20;
    pub const WS_POPUP: isize = 0x8000_0000_u32 as isize;
    pub const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
    pub const WS_EX_NOACTIVATE: isize = 0x0800_0000;
    pub const SW_SHOWNOACTIVATE: i32 = 4;
    pub const HWND_TOPMOST: isize = -1;
    pub const SWP_NOACTIVATE: u32 = 0x0010;
    pub const SWP_NOOWNERZORDER: u32 = 0x0200;
    pub const MONITOR_DEFAULTTONEAREST: u32 = 2;
    pub const SM_CXSCREEN: i32 = 0;
    pub const SM_CYSCREEN: i32 = 1;
    pub const VK_SHIFT: i32 = 0x10;
    pub const VK_TAB: i32 = 0x09;
    pub const VK_MENU: i32 = 0x12;
    pub const VK_L: i32 = 0x4C;
    pub const VK_ESCAPE: i32 = 0x1B;
    pub const GA_ROOTOWNER: u32 = 3;
    pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    pub const STILL_ACTIVE: u32 = 259;

    extern "system" {
        pub fn EnumWindows(cb: extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
        pub fn GetWindowThreadProcessId(hwnd: isize, lpdw_process_id: *mut u32) -> u32;
        pub fn IsWindowVisible(hwnd: isize) -> i32;
        pub fn IsIconic(hwnd: isize) -> i32;
        pub fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
        pub fn GetWindowLongPtrW(hwnd: isize, n_index: i32) -> isize;
        pub fn SetWindowLongPtrW(hwnd: isize, n_index: i32, dw_new_long: isize) -> isize;
        pub fn GetForegroundWindow() -> isize;
        pub fn GetAncestor(hwnd: isize, ga_flags: u32) -> isize;
        pub fn SetForegroundWindow(hwnd: isize) -> i32;
        pub fn ShowWindow(hwnd: isize, n_cmd_show: i32) -> i32;
        pub fn SetWindowPos(
            hwnd: isize,
            hwnd_insert_after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
        pub fn MonitorFromWindow(hwnd: isize, dw_flags: u32) -> isize;
        pub fn GetMonitorInfoW(hmonitor: isize, lpmi: *mut MonitorInfo) -> i32;
        pub fn ClipCursor(rect: *const Rect) -> i32;
        pub fn GetSystemMetrics(n_index: i32) -> i32;
        pub fn GetAsyncKeyState(v_key: i32) -> i16;
        pub fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
        pub fn GetExitCodeProcess(process: isize, exit_code: *mut u32) -> i32;
        pub fn CloseHandle(handle: isize) -> i32;
    }

    struct SearchCtx {
        target_pid: u32,
        best_hwnd: isize,
        best_area: i64,
    }

    extern "system" fn enum_proc(hwnd: isize, lparam: isize) -> i32 {
        unsafe {
            let ctx = &mut *(lparam as *mut SearchCtx);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != ctx.target_pid || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return 1;
            }
            let mut rc = Rect::default();
            if GetWindowRect(hwnd, &mut rc) == 0 {
                return 1;
            }
            let w = (rc.right - rc.left).max(0) as i64;
            let h = (rc.bottom - rc.top).max(0) as i64;
            let area = w * h;
            if w >= 320 && h >= 200 && area > ctx.best_area {
                ctx.best_area = area;
                ctx.best_hwnd = hwnd;
            }
            1
        }
    }

    pub fn find_main_hwnd_for_pid(pid: u32) -> isize {
        let mut ctx = SearchCtx {
            target_pid: pid,
            best_hwnd: 0,
            best_area: 0,
        };
        unsafe {
            EnumWindows(enum_proc, (&mut ctx as *mut SearchCtx) as isize);
        }
        ctx.best_hwnd
    }

    pub fn window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32, bool)> {
        if hwnd == 0 {
            return None;
        }
        let mut rc = Rect::default();
        let ok = unsafe { GetWindowRect(hwnd, &mut rc) };
        if ok == 0 {
            return None;
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w <= 0 || h <= 0 {
            return None;
        }
        let (sx, sy) = monitor_size_for_hwnd(hwnd);
        let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
        let looks_fullscreen = (style & WS_POPUP) != 0 && w >= sx && h >= sy;
        Some((rc.left, rc.top, w, h, looks_fullscreen))
    }

    pub fn monitor_size_for_hwnd(hwnd: isize) -> (i32, i32) {
        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        if mon != 0 {
            let mut mi = MonitorInfo {
                cb_size: std::mem::size_of::<MonitorInfo>() as u32,
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(mon, &mut mi) } != 0 {
                let mw = mi.rc_monitor.right - mi.rc_monitor.left;
                let mh = mi.rc_monitor.bottom - mi.rc_monitor.top;
                if mw > 0 && mh > 0 {
                    return (mw, mh);
                }
            }
        }
        primary_screen_size()
    }

    pub fn set_window_pos_topmost(hwnd: isize, x: i32, y: i32, w: u32, h: u32) -> bool {
        if hwnd == 0 {
            return false;
        }
        unsafe {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                x,
                y,
                w as i32,
                h as i32,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            ) != 0
        }
    }

    pub fn release_cursor_clip() {
        unsafe {
            ClipCursor(std::ptr::null());
        }
    }

    pub fn primary_screen_size() -> (i32, i32) {
        let sx = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1280);
        let sy = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(720);
        (sx, sy)
    }

    pub fn set_no_activate(hwnd: isize, no_activate: bool) {
        if hwnd == 0 {
            return;
        }
        unsafe {
            let mut ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            ex |= WS_EX_TOOLWINDOW;
            if no_activate {
                ex |= WS_EX_NOACTIVATE;
            } else {
                ex &= !WS_EX_NOACTIVATE;
            }
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex);
        }
    }

    pub fn show_no_activate(hwnd: isize) {
        if hwnd != 0 {
            unsafe {
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    pub fn is_pid_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle == 0 {
                return false;
            }
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            ok != 0 && code == STILL_ACTIVE
        }
    }

    pub fn key_down(vk: i32) -> bool {
        unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
    }

    pub fn foreground_hwnd() -> isize {
        unsafe { GetForegroundWindow() }
    }

    pub fn root_owner(hwnd: isize) -> isize {
        if hwnd == 0 {
            0
        } else {
            unsafe { GetAncestor(hwnd, GA_ROOTOWNER) }
        }
    }

    pub fn window_pid(hwnd: isize) -> u32 {
        if hwnd == 0 {
            return 0;
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
        }
        pid
    }

    pub fn is_minimized(hwnd: isize) -> bool {
        hwnd != 0 && unsafe { IsIconic(hwnd) != 0 }
    }

    pub fn set_foreground(hwnd: isize) {
        if hwnd != 0 {
            unsafe {
                SetForegroundWindow(hwnd);
            }
        }
    }
}

fn write_overlay_cmd_file(game: &OverlayAttachedGame, active: bool) {
    let _ = fs::create_dir_all(&game.rt_dir);
    let target = game.rt_dir.join("overlay_cmd.txt");
    let tmp = game
        .rt_dir
        .join(format!("overlay_cmd.{}.tmp", std::process::id()));
    let content = if active { "1" } else { "0" };
    if fs::write(&tmp, content).is_ok() && fs::rename(&tmp, &target).is_err() {
        let _ = fs::remove_file(&tmp);
        let _ = fs::write(&target, content);
    }
}

fn normalize_tab(raw: Option<&str>) -> String {
    match raw.unwrap_or("lobby").trim() {
        "achievements" => "achievements".to_string(),
        "actions" => "actions".to_string(),
        _ => "lobby".to_string(),
    }
}

fn should_dismiss_after_grace(interactive: bool, opened_at: Option<Instant>, now: Instant) -> bool {
    if !interactive {
        return false;
    }
    match opened_at {
        Some(t) => now.saturating_duration_since(t) >= FOCUS_LOSS_GRACE,
        None => true,
    }
}

impl OverlayManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sync_settings(&self, settings: &settings::UiSettings) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.hotkey = settings.overlay_hotkey.clone();
            guard.toast_corner = settings.overlay_toast_corner.clone();
        }
    }

    pub fn state_payload(&self) -> OverlayStatePayload {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        OverlayStatePayload {
            interactive: guard.interactive,
            active_tab: if guard.active_tab.is_empty() {
                "lobby".to_string()
            } else {
                guard.active_tab.clone()
            },
            attached_game_id: guard.attached.as_ref().map(|g| g.game_id.clone()),
            attached_game_name: guard.attached.as_ref().map(|g| g.game_name.clone()),
            steam_app_id: guard.attached.as_ref().and_then(|g| g.steam_app_id.clone()),
            attached_since_epoch_ms: guard.attached_since_epoch_ms,
            has_pinned_note: guard.has_pinned_note,
            exclusive_fullscreen_hint: guard.exclusive_fullscreen_hint,
            hotkey: if guard.hotkey.is_empty() {
                "shift_tab_and_alt_l".to_string()
            } else {
                guard.hotkey.clone()
            },
            toast_corner: if guard.toast_corner.is_empty() {
                "bottom-right".to_string()
            } else {
                guard.toast_corner.clone()
            },
        }
    }

    pub fn has_attached_game(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.attached.is_some())
            .unwrap_or(false)
    }

    pub fn set_has_pinned_note(&self, app: &AppHandle, has_pinned: bool) {
        let (attached, interactive, toast_live) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.has_pinned_note = has_pinned;
            let live = guard
                .toast_visible_until
                .is_some_and(|until| Instant::now() < until);
            (guard.attached.is_some(), guard.interactive, live)
        };
        if !interactive {
            if has_pinned && attached {
                if let Ok(win) = self.ensure_overlay_window(app) {
                    let rect = self.resolve_target_rect();
                    self.position_window(&win, rect);
                    let _ = win.set_ignore_cursor_events(true);
                    #[cfg(windows)]
                    if let Ok(hwnd) = win.hwnd() {
                        win32::set_no_activate(hwnd.0 as isize, true);
                        win32::show_no_activate(hwnd.0 as isize);
                    }
                    #[cfg(not(windows))]
                    let _ = win.show();
                }
            } else if !has_pinned && !toast_live {
                if let Some(win) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
                    let _ = win.hide();
                }
            }
        }
        let _ = app.emit("overlay-state-changed", self.state_payload());
    }

    fn ensure_overlay_window(&self, app: &AppHandle) -> Result<tauri::WebviewWindow, String> {
        if let Some(existing) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
            return Ok(existing);
        }
        let win = WebviewWindowBuilder::new(
            app,
            OVERLAY_WINDOW_LABEL,
            WebviewUrl::App("overlay.html".into()),
        )
        .title("LocalMulti Overlay")
        .decorations(false)
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .shadow(false)
        .focused(false)
        .resizable(false)
        .zoom_hotkeys_enabled(false)
        .devtools(false)
        .inner_size(1280.0, 720.0)
        .build()
        .map_err(|e| format!("Не удалось создать окно внешнего оверлея: {e}"))?;
        let _ = win.set_ignore_cursor_events(true);
        #[cfg(windows)]
        if let Ok(hwnd) = win.hwnd() {
            win32::set_no_activate(hwnd.0 as isize, true);
        }
        let mgr = self.clone();
        let app_handle = app.clone();
        let win_clone = win.clone();
        win.on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::Focused(false)) {
                #[cfg(windows)]
                {
                    let ov_hwnd = win_clone.hwnd().map(|h| h.0 as isize).unwrap_or(0);
                    let fg = win32::foreground_hwnd();
                    if ov_hwnd != 0 && (fg == ov_hwnd || win32::root_owner(fg) == ov_hwnd) {
                        return;
                    }
                }
                mgr.dismiss_on_focus_loss(&app_handle);
            }
        });
        Ok(win)
    }

    fn position_window(&self, win: &tauri::WebviewWindow, rect: (i32, i32, u32, u32)) {
        #[cfg(windows)]
        if let Ok(hwnd) = win.hwnd() {
            if win32::set_window_pos_topmost(hwnd.0 as isize, rect.0, rect.1, rect.2, rect.3) {
                return;
            }
        }
        let _ = win.set_position(PhysicalPosition::new(rect.0, rect.1));
        let _ = win.set_size(PhysicalSize::new(rect.2, rect.3));
    }

    fn resolve_target_rect(&self) -> (i32, i32, u32, u32) {
        #[cfg(windows)]
        {
            let hwnd = self.inner.lock().map(|g| g.game_hwnd).unwrap_or(0);
            if let Some((x, y, w, h, _)) = win32::window_rect(hwnd) {
                return clamp_overlay_rect(x, y, w, h);
            }
            let (sx, sy) = win32::primary_screen_size();
            clamp_overlay_rect(0, 0, sx, sy)
        }
        #[cfg(not(windows))]
        {
            (0, 0, 1280, 720)
        }
    }

    pub fn set_interactive(
        &self,
        app: &AppHandle,
        interactive: bool,
        tab: Option<&str>,
    ) -> Result<OverlayStatePayload, String> {
        self.set_interactive_ex(app, interactive, tab, true)
    }

    pub fn set_interactive_ex(
        &self,
        app: &AppHandle,
        interactive: bool,
        tab: Option<&str>,
        restore_game_focus: bool,
    ) -> Result<OverlayStatePayload, String> {
        let win = self.ensure_overlay_window(app)?;
        let (attached, game_hwnd, toast_active, has_pinned) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.interactive = interactive;
            guard.interactive_opened_at = if interactive {
                Some(Instant::now())
            } else {
                None
            };
            if tab.is_some() || guard.active_tab.is_empty() {
                guard.active_tab = normalize_tab(tab);
            }
            let toast_live = guard
                .toast_visible_until
                .is_some_and(|until| Instant::now() < until);
            (
                guard.attached.clone(),
                guard.game_hwnd,
                toast_live,
                guard.has_pinned_note,
            )
        };

        let rect = self.resolve_target_rect();
        if interactive {
            self.position_window(&win, rect);
            if let Some(ref g) = attached {
                write_overlay_cmd_file(g, true);
            }
            let _ = win.set_ignore_cursor_events(false);
            #[cfg(windows)]
            {
                win32::release_cursor_clip();
                if let Ok(hwnd) = win.hwnd() {
                    win32::set_no_activate(hwnd.0 as isize, false);
                }
            }
            let _ = win.show();
            let _ = win.set_focus();
        } else {
            if let Some(ref g) = attached {
                write_overlay_cmd_file(g, false);
            }
            let _ = win.set_ignore_cursor_events(true);
            #[cfg(windows)]
            if let Ok(hwnd) = win.hwnd() {
                win32::set_no_activate(hwnd.0 as isize, true);
            }
            if !restore_game_focus || (!toast_active && !has_pinned) {
                let _ = win.hide();
            }
            #[cfg(windows)]
            if restore_game_focus && game_hwnd != 0 {
                win32::set_foreground(game_hwnd);
            }
        }

        let payload = self.state_payload();
        let _ = app.emit("overlay-state-changed", &payload);
        Ok(payload)
    }

    pub fn dismiss_on_focus_loss(&self, app: &AppHandle) {
        let should_dismiss = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            should_dismiss_after_grace(
                guard.interactive,
                guard.interactive_opened_at,
                Instant::now(),
            )
        };
        if should_dismiss {
            let _ = self.set_interactive_ex(app, false, None, false);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_toast(
        &self,
        app: &AppHandle,
        kind: &str,
        title: String,
        body: String,
        icon_data_url: Option<String>,
        progress_cur: Option<u32>,
        progress_max: Option<u32>,
    ) {
        let id = self.next_toast_id.fetch_add(1, Ordering::Relaxed) + 1;
        let payload = OverlayToastPayload {
            id,
            kind: kind.to_string(),
            title,
            body,
            icon_data_url,
            progress_cur,
            progress_max,
        };

        let _ = app.emit_to("main", "overlay-toast", &payload);

        let (interactive, attached_pid, game_hwnd) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.toast_visible_until = Some(Instant::now() + TOAST_TTL);
            (
                guard.interactive,
                guard.attached.as_ref().map(|g| g.pid).unwrap_or(0),
                guard.game_hwnd,
            )
        };

        if let Ok(win) = self.ensure_overlay_window(app) {
            let rect = self.resolve_target_rect();
            if !interactive {
                let mut should_show = true;
                #[cfg(windows)]
                if game_hwnd != 0 {
                    let fg = win32::foreground_hwnd();
                    let ov_hwnd = win.hwnd().map(|h| h.0 as isize).unwrap_or(0);
                    should_show = fg != 0
                        && (fg == game_hwnd
                            || (attached_pid != 0 && win32::window_pid(fg) == attached_pid)
                            || (ov_hwnd != 0
                                && (fg == ov_hwnd || win32::root_owner(fg) == ov_hwnd)));
                }
                #[cfg(not(windows))]
                let _ = (attached_pid, game_hwnd);
                if should_show {
                    self.position_window(&win, rect);
                    let _ = win.set_ignore_cursor_events(true);
                    #[cfg(windows)]
                    if let Ok(hwnd) = win.hwnd() {
                        win32::set_no_activate(hwnd.0 as isize, true);
                        win32::show_no_activate(hwnd.0 as isize);
                    }
                    #[cfg(not(windows))]
                    let _ = win.show();
                }
            }
            let _ = win.emit("overlay-toast", &payload);
        }
    }

    pub fn attach_game(
        &self,
        app: AppHandle,
        game: OverlayAttachedGame,
        settings_lock: Arc<Mutex<settings::UiSettings>>,
    ) {
        let initial_pinned = load_game_notes(&crate::local_data_root(), &game.game_id)
            .iter()
            .any(|n| n.pinned);
        let my_gen = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.generation = guard.generation.wrapping_add(1);
            guard.attached = Some(game.clone());
            guard.attached_since_epoch_ms = Some(now_epoch_ms());
            guard.has_pinned_note = initial_pinned;
            guard.game_hwnd = 0;
            guard.last_rect = None;
            guard.exclusive_fullscreen_hint = false;
            guard.generation
        };

        if let Ok(s) = settings_lock.lock() {
            self.sync_settings(&s);
        }
        let _ = self.ensure_overlay_window(&app);
        if initial_pinned {
            self.set_has_pinned_note(&app, true);
        }
        let _ = app.emit("overlay-state-changed", self.state_payload());

        let mgr = self.clone();
        std::thread::spawn(move || {
            let events_path = game.rt_dir.join("overlay_events.jsonl");
            let mut events_offset = 0u64;
            let mut events_byte_buf: Vec<u8> = Vec::new();
            let mut announced_ach: HashSet<String> =
                achievements::read_earned_achievements(&game.saves_dir)
                    .into_iter()
                    .filter(|(_, r)| r.unlocked)
                    .map(|(k, _)| k)
                    .collect();

            let mut was_shift_tab = false;
            let mut was_alt_l = false;
            let mut was_esc = false;
            let mut hidden_for_focus_loss = false;
            let mut tick_count = 0u32;

            loop {
                std::thread::sleep(WATCH_TICK);
                tick_count = tick_count.wrapping_add(1);

                let (is_current, is_interactive, toast_until, has_pinned) = {
                    let guard = mgr.inner.lock().unwrap_or_else(|e| e.into_inner());
                    (
                        guard.generation == my_gen,
                        guard.interactive,
                        guard.toast_visible_until,
                        guard.has_pinned_note,
                    )
                };
                if !is_current {
                    break;
                }

                #[cfg(windows)]
                if !win32::is_pid_alive(game.pid) {
                    break;
                }

                let (ext_enabled, hotkey_mode) = settings_lock
                    .lock()
                    .map(|s| (s.external_overlay_enabled, s.overlay_hotkey.clone()))
                    .unwrap_or((true, "shift_tab_and_alt_l".to_string()));

                #[cfg(windows)]
                {
                    let hwnd = win32::find_main_hwnd_for_pid(game.pid);
                    if hwnd != 0 {
                        if let Some((x, y, w, h, full)) = win32::window_rect(hwnd) {
                            let clamped = clamp_overlay_rect(x, y, w, h);
                            let changed = {
                                let mut guard = mgr.inner.lock().unwrap_or_else(|e| e.into_inner());
                                guard.game_hwnd = hwnd;
                                let rect_changed = guard.last_rect != Some(clamped);
                                let fs_changed = guard.exclusive_fullscreen_hint != full;
                                guard.last_rect = Some(clamped);
                                guard.exclusive_fullscreen_hint = full;
                                (rect_changed, fs_changed)
                            };
                            if changed.0 {
                                if let Some(win) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
                                    mgr.position_window(&win, clamped);
                                }
                            }
                            if changed.1 {
                                let _ = app.emit("overlay-state-changed", mgr.state_payload());
                            }
                        }
                    }

                    let overlay_hwnd = app
                        .get_webview_window(OVERLAY_WINDOW_LABEL)
                        .and_then(|w| w.hwnd().ok())
                        .map(|h| h.0 as isize)
                        .unwrap_or(0);
                    let fg = win32::foreground_hwnd();
                    let game_focused = fg != 0
                        && ((hwnd != 0 && fg == hwnd) || win32::window_pid(fg) == game.pid)
                        && (hwnd == 0 || !win32::is_minimized(hwnd));
                    let overlay_focused = overlay_hwnd != 0
                        && fg != 0
                        && (fg == overlay_hwnd || win32::root_owner(fg) == overlay_hwnd);
                    let in_scope = game_focused || overlay_focused;

                    if ext_enabled && in_scope {
                        if hidden_for_focus_loss {
                            hidden_for_focus_loss = false;
                            let toast_live = toast_until.is_some_and(|u| Instant::now() < u);
                            if !is_interactive && (has_pinned || toast_live) {
                                if let Some(win) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
                                    let rect = mgr.resolve_target_rect();
                                    mgr.position_window(&win, rect);
                                    let _ = win.set_ignore_cursor_events(true);
                                    if overlay_hwnd != 0 {
                                        win32::set_no_activate(overlay_hwnd, true);
                                        win32::show_no_activate(overlay_hwnd);
                                    }
                                }
                            }
                        }
                        let allow_shift_tab =
                            hotkey_mode == "shift_tab_and_alt_l" || hotkey_mode == "shift_tab";
                        let allow_alt_l =
                            hotkey_mode == "shift_tab_and_alt_l" || hotkey_mode == "alt_l";

                        let shift_tab_down = allow_shift_tab
                            && win32::key_down(win32::VK_SHIFT)
                            && win32::key_down(win32::VK_TAB);
                        let alt_l_down = allow_alt_l
                            && win32::key_down(win32::VK_MENU)
                            && win32::key_down(win32::VK_L);
                        let esc_down = is_interactive && win32::key_down(win32::VK_ESCAPE);

                        if (shift_tab_down && !was_shift_tab) || (alt_l_down && !was_alt_l) {
                            let _ = mgr.set_interactive(&app, !is_interactive, None);
                        } else if esc_down && !was_esc {
                            let _ = mgr.set_interactive(&app, false, None);
                        }
                        was_shift_tab = shift_tab_down;
                        was_alt_l = alt_l_down;
                        was_esc = esc_down;
                    } else {
                        was_shift_tab = false;
                        was_alt_l = false;
                        was_esc = false;
                        if is_interactive {
                            mgr.dismiss_on_focus_loss(&app);
                        } else if let Some(win) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
                            if win.is_visible().unwrap_or(false) {
                                let _ = win.hide();
                                hidden_for_focus_loss = true;
                            }
                        }
                    }
                }

                // Auto-hide passive overlay once toast expires (unless a note is pinned)
                if !is_interactive {
                    if let Some(until) = toast_until {
                        if Instant::now() >= until {
                            if let Ok(mut guard) = mgr.inner.lock() {
                                guard.toast_visible_until = None;
                            }
                            if !has_pinned {
                                if let Some(win) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
                                    let _ = win.hide();
                                }
                            }
                        }
                    }
                }

                // Poll bridge overlay events JSONL (~210ms)
                if tick_count.is_multiple_of(EVENTS_POLL_EVERY_TICKS) && events_path.is_file() {
                    if let Ok(mut f) = fs::File::open(&events_path) {
                        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
                        if len < events_offset {
                            events_offset = 0;
                            events_byte_buf.clear();
                        }
                        if len > events_offset && f.seek(SeekFrom::Start(events_offset)).is_ok() {
                            let mut chunk = Vec::new();
                            let to_read = (len - events_offset).min(64 * 1024);
                            if f.take(to_read).read_to_end(&mut chunk).is_ok() {
                                events_offset += chunk.len() as u64;
                                events_byte_buf.extend_from_slice(&chunk);
                                while let Some(nl) =
                                    events_byte_buf.iter().position(|&b| b == b'\n')
                                {
                                    let line_bytes: Vec<u8> =
                                        events_byte_buf.drain(..=nl).collect();
                                    let line = String::from_utf8_lossy(&line_bytes);
                                    if let Some(ev) = parse_bridge_overlay_event_line(&line) {
                                        handle_bridge_event(
                                            &mgr,
                                            &app,
                                            &game,
                                            ev,
                                            &mut announced_ach,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }

                // Fallback watcher on saves/<slug>/.../achievements.json (~1.5s)
                if tick_count.is_multiple_of(ACH_FILE_POLL_EVERY_TICKS) {
                    let earned = achievements::read_earned_achievements(&game.saves_dir);
                    let mut newly: Vec<String> = Vec::new();
                    for (api, rec) in earned {
                        if rec.unlocked && announced_ach.insert(api.clone()) {
                            newly.push(api);
                        }
                    }
                    if !newly.is_empty() {
                        let snap = achievements::load_game_achievements(
                            &crate::local_data_root(),
                            &game.game_id,
                            game.steam_app_id.as_deref(),
                        );
                        for api in newly {
                            if let Some(item) = snap.items.iter().find(|i| i.api_name == api) {
                                mgr.push_toast(
                                    &app,
                                    "achievement",
                                    format!("Достижение: {}", item.display_name),
                                    item.description.clone(),
                                    item.icon_data_url.clone(),
                                    None,
                                    None,
                                );
                            } else {
                                mgr.push_toast(
                                    &app,
                                    "achievement",
                                    format!(
                                        "Достижение: {}",
                                        achievements::format_api_name_fallback(&api)
                                    ),
                                    String::new(),
                                    None,
                                    None,
                                    None,
                                );
                            }
                        }
                        let _ = app.emit("achievements-updated", &game.game_id);
                    }
                }
            }

            // Cleanup when attached game exits (only if still our generation)
            let cleared = {
                let mut guard = mgr.inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.generation == my_gen {
                    guard.attached = None;
                    guard.attached_since_epoch_ms = None;
                    guard.has_pinned_note = false;
                    guard.interactive = false;
                    guard.game_hwnd = 0;
                    guard.last_rect = None;
                    guard.exclusive_fullscreen_hint = false;
                    true
                } else {
                    false
                }
            };
            if cleared {
                if let Some(win) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
                    let _ = win.set_ignore_cursor_events(true);
                    let _ = win.hide();
                }
                let _ = app.emit("overlay-state-changed", mgr.state_payload());
            }
        });
    }

    pub fn shutdown(&self, app: &AppHandle) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.generation = guard.generation.wrapping_add(1);
            guard.attached = None;
            guard.interactive = false;
        }
        if let Some(win) = app.get_webview_window(OVERLAY_WINDOW_LABEL) {
            let _ = win.close();
        }
    }
}

fn handle_bridge_event(
    mgr: &OverlayManager,
    app: &AppHandle,
    game: &OverlayAttachedGame,
    ev: BridgeOverlayEvent,
    announced_ach: &mut HashSet<String>,
) {
    match ev {
        BridgeOverlayEvent::OpenOverlay { dialog } => {
            let tab = if dialog.eq_ignore_ascii_case("achievements") {
                "achievements"
            } else {
                "lobby"
            };
            let _ = mgr.set_interactive(app, true, Some(tab));
        }
        BridgeOverlayEvent::OpenInviteDialog { .. } => {
            let _ = mgr.set_interactive(app, true, Some("lobby"));
        }
        BridgeOverlayEvent::AchievementUnlocked { api_name } => {
            if !announced_ach.insert(api_name.clone()) {
                return;
            }
            let snap = achievements::load_game_achievements(
                &crate::local_data_root(),
                &game.game_id,
                game.steam_app_id.as_deref(),
            );
            if let Some(item) = snap.items.iter().find(|i| i.api_name == api_name) {
                mgr.push_toast(
                    app,
                    "achievement",
                    format!("Достижение: {}", item.display_name),
                    item.description.clone(),
                    item.icon_data_url.clone(),
                    None,
                    None,
                );
            } else {
                mgr.push_toast(
                    app,
                    "achievement",
                    format!(
                        "Достижение: {}",
                        achievements::format_api_name_fallback(&api_name)
                    ),
                    String::new(),
                    None,
                    None,
                    None,
                );
            }
            let _ = app.emit("achievements-updated", &game.game_id);
        }
        BridgeOverlayEvent::AchievementProgress { api_name, cur, max } => {
            if max == 0 {
                return;
            }
            mgr.push_toast(
                app,
                "achievement_progress",
                achievements::format_api_name_fallback(&api_name),
                format!("Прогресс: {cur} / {max}"),
                None,
                Some(cur),
                Some(max),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_bridge_overlay_event_variants() {
        assert_eq!(
            parse_bridge_overlay_event_line(r#"{"type":"open_overlay","dialog":"achievements"}"#),
            Some(BridgeOverlayEvent::OpenOverlay {
                dialog: "achievements".to_string()
            })
        );
        assert_eq!(
            parse_bridge_overlay_event_line(
                r#"{"type":"open_invite_dialog","lobbyId":"109775240967234373"}"#
            ),
            Some(BridgeOverlayEvent::OpenInviteDialog {
                lobby_id: "109775240967234373".to_string()
            })
        );
        assert_eq!(
            parse_bridge_overlay_event_line(
                r#"{"type":"achievement_unlocked","apiName":"ACH_WIN"}"#
            ),
            Some(BridgeOverlayEvent::AchievementUnlocked {
                api_name: "ACH_WIN".to_string()
            })
        );
        assert_eq!(
            parse_bridge_overlay_event_line(
                r#"{"type":"achievement_progress","apiName":"ACH_KILL","cur":3,"max":10}"#
            ),
            Some(BridgeOverlayEvent::AchievementProgress {
                api_name: "ACH_KILL".to_string(),
                cur: 3,
                max: 10
            })
        );
        assert_eq!(parse_bridge_overlay_event_line("not-json"), None);
    }

    #[test]
    fn clamps_overlay_rect_to_safe_bounds() {
        assert_eq!(clamp_overlay_rect(10, 20, 200, 100), (10, 20, 640, 420));
        assert_eq!(clamp_overlay_rect(0, 0, 1920, 1080), (0, 0, 1920, 1080));
    }

    #[test]
    fn saves_and_loads_sanitized_game_notes() {
        let root = std::env::temp_dir().join(format!("localmulti_notes_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let saved = save_game_notes(
            &root,
            "steam_12345",
            vec![GameNote {
                id: "n1".to_string(),
                title: "  Сектор\x07 3  ".to_string(),
                content: "Код: 4815-B\nВзять ремкомплект".to_string(),
                pinned: true,
                opacity: 10,
            }],
        )
        .unwrap();
        assert_eq!(saved[0].title, "Сектор 3");
        assert_eq!(saved[0].opacity, 35);
        let loaded = load_game_notes(&root, "steam_12345");
        assert_eq!(loaded, saved);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn respects_focus_loss_grace_period() {
        let t0 = Instant::now();
        assert!(!should_dismiss_after_grace(
            false,
            Some(t0),
            t0 + Duration::from_secs(1)
        ));
        assert!(!should_dismiss_after_grace(
            true,
            Some(t0),
            t0 + Duration::from_millis(120)
        ));
        assert!(should_dismiss_after_grace(
            true,
            Some(t0),
            t0 + Duration::from_millis(360)
        ));
        assert!(should_dismiss_after_grace(true, None, t0));
    }
}
