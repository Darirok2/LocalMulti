use crate::payload::{peek_file_count, unpack_and_verify};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(feature = "embedded-payload")]
const EMBEDDED_PAYLOAD: &[u8] = include_bytes!("../../payload/payload.lmpak");

#[cfg(not(feature = "embedded-payload"))]
const EMBEDDED_PAYLOAD: &[u8] = &[];

const UNINSTALL_REG_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Uninstall\LocalMulti";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallOptions {
    pub install_dir: String,
    pub create_desktop_shortcut: bool,
    pub create_start_menu_shortcut: bool,
    pub register_uninstaller: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallProgress {
    pub step: usize,
    pub percent: u8,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallResult {
    pub install_dir: String,
    pub executable_path: String,
    pub files_installed: usize,
}

pub fn default_install_dir() -> PathBuf {
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        if !local_app.trim().is_empty() {
            return PathBuf::from(local_app).join("Programs").join("LocalMulti");
        }
    }
    PathBuf::from(r"C:\LocalMulti")
}

pub fn normalize_picked_install_dir(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let mut cleaned = trimmed.to_string();
    while cleaned.len() > 3 && (cleaned.ends_with('\\') || cleaned.ends_with('/')) {
        cleaned.pop();
    }
    // Preserve `X:\` drive root format when user picks a root like `D:` or `D:\`.
    if cleaned.len() == 2 && cleaned.as_bytes()[1] == b':' {
        cleaned.push('\\');
    }

    let already_named = Path::new(&cleaned)
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("LocalMulti"));
    if already_named {
        cleaned
    } else {
        PathBuf::from(&cleaned)
            .join("LocalMulti")
            .to_string_lossy()
            .to_string()
    }
}

pub fn validate_install_dir(dir: &Path) -> Result<PathBuf, String> {
    let raw = dir.to_string_lossy().trim().to_string();
    if raw.is_empty()
        || raw.chars().any(char::is_control)
        || raw
            .chars()
            .any(|c| matches!(c, '"' | '*' | '?' | '<' | '>' | '|'))
    {
        return Err("Путь установки содержит недопустимые символы".to_string());
    }
    if raw.starts_with(r"\\") {
        return Err("Сетевые UNC-пути не поддерживаются для установки".to_string());
    }
    let bytes = raw.as_bytes();
    let has_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !has_drive {
        return Err(
            "Путь установки должен быть полным Windows-путём (например, C:\\Users\\...)"
                .to_string(),
        );
    }

    let cleaned_path = Path::new(&raw);
    let mut normal_segments: Vec<String> = Vec::new();
    for comp in cleaned_path.components() {
        match comp {
            std::path::Component::ParentDir => {
                return Err("Нельзя использовать '..' в пути установки".to_string());
            }
            std::path::Component::Normal(seg) => {
                normal_segments.push(seg.to_string_lossy().to_ascii_lowercase());
            }
            _ => {}
        }
    }

    if normal_segments.is_empty() {
        return Err("Нельзя устанавливать приложение в корень диска".to_string());
    }

    let sys_root_name = std::env::var("SystemRoot")
        .ok()
        .and_then(|r| {
            PathBuf::from(r)
                .file_name()
                .map(|n| n.to_string_lossy().to_ascii_lowercase())
        })
        .unwrap_or_else(|| "windows".to_string());
    if normal_segments[0] == "windows" || normal_segments[0] == sys_root_name {
        return Err("Нельзя устанавливать приложение в папку Windows".to_string());
    }

    if let Ok(meta) = fs::symlink_metadata(cleaned_path) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("Целевая папка установки не должна быть файлом или симлинком".to_string());
        }
    }

    Ok(PathBuf::from(raw))
}

pub fn load_payload_bytes() -> Result<Vec<u8>, String> {
    if !EMBEDDED_PAYLOAD.is_empty() {
        return Ok(EMBEDDED_PAYLOAD.to_vec());
    }

    // Fallback for dev/unembedded runs: look for payload.lmpak next to exe or in installer/payload/
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("payload.lmpak");
            if sibling.is_file() {
                return fs::read(&sibling)
                    .map_err(|e| format!("Не удалось прочитать {}: {e}", sibling.display()));
            }
            for anc in dir.ancestors().take(4) {
                let candidate = anc.join("installer").join("payload").join("payload.lmpak");
                if candidate.is_file() {
                    return fs::read(&candidate)
                        .map_err(|e| format!("Не удалось прочитать {}: {e}", candidate.display()));
                }
            }
        }
    }

    Err("В установщике отсутствует встроенный пакет файлов (соберите с --features embedded-payload)".to_string())
}

