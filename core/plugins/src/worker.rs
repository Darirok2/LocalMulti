use crate::installer::assert_path_outside_game_dir;
use crate::ui_nodes::{sanitize_ui_nodes, UiNode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const DEFAULT_INIT_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgePrepareResult {
    pub dll_path: String,
    #[serde(default)]
    pub file_redirects: BTreeMap<String, String>,
    #[serde(default)]
    pub extra_env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookResponse {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default)]
    pub extra_env: BTreeMap<String, String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

const MAX_RPC_LINE_BYTES: usize = 1024 * 1024;
const MAX_PLUGIN_LOG_BYTES: u64 = 1024 * 1024;

#[cfg(windows)]
struct WorkerJobObject {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for WorkerJobObject {}

#[cfg(windows)]
impl WorkerJobObject {
    fn new() -> Result<Self, String> {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle == 0 {
                return Err("Не удалось создать Win32 JobObject для воркера плагина".to_string());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                let _ = windows_sys::Win32::Foundation::CloseHandle(handle);
                return Err("Не удалось настроить KILL_ON_JOB_CLOSE для JobObject".to_string());
            }
            Ok(Self { handle })
        }
    }

    fn assign(&self, child: &Child) -> Result<(), String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        unsafe {
            let ok = AssignProcessToJobObject(
                self.handle,
                child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE,
            );
            if ok == 0 {
                return Err("Не удалось поместить воркер плагина в JobObject".to_string());
            }
            Ok(())
        }
    }
}

