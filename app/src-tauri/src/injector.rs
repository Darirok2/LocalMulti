use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{
    CloseHandle, FALSE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW,
    MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateProcessW, GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW,
    QueueUserAPC, ResumeThread, TerminateProcess, WaitForMultipleObjects, WaitForSingleObject,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, STARTUPINFOW,
};

static INIT_EVENT_SEQ: AtomicU64 = AtomicU64::new(1);

fn make_init_event_name() -> String {
    let seq = INIT_EVENT_SEQ.fetch_add(1, Ordering::Relaxed);
    format!(r"Local\LocalMultiInit_{}_{}", std::process::id(), seq)
}

/// Returns the PID of a currently running process whose full executable path matches `exe_path`
/// (case-insensitive, normalized slashes). Avoids false positives for generic names like `Game.exe`.
pub fn find_running_process_by_exe(exe_path: &Path) -> Option<u32> {
    let expected_name = exe_path.file_name()?.to_str()?;
    let raw_expected = exe_path.to_string_lossy();
    let stripped_expected = raw_expected.strip_prefix(r"\\?\").unwrap_or(&raw_expected);
    let expected_norm = stripped_expected.replace('/', "\\").to_ascii_lowercase();

    // SAFETY: Standard Win32 Toolhelp process enumeration; handles are always closed.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == 0 || snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = MaybeUninit::zeroed().assume_init();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found_pid: Option<u32> = None;

        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let proc_name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                if proc_name.eq_ignore_ascii_case(expected_name) && entry.th32ProcessID != 0 {
                    let h_proc = OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION,
                        FALSE,
                        entry.th32ProcessID,
                    );
                    if h_proc != 0 && h_proc != INVALID_HANDLE_VALUE {
                        let mut buf = [0u16; 1024];
                        let mut len = buf.len() as u32;
                        let ok = QueryFullProcessImageNameW(h_proc, 0, buf.as_mut_ptr(), &mut len);
                        let _ = CloseHandle(h_proc);
                        if ok != 0 && len > 0 {
                            let full_norm = String::from_utf16_lossy(&buf[..len as usize])
                                .replace('/', "\\")
                                .to_ascii_lowercase();
                            if full_norm == expected_norm {
                                found_pid = Some(entry.th32ProcessID);
                                break;
                            }
                        }
                    }
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found_pid
    }
}

/// Waits up to `max_wait_ms` for process `pid` to exit and returns its exit code if it exited in time.
pub fn wait_for_pid_exit(pid: u32, max_wait_ms: u32) -> Option<u32> {
    if pid == 0 {
        return None;
    }
    // SAFETY: Standard Win32 process synchronization by PID; handle is always closed before return.
    unsafe {
        let handle = OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            FALSE,
            pid,
        );
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let wait_res = WaitForSingleObject(handle, max_wait_ms);
        let code = if wait_res == WAIT_OBJECT_0 {
            let mut exit_code: u32 = 0;
            if GetExitCodeProcess(handle, &mut exit_code) != 0 {
                Some(exit_code)
            } else {
                Some(1)
            }
        } else {
            None
        };
        let _ = CloseHandle(handle);
        code
    }
}

/// Monitors a running process handle for both early-exit Crash Guard and eventual full exit.
/// Holds a single Win32 handle across the lifetime to avoid PID-reuse races.
pub fn wait_for_pid_lifecycle<F: FnOnce(u32, u64)>(
    pid: u32,
    early_window_ms: u32,
    on_early_exit: F,
) -> Option<(u32, u64)> {
    if pid == 0 {
        return None;
    }
    let started = std::time::Instant::now();
    // SAFETY: Standard Win32 process synchronization on a single owned handle.
    unsafe {
        let handle = OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            FALSE,
            pid,
        );
        if handle == 0 || handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let early_res = WaitForSingleObject(handle, early_window_ms);
        let result = if early_res == WAIT_OBJECT_0 {
            let mut exit_code: u32 = 0;
            let code = if GetExitCodeProcess(handle, &mut exit_code) != 0 {
                exit_code
            } else {
                1
            };
            let elapsed = started.elapsed().as_secs();
            on_early_exit(code, elapsed);
            Some((code, elapsed))
        } else {
            let full_res = WaitForSingleObject(handle, 0xFFFF_FFFF);
            if full_res == WAIT_OBJECT_0 {
                let mut exit_code: u32 = 0;
                let code = if GetExitCodeProcess(handle, &mut exit_code) != 0 {
                    exit_code
                } else {
                    1
                };
                Some((code, started.elapsed().as_secs()))
            } else {
                None
            }
        };
        let _ = CloseHandle(handle);
        result
    }
}

