use crate::inspector::hex_encode;
use crate::storage::{atomic_write_file, resolve_safe_child};
use localmulti_protocol::{ModDiff, ModEntry, ModManifest};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::Duration;

const MAX_SYNC_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 4096;
const MAX_SYNC_WORKERS: usize = 8;
const SYNC_CHUNK_BYTES: usize = 64 * 1024;
const SYNC_IO_TIMEOUT: Duration = Duration::from_secs(60);
static SYNC_TMP_COUNTER: AtomicU64 = AtomicU64::new(1);
pub const SHARED_SAVE_SYNC_KEY: &str = "__localmulti_shared_save__.lmsave";
pub const SHARED_STEAM_BRIDGE_SYNC_KEY: &str = "__localmulti_steam_bridge__.lmbridge";
pub const SHARED_EOS_BRIDGE_SYNC_KEY: &str = "__localmulti_eos_bridge__.lmbridge";
pub const SHARED_BEPINEX_LOADER_SYNC_KEY: &str = "__localmulti_bepinex_loader__.lmbridge";

pub fn workshop_sync_key(workshop_id: &str) -> Result<String, String> {
    if workshop_id.is_empty()
        || workshop_id.len() > 24
        || !workshop_id.bytes().all(|b| b.is_ascii_digit())
    {
        return Err("Некорректный Workshop ID".to_string());
    }
    Ok(format!("__localmulti_workshop_{workshop_id}__.lmpack"))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModSyncRequest {
    relative_path: String,
    #[serde(default)]
    token: String,
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModSyncHeader {
    ok: bool,
    size: Option<u64>,
    sha256: Option<String>,
    error: Option<String>,
}

pub fn validate_game_id(game_id: &str) -> Result<(), String> {
    if game_id.is_empty()
        || game_id.len() > 64
        || !game_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err("Некорректный идентификатор игры".to_string());
    }
    Ok(())
}

pub fn game_mod_library_dir(data_dir: &Path, game_id: &str) -> Result<PathBuf, String> {
    validate_game_id(game_id)?;
    let mods_root = data_dir.join("mods");
    fs::create_dir_all(&mods_root).map_err(|e| format!("Ошибка создания папки модов: {e}"))?;
    let canonical_root =
        fs::canonicalize(&mods_root).map_err(|e| format!("Ошибка доступа к папке модов: {e}"))?;
    let target = resolve_safe_child(&canonical_root, game_id)?;
    fs::create_dir_all(&target)
        .map_err(|e| format!("Ошибка создания библиотеки модов игры: {e}"))?;
    fs::canonicalize(&target).map_err(|e| format!("Ошибка канонизации папки модов: {e}"))
}

pub fn import_mod_file(
    data_dir: &Path,
    game_id: &str,
    source_path: &Path,
) -> Result<String, String> {
    let meta = fs::symlink_metadata(source_path)
        .map_err(|e| format!("Не удалось открыть файл {}: {e}", source_path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Можно импортировать только обычный файл мода".to_string());
    }
    if meta.len() > MAX_SYNC_FILE_BYTES {
        return Err("Размер файла мода превышает лимит 100 MiB".to_string());
    }

    let file_name = source_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "Некорректное имя файла".to_string())?
        .to_string();

    let dest_dir = game_mod_library_dir(data_dir, game_id)?;
    let _ = resolve_safe_child(&dest_dir, &file_name)?;

    let bytes = fs::read(source_path)
        .map_err(|e| format!("Ошибка чтения файла {}: {e}", source_path.display()))?;
    atomic_write_file(&dest_dir, &file_name, &bytes)?;
    Ok(file_name)
}

pub const DEFAULT_MOD_SYNC_PORT: u16 = 47822;

pub struct ModSyncServer {
    port: u16,
    sync_token: String,
    stop: Arc<AtomicBool>,
    allowlist: Arc<RwLock<HashMap<String, PathBuf>>>,
    handle: Option<JoinHandle<()>>,
}

impl ModSyncServer {
    pub fn start(bind_ip: Ipv4Addr, allowlist: HashMap<String, PathBuf>) -> Result<Self, String> {
        let mut token_bytes = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut token_bytes);
        let sync_token = hex_encode(&token_bytes);
        let listener = TcpListener::bind((bind_ip, DEFAULT_MOD_SYNC_PORT))
            .or_else(|_| TcpListener::bind((bind_ip, 0)))
            .map_err(|e| format!("Не удалось открыть TCP-сервер синхронизации модов: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Ошибка настройки nonblocking для ModSyncServer: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Ошибка получения порта ModSyncServer: {e}"))?
            .port();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let shared_map = Arc::new(RwLock::new(allowlist));
        let reader_map = Arc::clone(&shared_map);
        let sha_cache: ShaCacheMap = Arc::new(RwLock::new(HashMap::new()));
        let active_workers = Arc::new(AtomicUsize::new(0));
        let expected_token = Arc::new(sync_token.clone());

        let handle = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if active_workers.load(Ordering::Acquire) >= MAX_SYNC_WORKERS {
                            drop(stream);
                            continue;
                        }
                        let map = Arc::clone(&reader_map);
                        let cache = Arc::clone(&sha_cache);
                        let workers = Arc::clone(&active_workers);
                        let tok = Arc::clone(&expected_token);
                        workers.fetch_add(1, Ordering::AcqRel);
                        std::thread::spawn(move || {
                            struct WorkerGuard(Arc<AtomicUsize>);
                            impl Drop for WorkerGuard {
                                fn drop(&mut self) {
                                    self.0.fetch_sub(1, Ordering::AcqRel);
                                }
                            }
                            let _guard = WorkerGuard(workers);
                            handle_sync_client(stream, &map, &cache, &tok);
                        });
                    }
                    Err(e)
                        if matches!(
                            e.kind(),
                            ErrorKind::WouldBlock
                                | ErrorKind::Interrupted
                                | ErrorKind::ConnectionReset
                                | ErrorKind::ConnectionAborted
                        ) =>
                    {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            port,
            sync_token,
            stop,
            allowlist: shared_map,
            handle: Some(handle),
        })
    }

    pub fn sync_token(&self) -> &str {
        &self.sync_token
    }

    pub fn register_file(&self, key: String, path: PathBuf) {
        if let Ok(mut guard) = self.allowlist.write() {
            guard.insert(key.to_ascii_lowercase(), path);
        }
    }

    pub fn unregister_file(&self, key: &str) {
        if let Ok(mut guard) = self.allowlist.write() {
            guard.remove(&key.to_ascii_lowercase());
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for ModSyncServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn send_sync_error(stream: &mut TcpStream, msg: &str) {
    let hdr = ModSyncHeader {
        ok: false,
        size: None,
        sha256: None,
        error: Some(msg.to_string()),
    };
    if let Ok(line) = serde_json::to_string(&hdr) {
        let _ = writeln!(stream, "{line}");
        let _ = stream.flush();
    }
}

fn read_bounded_line<R: BufRead>(reader: &mut R) -> Result<String, String> {
    let mut line = String::new();
    let n = reader
        .take((MAX_HEADER_LINE_BYTES + 1) as u64)
        .read_line(&mut line)
        .map_err(|e| format!("Ошибка чтения строки протокола: {e}"))?;
    if n == 0 {
        return Err("Соединение закрыто".to_string());
    }
    if n > MAX_HEADER_LINE_BYTES || !line.ends_with('\n') {
        return Err("Строка заголовка превышает лимит 4 KiB".to_string());
    }
    Ok(line)
}

type ShaCacheMap = Arc<RwLock<HashMap<PathBuf, (u64, Option<std::time::SystemTime>, String)>>>;

fn handle_sync_client(
    mut stream: TcpStream,
    allowlist: &Arc<RwLock<HashMap<String, PathBuf>>>,
    sha_cache: &ShaCacheMap,
    expected_token: &str,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(SYNC_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SYNC_IO_TIMEOUT));

    let Ok(read_clone) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_clone);
    let Ok(line) = read_bounded_line(&mut reader) else {
        return;
    };

    let Ok(req) = serde_json::from_str::<ModSyncRequest>(line.trim()) else {
        send_sync_error(&mut stream, "Некорректный запрос");
        return;
    };

    if !constant_time_eq(req.token.as_bytes(), expected_token.as_bytes()) {
        send_sync_error(&mut stream, "Ошибка авторизации синхронизации");
        return;
    }

    let key = req.relative_path.to_ascii_lowercase();
    let file_path = {
        let Ok(guard) = allowlist.read() else {
            send_sync_error(&mut stream, "Внутренняя ошибка списка файлов");
            return;
        };
        match guard.get(&key).cloned() {
            Some(p) => p,
            None => {
                send_sync_error(&mut stream, "Файл отсутствует в разрешённом списке хоста");
                return;
            }
        }
    };

    let Ok(meta) = fs::symlink_metadata(&file_path) else {
        send_sync_error(&mut stream, "Файл не найден на диске хоста");
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_SYNC_FILE_BYTES {
        send_sync_error(&mut stream, "Файл недопустим для передачи");
        return;
    }

    let Ok(mut file) = File::open(&file_path) else {
        send_sync_error(&mut stream, "Не удалось открыть файл мода");
        return;
    };

    let mtime = meta.modified().ok();
    let cached_sha = sha_cache.read().ok().and_then(|g| {
        g.get(&file_path)
            .filter(|(len, mt, _)| *len == meta.len() && *mt == mtime)
            .map(|(_, _, sha)| sha.clone())
    });

    let mut chunk = vec![0u8; SYNC_CHUNK_BYTES];
    let (total_size, sha) = if let Some(hit) = cached_sha {
        (meta.len(), hit)
    } else {
        let mut hasher = Sha256::new();
        let mut total_size: u64 = 0;
        loop {
            match file.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    total_size = total_size.saturating_add(n as u64);
                    if total_size > MAX_SYNC_FILE_BYTES {
                        send_sync_error(&mut stream, "Размер файла превышает лимит 100 MiB");
                        return;
                    }
                    hasher.update(&chunk[..n]);
                }
                Err(_) => {
                    send_sync_error(&mut stream, "Ошибка чтения файла мода");
                    return;
                }
            }
        }
        if file.seek(SeekFrom::Start(0)).is_err() {
            send_sync_error(&mut stream, "Ошибка позиционирования файла мода");
            return;
        }
        let computed = hex_encode(&hasher.finalize());
        if let Ok(mut g) = sha_cache.write() {
            g.insert(file_path.clone(), (total_size, mtime, computed.clone()));
        }
        (total_size, computed)
    };

    let hdr = ModSyncHeader {
        ok: true,
        size: Some(total_size),
        sha256: Some(sha),
        error: None,
    };
    let Ok(hdr_json) = serde_json::to_string(&hdr) else {
        return;
    };
    if writeln!(stream, "{hdr_json}").is_err() {
        return;
    }

    let mut remaining = total_size;
    while remaining > 0 {
        let to_read = (remaining as usize).min(chunk.len());
        match file.read(&mut chunk[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&chunk[..n]).is_err() {
                    return;
                }
                remaining -= n as u64;
            }
            Err(_) => return,
        }
    }
    let _ = stream.flush();
}

