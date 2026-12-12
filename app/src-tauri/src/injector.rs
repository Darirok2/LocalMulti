use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::path::Path;
use windows_sys::Win32::Foundation::{
    CloseHandle, FreeLibrary, FALSE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW, DONT_RESOLVE_DLL_REFERENCES,
};
use windows_sys::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, CreateRemoteThread, GetExitCodeProcess, OpenProcess, ResumeThread,
    TerminateProcess, WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, STARTUPINFOW,
};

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

fn to_utf16_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn build_unicode_env_block(extra_vars: &[(String, String)]) -> Vec<u16> {
    let mut env_map: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    for (k, v) in extra_vars {
        env_map.insert(k.clone(), v.clone());
    }

    let mut block = Vec::new();
    for (k, v) in env_map {
        let entry = format!("{k}={v}");
        block.extend(entry.encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

/// Launches `exe_path` suspended, injects `bridge_dll` via LoadLibraryW, synchronously invokes
/// `localmulti_bridge_init` before main thread execution, and then resumes the game process.
/// Never modifies any file inside `game_dir`.
pub fn launch_game_with_bridge(
    exe_path: &Path,
    game_dir: &Path,
    bridge_dll: &Path,
    extra_env: &[(String, String)],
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

    let mut exe_w = to_utf16_nul(&exe_path.to_string_lossy());
    let dir_w = to_utf16_nul(&game_dir.to_string_lossy());
    let env_block = build_unicode_env_block(extra_env);
    let dll_w = to_utf16_nul(&bridge_dll.to_string_lossy());
    let dll_byte_len = dll_w.len() * std::mem::size_of::<u16>();

    // SAFETY: Win32 suspended child process creation + two-step bridge DLL injection & init.
    unsafe {
        let mut si = MaybeUninit::<STARTUPINFOW>::zeroed().assume_init();
        si.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut pi = MaybeUninit::<PROCESS_INFORMATION>::zeroed().assume_init();

        let created = CreateProcessW(
            exe_w.as_ptr(),
            exe_w.as_mut_ptr(),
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

        if let Err(err) = inject_dll_into_suspended_process(pi.hProcess, &dll_w, dll_byte_len) {
            let _ = TerminateProcess(pi.hProcess, 1);
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
            return Err(err);
        }

        if let Err(err) = invoke_bridge_init_synchronously(pi.hProcess, pi.dwProcessId, &dll_w) {
            let _ = TerminateProcess(pi.hProcess, 1);
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
            return Err(err);
        }

        if ResumeThread(pi.hThread) == u32::MAX {
            let _ = TerminateProcess(pi.hProcess, 1);
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
            return Err("Не удалось возобновить главный поток игры (ResumeThread)".to_string());
        }

        let pid = pi.dwProcessId;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
        Ok(pid)
    }
}

unsafe fn inject_dll_into_suspended_process(
    process_handle: windows_sys::Win32::Foundation::HANDLE,
    dll_w: &[u16],
    dll_byte_len: usize,
) -> Result<(), String> {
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
    let load_lib_addr = GetProcAddress(k32, c"LoadLibraryW".as_ptr() as *const u8);
    let Some(load_lib_fn) = load_lib_addr else {
        let _ = VirtualFreeEx(process_handle, remote_mem, 0, MEM_RELEASE);
        return Err("Не найден LoadLibraryW в kernel32.dll".to_string());
    };

    let start_routine: unsafe extern "system" fn(*mut c_void) -> u32 =
        std::mem::transmute(load_lib_fn);

    let thread_handle = CreateRemoteThread(
        process_handle,
        std::ptr::null(),
        0,
        Some(start_routine),
        remote_mem,
        0,
        std::ptr::null_mut(),
    );
    if thread_handle == 0 {
        let _ = VirtualFreeEx(process_handle, remote_mem, 0, MEM_RELEASE);
        return Err("Не удалось запустить поток загрузки моста (CreateRemoteThread)".to_string());
    }

    let wait = WaitForSingleObject(thread_handle, 5000);
    let _ = CloseHandle(thread_handle);
    let _ = VirtualFreeEx(process_handle, remote_mem, 0, MEM_RELEASE);

    if wait != WAIT_OBJECT_0 {
        return Err("Таймаут загрузки localmulti_bridge.dll в процесс игры".to_string());
    }

    Ok(())
}

unsafe fn resolve_bridge_init_rva(dll_w: &[u16]) -> Result<usize, String> {
    let local_mod = LoadLibraryExW(dll_w.as_ptr(), 0, DONT_RESOLVE_DLL_REFERENCES);
    if local_mod == 0 {
        return Err("Не удалось прочитать таблицу экспортов localmulti_bridge.dll".to_string());
    }
    let proc = GetProcAddress(local_mod, c"localmulti_bridge_init".as_ptr() as *const u8);
    let rva = proc.map(|addr| (addr as usize).saturating_sub(local_mod as usize));
    let _ = FreeLibrary(local_mod);
    rva.filter(|&offset| offset > 0).ok_or_else(|| {
        "В localmulti_bridge.dll отсутствует экспорт localmulti_bridge_init".to_string()
    })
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

unsafe fn invoke_bridge_init_synchronously(
    process_handle: windows_sys::Win32::Foundation::HANDLE,
    pid: u32,
    dll_w: &[u16],
) -> Result<(), String> {
    let init_rva = resolve_bridge_init_rva(dll_w)?;
    let remote_base = find_remote_module_base(pid, "localmulti_bridge.dll")?;
    let remote_init_addr = remote_base + init_rva;

    let start_routine: unsafe extern "system" fn(*mut c_void) -> u32 =
        std::mem::transmute(remote_init_addr);
    let thread_handle = CreateRemoteThread(
        process_handle,
        std::ptr::null(),
        0,
        Some(start_routine),
        std::ptr::null_mut(),
        0,
        std::ptr::null_mut(),
    );
    if thread_handle == 0 {
        return Err("Не удалось запустить localmulti_bridge_init в процессе игры".to_string());
    }

    let wait = WaitForSingleObject(thread_handle, 5000);
    let _ = CloseHandle(thread_handle);
    if wait != WAIT_OBJECT_0 {
        return Err("Таймаут инициализации localmulti_bridge_init".to_string());
    }

    Ok(())
}