pub fn perform_install<F>(opts: &InstallOptions, mut emit: F) -> Result<InstallResult, String>
where
    F: FnMut(InstallProgress),
{
    let target_dir = validate_install_dir(Path::new(&opts.install_dir))?;

    emit(InstallProgress {
        step: 1,
        percent: 10,
        detail: "Проверка контрольных сумм пакета установки…".to_string(),
    });
    let payload = load_payload_bytes()?;
    let _count = peek_file_count(&payload)?;

    // An upgrade over a running LocalMulti (it keeps living in the tray) cannot replace
    // LocalMulti.exe / localmulti-daemon.exe, and the old daemon would keep serving the
    // previous build. Stop them before unpacking, as the uninstaller already does.
    #[cfg(windows)]
    stop_running_processes();

    let unpacked = unpack_and_verify(&payload, &target_dir, |idx, total, name| {
        let pct = 20 + ((idx + 1) * 55 / total.max(1)) as u8;
        emit(InstallProgress {
            step: 2,
            percent: pct.min(75),
            detail: format!("Распаковка {name} ({}/{total})…", idx + 1),
        });
    })?;

    emit(InstallProgress {
        step: 3,
        percent: 82,
        detail: "Подготовка модуля удаления…".to_string(),
    });
    if let Ok(self_exe) = std::env::current_exe() {
        let uninstaller_path = target_dir.join("LocalMulti-Uninstall.exe");
        if self_exe != uninstaller_path {
            let _ = fs::copy(&self_exe, &uninstaller_path);
        }
    }

    let app_exe = target_dir.join("LocalMulti.exe");

    if opts.create_desktop_shortcut || opts.create_start_menu_shortcut {
        emit(InstallProgress {
            step: 3,
            percent: 90,
            detail: "Создание ярлыков Windows…".to_string(),
        });
        if opts.create_desktop_shortcut {
            let _ = create_windows_shortcut(&desktop_shortcut_path(), &app_exe, &target_dir);
        }
        if opts.create_start_menu_shortcut {
            let start_lnk = start_menu_shortcut_path();
            if let Some(parent) = start_lnk.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let _ = create_windows_shortcut(&start_lnk, &app_exe, &target_dir);
        }
    }

    if opts.register_uninstaller {
        emit(InstallProgress {
            step: 4,
            percent: 96,
            detail: "Регистрация в списке установленных программ…".to_string(),
        });
        register_in_windows_uninstall(&target_dir, &app_exe)?;
        #[cfg(windows)]
        {
            use winreg::enums::HKEY_CURRENT_USER;
            use winreg::RegKey;
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let exe_str = app_exe.to_string_lossy().to_string();
            if let Ok((root, _)) = hkcu.create_subkey(r"Software\Classes\localmulti") {
                let _ = root.set_value("", &"URL:LocalMulti Protocol");
                let _ = root.set_value("URL Protocol", &"");
                if let Ok((icon_key, _)) = root.create_subkey("DefaultIcon") {
                    let _ = icon_key.set_value("", &format!("\"{exe_str}\",0"));
                }
                if let Ok((cmd_key, _)) = root.create_subkey(r"shell\open\command") {
                    let _ = cmd_key.set_value("", &format!("\"{exe_str}\" \"%1\""));
                }
            }
        }
    }

    emit(InstallProgress {
        step: 4,
        percent: 100,
        detail: "Установка успешно завершена!".to_string(),
    });

    Ok(InstallResult {
        install_dir: target_dir.to_string_lossy().to_string(),
        executable_path: app_exe.to_string_lossy().to_string(),
        files_installed: unpacked.len(),
    })
}

pub fn silent_install(dest_dir: &Path) -> Result<InstallResult, String> {
    silent_install_with_options(dest_dir, false)
}

pub fn silent_install_with_options(
    dest_dir: &Path,
    relaunch: bool,
) -> Result<InstallResult, String> {
    let opts = InstallOptions {
        install_dir: dest_dir.to_string_lossy().to_string(),
        create_desktop_shortcut: false,
        create_start_menu_shortcut: false,
        register_uninstaller: false,
    };
    let result = perform_install(&opts, |_| {});
    match result {
        Ok(res) => {
            #[cfg(windows)]
            {
                use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_WRITE};
                use winreg::RegKey;
                let hkcu = RegKey::predef(HKEY_CURRENT_USER);
                if let Ok(key) =
                    hkcu.open_subkey_with_flags(UNINSTALL_REG_SUBKEY, KEY_READ | KEY_WRITE)
                {
                    if let Ok(loc) = key.get_value::<String, _>("InstallLocation") {
                        if same_windows_path(Path::new(&loc), Path::new(&res.install_dir)) {
                            let _ = key.set_value("DisplayVersion", &env!("CARGO_PKG_VERSION"));
                        }
                    }
                }
            }
            if relaunch {
                let _ = Command::new(&res.executable_path)
                    .current_dir(&res.install_dir)
                    .spawn();
            }
            Ok(res)
        }
        Err(err) => {
            #[cfg(windows)]
            if relaunch {
                show_message_box(
                    "Обновление LocalMulti",
                    &format!("Не удалось завершить обновление: {err}"),
                    MB_OK | MB_ICONERROR,
                );
            }
            Err(err)
        }
    }
}