pub fn build_host_allowlist(
    game_dir: &Path,
    local_mod_dir: Option<&Path>,
    manifest: &ModManifest,
) -> HashMap<String, PathBuf> {
    let mut map = HashMap::new();
    for entry in &manifest.mods {
        let key = entry.relative_path.to_ascii_lowercase();
        if entry.source == "localmulti" {
            if let Some(lib_dir) = local_mod_dir {
                if let Ok(path) = resolve_safe_child(lib_dir, &entry.name) {
                    map.insert(key, path);
                }
            }
        } else {
            let candidate = game_dir.join(entry.relative_path.replace('/', r"\"));
            if let Ok(canonical_root) = fs::canonicalize(game_dir) {
                if let Ok(canonical_file) = fs::canonicalize(&candidate) {
                    if canonical_file.starts_with(&canonical_root) {
                        map.insert(key, canonical_file);
                    }
                }
            }
        }
    }
    map
}

fn fetch_verified_file(
    addr: &SocketAddr,
    request_key: &str,
    sync_token: &str,
    display_name: &str,
    expected_sha256: &str,
    canonical_dest: &Path,
    dest_file_name: &str,
) -> Result<PathBuf, String> {
    let dest_path = resolve_safe_child(canonical_dest, dest_file_name)?;
    let mut stream = TcpStream::connect_timeout(addr, Duration::from_secs(5))
        .map_err(|e| format!("Не удалось подключиться к каналу передачи хоста ({addr}): {e}"))?;
    let _ = stream.set_read_timeout(Some(SYNC_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SYNC_IO_TIMEOUT));

    let req = serde_json::to_string(&ModSyncRequest {
        relative_path: request_key.to_string(),
        token: sync_token.to_string(),
    })
    .map_err(|e| format!("Ошибка сериализации запроса: {e}"))?;
    writeln!(stream, "{req}").map_err(|e| format!("Ошибка отправки запроса файла: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("Ошибка flush запроса файла: {e}"))?;

    let mut reader = BufReader::new(stream);
    let hdr_line = read_bounded_line(&mut reader)?;
    let hdr: ModSyncHeader = serde_json::from_str(hdr_line.trim())
        .map_err(|e| format!("Некорректный заголовок ответа хоста: {e}"))?;

    if !hdr.ok {
        return Err(hdr
            .error
            .unwrap_or_else(|| format!("Хост отказал в передаче {display_name}")));
    }

    let size = hdr
        .size
        .ok_or_else(|| "Хост не указал размер файла".to_string())?;
    if size > MAX_SYNC_FILE_BYTES {
        return Err(format!("Файл {display_name} превышает лимит 100 MiB"));
    }

    let seq = SYNC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("{dest_file_name}.sync.{}.{seq}.tmp", std::process::id());
    let tmp_path = resolve_safe_child(canonical_dest, &tmp_name)?;

    let stream_res = (|| -> Result<(), String> {
        let mut tmp_file = File::create(&tmp_path)
            .map_err(|e| format!("Ошибка создания временного файла: {e}"))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; SYNC_CHUNK_BYTES];
        let mut remaining = size;
        while remaining > 0 {
            let to_read = (remaining as usize).min(buf.len());
            reader
                .read_exact(&mut buf[..to_read])
                .map_err(|e| format!("Ошибка скачивания {display_name}: {e}"))?;
            tmp_file
                .write_all(&buf[..to_read])
                .map_err(|e| format!("Ошибка записи {display_name}: {e}"))?;
            hasher.update(&buf[..to_read]);
            remaining -= to_read as u64;
        }
        tmp_file
            .sync_all()
            .map_err(|e| format!("Ошибка sync_all {display_name}: {e}"))?;

        let actual_sha = hex_encode(&hasher.finalize());
        if actual_sha != expected_sha256 {
            return Err(format!(
                "Контрольная сумма SHA-256 файла {display_name} не совпала с манифестом хоста"
            ));
        }
        Ok(())
    })();

    if let Err(err) = stream_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let mut last_err = None;
    for attempt in 0..5 {
        match fs::rename(&tmp_path, &dest_path) {
            Ok(()) => return Ok(dest_path),
            Err(e) if e.kind() == ErrorKind::PermissionDenied && attempt < 4 => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }
    let _ = fs::remove_file(&tmp_path);
    Err(format!(
        "Ошибка сохранения {}: {}",
        dest_path.display(),
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "неизвестная ошибка".to_string())
    ))
}

/// Downloads a single file from the host's sync server and verifies its SHA-256 hash.
pub fn download_single_file(
    host_ip: &str,
    mod_sync_port: u16,
    sync_token: &str,
    key: &str,
    expected_sha256: &str,
    dest_dir: &Path,
    dest_file_name: &str,
) -> Result<PathBuf, String> {
    let parsed_ip: Ipv4Addr = host_ip
        .trim()
        .parse()
        .map_err(|_| format!("Некорректный IP хоста: {host_ip}"))?;
    let addr = SocketAddr::V4(SocketAddrV4::new(parsed_ip, mod_sync_port));
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("Не удалось создать папку {}: {e}", dest_dir.display()))?;
    let canonical_dest =
        fs::canonicalize(dest_dir).map_err(|e| format!("Ошибка канонизации папки: {e}"))?;
    fetch_verified_file(
        &addr,
        key,
        sync_token,
        dest_file_name,
        expected_sha256,
        &canonical_dest,
        dest_file_name,
    )
}

pub fn sync_missing_mods(
    host_ip: &str,
    mod_sync_port: u16,
    sync_token: &str,
    host_manifest: &ModManifest,
    diff: &ModDiff,
    dest_dir: &Path,
) -> Result<Vec<String>, String> {
    let parsed_ip: Ipv4Addr = host_ip
        .trim()
        .parse()
        .map_err(|_| format!("Некорректный IP хоста: {host_ip}"))?;
    let addr = SocketAddr::V4(SocketAddrV4::new(parsed_ip, mod_sync_port));

    let mut needed_names = BTreeSet::new();
    for name in &diff.missing_on_client {
        needed_names.insert(name.to_ascii_lowercase());
    }
    for name in &diff.version_mismatch {
        needed_names.insert(name.to_ascii_lowercase());
    }

    if needed_names.is_empty() {
        return Ok(Vec::new());
    }

    fs::create_dir_all(dest_dir).map_err(|e| {
        format!(
            "Не удалось создать папку для модов {}: {e}",
            dest_dir.display()
        )
    })?;
    let canonical_dest =
        fs::canonicalize(dest_dir).map_err(|e| format!("Ошибка канонизации папки модов: {e}"))?;

    let targets: Vec<&ModEntry> = host_manifest
        .mods
        .iter()
        .filter(|m| needed_names.contains(&m.name.to_ascii_lowercase()))
        .collect();

    if targets.is_empty() {
        return Err("В манифесте хоста не найдены недостающие моды".to_string());
    }

    let mut synced = Vec::new();
    for entry in targets {
        fetch_verified_file(
            &addr,
            &entry.relative_path,
            sync_token,
            &entry.name,
            &entry.sha256,
            &canonical_dest,
            &entry.name,
        )?;
        synced.push(entry.name.clone());
    }

    Ok(synced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use localmulti_protocol::compute_mod_diff;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("localmulti_modsync_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn p2p_sync_downloads_verifies_sha256_and_makes_manifests_compatible() {
        let root = temp_dir("p2p");
        let host_game = root.join("HostGame");
        let host_plugins = host_game.join("BepInEx").join("plugins");
        let client_lib = root.join("client_mods");
        fs::create_dir_all(&host_plugins).unwrap();
        fs::create_dir_all(&client_lib).unwrap();

        let mod_bytes = b"sample-bepinex-plugin-binary";
        fs::write(host_plugins.join("CoopFix.dll"), mod_bytes).unwrap();

        let mut hasher = Sha256::new();
        hasher.update(mod_bytes);
        let sha = hex_encode(&hasher.finalize());

        let host_manifest = ModManifest {
            loader: "BepInEx".to_string(),
            mods: vec![ModEntry {
                name: "CoopFix.dll".to_string(),
                relative_path: "BepInEx/plugins/CoopFix.dll".to_string(),
                version_hint: None,
                sha256: sha,
                size_bytes: mod_bytes.len() as u64,
                source: "game".to_string(),
            }],
            manifest_hash: "hm1".to_string(),
        };

        let empty_client = ModManifest {
            loader: "Нет мод-лоадера".to_string(),
            mods: vec![],
            manifest_hash: "cm0".to_string(),
        };

        let diff = compute_mod_diff(&host_manifest, &empty_client);
        assert!(!diff.is_compatible);
        assert_eq!(diff.missing_on_client, vec!["CoopFix.dll"]);

        let allowlist = build_host_allowlist(&host_game, None, &host_manifest);
        let mut server = ModSyncServer::start(Ipv4Addr::LOCALHOST, allowlist).unwrap();

        // Reject missing/invalid token before serving any file
        assert!(sync_missing_mods(
            "127.0.0.1",
            server.port(),
            "wrong-token",
            &host_manifest,
            &diff,
            &client_lib,
        )
        .is_err());

        let synced = sync_missing_mods(
            "127.0.0.1",
            server.port(),
            server.sync_token(),
            &host_manifest,
            &diff,
            &client_lib,
        )
        .unwrap();
        assert_eq!(synced, vec!["CoopFix.dll"]);
        assert_eq!(fs::read(client_lib.join("CoopFix.dll")).unwrap(), mod_bytes);

        let updated_client = ModManifest {
            loader: "LocalMulti".to_string(),
            mods: vec![ModEntry {
                name: "CoopFix.dll".to_string(),
                relative_path: "LocalMulti/CoopFix.dll".to_string(),
                version_hint: None,
                sha256: host_manifest.mods[0].sha256.clone(),
                size_bytes: mod_bytes.len() as u64,
                source: "localmulti".to_string(),
            }],
            manifest_hash: "cm1".to_string(),
        };
        let after_diff = compute_mod_diff(&host_manifest, &updated_client);
        assert!(after_diff.is_compatible);

        server.stop();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_bounded_line_rejects_oversized_header() {
        let oversized = format!("{}\n", "x".repeat(MAX_HEADER_LINE_BYTES + 16));
        let mut cursor = std::io::Cursor::new(oversized.into_bytes());
        assert!(read_bounded_line(&mut cursor).is_err());

        let valid = b"{\"ok\":true}\n";
        let mut ok_cursor = std::io::Cursor::new(valid.as_slice());
        assert_eq!(
            read_bounded_line(&mut ok_cursor).unwrap(),
            "{\"ok\":true}\n"
        );
    }
}
