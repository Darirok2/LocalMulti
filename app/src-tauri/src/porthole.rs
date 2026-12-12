use serde::Serialize;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortholeStatus {
    pub available: bool,
    pub exe_path: Option<String>,
    pub active_mode: Option<String>,
    pub share_code: Option<String>,
    pub local_endpoint: Option<String>,
}

pub struct PortholeManager {
    custom_exe: Mutex<Option<PathBuf>>,
    active_child: Mutex<Option<Child>>,
    active_mode: Mutex<Option<String>>,
    share_code: Mutex<Option<String>>,
    local_endpoint: Mutex<Option<String>>,
}

impl Default for PortholeManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PortholeManager {
    pub fn new() -> Self {
        Self {
            custom_exe: Mutex::new(None),
            active_child: Mutex::new(None),
            active_mode: Mutex::new(None),
            share_code: Mutex::new(None),
            local_endpoint: Mutex::new(None),
        }
    }

    pub fn set_custom_exe(&self, path: PathBuf) -> Result<PortholeStatus, String> {
        if !path.is_file() {
            return Err(format!("Файл не найден: {}", path.display()));
        }
        *self.custom_exe.lock().unwrap() = Some(path);
        Ok(self.status())
    }

    pub fn status(&self) -> PortholeStatus {
        let exe = self.find_porthole_exe();
        PortholeStatus {
            available: exe.is_some(),
            exe_path: exe.map(|p| p.to_string_lossy().to_string()),
            active_mode: self.active_mode.lock().unwrap().clone(),
            share_code: self.share_code.lock().unwrap().clone(),
            local_endpoint: self.local_endpoint.lock().unwrap().clone(),
        }
    }

    pub fn expose_udp(&self, port: u16) -> Result<PortholeStatus, String> {
        if port < 1024 {
            return Err("Некорректный порт для Porthole".to_string());
        }
        let exe = self.find_porthole_exe().ok_or_else(|| {
            "porthole.exe не найден. Укажите его путь во вкладке «Диагностика и Мост»".to_string()
        })?;

        self.stop();

        let target = format!("udp/127.0.0.1:{port}");
        let mut cmd = Command::new(&exe);
        cmd.args(["expose", &target])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Не удалось запустить Porthole: {e}"))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let code = wait_for_share_code(stdout, stderr)?;

        *self.active_child.lock().unwrap() = Some(child);
        *self.active_mode.lock().unwrap() = Some("expose".to_string());
        *self.share_code.lock().unwrap() = Some(code);
        *self.local_endpoint.lock().unwrap() = Some(format!("127.0.0.1:{port}"));

        Ok(self.status())
    }

    pub fn connect(&self, share_code: &str) -> Result<PortholeStatus, String> {
        let valid_code = validate_share_code(share_code)?;
        let exe = self.find_porthole_exe().ok_or_else(|| {
            "porthole.exe не найден. Укажите его путь во вкладке «Диагностика и Мост»".to_string()
        })?;

        self.stop();

        let mut cmd = Command::new(&exe);
        cmd.args(["connect", &valid_code])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Не удалось запустить Porthole connect: {e}"))?;

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let endpoint = wait_for_local_endpoint(stdout, stderr)?;

        *self.active_child.lock().unwrap() = Some(child);
        *self.active_mode.lock().unwrap() = Some("connect".to_string());
        *self.share_code.lock().unwrap() = Some(valid_code);
        *self.local_endpoint.lock().unwrap() = Some(endpoint);

        Ok(self.status())
    }

    pub fn stop(&self) {
        if let Some(mut child) = self.active_child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        *self.active_mode.lock().unwrap() = None;
        *self.share_code.lock().unwrap() = None;
        *self.local_endpoint.lock().unwrap() = None;
    }

    fn find_porthole_exe(&self) -> Option<PathBuf> {
        if let Some(custom) = self.custom_exe.lock().unwrap().as_ref() {
            if custom.is_file() {
                return Some(custom.clone());
            }
        }

        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join("porthole.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }

        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let c1 = Path::new(&local_app)
                .join("Programs")
                .join("Porthole")
                .join("porthole.exe");
            if c1.is_file() {
                return Some(c1);
            }
            let c2 = Path::new(&local_app).join("Porthole").join("porthole.exe");
            if c2.is_file() {
                return Some(c2);
            }
        }

        for fixed in [
            r"C:\Program Files\Porthole\porthole.exe",
            r"C:\Program Files (x86)\Porthole\porthole.exe",
        ] {
            let p = PathBuf::from(fixed);
            if p.is_file() {
                return Some(p);
            }
        }

        None
    }
}