pub fn perform_uninstall() -> Result<(), String> {
    perform_uninstall_with_options(false, None).map(|_| ())
}

pub fn perform_uninstall_with_options(
    interactive: bool,
    explicit_dir: Option<&Path>,
) -> Result<bool, String> {
    let result = perform_uninstall_inner(interactive, explicit_dir);
    #[cfg(windows)]
    if interactive {
        if let Err(ref err) = result {
            show_message_box("Удаление LocalMulti", err, MB_OK | MB_ICONERROR);
        }
    }
    result
}

fn perform_uninstall_inner(interactive: bool, explicit_dir: Option<&Path>) -> Result<bool, String> {
    #[cfg(windows)]
    {
        use std::time::Duration;
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let reg_install_loc: Option<PathBuf> = hkcu
            .open_subkey(UNINSTALL_REG_SUBKEY)
            .ok()
            .and_then(|k| k.get_value::<String, _>("InstallLocation").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        let uninstaller_exe_dir: Option<PathBuf> = std::env::current_exe()
            .ok()
            .filter(|exe| {
                exe.file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|stem| stem.to_ascii_lowercase().contains("uninstall"))
            })
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
            .filter(|dir| {
                [
                    "LocalMulti.exe",
                    "localmulti-daemon.exe",
                    "localmulti_bridge.dll",
                    "lm_eos_shim64.dll",
                    "lm_sw_shim64.dll",
                    "LocalMulti-Uninstall.exe",
                ]
                .iter()
                .any(|name| dir.join(name).is_file())
            });

        let install_loc: Option<PathBuf> = explicit_dir
            .map(PathBuf::from)
            .or(uninstaller_exe_dir)
            .or_else(|| reg_install_loc.clone());

        let target_dir = match install_loc {
            Some(dir) => match validate_install_dir(&dir) {
                Ok(valid) => Some(valid),
                Err(_) if explicit_dir.is_none() => None,
                Err(err) => return Err(err),
            },
            None => None,
        };

        let matches_registered = match (&target_dir, &reg_install_loc) {
            (Some(t), Some(r)) => same_windows_path(t, r),
            (None, Some(_)) => true,
            (_, None) => true,
        };

        if interactive {
            let prompt = match &target_dir {
                Some(dir) => format!(
                    "Вы действительно хотите полностью удалить LocalMulti из папки:\n{}\n\nБудут удалены программа, модули и ярлыки.",
                    dir.display()
                ),
                None => "Удалить ярлыки и запись LocalMulti из списка установленных программ?".to_string(),
            };
            if show_message_box("Удаление LocalMulti", &prompt, MB_YESNO | MB_ICONQUESTION) != IDYES
            {
                return Ok(false);
            }
        }

        if let Some(ref dir) = target_dir {
            let mut stopped_processes = false;

            for file in [
                "LocalMulti.exe",
                "localmulti-daemon.exe",
                "localmulti_bridge.dll",
                "lm_eos_shim64.dll",
                "lm_sw_shim64.dll",
                "КАК_ЗАПУСТИТЬ.txt",
            ] {
                let p = dir.join(file);
                if !p.is_file() {
                    continue;
                }
                let mut last_err = None;
                for attempt in 0..4 {
                    match fs::remove_file(&p) {
                        Ok(()) => {
                            last_err = None;
                            break;
                        }
                        Err(e) if attempt < 3 => {
                            last_err = Some(e);
                            if !stopped_processes {
                                stop_running_processes();
                                stopped_processes = true;
                            } else {
                                std::thread::sleep(Duration::from_millis(150));
                            }
                        }
                        Err(e) => {
                            last_err = Some(e);
                            break;
                        }
                    }
                }
                if let Some(e) = last_err {
                    return Err(format!(
                        "Не удалось удалить {} (закройте LocalMulti и повторите): {e}",
                        p.display()
                    ));
                }
            }
            // Remove leftover atomic-swap *.old.* files (regular non-symlink only)
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if name.contains(".old.") {
                        if let Ok(meta) = fs::symlink_metadata(&path) {
                            if meta.file_type().is_file() {
                                let _ = fs::remove_file(&path);
                            }
                        }
                    }
                }
            }
        }

        if matches_registered {
            let _ = fs::remove_file(desktop_shortcut_path());
            let start_lnk = start_menu_shortcut_path();
            let _ = fs::remove_file(&start_lnk);
            if let Some(start_dir) = start_lnk.parent() {
                let _ = fs::remove_dir(start_dir);
            }
            let _ = hkcu.delete_subkey_all(UNINSTALL_REG_SUBKEY);
            let _ = hkcu.delete_subkey_all(r"Software\Classes\localmulti");
        }

        if interactive {
            show_message_box(
                "Удаление LocalMulti",
                "LocalMulti успешно удалён с компьютера.",
                MB_OK | MB_ICONINFORMATION,
            );
        }

        if let Some(ref dir) = target_dir {
            let self_uninstaller = dir.join("LocalMulti-Uninstall.exe");
            let current_exe = std::env::current_exe().ok();
            let running_self = current_exe
                .as_ref()
                .is_some_and(|cur| same_windows_path(cur, &self_uninstaller));
            if self_uninstaller.is_file() {
                if running_self {
                    schedule_self_cleanup(&self_uninstaller, dir);
                } else {
                    let _ = fs::remove_file(&self_uninstaller);
                    let _ = fs::remove_dir(dir);
                }
            } else {
                let _ = fs::remove_dir(dir);
            }
        }
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        let _ = (interactive, explicit_dir);
        Ok(true)
    }
}

