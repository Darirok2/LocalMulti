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

pub fn validate_install_dir(dir: &Path) -> Result<PathBuf, String> {
    let raw = dir.to_string_lossy().trim().to_string();
    if raw.is_empty() {
        return Err("Путь установки не может быть пустым".to_string());
    }
    let normalized = raw.replace('/', r"\").to_ascii_lowercase();
    if normalized.len() <= 3
        || normalized == r"c:\windows"
        || normalized.starts_with(r"c:\windows\")
    {
        return Err("Нельзя устанавливать приложение в корень диска или папку Windows".to_string());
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
    let opts = InstallOptions {
        install_dir: dest_dir.to_string_lossy().to_string(),
        create_desktop_shortcut: false,
        create_start_menu_shortcut: false,
        register_uninstaller: false,
    };
    perform_install(&opts, |_| {})
}

pub fn perform_uninstall() -> Result<(), String> {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;

        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let install_loc: Option<String> = hkcu
            .open_subkey(UNINSTALL_REG_SUBKEY)
            .ok()
            .and_then(|k| k.get_value::<String, _>("InstallLocation").ok());

        if let Some(loc) = install_loc {
            let dir = PathBuf::from(loc);
            for file in [
                "LocalMulti.exe",
                "localmulti-daemon.exe",
                "localmulti_bridge.dll",
                "КАК_ЗАПУСТИТЬ.txt",
            ] {
                let p = dir.join(file);
                if p.is_file() {
                    let _ = fs::remove_file(p);
                }
            }
        }

        let _ = fs::remove_file(desktop_shortcut_path());
        let _ = fs::remove_file(start_menu_shortcut_path());
        let _ = hkcu.delete_subkey_all(UNINSTALL_REG_SUBKEY);
    }
    Ok(())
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
        let lnk = lnk_path.to_string_lossy().replace('\'', "''");
        let tgt = target_exe.to_string_lossy().replace('\'', "''");
        let wd = working_dir.to_string_lossy().replace('\'', "''");
        let script = format!(
            "$ws = New-Object -ComObject WScript.Shell; $s = $ws.CreateShortcut('{lnk}'); $s.TargetPath = '{tgt}'; $s.WorkingDirectory = '{wd}'; $s.IconLocation = '{tgt},0'; $s.Save()"
        );
        let out = Command::new(powershell_path())
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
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
        assert!(validate_install_dir(Path::new(r"C:\Windows")).is_err());
        assert!(validate_install_dir(Path::new(r"C:\Windows\System32")).is_err());
        assert!(validate_install_dir(Path::new(r"D:\Apps\LocalMulti")).is_ok());
    }
}