fn to_utf16_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn format_quoted_command_line(exe_path: &Path, extra_args: &[String]) -> Vec<u16> {
    let mut cmd = format!("\"{}\"", exe_path.display());
    for arg in extra_args {
        if arg.is_empty() {
            continue;
        }
        cmd.push(' ');
        if arg.contains([' ', '\t', '"']) {
            cmd.push('"');
            cmd.push_str(&arg.replace('"', "\\\""));
            cmd.push('"');
        } else {
            cmd.push_str(arg);
        }
    }
    to_utf16_nul(&cmd)
}

fn build_unicode_env_block(extra_vars: &[(String, String)]) -> Vec<u16> {
    // Win32 CREATE_UNICODE_ENVIRONMENT requires case-insensitive deduplication and
    // alphabetical ordering by uppercase UTF-16 code units.
    let mut env_entries: Vec<(Vec<u16>, String, String)> = Vec::new();
    let mut insert_or_replace = |key: String, val: String| {
        let upper_utf16: Vec<u16> = key.to_uppercase().encode_utf16().collect();
        if let Some(existing) = env_entries
            .iter_mut()
            .find(|(existing_upper, _, _)| *existing_upper == upper_utf16)
        {
            existing.1 = key;
            existing.2 = val;
        } else {
            env_entries.push((upper_utf16, key, val));
        }
    };

    for (k, v) in std::env::vars() {
        insert_or_replace(k, v);
    }
    for (k, v) in extra_vars {
        insert_or_replace(k.clone(), v.clone());
    }

    env_entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut block = Vec::new();
    for (_, k, v) in env_entries {
        let entry = format!("{k}={v}");
        block.extend(entry.encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

fn validate_pe64_executable(exe_path: &Path) -> Result<(), String> {
    use std::io::Read;
    let mut f = std::fs::File::open(exe_path)
        .map_err(|e| format!("Не удалось открыть {}: {e}", exe_path.display()))?;
    let mut hdr = vec![0u8; 4096];
    let n = f
        .read(&mut hdr)
        .map_err(|e| format!("Не удалось прочитать заголовок {}: {e}", exe_path.display()))?;
    let buf = &hdr[..n];
    if buf.len() < 0x40 || &buf[0..2] != b"MZ" {
        return Ok(());
    }
    let e_lfanew = u32::from_le_bytes([buf[0x3C], buf[0x3D], buf[0x3E], buf[0x3F]]) as usize;
    if e_lfanew.saturating_add(6) > buf.len() || &buf[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
        return Ok(());
    }
    let machine = u16::from_le_bytes([buf[e_lfanew + 4], buf[e_lfanew + 5]]);
    if machine == 0x014C {
        return Err(
            "Выбрана 32-битная (x86) игра: 64-битный мост LocalMulti не может внедряться в 32-битный процесс. Запустите её в режиме «Прямой запуск»."
                .to_string(),
        );
    }
    if machine != 0x8664 {
        return Err(format!(
            "Неподдерживаемая архитектура PE (0x{machine:04X}) для внедрения 64-битного моста"
        ));
    }
    Ok(())
}

/// Launches `exe_path` suspended and injects `bridge_dll` via Early Bird `QueueUserAPC`
/// onto the game's real main thread (`pi.hThread`), ensuring OS loader initialization and
/// allocators such as Unity 6's `mimalloc` record the main thread's TEB as `thread_main_id`.
/// Never creates a remote thread and never modifies any file inside `game_dir`.
pub fn launch_game_with_bridge(
    exe_path: &Path,
    game_dir: &Path,
    bridge_dll: &Path,
    extra_env: &[(String, String)],
    extra_args: &[String],
) -> Result<u32, String> {
    if !exe_path.is_file() {
        return Err(format!(
            "Исполняемый файл игры не найден: {}",
            exe_path.display()
        ));
    }
    if !bridge_dll.is_file() {
        return Err(format!("Не найден модуль моста: {}", bridge_dll.display()));
    }
    validate_pe64_executable(exe_path)?;

    let init_event_name = make_init_event_name();
    let init_event_w = to_utf16_nul(&init_event_name);

    let mut merged_env = extra_env.to_vec();
    merged_env.push(("LOCALMULTI_APC_INIT".to_string(), "1".to_string()));
    merged_env.push(("LOCALMULTI_INIT_EVENT".to_string(), init_event_name));

    let exe_w = to_utf16_nul(&exe_path.to_string_lossy());
    let mut cmdline_w = format_quoted_command_line(exe_path, extra_args);
    let dir_w = to_utf16_nul(&game_dir.to_string_lossy());
    let env_block = build_unicode_env_block(&merged_env);
    let dll_w = to_utf16_nul(&bridge_dll.to_string_lossy());
    let dll_byte_len = dll_w.len() * std::mem::size_of::<u16>();

    // SAFETY: Win32 suspended child process creation + Early Bird APC bridge injection.
    unsafe {
        let init_event = CreateEventW(std::ptr::null(), 1, FALSE, init_event_w.as_ptr());
        if init_event == 0 || init_event == INVALID_HANDLE_VALUE {
            return Err(
                "Не удалось создать событие синхронизации моста (CreateEventW)".to_string(),
            );
        }
        struct EventGuard(windows_sys::Win32::Foundation::HANDLE);
        impl Drop for EventGuard {
            fn drop(&mut self) {
                if self.0 != 0 && self.0 != INVALID_HANDLE_VALUE {
                    unsafe {
                        let _ = CloseHandle(self.0);
                    }
                }
            }
        }
        let _event_guard = EventGuard(init_event);

        let mut si = MaybeUninit::<STARTUPINFOW>::zeroed().assume_init();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi = MaybeUninit::<PROCESS_INFORMATION>::zeroed().assume_init();

        let created = CreateProcessW(
            exe_w.as_ptr(),
            cmdline_w.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            FALSE,
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            env_block.as_ptr() as *const c_void,
            dir_w.as_ptr(),
            &si,
            &mut pi,
        );

        if created == 0 {
            return Err("Не удалось создать процесс игры (CreateProcessW)".to_string());
        }

        let remote_mem =
            match queue_early_bird_apc_load(pi.hProcess, pi.hThread, &dll_w, dll_byte_len) {
                Ok(mem) => mem,
                Err(err) => {
                    let _ = TerminateProcess(pi.hProcess, 1);
                    let _ = CloseHandle(pi.hThread);
                    let _ = CloseHandle(pi.hProcess);
                    return Err(err);
                }
            };

        if ResumeThread(pi.hThread) == u32::MAX {
            let _ = VirtualFreeEx(pi.hProcess, remote_mem, 0, MEM_RELEASE);
            let _ = TerminateProcess(pi.hProcess, 1);
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
            return Err("Не удалось возобновить главный поток игры (ResumeThread)".to_string());
        }

        let wait_handles = [init_event, pi.hProcess];
        let wait_res = WaitForMultipleObjects(2, wait_handles.as_ptr(), FALSE, 15_000);
        let pid = pi.dwProcessId;

        if wait_res == WAIT_OBJECT_0 {
            let _ = VirtualFreeEx(pi.hProcess, remote_mem, 0, MEM_RELEASE);
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
            return Ok(pid);
        }

        if wait_res == WAIT_OBJECT_0 + 1 {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
            return Err(
                "Процесс игры завершился до завершения инициализации localmulti_bridge.dll"
                    .to_string(),
            );
        }

        if wait_res == WAIT_TIMEOUT {
            // Do not free remote_mem while the target process may still read it in LoadLibraryW.
            if find_remote_module_base(pid, "localmulti_bridge.dll").is_ok() {
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
                return Ok(pid);
            }
            let _ = TerminateProcess(pi.hProcess, 1);
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
            return Err("Таймаут инициализации localmulti_bridge.dll через APC".to_string());
        }

        let _ = TerminateProcess(pi.hProcess, 1);
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
        Err("Ошибка ожидания инициализации localmulti_bridge.dll".to_string())
    }
}

unsafe fn queue_early_bird_apc_load(
    process_handle: windows_sys::Win32::Foundation::HANDLE,
    main_thread_handle: windows_sys::Win32::Foundation::HANDLE,
    dll_w: &[u16],
    dll_byte_len: usize,
) -> Result<*mut c_void, String> {
    let remote_mem = VirtualAllocEx(
        process_handle,
        std::ptr::null(),
        dll_byte_len,
        MEM_COMMIT | MEM_RESERVE,
        PAGE_READWRITE,
    );
    if remote_mem.is_null() {
        return Err("Ошибка выделения памяти в процессе игры (VirtualAllocEx)".to_string());
    }

    let mut written = 0usize;
    let write_ok = WriteProcessMemory(
        process_handle,
        remote_mem,
        dll_w.as_ptr() as *const c_void,
        dll_byte_len,
        &mut written,
    );
    if write_ok == 0 || written != dll_byte_len {
        let _ = VirtualFreeEx(process_handle, remote_mem, 0, MEM_RELEASE);
        return Err("Ошибка записи пути моста в память процесса".to_string());
    }

    let k32_w = to_utf16_nul("kernel32.dll");
    let k32 = GetModuleHandleW(k32_w.as_ptr());
    let Some(load_lib_addr) = GetProcAddress(k32, c"LoadLibraryW".as_ptr() as *const u8) else {
        let _ = VirtualFreeEx(process_handle, remote_mem, 0, MEM_RELEASE);
        return Err("Не найден LoadLibraryW в kernel32.dll".to_string());
    };

    let ntdll_w = to_utf16_nul("ntdll.dll");
    let ntdll = GetModuleHandleW(ntdll_w.as_ptr());
    let Some(test_alert_addr) = GetProcAddress(ntdll, c"NtTestAlert".as_ptr() as *const u8) else {
        let _ = VirtualFreeEx(process_handle, remote_mem, 0, MEM_RELEASE);
        return Err("Не найден NtTestAlert в ntdll.dll".to_string());
    };

    let load_lib_apc: unsafe extern "system" fn(usize) = std::mem::transmute(load_lib_addr);
    let test_alert_apc: unsafe extern "system" fn(usize) = std::mem::transmute(test_alert_addr);

    if QueueUserAPC(Some(load_lib_apc), main_thread_handle, remote_mem as usize) == 0 {
        let _ = VirtualFreeEx(process_handle, remote_mem, 0, MEM_RELEASE);
        return Err(
            "Не удалось поставить загрузку моста в очередь главного потока (QueueUserAPC)"
                .to_string(),
        );
    }
    if QueueUserAPC(Some(test_alert_apc), main_thread_handle, 0) == 0 {
        let _ = VirtualFreeEx(process_handle, remote_mem, 0, MEM_RELEASE);
        return Err(
            "Не удалось поставить инициализацию моста в очередь главного потока (QueueUserAPC)"
                .to_string(),
        );
    }

    Ok(remote_mem)
}

unsafe fn find_remote_module_base(pid: u32, module_name: &str) -> Result<usize, String> {
    for _ in 0..8 {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid);
        if snap == INVALID_HANDLE_VALUE || snap == 0 {
            std::thread::sleep(std::time::Duration::from_millis(15));
            continue;
        }
        let mut entry: MODULEENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
        let mut ok = Module32FirstW(snap, &mut entry);
        let mut found = None;
        while ok != 0 {
            let end = entry
                .szModule
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szModule.len());
            let name = String::from_utf16_lossy(&entry.szModule[..end]);
            if name.eq_ignore_ascii_case(module_name) && !entry.modBaseAddr.is_null() {
                found = Some(entry.modBaseAddr as usize);
                break;
            }
            ok = Module32NextW(snap, &mut entry);
        }
        let _ = CloseHandle(snap);
        if let Some(base) = found {
            return Ok(base);
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    Err(format!(
        "Модуль {module_name} не найден в адресном пространстве процесса игры"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_quoted_command_line_with_spaces_and_nul() {
        let w = format_quoted_command_line(Path::new(r"C:\Program Files\My Game\game.exe"), &[]);
        assert_eq!(w.last(), Some(&0));
        let decoded = String::from_utf16_lossy(&w[..w.len() - 1]);
        assert_eq!(decoded, "\"C:\\Program Files\\My Game\\game.exe\"");

        let with_lobby = format_quoted_command_line(
            Path::new(r"C:\Program Files\My Game\game.exe"),
            &[
                "+connect_lobby".to_string(),
                "109775240967234373".to_string(),
            ],
        );
        let decoded_lobby = String::from_utf16_lossy(&with_lobby[..with_lobby.len() - 1]);
        assert_eq!(
            decoded_lobby,
            "\"C:\\Program Files\\My Game\\game.exe\" +connect_lobby 109775240967234373"
        );
    }

    #[test]
    fn builds_case_insensitive_sorted_unicode_env_block() {
        let block = build_unicode_env_block(&[
            ("zzz_custom".to_string(), "1".to_string()),
            ("Path".to_string(), "override".to_string()),
            ("AAA_FIRST".to_string(), "top".to_string()),
        ]);
        assert!(block.ends_with(&[0, 0]));
        let mut entries = Vec::new();
        let mut start = 0usize;
        for (idx, &ch) in block.iter().enumerate() {
            if ch == 0 {
                if idx == start {
                    break;
                }
                entries.push(String::from_utf16_lossy(&block[start..idx]));
                start = idx + 1;
            }
        }
        assert!(entries.iter().any(|e| e == "AAA_FIRST=top"));
        assert_eq!(
            entries
                .iter()
                .filter(|e| e
                    .split('=')
                    .next()
                    .is_some_and(|k| k.eq_ignore_ascii_case("PATH")))
                .count(),
            1
        );
        for pair in entries.windows(2) {
            let k1: Vec<u16> = pair[0]
                .split('=')
                .next()
                .unwrap()
                .to_uppercase()
                .encode_utf16()
                .collect();
            let k2: Vec<u16> = pair[1]
                .split('=')
                .next()
                .unwrap()
                .to_uppercase()
                .encode_utf16()
                .collect();
            assert!(k1 <= k2);
        }
    }

    #[test]
    fn validates_pe64_and_rejects_pe32_executable() {
        let dir = std::env::temp_dir().join(format!("localmulti_pe_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let make_pe = |machine: u16| -> Vec<u8> {
            let mut buf = vec![0u8; 0x100];
            buf[0] = b'M';
            buf[1] = b'Z';
            buf[0x3C..0x40].copy_from_slice(&(0x80u32).to_le_bytes());
            buf[0x80..0x84].copy_from_slice(b"PE\0\0");
            buf[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
            buf
        };

        let pe32 = dir.join("game32.exe");
        std::fs::write(&pe32, make_pe(0x014C)).unwrap();
        assert!(validate_pe64_executable(&pe32).is_err());

        let pe64 = dir.join("game64.exe");
        std::fs::write(&pe64, make_pe(0x8664)).unwrap();
        assert!(validate_pe64_executable(&pe64).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generates_unique_local_init_event_names() {
        let a = make_init_event_name();
        let b = make_init_event_name();
        assert!(a.starts_with(r"Local\LocalMultiInit_"));
        assert!(b.starts_with(r"Local\LocalMultiInit_"));
        assert_ne!(a, b);
    }
}
