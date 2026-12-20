use crate::job_object::ChildJobObject;
use serde::Serialize;
use serde_json::Value;
use std::fs;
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
const PORTHOLE_STEAM_APP_ID: &str = "4963920";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortholeStatus {
    pub available: bool,
    pub exe_path: Option<String>,
    pub active_mode: Option<String>,
    pub share_code: Option<String>,
    pub local_endpoint: Option<String>,
    pub game_port: Option<u16>,
    pub game_endpoint: Option<String>,
    /// Local TCP endpoint for mod/world/bridge sync through the tunnel.
    pub transfer_endpoint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortholeReadyPort {
    pub proto: String,
    pub remote_port: u16,
    pub local_endpoint: String,
}

#[derive(Default)]
struct PortholeState {
    custom_exe: Option<PathBuf>,
    active_child: Option<Child>,
    active_mode: Option<String>,
    share_code: Option<String>,
    local_endpoint: Option<String>,
    game_port: Option<u16>,
    game_endpoint: Option<String>,
    transfer_endpoint: Option<String>,
    exposed_target: Option<String>,
    generation: u64,
}

impl PortholeState {
    fn clear_active(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(mut child) = self.active_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.active_mode = None;
        self.share_code = None;
        self.local_endpoint = None;
        self.game_port = None;
        self.game_endpoint = None;
        self.transfer_endpoint = None;
        self.exposed_target = None;
    }

    fn is_child_alive(&mut self) -> bool {
        match self.active_child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }
}

pub struct PortholeManager {
    state: Mutex<PortholeState>,
    job: ChildJobObject,
}

impl Default for PortholeManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PortholeManager {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(PortholeState::default()),
            job: ChildJobObject::new(),
        }
    }

    pub fn set_custom_exe(&self, path: PathBuf) -> Result<PortholeStatus, String> {
        if !path.is_file() {
            return Err(format!("Файл не найден: {}", path.display()));
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.custom_exe = Some(path);
        Ok(Self::build_status(&st))
    }

    pub fn status(&self) -> PortholeStatus {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.active_mode.is_some() && !st.is_child_alive() {
            st.clear_active();
        }
        Self::build_status(&st)
    }

    fn build_status(st: &PortholeState) -> PortholeStatus {
        let exe = Self::find_porthole_exe_with_custom(st.custom_exe.as_deref());
        PortholeStatus {
            available: exe.is_some(),
            exe_path: exe.map(|p| p.to_string_lossy().to_string()),
            active_mode: st.active_mode.clone(),
            share_code: st.share_code.clone(),
            local_endpoint: st.local_endpoint.clone(),
            game_port: st.game_port,
            game_endpoint: st.game_endpoint.clone(),
            transfer_endpoint: st.transfer_endpoint.clone(),
        }
    }

    pub fn open_gui(&self) -> Result<(), String> {
        let exe = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            Self::find_porthole_exe_with_custom(st.custom_exe.as_deref())
        }
        .ok_or_else(|| {
            "porthole.exe не найден. Установите Porthole в Steam или укажите путь вручную."
                .to_string()
        })?;

        let lower = exe.to_string_lossy().to_ascii_lowercase();
        if lower.contains(r"\steamapps\common\porthole\") {
            #[cfg(windows)]
            {
                let explorer = std::env::var("SystemRoot")
                    .map(|r| format!(r"{r}\explorer.exe"))
                    .unwrap_or_else(|_| r"C:\Windows\explorer.exe".to_string());
                Command::new(explorer)
                    .arg(format!("steam://rungameid/{PORTHOLE_STEAM_APP_ID}"))
                    .spawn()
                    .map_err(|e| format!("Не удалось открыть Porthole через Steam: {e}"))?;
                return Ok(());
            }
        }

        Command::new(&exe)
            .spawn()
            .map_err(|e| format!("Не удалось запустить Porthole GUI: {e}"))?;
        Ok(())
    }

    pub fn expose_udp(
        &self,
        session_host: &str,
        port: u16,
        game_port: Option<u16>,
        transfer_port: Option<u16>,
        include_photon_ports: bool,
    ) -> Result<PortholeStatus, String> {
        if port < 1024 {
            return Err("Некорректный порт для Porthole".to_string());
        }

        let effective_game_port = game_port.filter(|&gp| gp >= 1024 && gp != port);
        let effective_transfer_port =
            transfer_port.filter(|&tp| tp >= 1024 && tp != port && effective_game_port != Some(tp));
        let resolved_host = resolve_session_host(session_host);
        let target = build_expose_backends(
            &resolved_host,
            port,
            effective_game_port,
            effective_transfer_port,
            include_photon_ports,
        );

        // Hold the mutex only around state mutation and process spawn. Waiting for
        // share_code can take up to ~12s; blocking status()/stop() that long freezes
        // the UI and prevents cancel. Child is stored before the wait so stop() can
        // kill it mid-startup.
        let (my_gen, stdout, stderr) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let exe =
                Self::find_porthole_exe_with_custom(st.custom_exe.as_deref()).ok_or_else(|| {
                    "porthole.exe не найден. Укажите его путь во вкладке «Диагностика и Мост»"
                        .to_string()
                })?;

            // Reuse an already-running host tunnel when it is alive and covers all requested
            // backends so switching games or recreating rooms does not wait 10-20s again.
            if st.active_mode.as_deref() == Some("expose")
                && st.share_code.is_some()
                && st.is_child_alive()
                && can_reuse_expose_target(st.exposed_target.as_deref(), &target)
            {
                return Ok(Self::build_status(&st));
            }

            st.clear_active();
            let my_gen = st.generation;

            let cfg_path = ensure_isolated_config_file()?;
            let mut cmd = Command::new(&exe);
            if let Some(dir) = exe.parent() {
                cmd.current_dir(dir);
            }
            cmd.args([
                "--json",
                "--config",
                &cfg_path.to_string_lossy(),
                "expose",
                "--visibility",
                "friends",
                &target,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Не удалось запустить Porthole: {e}"))?;
            self.job.assign_child(&child);

            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            st.active_child = Some(child);
            st.active_mode = Some("expose".to_string());
            (my_gen, stdout, stderr)
        };

        let code = match wait_for_share_code(stdout, stderr) {
            Ok(code) => code,
            Err(err) => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.generation == my_gen {
                    st.clear_active();
                }
                return Err(err);
            }
        };

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.generation != my_gen
            || st.active_child.is_none()
            || st.active_mode.as_deref() != Some("expose")
        {
            if st.generation == my_gen {
                st.clear_active();
            }
            return Err("Porthole был остановлен во время открытия туннеля".to_string());
        }
        st.share_code = Some(code);
        st.local_endpoint = Some(format!("{resolved_host}:{port}"));
        st.game_port = effective_game_port;
        st.game_endpoint = effective_game_port.map(|gp| format!("127.0.0.1:{gp}"));
        st.transfer_endpoint = effective_transfer_port.map(|tp| format!("127.0.0.1:{tp}"));
        st.exposed_target = Some(target);

        Ok(Self::build_status(&st))
    }

    pub fn connect(
        &self,
        share_code: &str,
        expected_session_port: Option<u16>,
    ) -> Result<PortholeStatus, String> {
        let valid_code = validate_share_code(share_code)?;

        // Same lock discipline as expose_udp: do not hold state across the multi-second
        // wait_for_local_endpoints so status()/stop() stay responsive.
        let (my_gen, target_session_port, stdout, stderr) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let exe =
                Self::find_porthole_exe_with_custom(st.custom_exe.as_deref()).ok_or_else(|| {
                    "porthole.exe не найден. Укажите его путь во вкладке «Диагностика и Мост»"
                        .to_string()
                })?;

            st.clear_active();
            let my_gen = st.generation;

            let target_session_port = expected_session_port.unwrap_or(47821);
            let remap_arg = format!("{target_session_port}:0");
            let cfg_path = ensure_isolated_config_file()?;
            let mut cmd = Command::new(&exe);
            if let Some(dir) = exe.parent() {
                cmd.current_dir(dir);
            }
            cmd.args([
                "--json",
                "--config",
                &cfg_path.to_string_lossy(),
                "connect",
                "--auto-approve",
                "--remap",
                &remap_arg,
                &valid_code,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Не удалось запустить Porthole connect: {e}"))?;
            self.job.assign_child(&child);

            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            st.active_child = Some(child);
            st.active_mode = Some("connect".to_string());
            (my_gen, target_session_port, stdout, stderr)
        };

        let (ready_ports, fallback_endpoints) =
            match wait_for_local_endpoints(stdout, stderr, Some(target_session_port)) {
                Ok(res) => res,
                Err(err) => {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.generation == my_gen {
                        st.clear_active();
                    }
                    return Err(err);
                }
            };

        let (primary_ep, secondary_ep) =
            select_ready_ports(&ready_ports, &fallback_endpoints, expected_session_port);
        let secondary_port = secondary_ep.as_deref().and_then(extract_endpoint_port);
        let transfer_ep =
            select_transfer_endpoint(&ready_ports, expected_session_port, secondary_port);

        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.generation != my_gen
            || st.active_child.is_none()
            || st.active_mode.as_deref() != Some("connect")
        {
            if st.generation == my_gen {
                st.clear_active();
            }
            return Err("Porthole был остановлен во время подключения".to_string());
        }
        st.share_code = Some(valid_code);
        st.local_endpoint = primary_ep;
        st.game_port = secondary_port;
        st.game_endpoint = secondary_ep;
        st.transfer_endpoint = transfer_ep;

        Ok(Self::build_status(&st))
    }

    pub fn run_selftest(&self) -> Result<String, String> {
        let exe = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            Self::find_porthole_exe_with_custom(st.custom_exe.as_deref())
        }
        .ok_or_else(|| "porthole.exe не найден".to_string())?;
        let cfg_path = ensure_isolated_config_file()?;
        let mut cmd = Command::new(&exe);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        cmd.args(["--config", &cfg_path.to_string_lossy(), "selftest"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Не удалось запустить selftest Porthole: {e}"))?;
        self.job.assign_child(&child);

        let (tx, rx) = mpsc::channel();
        spawn_pipe_collector(child.stdout.take(), tx.clone(), false);
        spawn_pipe_collector(child.stderr.take(), tx, true);

        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        let mut stdout_lines = Vec::new();
        let mut stderr_lines = Vec::new();

        let exit_status = loop {
            while let Ok(item) = rx.try_recv() {
                match item {
                    PipeLine::Stdout(s) if !s.is_empty() && stdout_lines.len() < 16 => {
                        stdout_lines.push(s);
                    }
                    PipeLine::Stderr(s) if !s.is_empty() && stderr_lines.len() < 16 => {
                        stderr_lines.push(s);
                    }
                    _ => {}
                }
            }

            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if std::time::Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err("Таймаут selftest Porthole (6 сек)".to_string());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("Ошибка ожидания Porthole selftest: {e}"));
                }
            }
        };

        while let Ok(item) = rx.recv_timeout(Duration::from_millis(60)) {
            match item {
                PipeLine::Stdout(s) if !s.is_empty() && stdout_lines.len() < 16 => {
                    stdout_lines.push(s);
                }
                PipeLine::Stderr(s) if !s.is_empty() && stderr_lines.len() < 16 => {
                    stderr_lines.push(s);
                }
                _ => {}
            }
        }

        let stdout_s = stdout_lines.join(" | ");
        let stderr_s = stderr_lines.join(" | ");
        if exit_status.success() {
            Ok(if !stdout_s.is_empty() {
                stdout_s
            } else {
                "Porthole selftest пройден".to_string()
            })
        } else {
            let msg = if !stderr_s.is_empty() {
                stderr_s
            } else {
                stdout_s
            };
            Err(format_porthole_error(
                "Porthole selftest завершился с ошибкой",
                &[msg],
            ))
        }
    }

    pub fn stop(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.clear_active();
    }

    fn find_porthole_exe_with_custom(custom: Option<&Path>) -> Option<PathBuf> {
        // 1. Standalone Porthole installed by LocalMulti (no Steam dependency)
        if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
            let standalone = Path::new(&local_app)
                .join("LocalMulti")
                .join("tunnels")
                .join("porthole")
                .join("porthole.exe");
            if standalone.is_file() {
                return Some(standalone);
            }
        }

        // 2. Manually selected path in settings
        if let Some(custom) = custom {
            if custom.is_file() {
                return Some(custom.to_path_buf());
            }
        }

        // 3. PATH
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join("porthole.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }

        // 4. Standalone Porthole common install folders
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

        // 5. Legacy Steam library fallback
        for lib_root in discover_steam_library_roots() {
            let steam_porthole = lib_root
                .join("steamapps")
                .join("common")
                .join("porthole")
                .join("porthole.exe");
            if steam_porthole.is_file() {
                return Some(steam_porthole);
            }
        }

        for fixed in [
            r"C:\Program Files (x86)\Steam\steamapps\common\porthole\porthole.exe",
            r"C:\Program Files\Steam\steamapps\common\porthole\porthole.exe",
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

fn ensure_isolated_config_file() -> Result<PathBuf, String> {
    let base = if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        if !local_app_data.trim().is_empty() {
            PathBuf::from(local_app_data).join("LocalMulti")
        } else {
            PathBuf::from("data")
        }
    } else {
        PathBuf::from("data")
    };
    fs::create_dir_all(&base)
        .map_err(|e| format!("Не удалось создать папку конфигурации Porthole: {e}"))?;
    let cfg = base.join("porthole_cli.toml");
    if !cfg.exists() {
        fs::write(&cfg, "").map_err(|e| format!("Не удалось подготовить конфиг Porthole: {e}"))?;
    }
    Ok(cfg)
}

fn discover_steam_library_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(out) = Command::new("reg")
            .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                for line in text.lines() {
                    if let Some(idx) = line.find("REG_SZ") {
                        let raw = line[idx + 6..].trim().replace('/', r"\");
                        if !raw.is_empty() {
                            roots.push(PathBuf::from(raw));
                        }
                    }
                }
            }
        }
    }
    for def in [
        r"C:\Program Files (x86)\Steam",
        r"C:\Program Files\Steam",
        r"D:\Steam",
    ] {
        let p = PathBuf::from(def);
        if p.is_dir() && !roots.contains(&p) {
            roots.push(p);
        }
    }

    let mut all_libs = roots.clone();
    for root in roots {
        let vdf_path = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(vdf) = fs::read_to_string(&vdf_path) {
            for line in vdf.lines() {
                let trimmed = line.trim();
                if trimmed.to_ascii_lowercase().starts_with("\"path\"") {
                    let parts: Vec<&str> = trimmed.split('"').collect();
                    if parts.len() >= 4 {
                        let p = PathBuf::from(parts[3].replace(r"\\", r"\"));
                        if !all_libs.contains(&p) {
                            all_libs.push(p);
                        }
                    }
                }
            }
        }
    }
    all_libs
}

pub fn validate_share_code(code: &str) -> Result<String, String> {
    let trimmed = code.trim();
    if trimmed.len() < 4 || trimmed.len() > 128 {
        return Err("SHARE_CODE Porthole должен быть длиной от 4 до 128 символов".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("SHARE_CODE не может начинаться с '-'".to_string());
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
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            let ev = v.get("event").and_then(|x| x.as_str()).unwrap_or("");
            if matches!(ev, "static_code" | "temp_code" | "share_code") {
                if let Some(code) = v
                    .get("code")
                    .or_else(|| v.get("share_code"))
                    .and_then(|x| x.as_str())
                {
                    if validate_share_code(code).is_ok() {
                        return Some(code.trim().to_string());
                    }
                }
            }
            if let Some(code) = v.get("share_code").and_then(|x| x.as_str()) {
                if validate_share_code(code).is_ok() {
                    return Some(code.trim().to_string());
                }
            }
            return None;
        }
    }

    if trimmed.contains("Setting breakpad")
        || trimmed.contains("SteamInternal_")
        || trimmed.contains("Caching Steam ID")
        || trimmed.contains("AppID =")
    {
        return None;
    }

    for token in line.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';')) {
        let cleaned = token.trim();
        if cleaned.starts_with('-') || cleaned.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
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

fn collect_loopback_endpoints_in_value(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => {
            for ep in extract_loopback_endpoints_from_line(s) {
                if !out.contains(&ep) {
                    out.push(ep);
                }
            }
        }
        Value::Object(map) => {
            for key in ["local_endpoint", "local_addr", "endpoint", "bind", "addr"] {
                if let Some(v) = map.get(key) {
                    collect_loopback_endpoints_in_value(v, out);
                }
            }
            for key in ["local_port", "bind_port", "listen_port", "port"] {
                if let Some(p) = map.get(key).and_then(|x| x.as_u64()) {
                    if (1024..=65535).contains(&p) {
                        let ep = format!("127.0.0.1:{p}");
                        if !out.contains(&ep) {
                            out.push(ep);
                        }
                    }
                }
            }
            for key in [
                "ports", "forwards", "tunnels", "bindings", "local", "listen",
            ] {
                if let Some(v) = map.get(key) {
                    collect_loopback_endpoints_in_value(v, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_loopback_endpoints_in_value(item, out);
            }
        }
        _ => {}
    }
}

pub fn parse_port_ready_from_line(line: &str) -> Option<PortholeReadyPort> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let v = serde_json::from_str::<Value>(trimmed).ok()?;
    if v.get("event").and_then(|x| x.as_str()) != Some("port_ready") {
        return None;
    }
    let local_raw = v.get("local").and_then(|x| x.as_str())?.trim();
    let port_local = local_raw
        .strip_prefix("127.0.0.1:")
        .and_then(|p| p.parse::<u16>().ok())
        .filter(|&p| p >= 1024)?;
    let local_endpoint = format!("127.0.0.1:{port_local}");
    let remote_port = v
        .get("port")
        .and_then(|x| x.as_u64())
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(port_local);
    let proto = v
        .get("proto")
        .and_then(|x| x.as_str())
        .unwrap_or("udp")
        .to_ascii_lowercase();
    Some(PortholeReadyPort {
        proto,
        remote_port,
        local_endpoint,
    })
}

pub fn parse_porthole_denied_from_line(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let v = serde_json::from_str::<Value>(trimmed).ok()?;
    if v.get("event").and_then(|x| x.as_str()) != Some("denied") {
        return None;
    }
    let reason = v
        .get("reason")
        .and_then(|x| x.as_str())
        .unwrap_or("unknown");
    Some(match reason {
        "friends_only" => {
            "Porthole отклонил вход: хост и участник должны быть в друзьях в Steam".to_string()
        }
        other => format!("Porthole отклонил подключение ({other})"),
    })
}

pub fn extract_loopback_endpoints_from_line(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let mut out = Vec::new();
    if trimmed.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            let ev = v.get("event").and_then(|x| x.as_str()).unwrap_or("");
            if ev == "port_offered" {
                return out;
            }
            if ev == "port_ready" {
                if let Some(local_val) = v.get("local") {
                    collect_loopback_endpoints_in_value(local_val, &mut out);
                }
                return out;
            }
            collect_loopback_endpoints_in_value(&v, &mut out);
            return out;
        }
    }

    for token in line.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
        let candidate = cleaned.strip_prefix("udp/").unwrap_or(cleaned);
        if let Some(rest) = candidate.strip_prefix("127.0.0.1:") {
            if let Ok(port) = rest.parse::<u16>() {
                if port >= 1024 {
                    let ep = format!("127.0.0.1:{port}");
                    if !out.contains(&ep) {
                        out.push(ep);
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
pub fn parse_local_endpoint_from_line(line: &str) -> Option<String> {
    extract_loopback_endpoints_from_line(line)
        .into_iter()
        .next()
}

enum PipeLine {
    Stdout(String),
    Stderr(String),
}

fn spawn_pipe_collector(
    pipe: Option<impl std::io::Read + Send + 'static>,
    tx: mpsc::Sender<PipeLine>,
    is_stderr: bool,
) {
    if let Some(p) = pipe {
        std::thread::spawn(move || {
            let mut reader = BufReader::new(p);
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line) {
                if n == 0 {
                    break;
                }
                let cleaned = line.trim().to_string();
                let msg = if is_stderr {
                    PipeLine::Stderr(cleaned)
                } else {
                    PipeLine::Stdout(cleaned)
                };
                let _ = tx.send(msg);
                line.clear();
            }
        });
    }
}

pub fn format_porthole_error(default_prefix: &str, lines: &[String]) -> String {
    let joined = lines.join(" | ");
    let lower = joined.to_ascii_lowercase();
    if lower.contains("we're not logged into steam")
        || lower.contains("cert failure")
        || lower.contains("invalid cert")
        || lower.contains("steam datagram")
        || lower.contains("sdr")
    {
        return "Porthole: Steam SDR недоступен (Valve отключила SDR для Porthole 15.12.2026). Переключитесь на встроенный P2P-туннель (iroh) или установите standalone SeStudio/porthole с поддержкой STUN/TURN.".to_string();
    }
    if lower.contains("steam is not running") || lower.contains("steamapi_init") {
        return "Porthole: старая Steam-версия требует запущенный Steam (и его SDR отключён 15.12.2026). Рекомендуем встроенный P2P-туннель (iroh) или standalone Porthole из Настроек."
            .to_string();
    }
    format!("{default_prefix} ({joined})")
}

/// Downloads and installs the latest Windows standalone release of `SeStudio/porthole`
/// into `<data_root>/tunnels/porthole/porthole.exe` (no Steam dependency).
pub fn install_standalone_porthole<F: FnMut(String)>(
    data_root: &Path,
    mut on_progress: F,
) -> Result<PathBuf, String> {
    use crate::http_client;
    use crate::steam_bridge;

    on_progress("Поиск последнего релиза SeStudio/porthole на GitHub…".to_string());
    let release = steam_bridge::fetch_github_release_via_web("SeStudio/porthole")?;
    let asset = release
        .assets
        .iter()
        .find(|a| {
            let l = a.name.to_ascii_lowercase();
            (l.contains("win") || l.contains("windows"))
                && (l.ends_with(".zip") || l.ends_with(".exe"))
                && l.contains("porthole")
        })
        .or_else(|| {
            release.assets.iter().find(|a| {
                let l = a.name.to_ascii_lowercase();
                l.ends_with(".zip") || l.ends_with(".exe")
            })
        })
        .ok_or_else(|| {
            "В последнем релизе SeStudio/porthole не найден Windows-архив или .exe".to_string()
        })?;

    let install_dir = data_root.join("tunnels").join("porthole");
    fs::create_dir_all(&install_dir)
        .map_err(|e| format!("Не удалось создать папку для standalone Porthole: {e}"))?;
    let tmp_dir = data_root
        .join("tmp")
        .join(format!("porthole_dl_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| format!("Не удалось создать временную папку загрузки Porthole: {e}"))?;
    let _guard = steam_bridge::TempDirGuard {
        path: tmp_dir.clone(),
    };

    let dst_tmp = tmp_dir.join(&asset.name);
    on_progress(format!("Загрузка {}…", asset.name));
    http_client::https_download_to_file_with_progress(
        &asset.download_url,
        &dst_tmp,
        64 * 1024 * 1024,
        |_, _| {},
    )?;

    let target_exe = install_dir.join("porthole.exe");
    let lower_name = asset.name.to_ascii_lowercase();
    if lower_name.ends_with(".exe") {
        fs::copy(&dst_tmp, &target_exe)
            .map_err(|e| format!("Не удалось сохранить porthole.exe: {e}"))?;
    } else {
        on_progress("Распаковка standalone Porthole…".to_string());
        let extract_dir = tmp_dir.join("extracted");
        steam_bridge::extract_archive_to_dir(&dst_tmp, &asset.name, &extract_dir)?;
        let found = find_file_recursive(&extract_dir, "porthole.exe", 5)
            .ok_or_else(|| "В архиве SeStudio/porthole не найден porthole.exe".to_string())?;
        fs::copy(&found, &target_exe)
            .map_err(|e| format!("Не удалось скопировать porthole.exe: {e}"))?;
    }
    on_progress("Standalone Porthole установлен".to_string());
    Ok(target_exe)
}

fn find_file_recursive(dir: &Path, target_name: &str, max_depth: usize) -> Option<PathBuf> {
    if max_depth == 0 {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(target_name))
        {
            return Some(p);
        }
        if p.is_dir() {
            if let Some(found) = find_file_recursive(&p, target_name, max_depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn wait_for_share_code(
    stdout: Option<std::process::ChildStdout>,
    stderr: Option<std::process::ChildStderr>,
) -> Result<String, String> {
    let (tx, rx) = mpsc::channel();
    spawn_pipe_collector(stdout, tx.clone(), false);
    spawn_pipe_collector(stderr, tx, true);

    let deadline = std::time::Instant::now() + Duration::from_secs(12);
    let mut lobby_deadline: Option<std::time::Instant> = None;
    let mut found_code: Option<String> = None;
    let mut last_lines = Vec::new();
    loop {
        let now = std::time::Instant::now();
        let active_deadline = lobby_deadline.map_or(deadline, |ld| ld.min(deadline));
        if now >= active_deadline {
            break;
        }
        let wait = (active_deadline - now).min(Duration::from_millis(200));
        if let Ok(item) = rx.recv_timeout(wait) {
            let line = match item {
                PipeLine::Stdout(s) => {
                    if let Some(code) = parse_share_code_from_line(&s) {
                        found_code = Some(code);
                        if lobby_deadline.is_none() {
                            lobby_deadline =
                                Some(std::time::Instant::now() + Duration::from_secs(2));
                        }
                    }
                    if found_code.is_some()
                        && s.contains("\"event\"")
                        && s.contains("\"lobby_ready\"")
                    {
                        break;
                    }
                    s
                }
                PipeLine::Stderr(s) => s,
            };
            if !line.is_empty() && !line.starts_with("{\"event\":\"tick\"") && last_lines.len() < 8
            {
                last_lines.push(line);
            }
        }
    }
    if let Some(code) = found_code {
        return Ok(code);
    }
    Err(format_porthole_error(
        "Не удалось получить SHARE_CODE от Porthole",
        &last_lines,
    ))
}

pub fn resolve_session_host(session_host: &str) -> String {
    let trimmed = session_host.trim();
    if trimmed.is_empty() || trimmed == "0.0.0.0" {
        "127.0.0.1".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn build_expose_backends(
    session_host: &str,
    session_port: u16,
    game_port: Option<u16>,
    transfer_port: Option<u16>,
    include_photon_ports: bool,
) -> String {
    let host = resolve_session_host(session_host);
    let mut entries = vec![format!("udp/{host}:{session_port}")];
    if include_photon_ports {
        for p in [5058u16, 5055u16, 5056u16] {
            if p != session_port {
                entries.push(format!("udp/127.0.0.1:{p}"));
            }
        }
    }
    if let Some(gp) = game_port {
        if gp >= 1024
            && gp != session_port
            && (!include_photon_ports || ![5058, 5055, 5056].contains(&gp))
        {
            entries.push(format!("udp/127.0.0.1:{gp}"));
            entries.push(format!("tcp/127.0.0.1:{gp}"));
        } else if gp >= 1024 && gp != session_port && include_photon_ports {
            entries.push(format!("tcp/127.0.0.1:{gp}"));
        }
    }
    if let Some(tp) = transfer_port {
        if tp >= 1024 && tp != session_port && game_port != Some(tp) {
            let tcp = format!("tcp/127.0.0.1:{tp}");
            if !entries.contains(&tcp) {
                entries.push(tcp);
            }
        }
    }
    entries.join(",")
}

fn is_game_or_photon_port(port: u16) -> bool {
    matches!(port, 47584 | 5055 | 5056 | 5058)
}

pub fn select_session_and_game_endpoints(
    endpoints: &[String],
    expected_session_port: Option<u16>,
) -> (Option<String>, Option<String>) {
    let target_session_port = expected_session_port.unwrap_or(47821);
    let primary_ep = endpoints
        .iter()
        .find(|ep| extract_endpoint_port(ep) == Some(target_session_port))
        .or_else(|| {
            endpoints.iter().find(|ep| {
                extract_endpoint_port(ep)
                    .filter(|p| !is_game_or_photon_port(*p))
                    .is_some()
            })
        })
        .cloned();

    let primary_port = primary_ep.as_deref().and_then(extract_endpoint_port);
    let secondary_ep = endpoints
        .iter()
        .find(|ep| {
            let p = extract_endpoint_port(ep);
            p != primary_port && p == Some(47584)
        })
        .or_else(|| {
            endpoints.iter().find(|ep| {
                let p = extract_endpoint_port(ep);
                p != primary_port && p.is_some_and(is_game_or_photon_port)
            })
        })
        .or_else(|| {
            endpoints
                .iter()
                .find(|ep| extract_endpoint_port(ep) != primary_port)
        })
        .cloned();

    (primary_ep, secondary_ep)
}

pub fn select_ready_ports(
    ready: &[PortholeReadyPort],
    fallback_eps: &[String],
    expected_session_port: Option<u16>,
) -> (Option<String>, Option<String>) {
    if ready.is_empty() {
        return select_session_and_game_endpoints(fallback_eps, expected_session_port);
    }

    let target_session_port = expected_session_port.unwrap_or(47821);
    let primary = ready
        .iter()
        .find(|p| p.proto == "udp" && p.remote_port == target_session_port)
        .or_else(|| {
            ready
                .iter()
                .find(|p| p.proto == "udp" && !is_game_or_photon_port(p.remote_port))
        });

    let primary_remote = primary.map(|p| p.remote_port);
    let primary_local = primary.map(|p| p.local_endpoint.as_str());

    let secondary = ready
        .iter()
        .find(|p| {
            p.proto == "udp"
                && p.remote_port == 47584
                && Some(p.local_endpoint.as_str()) != primary_local
        })
        .or_else(|| {
            ready.iter().find(|p| {
                p.proto == "udp"
                    && Some(p.remote_port) != primary_remote
                    && Some(p.local_endpoint.as_str()) != primary_local
                    && is_game_or_photon_port(p.remote_port)
            })
        })
        .or_else(|| {
            ready.iter().find(|p| {
                p.proto == "udp"
                    && Some(p.remote_port) != primary_remote
                    && Some(p.local_endpoint.as_str()) != primary_local
            })
        });

    (
        primary.map(|p| p.local_endpoint.clone()),
        secondary.map(|p| p.local_endpoint.clone()),
    )
}

/// Pick the local TCP endpoint that forwards the host's mod/world/bridge sync port.
/// Game TCP (47584) and Photon ports are ignored; a remapped local port is preferred
/// over assuming the remote port number is free on the client.
pub fn select_transfer_endpoint(
    ready: &[PortholeReadyPort],
    expected_session_port: Option<u16>,
    game_port: Option<u16>,
) -> Option<String> {
    let session_port = expected_session_port.unwrap_or(47821);
    let game = game_port.unwrap_or(47584);
    ready
        .iter()
        .find(|p| {
            p.proto == "tcp"
                && p.remote_port != session_port
                && p.remote_port != game
                && !is_game_or_photon_port(p.remote_port)
        })
        .or_else(|| {
            ready.iter().find(|p| {
                p.proto == "tcp" && p.remote_port != session_port && p.remote_port != game
            })
        })
        .map(|p| p.local_endpoint.clone())
}

fn extract_endpoint_port(ep: &str) -> Option<u16> {
    ep.rsplit_once(':').and_then(|(_, p)| p.parse::<u16>().ok())
}

fn wait_for_local_endpoints(
    stdout: Option<std::process::ChildStdout>,
    stderr: Option<std::process::ChildStderr>,
    expected_session_port: Option<u16>,
) -> Result<(Vec<PortholeReadyPort>, Vec<String>), String> {
    let (tx, rx) = mpsc::channel();
    spawn_pipe_collector(stdout, tx.clone(), false);
    spawn_pipe_collector(stderr, tx, true);

    let target_session_port = expected_session_port.unwrap_or(47821);
    let mut ready_ports: Vec<PortholeReadyPort> = Vec::new();
    let mut endpoints = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut drain_deadline: Option<std::time::Instant> = None;
    let mut last_lines = Vec::new();

    let has_session_ready = |ready: &[PortholeReadyPort]| {
        ready
            .iter()
            .any(|p| p.proto == "udp" && p.remote_port == target_session_port)
    };
    let has_session_fallback = |eps: &[String]| {
        eps.iter()
            .any(|ep| extract_endpoint_port(ep) == Some(target_session_port))
            || eps.iter().any(|ep| {
                extract_endpoint_port(ep)
                    .filter(|p| !is_game_or_photon_port(*p))
                    .is_some()
            })
    };

    loop {
        let now = std::time::Instant::now();
        let active_deadline = drain_deadline.unwrap_or(deadline);
        if now >= active_deadline {
            break;
        }
        let wait_ms = (active_deadline - now).min(Duration::from_millis(200));
        if let Ok(item) = rx.recv_timeout(wait_ms) {
            let line = match item {
                PipeLine::Stdout(s) => {
                    if let Some(denied_err) = parse_porthole_denied_from_line(&s) {
                        return Err(denied_err);
                    }
                    if let Some(rp) = parse_port_ready_from_line(&s) {
                        if !endpoints.contains(&rp.local_endpoint) {
                            endpoints.push(rp.local_endpoint.clone());
                        }
                        if !ready_ports.contains(&rp) {
                            ready_ports.push(rp);
                        }
                        // Short drain only after session port is known; otherwise keep
                        // waiting up to the full deadline so a late remapped session
                        // port_ready is not lost behind an early game-port event.
                        if has_session_ready(&ready_ports) {
                            // Keep draining a bit longer so TCP transfer port_ready
                            // (mod/world/bridge sync) arrives alongside session/game UDP.
                            drain_deadline =
                                Some(std::time::Instant::now() + Duration::from_millis(1200));
                        }
                        continue;
                    }
                    let parsed = extract_loopback_endpoints_from_line(&s);
                    if !parsed.is_empty() {
                        for ep in parsed {
                            if !endpoints.contains(&ep) {
                                endpoints.push(ep);
                            }
                        }
                        if has_session_fallback(&endpoints) {
                            drain_deadline =
                                Some(std::time::Instant::now() + Duration::from_millis(750));
                        }
                        continue;
                    }
                    s
                }
                PipeLine::Stderr(s) => {
                    if let Some(denied_err) = parse_porthole_denied_from_line(&s) {
                        return Err(denied_err);
                    }
                    s
                }
            };
            if !line.is_empty() && !line.starts_with("{\"event\":\"tick\"") && last_lines.len() < 8
            {
                last_lines.push(line);
            }
        }
    }

    if ready_ports.is_empty() && endpoints.is_empty() {
        Err(format_porthole_error(
            "Не удалось получить локальный адрес туннеля Porthole",
            &last_lines,
        ))
    } else {
        Ok((ready_ports, endpoints))
    }
}

pub fn can_reuse_expose_target(current: Option<&str>, requested: &str) -> bool {
    let Some(cur) = current else {
        return false;
    };
    let cur_parts: Vec<&str> = cur.split(',').filter(|s| !s.is_empty()).collect();
    let req_parts: Vec<&str> = requested.split(',').filter(|s| !s.is_empty()).collect();
    !req_parts.is_empty() && req_parts.iter().all(|req| cur_parts.contains(req))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_single_and_multi_port_backends() {
        assert_eq!(
            build_expose_backends("0.0.0.0", 47821, None, None, false),
            "udp/127.0.0.1:47821"
        );
        assert_eq!(
            build_expose_backends("198.51.100.10", 47821, Some(47584), None, false),
            "udp/198.51.100.10:47821,udp/127.0.0.1:47584,tcp/127.0.0.1:47584"
        );
        assert_eq!(
            build_expose_backends("127.0.0.1", 47821, Some(47821), None, false),
            "udp/127.0.0.1:47821"
        );
        assert_eq!(
            build_expose_backends("", 47821, Some(47584), None, false),
            "udp/127.0.0.1:47821,udp/127.0.0.1:47584,tcp/127.0.0.1:47584"
        );
    }

    #[test]
    fn selects_session_port_even_when_game_port_is_listed_first() {
        let eps = vec!["127.0.0.1:47584".to_string(), "127.0.0.1:47821".to_string()];
        let (primary, secondary) = select_session_and_game_endpoints(&eps, Some(47821));
        assert_eq!(primary.as_deref(), Some("127.0.0.1:47821"));
        assert_eq!(secondary.as_deref(), Some("127.0.0.1:47584"));

        let eps_custom = vec!["127.0.0.1:47584".to_string(), "127.0.0.1:48000".to_string()];
        let (p2, s2) = select_session_and_game_endpoints(&eps_custom, Some(48000));
        assert_eq!(p2.as_deref(), Some("127.0.0.1:48000"));
        assert_eq!(s2.as_deref(), Some("127.0.0.1:47584"));
    }

    #[test]
    fn validates_share_codes_strictly() {
        assert_eq!(validate_share_code("ab12-cd34").unwrap(), "ab12-cd34");
        assert_eq!(validate_share_code("5AS38BH").unwrap(), "5AS38BH");
        assert!(validate_share_code("--config").is_err());
        assert!(validate_share_code("abc").is_err());
        assert!(validate_share_code("bad code; rm -rf").is_err());
        assert!(validate_share_code("bad&cmd").is_err());
    }

    #[test]
    fn parses_porthole_cli_output() {
        assert_eq!(
            parse_share_code_from_line(r#"{"code":"5AS38BH","event":"static_code"}"#),
            Some("5AS38BH".to_string())
        );
        assert_eq!(
            parse_share_code_from_line(r#"{"event":"steam_id","steam_id":"76561198000000000"}"#),
            None
        );
        assert_eq!(
            parse_share_code_from_line("Usage: porthole.exe --config <FILE>"),
            None
        );
        assert_eq!(
            parse_share_code_from_line("Share code: porthole_91ab-cd22"),
            Some("porthole_91ab-cd22".to_string())
        );
        assert_eq!(
            parse_local_endpoint_from_line(
                r#"{"event":"listening","local_addr":"udp/127.0.0.1:51234"}"#
            ),
            Some("127.0.0.1:51234".to_string())
        );
        assert_eq!(
            parse_local_endpoint_from_line("Tunnel listening on udp/127.0.0.1:51234 -> peer"),
            Some("127.0.0.1:51234".to_string())
        );
        assert_eq!(
            parse_share_code_from_line("Setting breakpad minidump AppID = 4963920"),
            None
        );
        assert_eq!(
            parse_share_code_from_line(
                "SteamInternal_SetMinidumpSteamID:  Caching Steam ID:  76561198000000000 [API loaded no]"
            ),
            None
        );
        assert_eq!(
            extract_loopback_endpoints_from_line(
                r#"{"event":"connected","ports":[{"bind_port":51234},{"bind_port":51235}]}"#
            ),
            vec!["127.0.0.1:51234".to_string(), "127.0.0.1:51235".to_string()]
        );
        assert!(format_porthole_error(
            "Err",
            &["(5005) Cert failure: We're not logged into Steam".to_string()]
        )
        .contains("Steam SDR недоступен"));
        assert_eq!(
            build_expose_backends("0.0.0.0", 27150, None, None, false),
            "udp/127.0.0.1:27150"
        );
        assert_eq!(
            build_expose_backends("0.0.0.0", 27150, None, None, true),
            "udp/127.0.0.1:27150,udp/127.0.0.1:5058,udp/127.0.0.1:5055,udp/127.0.0.1:5056"
        );
    }

    #[test]
    fn ignores_port_offered_and_selects_remapped_port_ready() {
        let offered =
            r#"{"event":"port_offered","label":"127.0.0.1:47821","port":47821,"proto":"udp"}"#;
        assert!(extract_loopback_endpoints_from_line(offered).is_empty());
        assert_eq!(parse_port_ready_from_line(offered), None);

        let ready_game =
            r#"{"event":"port_ready","local":"127.0.0.1:47584","port":47584,"proto":"udp"}"#;
        let ready_sess =
            r#"{"event":"port_ready","local":"127.0.0.1:59406","port":47821,"proto":"udp"}"#;
        assert_eq!(
            extract_loopback_endpoints_from_line(ready_sess),
            vec!["127.0.0.1:59406".to_string()]
        );

        let ready = vec![
            parse_port_ready_from_line(ready_game).unwrap(),
            parse_port_ready_from_line(ready_sess).unwrap(),
        ];
        let (primary, secondary) = select_ready_ports(&ready, &[], Some(47821));
        assert_eq!(primary.as_deref(), Some("127.0.0.1:59406"));
        assert_eq!(secondary.as_deref(), Some("127.0.0.1:47584"));

        let denied = r#"{"event":"denied","reason":"friends_only","wait_seconds":0}"#;
        assert!(parse_porthole_denied_from_line(denied)
            .unwrap()
            .contains("друзьях"));

        // Early game-port-only events must not become the session endpoint.
        let game_only = vec![parse_port_ready_from_line(ready_game).unwrap()];
        let (no_primary, secondary_only) = select_ready_ports(&game_only, &[], Some(47821));
        assert_eq!(no_primary, None);
        assert_eq!(secondary_only.as_deref(), Some("127.0.0.1:47584"));

        let eps_game_only = vec!["127.0.0.1:47584".to_string()];
        let (p_none, s_game) = select_session_and_game_endpoints(&eps_game_only, Some(47821));
        assert_eq!(p_none, None);
        assert_eq!(s_game.as_deref(), Some("127.0.0.1:47584"));
    }

    #[test]
    fn includes_transfer_tcp_and_selects_remapped_transfer() {
        assert_eq!(
            build_expose_backends("127.0.0.1", 47821, Some(47584), Some(51008), false),
            "udp/127.0.0.1:47821,udp/127.0.0.1:47584,tcp/127.0.0.1:47584,tcp/127.0.0.1:51008"
        );
        assert_eq!(
            build_expose_backends("127.0.0.1", 47821, Some(47584), Some(47584), false),
            "udp/127.0.0.1:47821,udp/127.0.0.1:47584,tcp/127.0.0.1:47584"
        );

        let ready_game_tcp = parse_port_ready_from_line(
            r#"{"event":"port_ready","local":"127.0.0.1:47584","port":47584,"proto":"tcp"}"#,
        )
        .unwrap();
        let ready_transfer = parse_port_ready_from_line(
            r#"{"event":"port_ready","local":"127.0.0.1:61234","port":51008,"proto":"tcp"}"#,
        )
        .unwrap();
        let ready_sess = parse_port_ready_from_line(
            r#"{"event":"port_ready","local":"127.0.0.1:59406","port":47821,"proto":"udp"}"#,
        )
        .unwrap();
        let ready = vec![ready_game_tcp.clone(), ready_transfer, ready_sess];
        assert_eq!(
            select_transfer_endpoint(&ready, Some(47821), Some(47584)).as_deref(),
            Some("127.0.0.1:61234")
        );
        // Same-port mapping still works when the client keeps the host TCP port.
        let same = vec![parse_port_ready_from_line(
            r#"{"event":"port_ready","local":"127.0.0.1:51008","port":51008,"proto":"tcp"}"#,
        )
        .unwrap()];
        assert_eq!(
            select_transfer_endpoint(&same, Some(47821), Some(47584)).as_deref(),
            Some("127.0.0.1:51008")
        );
        assert_eq!(
            select_transfer_endpoint(
                std::slice::from_ref(&ready_game_tcp),
                Some(47821),
                Some(47584)
            ),
            None
        );
    }

    #[test]
    fn reuses_expose_target_when_identical_or_superset_and_restarts_when_ports_missing() {
        let steam = build_expose_backends("127.0.0.1", 47821, Some(47584), Some(47822), false);
        let photon = build_expose_backends("127.0.0.1", 47821, Some(47584), Some(47822), true);
        let diff_transfer =
            build_expose_backends("127.0.0.1", 47821, Some(47584), Some(51008), false);

        assert!(can_reuse_expose_target(Some(&steam), &steam));
        assert!(can_reuse_expose_target(Some(&photon), &steam));
        assert!(!can_reuse_expose_target(Some(&steam), &photon));
        assert!(!can_reuse_expose_target(Some(&steam), &diff_transfer));
        assert!(!can_reuse_expose_target(None, &steam));
    }
}