#[cfg(windows)]
impl Drop for WorkerJobObject {
    fn drop(&mut self) {
        unsafe {
            let _ = windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

pub struct PluginWorker {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<String>,
    next_id: u64,
    #[cfg(windows)]
    _job: Option<WorkerJobObject>,
}

impl PluginWorker {
    pub fn spawn(
        plugin_dir: &Path,
        command: &str,
        args: &[String],
        plugin_data_dir: Option<&Path>,
    ) -> Result<Self, String> {
        let cmd_trimmed = command.trim();
        let cmd_low = cmd_trimmed.to_ascii_lowercase();
        let canon_plugin_dir = plugin_dir
            .canonicalize()
            .map_err(|e| format!("Не удалось канонизировать папку плагина: {e}"))?;

        let resolved_cmd = if cmd_low == "powershell.exe" || cmd_low == "powershell" {
            // Strictly allow PowerShell only with `-File bin/*.ps1` inside plugin_dir.
            let mut has_safe_file = false;
            let mut i = 0;
            while i < args.len() {
                let a = args[i].trim();
                let a_low = a.to_ascii_lowercase();
                if a.chars().any(char::is_control) || a.starts_with(r"\\") {
                    return Err("Небезопасный аргумент PowerShell".to_string());
                }
                if matches!(
                    a_low.as_str(),
                    "-command" | "-c" | "-encodedcommand" | "-enc" | "-e"
                ) {
                    return Err("Флаги -Command/-EncodedCommand запрещены".to_string());
                }
                if a_low == "-file" {
                    let target = args
                        .get(i + 1)
                        .ok_or_else(|| "Отсутствует путь после -File".to_string())?;
                    let norm = target.replace('\\', "/");
                    if !crate::manifest::is_safe_relative_asset_path(&norm)
                        || !norm.starts_with("bin/")
                        || !norm.to_ascii_lowercase().ends_with(".ps1")
                    {
                        return Err(format!("Запрещённый скрипт плагина: '{target}'"));
                    }
                    let script_canon = plugin_dir
                        .join(norm)
                        .canonicalize()
                        .map_err(|_| format!("Скрипт плагина не найден: '{target}'"))?;
                    if !script_canon.starts_with(&canon_plugin_dir) || !script_canon.is_file() {
                        return Err("Скрипт плагина выходит за пределы папки плагина".to_string());
                    }
                    has_safe_file = true;
                    i += 2;
                    continue;
                }
                i += 1;
            }
            if !has_safe_file {
                return Err("PowerShell-воркер требует -File bin/*.ps1".to_string());
            }
            let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
            let ps_path =
                Path::new(&sys_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
            if ps_path.is_file() {
                ps_path.to_string_lossy().to_string()
            } else {
                "powershell.exe".to_string()
            }
        } else {
            let norm = cmd_trimmed.replace('\\', "/");
            if !crate::manifest::is_safe_relative_asset_path(&norm)
                || !norm.starts_with("bin/")
                || norm.to_ascii_lowercase().ends_with(".bat")
                || norm.to_ascii_lowercase().ends_with(".cmd")
            {
                return Err(format!(
                    "Исполняемый файл воркера должен находиться в bin/: '{command}'"
                ));
            }
            let candidate = plugin_dir
                .join(&norm)
                .canonicalize()
                .map_err(|_| format!("Бинарник воркера не найден: '{command}'"))?;
            if !candidate.starts_with(&canon_plugin_dir) || !candidate.is_file() {
                return Err("Бинарник воркера выходит за пределы папки плагина".to_string());
            }
            candidate.to_string_lossy().to_string()
        };

        let mut cmd = Command::new(&resolved_cmd);
        cmd.args(args)
            .current_dir(plugin_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(dir) = plugin_data_dir {
            let _ = std::fs::create_dir_all(dir);
            cmd.env("LOCALMULTI_PLUGIN_DATA_DIR", dir);
            let log_dir = dir
                .parent()
                .and_then(|p| p.parent())
                .map(|root| root.join("logs").join("plugins"));
            let stderr_cfg = if let (Some(ld), Some(pid)) = (log_dir, dir.file_name()) {
                if std::fs::create_dir_all(&ld).is_ok() {
                    let log_path = ld.join(format!("{}.log", pid.to_string_lossy()));
                    let append = std::fs::metadata(&log_path)
                        .map(|m| m.len() < MAX_PLUGIN_LOG_BYTES)
                        .unwrap_or(true);
                    std::fs::OpenOptions::new()
                        .create(true)
                        .write(true)
                        .append(append)
                        .truncate(!append)
                        .open(&log_path)
                        .map(Stdio::from)
                        .unwrap_or_else(|_| Stdio::null())
                } else {
                    Stdio::null()
                }
            } else {
                Stdio::null()
            };
            cmd.stderr(stderr_cfg);
        } else {
            cmd.env_remove("LOCALMULTI_PLUGIN_DATA_DIR");
            cmd.stderr(Stdio::null());
        }
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        #[cfg(windows)]
        let job = WorkerJobObject::new()?;

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Не удалось запустить воркер плагина '{command}': {e}"))?;
        #[cfg(windows)]
        if let Err(err) = job.assign(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Не удалось открыть stdin воркера плагина".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Не удалось открыть stdout воркера плагина".to_string())?;

        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::with_capacity(1024);
            loop {
                line.clear();
                let mut take = (&mut reader).take((MAX_RPC_LINE_BYTES + 1) as u64);
                match std::io::BufRead::read_until(&mut take, b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if n > MAX_RPC_LINE_BYTES || line.len() > MAX_RPC_LINE_BYTES {
                            break;
                        }
                        let trimmed = String::from_utf8_lossy(&line).trim().to_string();
                        if !trimmed.is_empty() && tx.send(trimmed).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin,
            rx,
            next_id: 1,
            #[cfg(windows)]
            _job: Some(job),
        })
    }

    pub fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&req)
            .map_err(|e| format!("Ошибка сериализации JSON-RPC запроса: {e}"))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("Ошибка отправки команды воркеру '{method}': {e}"))?;

        let deadline = std::time::Instant::now() + timeout;
        loop {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                let _ = self.child.kill();
                return Err(format!(
                    "Таймаут ответа воркера плагина на метод '{method}'"
                ));
            };
            let resp_line = self.rx.recv_timeout(remaining).map_err(|err| {
                let _ = self.child.kill();
                match err {
                    mpsc::RecvTimeoutError::Timeout => {
                        format!("Таймаут ответа воркера плагина на метод '{method}'")
                    }
                    mpsc::RecvTimeoutError::Disconnected => {
                        format!("Воркер плагина завершился до ответа на метод '{method}'")
                    }
                }
            })?;
            let val: serde_json::Value = serde_json::from_str(&resp_line)
                .map_err(|e| format!("Некорректный JSON-RPC ответ от воркера: {e}"))?;
            if val.get("id").and_then(|v| v.as_u64()) != Some(id) {
                continue;
            }
            if let Some(err) = val.get("error") {
                let msg = err
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Неизвестная ошибка воркера");
                return Err(format!("Ошибка плагина ({method}): {msg}"));
            }
            return Ok(val
                .get("result")
                .cloned()
                .unwrap_or(serde_json::Value::Null));
        }
    }

    pub fn init(&mut self, launcher_version: &str) -> Result<serde_json::Value, String> {
        self.call(
            "plugin.init",
            serde_json::json!({
                "api_version": 1,
                "launcher_version": launcher_version,
            }),
            DEFAULT_INIT_TIMEOUT,
        )
    }

    pub fn shutdown(&mut self) {
        let _ = self.call(
            "plugin.shutdown",
            serde_json::json!({}),
            DEFAULT_SHUTDOWN_TIMEOUT,
        );
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn hook_before_launch(&mut self, ctx: serde_json::Value) -> Result<HookResponse, String> {
        let res = self.call("hook.before_launch", ctx, DEFAULT_CALL_TIMEOUT)?;
        serde_json::from_value(res)
            .map_err(|e| format!("Некорректный ответ hook.before_launch: {e}"))
    }

    pub fn hook_after_launch(&mut self, ctx: serde_json::Value) -> Result<HookResponse, String> {
        let res = self.call("hook.after_launch", ctx, DEFAULT_CALL_TIMEOUT)?;
        serde_json::from_value(res)
            .map_err(|e| format!("Некорректный ответ hook.after_launch: {e}"))
    }

    pub fn hook_on_game_exit(&mut self, ctx: serde_json::Value) -> Result<HookResponse, String> {
        let res = self.call("hook.on_game_exit", ctx, DEFAULT_CALL_TIMEOUT)?;
        serde_json::from_value(res)
            .map_err(|e| format!("Некорректный ответ hook.on_game_exit: {e}"))
    }

    pub fn bridge_info(&mut self) -> Result<serde_json::Value, String> {
        self.call("bridge.info", serde_json::json!({}), DEFAULT_CALL_TIMEOUT)
    }

    pub fn bridge_prepare_runtime(
        &mut self,
        params: serde_json::Value,
        game_dir: &Path,
    ) -> Result<BridgePrepareResult, String> {
        let res = self.call("bridge.prepare_runtime", params, DEFAULT_CALL_TIMEOUT)?;
        let parsed: BridgePrepareResult = serde_json::from_value(res)
            .map_err(|e| format!("Некорректный ответ bridge.prepare_runtime: {e}"))?;
        assert_path_outside_game_dir(Path::new(&parsed.dll_path), game_dir)?;
        for target in parsed.file_redirects.values() {
            assert_path_outside_game_dir(PathBuf::from(target).as_path(), game_dir)?;
        }
        Ok(parsed)
    }

    pub fn tunnel_status(&mut self) -> Result<serde_json::Value, String> {
        self.call("tunnel.status", serde_json::json!({}), DEFAULT_CALL_TIMEOUT)
    }

    pub fn tunnel_start_host(
        &mut self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.call("tunnel.start_host", params, DEFAULT_CALL_TIMEOUT)
    }

    pub fn tunnel_start_client(
        &mut self,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.call("tunnel.start_client", params, DEFAULT_CALL_TIMEOUT)
    }

    pub fn tunnel_stop(&mut self) -> Result<serde_json::Value, String> {
        self.call("tunnel.stop", serde_json::json!({}), DEFAULT_CALL_TIMEOUT)
    }

    pub fn ui_render_slot(
        &mut self,
        slot: &str,
        context: serde_json::Value,
    ) -> Result<Vec<UiNode>, String> {
        if !crate::ui_nodes::is_allowed_ui_slot(slot) {
            return Err(format!("Запрещённый UI-слот: '{slot}'"));
        }
        let res = self.call(
            "ui.render_slot",
            serde_json::json!({ "slot": slot, "context": context }),
            DEFAULT_CALL_TIMEOUT,
        )?;
        let nodes: Vec<UiNode> = serde_json::from_value(res)
            .map_err(|e| format!("Некорректный ответ ui.render_slot: {e}"))?;
        sanitize_ui_nodes(nodes)
    }

    pub fn ui_invoke_action(
        &mut self,
        action_id: &str,
        values: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        self.call(
            "ui.invoke_action",
            serde_json::json!({ "action_id": action_id, "values": values }),
            DEFAULT_CALL_TIMEOUT,
        )
    }
}

impl Drop for PluginWorker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn jsonrpc_worker_lifecycle_hooks_bridge_and_ui_slots() {
        let dir = std::env::temp_dir().join(format!("lm_plug_wrk_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let plugin_dir = dir.join("plugin");
        let data_dir = dir.join("data");
        let game_dir = dir.join("Game");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&game_dir).unwrap();

        let bin_dir = plugin_dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let script_path = bin_dir.join("worker.ps1");
        let safe_dll = data_dir
            .join("safe_bridge.dll")
            .to_string_lossy()
            .to_string();
        let bad_dll = game_dir.join("evil.dll").to_string_lossy().to_string();
        let script = format!(
            r#"
$ErrorActionPreference = 'Stop'
while ($null -ne ($line = [Console]::In.ReadLine())) {{
  if ($line.Trim() -eq '') {{ continue }}
  $req = $line | ConvertFrom-Json
  $id = $req.id
  $m = $req.method
  if ($m -eq 'plugin.init') {{
    $resp = @{{ jsonrpc='2.0'; id=$id; result=@{{ ok=$true; name='TestWorker' }} }}
  }} elseif ($m -eq 'hook.before_launch') {{
    $resp = @{{ jsonrpc='2.0'; id=$id; result=@{{ ok=$true; extra_args=@('-test'); extra_env=@{{ TEST_HOOK='1' }} }} }}
  }} elseif ($m -eq 'bridge.prepare_runtime') {{
    if ($req.params.bad -eq $true) {{
      $resp = @{{ jsonrpc='2.0'; id=$id; result=@{{ dll_path='{bad_dll}'; file_redirects=@{{}}; extra_env=@{{}} }} }}
    }} else {{
      $resp = @{{ jsonrpc='2.0'; id=$id; result=@{{ dll_path='{safe_dll}'; file_redirects=@{{}}; extra_env=@{{}} }} }}
    }}
  }} elseif ($m -eq 'ui.render_slot') {{
    $resp = @{{ jsonrpc='2.0'; id=$id; result=@(@{{ type='badge'; id='b1'; label='Ready'; tone='ok' }}) }}
  }} elseif ($m -eq 'ui.invoke_action') {{
    $resp = @{{ jsonrpc='2.0'; id=$id; result=@{{ ok=$true; action=$req.params.action_id }} }}
  }} elseif ($m -eq 'plugin.shutdown') {{
    $resp = @{{ jsonrpc='2.0'; id=$id; result=@{{ ok=$true }} }}
    [Console]::Out.WriteLine(($resp | ConvertTo-Json -Compress -Depth 6))
    [Console]::Out.Flush()
    break
  }} else {{
    $resp = @{{ jsonrpc='2.0'; id=$id; error=@{{ code=-32601; message='Unknown method' }} }}
  }}
  [Console]::Out.WriteLine(($resp | ConvertTo-Json -Compress -Depth 6))
  [Console]::Out.Flush()
}}
"#
        );
        std::fs::write(&script_path, script).unwrap();

        let args = vec![
            "-NoProfile".to_string(),
            "-ExecutionPolicy".to_string(),
            "Bypass".to_string(),
            "-File".to_string(),
            "bin/worker.ps1".to_string(),
        ];
        let mut worker =
            PluginWorker::spawn(&plugin_dir, "powershell.exe", &args, Some(&data_dir)).unwrap();
        let init = worker.init("1.0.0").unwrap();
        assert_eq!(init["ok"], true);

        let hook = worker
            .hook_before_launch(serde_json::json!({"game_id":"g1"}))
            .unwrap();
        assert_eq!(hook.extra_args, vec!["-test".to_string()]);
        assert_eq!(
            hook.extra_env.get("TEST_HOOK").map(String::as_str),
            Some("1")
        );

        let ok_bridge = worker
            .bridge_prepare_runtime(serde_json::json!({"bad": false}), &game_dir)
            .unwrap();
        assert!(ok_bridge.dll_path.ends_with("safe_bridge.dll"));

        // Zero-Overwrite must reject a bridge DLL inside game_dir.
        assert!(worker
            .bridge_prepare_runtime(serde_json::json!({"bad": true}), &game_dir)
            .is_err());

        let nodes = worker
            .ui_render_slot("game.actions", serde_json::json!({}))
            .unwrap();
        assert_eq!(nodes.len(), 1);
        let act = worker
            .ui_invoke_action("ping", serde_json::json!({}))
            .unwrap();
        assert_eq!(act["action"], "ping");

        worker.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn jsonrpc_worker_kills_on_timeout() {
        let dir = std::env::temp_dir().join(format!("lm_plug_to_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let script = bin_dir.join("hang.ps1");
        std::fs::write(&script, "Start-Sleep -Seconds 30\n").unwrap();
        let args = vec![
            "-NoProfile".to_string(),
            "-ExecutionPolicy".to_string(),
            "Bypass".to_string(),
            "-File".to_string(),
            "bin/hang.ps1".to_string(),
        ];
        let mut worker = PluginWorker::spawn(&dir, "powershell.exe", &args, Some(&dir)).unwrap();
        let err = worker
            .call(
                "plugin.init",
                serde_json::json!({}),
                Duration::from_millis(250),
            )
            .unwrap_err();
        assert!(err.contains("Таймаут"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
