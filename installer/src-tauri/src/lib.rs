pub mod install_ops;
pub mod payload;

use install_ops::{
    default_install_dir, perform_install, powershell_path, InstallOptions, InstallResult,
};
use serde::Serialize;
use std::path::Path;
use std::process::Command;
use tauri::{AppHandle, Emitter, Window};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct InstallerInfo {
    version: String,
    default_install_dir: String,
}

#[tauri::command]
fn get_installer_info() -> InstallerInfo {
    InstallerInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        default_install_dir: default_install_dir().to_string_lossy().to_string(),
    }
}

#[tauri::command]
fn pick_install_dir(current_dir: String) -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let ps = powershell_path();
        let escaped = current_dir.replace('\'', "''");
        let script = format!(
            "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.Description = 'Выберите папку установки LocalMulti'; $d.UseDescriptionForTitle = $true; if (Test-Path '{escaped}') {{ $d.SelectedPath = '{escaped}' }}; if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {{ Write-Output $d.SelectedPath }}"
        );
        let out = Command::new(ps)
            .args(["-NoProfile", "-STA", "-Command", &script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if path.is_empty() {
            None
        } else {
            Some(path)
        }
    }
    #[cfg(not(windows))]
    {
        let _ = current_dir;
        None
    }
}

#[tauri::command]
async fn start_install(app: AppHandle, options: InstallOptions) -> Result<InstallResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        perform_install(&options, |progress| {
            let _ = app.emit("install-progress", progress);
        })
    })
    .await
    .map_err(|e| format!("Ошибка фонового потока установки: {e}"))?
}

#[tauri::command]
fn launch_installed_app(executable_path: String) -> Result<(), String> {
    let exe = Path::new(&executable_path);
    if !exe.is_file() {
        return Err(format!("Исполняемый файл не найден: {}", exe.display()));
    }
    let mut cmd = Command::new(exe);
    if let Some(parent) = exe.parent() {
        cmd.current_dir(parent);
    }
    cmd.spawn()
        .map_err(|e| format!("Не удалось запустить LocalMulti: {e}"))?;
    Ok(())
}

#[tauri::command]
fn window_minimize(window: Window) -> Result<(), String> {
    window.minimize().map_err(|e| e.to_string())
}

#[tauri::command]
fn window_close(window: Window) -> Result<(), String> {
    window.close().map_err(|e| e.to_string())
}

#[tauri::command]
fn window_start_drag(window: Window) -> Result<(), String> {
    window.start_dragging().map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            get_installer_info,
            pick_install_dir,
            start_install,
            launch_installed_app,
            window_minimize,
            window_close,
            window_start_drag
        ])
        .run(tauri::generate_context!())
        .expect("Ошибка запуска установщика LocalMulti");
}
