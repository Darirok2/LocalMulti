//! Opt-in Windows Firewall ("Network Doctor") rule helper for LocalMulti.
//!
//! Read-only status checks run without elevation. Adding Inbound/Outbound Allow
//! rules happens strictly on user click via standard UAC prompt (`Start-Process -Verb RunAs`
//! with `-EncodedCommand` passed via environment variable so no path is ever spliced
//! into a shell command line). The firewall itself is never disabled.

use serde::Serialize;
use std::path::{Component, Path, PathBuf};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const EXIT_OK: i32 = 0;
const EXIT_NO_CMDLET: i32 = 10;
const EXIT_ADD_FAILED: i32 = 11;
const EXIT_ELEVATION_FAILED: i32 = 20;
const EXIT_UAC_CANCELLED: i32 = 1223;

#[derive(Debug, Clone)]
pub struct FirewallTarget {
    pub display_name: String,
    pub exe_path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallRuleStatus {
    pub display_name: String,
    pub exe_path: String,
    pub allowed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallStatusReport {
    pub rules: Vec<FirewallRuleStatus>,
    pub all_allowed: bool,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallOutcome {
    pub applied_rules: Vec<String>,
    pub message: String,
}

fn strip_verbatim(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

/// Validates that `path` is a safe absolute local Windows `.exe` path.
pub fn validate_exe_path(path: &Path) -> Result<PathBuf, String> {
    let text = strip_verbatim(path).trim().replace('/', r"\");
    if text.is_empty() || text.chars().any(char::is_control) || text.contains('"') {
        return Err("Некорректный путь к исполняемому файлу для правила Брандмауэра".to_string());
    }
    if text.starts_with(r"\\") {
        return Err(format!(
            "Сетевые пути не поддерживаются для правил Брандмауэра: {text}"
        ));
    }
    let bytes = text.as_bytes();
    let has_drive =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    if !has_drive {
        return Err(format!("Путь должен быть полным (с буквой диска): {text}"));
    }
    if !text.to_ascii_lowercase().ends_with(".exe") {
        return Err(format!(
            "Для правила Брандмауэра требуется файл .exe: {text}"
        ));
    }
    let pb = PathBuf::from(&text);
    if pb.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("Путь не должен содержать «..»: {text}"));
    }
    Ok(pb)
}

/// Produces a clean display label for a Windows Firewall rule name.
pub fn sanitize_rule_label(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_') {
            out.push(ch);
        }
        if out.chars().count() >= 48 {
            break;
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        "LocalMulti App".to_string()
    } else {
        trimmed.to_string()
    }
}

fn ps_utf8_base64_expr(s: &str) -> String {
    let b64 = base64_std(s.as_bytes());
    format!("([System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String('{b64}')))")
}

fn base64_std(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn encode_ps_command(script: &str) -> String {
    let bytes: Vec<u8> = script
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    base64_std(&bytes)
}

#[cfg(windows)]
fn powershell_exe() -> PathBuf {
    if let Ok(root) = std::env::var("SystemRoot") {
        let p = PathBuf::from(root)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        if p.is_file() {
            return p;
        }
    }
    PathBuf::from("powershell.exe")
}

/// Builds the read-only PowerShell script returning normalized program paths that
/// currently have an enabled Inbound Allow rule in Windows Firewall.
fn build_status_script() -> String {
    [
        "$ErrorActionPreference = 'SilentlyContinue'",
        "if (-not (Get-Command Get-NetFirewallRule -ErrorAction SilentlyContinue)) { exit 10 }",
        "$rules = Get-NetFirewallRule -Enabled True -Action Allow -Direction Inbound",
        "if (-not $rules) { exit 0 }",
        "$filters = $rules | Get-NetFirewallApplicationFilter",
        "foreach ($f in $filters) { if ($f.Program -and $f.Program -ne 'Any') { [Environment]::ExpandEnvironmentVariables($f.Program) } }",
    ]
    .join("\r\n")
}

/// Builds the elevated PowerShell script that adds Inbound + Outbound Allow rules
/// for every validated target executable. Never disables the firewall.
pub fn build_elevated_firewall_script(targets: &[FirewallTarget]) -> Result<String, String> {
    if targets.is_empty() {
        return Err("Нет исполняемых файлов для добавления в Брандмауэр".to_string());
    }
    let mut lines = vec![
        "$ErrorActionPreference = 'Stop'".to_string(),
        format!(
            "if (-not (Get-Command New-NetFirewallRule -ErrorAction SilentlyContinue)) {{ exit {EXIT_NO_CMDLET} }}"
        ),
    ];
    for t in targets {
        let exe = validate_exe_path(&t.exe_path)?;
        let label = sanitize_rule_label(&t.display_name);
        let in_name = format!("LocalMulti - {label} (Inbound)");
        let out_name = format!("LocalMulti - {label} (Outbound)");
        let exe_expr = ps_utf8_base64_expr(&exe.to_string_lossy());
        let in_expr = ps_utf8_base64_expr(&in_name);
        let out_expr = ps_utf8_base64_expr(&out_name);
        lines.push(format!(
            "try {{ $p = {exe_expr}; $inN = {in_expr}; $outN = {out_expr}; Get-NetFirewallRule -DisplayName $inN -ErrorAction SilentlyContinue | Remove-NetFirewallRule -ErrorAction SilentlyContinue; New-NetFirewallRule -DisplayName $inN -Direction Inbound -Action Allow -Profile Any -Program $p | Out-Null; Get-NetFirewallRule -DisplayName $outN -ErrorAction SilentlyContinue | Remove-NetFirewallRule -ErrorAction SilentlyContinue; New-NetFirewallRule -DisplayName $outN -Direction Outbound -Action Allow -Profile Any -Program $p | Out-Null }} catch {{ exit {EXIT_ADD_FAILED} }}"
        ));
    }
    lines.push(format!("exit {EXIT_OK}"));
    Ok(lines.join("\r\n"))
}

fn build_wrapper_script() -> String {
    format!(
        "$ErrorActionPreference = 'Stop'; try {{ $p = Start-Process -FilePath $env:LM_FW_PS -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList @('-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-EncodedCommand',$env:LM_FW_ENC); exit [int]$p.ExitCode }} catch {{ if ($_.Exception.Message -match 'cancel|отмен') {{ exit {EXIT_UAC_CANCELLED} }}; $e = $_.Exception; while ($e) {{ if ($e.NativeErrorCode -eq {EXIT_UAC_CANCELLED}) {{ exit {EXIT_UAC_CANCELLED} }}; $e = $e.InnerException }}; exit {EXIT_ELEVATION_FAILED} }}"
    )
}

pub fn describe_exit_code(code: Option<i32>, rules: &[String]) -> Result<String, String> {
    let hint = "Можно открыть Брандмауэр вручную (wf.msc) и разрешить входящие/исходящие подключения для перечисленных .exe.";
    match code {
        Some(EXIT_OK) => Ok(format!(
            "Правила Брандмауэра Windows успешно добавлены для: {}.",
            rules.join(", ")
        )),
        Some(EXIT_UAC_CANCELLED) => Err(format!(
            "Запрос прав администратора отклонён — правила Брандмауэра не изменены. {hint}"
        )),
        Some(EXIT_NO_CMDLET) => Err(format!("Командлеты Брандмауэра Windows недоступны. {hint}")),
        Some(EXIT_ADD_FAILED) => Err(format!(
            "Не удалось добавить одно или несколько правил Брандмауэра. {hint}"
        )),
        Some(EXIT_ELEVATION_FAILED) => Err(format!(
            "Не удалось запросить права администратора для Брандмауэра. {hint}"
        )),
        Some(other) => Err(format!(
            "Команда Брандмауэра завершилась с кодом {other}. {hint}"
        )),
        None => Err(format!("Процесс PowerShell был прерван. {hint}")),
    }
}

/// Checks whether each target executable already has an enabled Inbound Allow rule (no UAC).
pub fn check_firewall_status(targets: &[FirewallTarget]) -> FirewallStatusReport {
    let mut allowed_programs: Vec<String> = Vec::new();
    #[cfg(windows)]
    {
        let encoded = encode_ps_command(&build_status_script());
        let ps = powershell_exe();
        if let Ok(output) = std::process::Command::new(&ps)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-EncodedCommand",
                &encoded,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                for line in text.lines() {
                    let norm = line.trim().replace('/', r"\").to_ascii_lowercase();
                    if !norm.is_empty() {
                        allowed_programs.push(norm);
                    }
                }
            }
        }
    }

    let mut rules = Vec::with_capacity(targets.len());
    let mut missing = 0usize;
    for t in targets {
        let exe_str = strip_verbatim(&t.exe_path).replace('/', r"\");
        let norm = exe_str.to_ascii_lowercase();
        let allowed = allowed_programs.iter().any(|p| p == &norm);
        if !allowed {
            missing += 1;
        }
        rules.push(FirewallRuleStatus {
            display_name: sanitize_rule_label(&t.display_name),
            exe_path: exe_str,
            allowed,
        });
    }
    let all_allowed = !rules.is_empty() && missing == 0;
    let summary = if rules.is_empty() {
        "Не найдены исполняемые файлы для проверки.".to_string()
    } else if all_allowed {
        "Все правила Брандмауэра настроены — входящий трафик разрешён.".to_string()
    } else {
        format!(
            "Не хватает правил для {missing} из {} программ — нажмите «Разрешить в Брандмауэре».",
            rules.len()
        )
    };
    FirewallStatusReport {
        rules,
        all_allowed,
        summary,
    }
}

/// Adds Inbound + Outbound Allow rules for `targets` via a single UAC prompt.
pub fn add_firewall_rules(targets: &[FirewallTarget]) -> Result<FirewallOutcome, String> {
    let mut validated = Vec::with_capacity(targets.len());
    let mut labels = Vec::with_capacity(targets.len());
    for t in targets {
        let exe = validate_exe_path(&t.exe_path)?;
        let label = sanitize_rule_label(&t.display_name);
        labels.push(label.clone());
        validated.push(FirewallTarget {
            display_name: label,
            exe_path: exe,
        });
    }
    let script = build_elevated_firewall_script(&validated)?;
    #[cfg(windows)]
    {
        let encoded = encode_ps_command(&script);
        let ps = powershell_exe();
        let status = std::process::Command::new(&ps)
            .env("LM_FW_PS", &ps)
            .env("LM_FW_ENC", &encoded)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &build_wrapper_script(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .map_err(|e| format!("Не удалось запустить PowerShell для Брандмауэра: {e}"))?;
        let message = describe_exit_code(status.code(), &labels)?;
        Ok(FirewallOutcome {
            applied_rules: labels,
            message,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = script;
        Err("Настройка Брандмауэра доступна только в Windows".to_string())
    }
}

/// Opens the Windows Security "Firewall & network protection" page (no elevation).
pub fn open_firewall_settings() -> Result<(), String> {
    #[cfg(windows)]
    {
        let explorer = std::env::var("SystemRoot")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|root| format!(r"{root}\explorer.exe"))
            .unwrap_or_else(|| r"C:\Windows\explorer.exe".to_string());
        std::process::Command::new(explorer)
            .arg("windowsdefender://network")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Не удалось открыть настройки Брандмауэра: {e}"))
    }
    #[cfg(not(windows))]
    {
        Err("Настройки Брандмауэра доступны только в Windows".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_firewall_exe_paths_and_labels() {
        assert!(validate_exe_path(Path::new(r"D:\Apps\LocalMulti\localmulti-daemon.exe")).is_ok());
        assert!(validate_exe_path(Path::new(r"\\?\D:\Games\Coop\Game.exe")).is_ok());
        assert!(validate_exe_path(Path::new(r"D:\Apps\LocalMulti\readme.txt")).is_err());
        assert!(validate_exe_path(Path::new(r"\\server\share\Game.exe")).is_err());
        assert!(validate_exe_path(Path::new(r"D:\Games\..\Game.exe")).is_err());
        assert_eq!(sanitize_rule_label("My's Game! (v1)"), "Mys Game v1");
        assert_eq!(sanitize_rule_label("!!!"), "LocalMulti App");
    }

    #[test]
    fn builds_safe_allow_only_firewall_script() {
        let targets = vec![
            FirewallTarget {
                display_name: "Daemon".to_string(),
                exe_path: PathBuf::from(r"D:\It's\LocalMulti\localmulti-daemon.exe"),
            },
            FirewallTarget {
                display_name: "Baldur’s Gate 3".to_string(),
                exe_path: PathBuf::from(
                    "D:\\Games\\a\u{2019}; Start-Process calc; #\u{2018}\\game.exe",
                ),
            },
        ];
        let script = build_elevated_firewall_script(&targets).unwrap();
        assert!(script.contains("New-NetFirewallRule"));
        assert!(script.contains("-Direction Inbound -Action Allow -Profile Any"));
        assert!(script.contains("-Direction Outbound -Action Allow -Profile Any"));
        assert!(script.contains("FromBase64String('"));
        assert!(!script.contains("Start-Process calc"));
        assert!(!script.contains('\u{2019}'));
        assert!(!script.contains("Set-NetFirewallProfile"));
        assert!(!script.contains("Enabled False"));
    }

    #[test]
    fn maps_firewall_exit_codes() {
        let labels = vec!["Daemon".to_string()];
        assert!(describe_exit_code(Some(0), &labels).is_ok());
        assert!(describe_exit_code(Some(1223), &labels)
            .unwrap_err()
            .contains("отклонён"));
        assert!(describe_exit_code(None, &labels).is_err());
    }
}