impl Drop for PortholeManager {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn validate_share_code(code: &str) -> Result<String, String> {
    let trimmed = code.trim();
    if trimmed.len() < 4 || trimmed.len() > 128 {
        return Err("SHARE_CODE Porthole должен быть длиной от 4 до 128 символов".to_string());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("SHARE_CODE содержит недопустимые символы".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn parse_share_code_from_line(line: &str) -> Option<String> {
    for token in line.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';')) {
        let cleaned = token.trim();
        if cleaned.len() >= 6
            && cleaned.len() <= 128
            && cleaned
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            && (cleaned.contains('-')
                || cleaned.contains('_')
                || cleaned.chars().any(|c| c.is_ascii_digit()))
            && !cleaned.eq_ignore_ascii_case("127-0-0-1")
        {
            return Some(cleaned.to_string());
        }
    }
    None
}

pub fn parse_local_endpoint_from_line(line: &str) -> Option<String> {
    for token in line.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
        let candidate = cleaned.strip_prefix("udp/").unwrap_or(cleaned);
        if let Some(rest) = candidate.strip_prefix("127.0.0.1:") {
            if let Ok(port) = rest.parse::<u16>() {
                if port >= 1024 {
                    return Some(format!("127.0.0.1:{port}"));
                }
            }
        }
    }
    None
}

fn spawn_pipe_collector(
    pipe: Option<impl std::io::Read + Send + 'static>,
    tx: mpsc::Sender<String>,
) {
    if let Some(p) = pipe {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(p);
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line) {
                if n == 0 {
                    break;
                }
                let _ = tx.send(line.trim().to_string());
                line.clear();
            }
        });
    }
}

fn wait_for_share_code(
    stdout: Option<std::process::ChildStdout>,
    stderr: Option<std::process::ChildStderr>,
) -> Result<String, String> {
    let (tx, rx) = mpsc::channel();
    spawn_pipe_collector(stdout, tx.clone());
    spawn_pipe_collector(stderr, tx);

    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    let mut last_lines = Vec::new();
    while std::time::Instant::now() < deadline {
        if let Ok(line) = rx.recv_timeout(Duration::from_millis(200)) {
            if let Some(code) = parse_share_code_from_line(&line) {
                return Ok(code);
            }
            if !line.is_empty() {
                last_lines.push(line);
            }
        }
    }
    Err(format!(
        "Не удалось получить SHARE_CODE от Porthole ({})",
        last_lines.join(" | ")
    ))
}

fn wait_for_local_endpoint(
    stdout: Option<std::process::ChildStdout>,
    stderr: Option<std::process::ChildStderr>,
) -> Result<String, String> {
    let (tx, rx) = mpsc::channel();
    spawn_pipe_collector(stdout, tx.clone());
    spawn_pipe_collector(stderr, tx);

    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    let mut last_lines = Vec::new();
    while std::time::Instant::now() < deadline {
        if let Ok(line) = rx.recv_timeout(Duration::from_millis(200)) {
            if let Some(ep) = parse_local_endpoint_from_line(&line) {
                return Ok(ep);
            }
            if !line.is_empty() {
                last_lines.push(line);
            }
        }
    }
    Err(format!(
        "Не удалось получить локальный адрес туннеля Porthole ({})",
        last_lines.join(" | ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_share_codes_strictly() {
        assert_eq!(validate_share_code("ab12-cd34").unwrap(), "ab12-cd34");
        assert!(validate_share_code("abc").is_err());
        assert!(validate_share_code("bad code; rm -rf").is_err());
        assert!(validate_share_code("bad&cmd").is_err());
    }

    #[test]
    fn parses_porthole_cli_output() {
        assert_eq!(
            parse_share_code_from_line("Share code: porthole_91ab-cd22"),
            Some("porthole_91ab-cd22".to_string())
        );
        assert_eq!(
            parse_local_endpoint_from_line("Tunnel listening on udp/127.0.0.1:51234 -> peer"),
            Some("127.0.0.1:51234".to_string())
        );
    }
}
