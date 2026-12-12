use std::ffi::c_void;
use std::mem::MaybeUninit;
use std::path::Path;
use windows_sys::Win32::Foundation::{CloseHandle, FALSE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, CreateRemoteThread, ResumeThread, TerminateProcess, WaitForSingleObject,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
};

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

/// Launches `exe_path` suspended, injects `bridge_dll` into process memory via LoadLibraryW,
/// and resumes the main thread. Never modifies any file inside `game_dir`.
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

    // SAFETY: Win32 process creation + remote LoadLibraryW injection on a suspended child process.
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

        let inject_res = inject_dll_into_suspended_process(pi.hProcess, &dll_w, dll_byte_len);
        if let Err(err) = inject_res {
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
