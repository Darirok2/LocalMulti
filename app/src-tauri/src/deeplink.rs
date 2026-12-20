//! `localmulti://join/...` URI protocol registration in HKCU (no admin required),
//! CLI deep-link extraction, and native Win32 clipboard helpers (zero WebView2 prompts).

use crate::invite::extract_invite_code_from_text;

#[cfg(windows)]
mod win_clipboard {
    use core::ffi::c_void;
    use std::time::Duration;

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(hwnd_new_owner: isize) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn GetClipboardData(format: u32) -> isize;
        fn SetClipboardData(format: u32, hmem: isize) -> isize;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
        fn GlobalFree(hmem: isize) -> isize;
        fn GlobalLock(hmem: isize) -> *mut c_void;
        fn GlobalUnlock(hmem: isize) -> i32;
        fn GlobalSize(hmem: isize) -> usize;
    }

    struct ClipboardGuard;

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    struct GlobalLockGuard(isize);

    impl Drop for GlobalLockGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = GlobalUnlock(self.0);
            }
        }
    }

    pub fn read_unicode_text_bounded(max_units: usize) -> Option<String> {
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
                return None;
            }
            if OpenClipboard(0) == 0 {
                return None;
            }
            let _clip = ClipboardGuard;
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle == 0 {
                return None;
            }
            let byte_len = GlobalSize(handle);
            if byte_len < 2 {
                return None;
            }
            let units = (byte_len / 2).min(max_units);
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let _lock = GlobalLockGuard(handle);
            let slice = std::slice::from_raw_parts(ptr, units);
            let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            Some(String::from_utf16_lossy(&slice[..end]))
        }
    }

    pub fn write_unicode_text(text: &str) -> Result<(), String> {
        let mut utf16: Vec<u16> = text.encode_utf16().collect();
        utf16.push(0);
        let byte_len = utf16.len() * std::mem::size_of::<u16>();

        unsafe {
            let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len);
            if hmem == 0 {
                return Err("Не удалось выделить память для буфера обмена".to_string());
            }

            let dst = GlobalLock(hmem) as *mut u16;
            if dst.is_null() {
                GlobalFree(hmem);
                return Err("Не удалось заблокировать память для буфера обмена".to_string());
            }
            std::ptr::copy_nonoverlapping(utf16.as_ptr(), dst, utf16.len());
            let _ = GlobalUnlock(hmem);

            let mut opened = false;
            for attempt in 0..3 {
                if OpenClipboard(0) != 0 {
                    opened = true;
                    break;
                }
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            if !opened {
                GlobalFree(hmem);
                return Err("Буфер обмена временно занят другим приложением".to_string());
            }
            let _clip = ClipboardGuard;

            if EmptyClipboard() == 0 {
                GlobalFree(hmem);
                return Err("Не удалось очистить буфер обмена".to_string());
            }
            if SetClipboardData(CF_UNICODETEXT, hmem) == 0 {
                GlobalFree(hmem);
                return Err("Не удалось записать текст в буфер обмена".to_string());
            }
            // OS owns `hmem` once SetClipboardData succeeds.
            Ok(())
        }
    }
}

/// Reads the Windows clipboard via Win32 (`CF_UNICODETEXT`) without triggering any WebView2
/// permission dialog, and returns only a validated `LM-...` invite code if present.
pub fn read_clipboard_invite_code() -> Option<String> {
    #[cfg(windows)]
    {
        let text = win_clipboard::read_unicode_text_bounded(4608)?;
        extract_invite_code_from_text(&text)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Reads plain UTF-8 text from the Windows clipboard via Win32 (`CF_UNICODETEXT`)
/// without triggering any WebView2 permission dialog.
pub fn read_clipboard_text() -> Option<String> {
    #[cfg(windows)]
    {
        win_clipboard::read_unicode_text_bounded(16384)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Writes UTF-8 text to the Windows clipboard via Win32 (`CF_UNICODETEXT`).
pub fn write_clipboard_text(text: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_clipboard::write_unicode_text(text)
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        Ok(())
    }
}

/// Extracts a validated `LM-...` invite code from command-line arguments.
pub fn extract_pending_invite_from_args(args: &[String]) -> Option<String> {
    for arg in args {
        if let Some(code) = extract_invite_code_from_text(arg) {
            return Some(code);
        }
    }
    None
}

/// Registers the `localmulti://` custom URL protocol for the current Windows user
/// (`HKCU\Software\Classes\localmulti`) without requesting elevation.
pub fn register_localmulti_protocol() -> Result<(), String> {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let exe = std::env::current_exe()
            .map_err(|e| format!("Не удалось определить путь LocalMulti.exe: {e}"))?;
        let exe_str = exe.to_string_lossy().to_string();
        let command = format!("\"{exe_str}\" \"%1\"");

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (root, _) = hkcu
            .create_subkey(r"Software\Classes\localmulti")
            .map_err(|e| format!("Не удалось зарегистрировать localmulti:// в HKCU: {e}"))?;
        let _ = root.set_value("", &"URL:LocalMulti Protocol");
        let _ = root.set_value("URL Protocol", &"");

        let (icon_key, _) = root
            .create_subkey("DefaultIcon")
            .map_err(|e| format!("Не удалось создать DefaultIcon для localmulti://: {e}"))?;
        let _ = icon_key.set_value("", &format!("\"{exe_str}\",0"));

        let (cmd_key, _) = root
            .create_subkey(r"shell\open\command")
            .map_err(|e| format!("Не удалось создать command для localmulti://: {e}"))?;
        cmd_key
            .set_value("", &command)
            .map_err(|e| format!("Не удалось записать команду запуска localmulti://: {e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_deep_link_invite_from_args() {
        let args = vec![
            "LocalMulti.exe".to_string(),
            "--flag".to_string(),
            "localmulti://join/LM-abc123_XYZ".to_string(),
        ];
        assert_eq!(
            extract_pending_invite_from_args(&args).as_deref(),
            Some("LM-abc123_XYZ")
        );
        assert_eq!(
            extract_pending_invite_from_args(&["LocalMulti.exe".to_string()]),
            None
        );
    }
}