#[cfg(windows)]
const MB_OK: u32 = 0x0000_0000;
#[cfg(windows)]
const MB_YESNO: u32 = 0x0000_0004;
#[cfg(windows)]
const MB_ICONERROR: u32 = 0x0000_0010;
#[cfg(windows)]
const MB_ICONQUESTION: u32 = 0x0000_0020;
#[cfg(windows)]
const MB_ICONINFORMATION: u32 = 0x0000_0040;
#[cfg(windows)]
const IDYES: i32 = 6;

#[cfg(windows)]
fn show_message_box(title: &str, text: &str, flags: u32) -> i32 {
    unsafe extern "system" {
        fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, utype: u32) -> i32;
    }
    let w_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let w_text: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { MessageBoxW(0, w_text.as_ptr(), w_title.as_ptr(), flags) }
}

#[cfg(windows)]
fn system32_tool(name: &str) -> String {
    if let Ok(root) = std::env::var("SystemRoot") {
        if !root.trim().is_empty() {
            return format!(r"{root}\System32\{name}");
        }
    }
    format!(r"C:\Windows\System32\{name}")
}

#[cfg(windows)]
fn stop_running_processes() {
    // Do NOT pass /T: during silent auto-update this installer is launched as a child
    // of LocalMulti.exe, so /T would kill the installer itself before unpacking.
    let _ = Command::new(system32_tool("taskkill.exe"))
        .args([
            "/F",
            "/IM",
            "LocalMulti.exe",
            "/IM",
            "localmulti-daemon.exe",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    std::thread::sleep(std::time::Duration::from_millis(150));
}

#[cfg(windows)]
fn same_windows_path(a: &Path, b: &Path) -> bool {
    let canon_a = fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let canon_b = fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    canon_a
        .to_string_lossy()
        .eq_ignore_ascii_case(&canon_b.to_string_lossy())
}

#[cfg(windows)]
fn schedule_self_cleanup(self_exe: &Path, install_dir: &Path) {
    let _ = Command::new(system32_tool("cmd.exe"))
        .current_dir(std::env::temp_dir())
        .env("LM_SELF", self_exe.to_string_lossy().as_ref())
        .env("LM_DIR", install_dir.to_string_lossy().as_ref())
        .arg("/C")
        .raw_arg(r#"ping 127.0.0.1 -n 2 > nul & del /F /Q "%LM_SELF%" > nul 2>&1 & rmdir "%LM_DIR%" > nul 2>&1"#)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

fn register_in_windows_uninstall(install_dir: &Path, app_exe: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (key, _) = hkcu
            .create_subkey(UNINSTALL_REG_SUBKEY)
            .map_err(|e| format!("Не удалось записать ключ удаления в реестр: {e}"))?;

        let uninstall_exe = install_dir.join("LocalMulti-Uninstall.exe");
        let uninstall_cmd = format!("\"{}\" --uninstall", uninstall_exe.display());

        let _ = key.set_value("DisplayName", &"LocalMulti");
        let _ = key.set_value("DisplayVersion", &env!("CARGO_PKG_VERSION"));
        let _ = key.set_value("Publisher", &"LocalMulti");
        let _ = key.set_value(
            "InstallLocation",
            &install_dir.to_string_lossy().to_string(),
        );
        let _ = key.set_value("DisplayIcon", &app_exe.to_string_lossy().to_string());
        let _ = key.set_value("UninstallString", &uninstall_cmd);
        let _ = key.set_value("NoModify", &1u32);
        let _ = key.set_value("NoRepair", &1u32);
    }
    #[cfg(not(windows))]
    {
        let _ = (install_dir, app_exe);
    }
    Ok(())
}

fn desktop_shortcut_path() -> PathBuf {
    let profile = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(profile)
        .join("Desktop")
        .join("LocalMulti.lnk")
}

fn start_menu_shortcut_path() -> PathBuf {
    let appdata = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("LocalMulti")
        .join("LocalMulti.lnk")
}

pub fn powershell_path() -> String {
    if let Ok(root) = std::env::var("SystemRoot") {
        if !root.trim().is_empty() {
            return format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe");
        }
    }
    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string()
}

fn create_windows_shortcut(
    lnk_path: &Path,
    target_exe: &Path,
    working_dir: &Path,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let script = "$ws = New-Object -ComObject WScript.Shell; $s = $ws.CreateShortcut($env:LM_LNK); $s.TargetPath = $env:LM_TGT; $s.WorkingDirectory = $env:LM_WD; $s.IconLocation = \"$env:LM_TGT,0\"; $s.Save()";
        let out = Command::new(powershell_path())
            .env("LM_LNK", lnk_path.to_string_lossy().as_ref())
            .env("LM_TGT", target_exe.to_string_lossy().as_ref())
            .env("LM_WD", working_dir.to_string_lossy().as_ref())
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Ошибка создания ярлыка: {e}"))?;
        if !out.status.success() {
            return Err("Не удалось создать ярлык Windows".to_string());
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (lnk_path, target_exe, working_dir);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_install_dirs() {
        assert!(validate_install_dir(Path::new("")).is_err());
        assert!(validate_install_dir(Path::new(r"C:\")).is_err());
        assert!(validate_install_dir(Path::new(r"D:\")).is_err());
        assert!(validate_install_dir(Path::new(r"C:\Windows")).is_err());
        assert!(validate_install_dir(Path::new(r"D:\Windows")).is_err());
        assert!(validate_install_dir(Path::new(r"C:\Windows\System32")).is_err());
        assert!(validate_install_dir(Path::new(r"D:\Apps\..\LocalMulti")).is_err());
        assert!(validate_install_dir(Path::new(r"\\server\share\LocalMulti")).is_err());
        assert!(validate_install_dir(Path::new(r"D:\Apps\LocalMulti")).is_ok());
    }

    #[test]
    fn silent_uninstall_removes_installed_files_in_explicit_dir() {
        let tmp =
            std::env::temp_dir().join(format!("localmulti_uninst_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        for name in [
            "LocalMulti.exe",
            "localmulti-daemon.exe",
            "localmulti_bridge.dll",
            "lm_eos_shim64.dll",
            "lm_sw_shim64.dll",
        ] {
            fs::write(tmp.join(name), b"MZ_TEST").unwrap();
        }
        fs::write(tmp.join("LocalMulti.exe.old.123.1"), b"OLD").unwrap();

        let removed = perform_uninstall_with_options(false, Some(&tmp)).unwrap();
        assert!(removed);
        assert!(
            !tmp.exists(),
            "expected explicit install directory to be removed"
        );
    }

    #[test]
    fn normalizes_picked_install_dir_with_localmulti_suffix() {
        assert_eq!(normalize_picked_install_dir(r"D:\"), r"D:\LocalMulti");
        assert_eq!(
            normalize_picked_install_dir(r"D:\Games"),
            r"D:\Games\LocalMulti"
        );
        assert_eq!(
            normalize_picked_install_dir(r"D:\Games\"),
            r"D:\Games\LocalMulti"
        );
        assert_eq!(
            normalize_picked_install_dir(r"D:\Games\LocalMulti"),
            r"D:\Games\LocalMulti"
        );
        assert_eq!(
            normalize_picked_install_dir(r"D:\Games\localmulti\"),
            r"D:\Games\localmulti"
        );
    }
}
