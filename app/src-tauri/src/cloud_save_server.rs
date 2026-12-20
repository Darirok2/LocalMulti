use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const MAX_HTTP_HEADER_BYTES: usize = 32 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;
const MAX_HTTP_WORKERS: usize = 8;
static STORE_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Default, Serialize, Deserialize)]
struct CloudStoreFile {
    items: BTreeMap<String, Value>,
}

/// Loopback-only (`127.0.0.1`) HTTP server that persists `Unity.Services.CloudSave`
/// key-value data locally under `%LOCALAPPDATA%\LocalMulti\cloudsave\`.
pub struct LocalCloudSaveServer {
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LocalCloudSaveServer {
    pub fn start(data_root: PathBuf) -> Result<Self, String> {
        let store_root = data_root.join("cloudsave");
        fs::create_dir_all(&store_root)
            .map_err(|e| format!("Не удалось создать папку локального CloudSave: {e}"))?;

        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("Не удалось запустить локальный CloudSave-сервер: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Ошибка nonblocking для CloudSave-сервера: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Не удалось получить порт CloudSave-сервера: {e}"))?
            .port();

        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let io_lock = Arc::new(Mutex::new(()));
        let active_workers = Arc::new(AtomicUsize::new(0));

        let handle = std::thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if active_workers.load(Ordering::Acquire) >= MAX_HTTP_WORKERS {
                            drop(stream);
                            continue;
                        }
                        let root = store_root.clone();
                        let lock = Arc::clone(&io_lock);
                        let workers = Arc::clone(&active_workers);
                        workers.fetch_add(1, Ordering::AcqRel);
                        std::thread::spawn(move || {
                            struct WorkerGuard(Arc<AtomicUsize>);
                            impl Drop for WorkerGuard {
                                fn drop(&mut self) {
                                    self.0.fetch_sub(1, Ordering::AcqRel);
                                }
                            }
                            let _guard = WorkerGuard(workers);
                            handle_http_client(stream, &root, &lock);
                        });
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            port,
            stop,
            handle: Some(handle),
        })
    }

    pub fn base_url_for_game(&self, game_id: &str) -> String {
        let slug: String = game_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(8)
            .collect();
        let clean = if slug.is_empty() {
            "default".to_string()
        } else {
            slug
        };
        format!("http://127.0.0.1:{}/g/{clean}", self.port)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LocalCloudSaveServer {
    fn drop(&mut self) {
        self.stop();
    }
}

enum HttpReadOutcome {
    Ok(String, String, Vec<u8>),
    PayloadTooLarge,
    BadRequest,
}

fn read_http_request(stream: &mut TcpStream) -> HttpReadOutcome {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut raw = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end;
    loop {
        let Ok(n) = stream.read(&mut chunk) else {
            return HttpReadOutcome::BadRequest;
        };
        if n == 0 {
            return HttpReadOutcome::BadRequest;
        }
        raw.extend_from_slice(&chunk[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if raw.len() > MAX_HTTP_HEADER_BYTES {
            return HttpReadOutcome::BadRequest;
        }
    }

    let Ok(hdr_str) = std::str::from_utf8(&raw[..header_end]) else {
        return HttpReadOutcome::BadRequest;
    };
    let mut lines = hdr_str.split("\r\n");
    let Some(req_line) = lines.next() else {
        return HttpReadOutcome::BadRequest;
    };
    let mut parts = req_line.split_whitespace();
    let Some(method) = parts.next().map(|s| s.to_ascii_uppercase()) else {
        return HttpReadOutcome::BadRequest;
    };
    let Some(target) = parts.next().map(ToOwned::to_owned) else {
        return HttpReadOutcome::BadRequest;
    };

    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                let Ok(parsed_len) = v.trim().parse::<usize>() else {
                    return HttpReadOutcome::BadRequest;
                };
                if parsed_len > MAX_HTTP_BODY_BYTES {
                    return HttpReadOutcome::PayloadTooLarge;
                }
                content_len = parsed_len;
            }
        }
    }

    let mut body = raw[header_end..].to_vec();
    while body.len() < content_len {
        let need = (content_len - body.len()).min(chunk.len());
        let Ok(n) = stream.read(&mut chunk[..need]) else {
            return HttpReadOutcome::BadRequest;
        };
        if n == 0 {
            return HttpReadOutcome::BadRequest;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(content_len);
    HttpReadOutcome::Ok(method, target, body)
}

fn write_json_response(stream: &mut TcpStream, status_code: u16, json_body: &str) {
    let reason = match status_code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    };
    let resp = format!(
        "HTTP/1.1 {status_code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
        json_body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

fn split_game_bucket_and_path(target: &str) -> (String, &str, &str) {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if let Some(rest) = path.strip_prefix("/g/") {
        if let Some((slug, tail)) = rest.split_once('/') {
            let clean_slug: String = slug
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .take(32)
                .collect();
            if !clean_slug.is_empty() {
                return (clean_slug, tail, query);
            }
        }
    }
    ("default".to_string(), path.trim_start_matches('/'), query)
}

fn load_store(store_dir: &Path) -> CloudStoreFile {
    let path = store_dir.join("data.json");
    let Ok(raw) = fs::read_to_string(&path) else {
        return CloudStoreFile::default();
    };
    match serde_json::from_str(&raw) {
        Ok(store) => store,
        Err(_) => {
            // Keep the unreadable file aside instead of letting the next save overwrite
            // the player's cloud data with an empty store.
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = fs::rename(&path, store_dir.join(format!("data.json.corrupt-{stamp}")));
            CloudStoreFile::default()
        }
    }
}

fn save_store(store_dir: &Path, store: &CloudStoreFile) -> Result<(), String> {
    fs::create_dir_all(store_dir).map_err(|e| format!("CloudSave mkdir: {e}"))?;
    let seq = STORE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = store_dir.join(format!("data.json.tmp.{}.{seq}", std::process::id()));
    let target = store_dir.join("data.json");
    let json = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    {
        let mut f = fs::File::create(&tmp).map_err(|e| format!("CloudSave create: {e}"))?;
        f.write_all(json.as_bytes())
            .map_err(|e| format!("CloudSave write: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("CloudSave sync_all: {e}"))?;
    }
    let mut last_err = None;
    for attempt in 0..5 {
        match fs::rename(&tmp, &target) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::PermissionDenied && attempt < 4 => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!(
        "CloudSave rename: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

fn extract_query_keys(query: &str) -> Vec<String> {
    let mut keys = Vec::new();
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "keys" {
                for item in v.split(',') {
                    let clean = item.trim();
                    if !clean.is_empty() {
                        keys.push(clean.to_string());
                    }
                }
            }
        }
    }
    keys
}

fn make_item_result(key: &str, value: &Value) -> Value {
    serde_json::json!({
        "key": key,
        "value": value,
        "writeLock": "1",
        "created": { "date": "2026-01-01T00:00:00Z" },
        "modified": { "date": "2026-01-01T00:00:00Z" }
    })
}

fn handle_http_client(mut stream: TcpStream, store_root: &Path, io_lock: &Mutex<()>) {
    let (method, target, body) = match read_http_request(&mut stream) {
        HttpReadOutcome::Ok(m, t, b) => (m, t, b),
        HttpReadOutcome::PayloadTooLarge => {
            write_json_response(&mut stream, 413, r#"{"detail":"payload too large"}"#);
            return;
        }
        HttpReadOutcome::BadRequest => return,
    };
    let (bucket, path, query) = split_game_bucket_and_path(&target);
    let bucket_dir = store_root.join(bucket);
    let Ok(_guard) = io_lock.lock() else {
        write_json_response(&mut stream, 500, r#"{"detail":"lock poisoned"}"#);
        return;
    };

    let mut store = load_store(&bucket_dir);

    if path.ends_with("/keys") && method == "GET" {
        let results: Vec<Value> = store
            .items
            .keys()
            .map(|k| serde_json::json!({ "key": k, "writeLock": "1" }))
            .collect();
        let json = serde_json::json!({ "results": results, "links": { "next": null } });
        write_json_response(&mut stream, 200, &json.to_string());
        return;
    }

    if path.ends_with("/queries") && method == "POST" {
        let json = serde_json::json!({ "results": [], "links": { "next": null } });
        write_json_response(&mut stream, 200, &json.to_string());
        return;
    }

    if path.ends_with("/items/batch") && method == "POST" {
        let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let mut results = Vec::new();
        if let Some(arr) = parsed
            .get("data")
            .or_else(|| parsed.get("items"))
            .and_then(|v| v.as_array())
        {
            for item in arr {
                if let Some(key) = item.get("key").and_then(|v| v.as_str()) {
                    let val = item.get("value").cloned().unwrap_or(Value::Null);
                    store.items.insert(key.to_string(), val);
                    results.push(serde_json::json!({ "key": key, "writeLock": "1" }));
                }
            }
            if save_store(&bucket_dir, &store).is_err() {
                write_json_response(&mut stream, 500, r#"{"detail":"save failed"}"#);
                return;
            }
        }
        let json = serde_json::json!({ "results": results });
        write_json_response(&mut stream, 200, &json.to_string());
        return;
    }

    if path.ends_with("/items") {
        match method.as_str() {
            "GET" => {
                let wanted = extract_query_keys(query);
                let results: Vec<Value> = if wanted.is_empty() {
                    store
                        .items
                        .iter()
                        .map(|(k, v)| make_item_result(k, v))
                        .collect()
                } else {
                    wanted
                        .iter()
                        .filter_map(|k| store.items.get(k).map(|v| make_item_result(k, v)))
                        .collect()
                };
                let json = serde_json::json!({ "results": results, "links": { "next": null } });
                write_json_response(&mut stream, 200, &json.to_string());
                return;
            }
            "POST" => {
                if let Ok(parsed) = serde_json::from_slice::<Value>(&body) {
                    if let Some(key) = parsed.get("key").and_then(|v| v.as_str()) {
                        let val = parsed.get("value").cloned().unwrap_or(Value::Null);
                        store.items.insert(key.to_string(), val);
                        if save_store(&bucket_dir, &store).is_err() {
                            write_json_response(&mut stream, 500, r#"{"detail":"save failed"}"#);
                            return;
                        }
                        let json = serde_json::json!({ "writeLock": "1" });
                        write_json_response(&mut stream, 200, &json.to_string());
                        return;
                    }
                }
                write_json_response(&mut stream, 400, r#"{"detail":"missing key"}"#);
                return;
            }
            "DELETE" => {
                store.items.clear();
                if save_store(&bucket_dir, &store).is_err() {
                    write_json_response(&mut stream, 500, r#"{"detail":"save failed"}"#);
                    return;
                }
                write_json_response(&mut stream, 200, "{}");
                return;
            }
            _ => {}
        }
    }

    if let Some((_, key_part)) = path.rsplit_once("/items/") {
        if !key_part.is_empty() {
            if method == "DELETE" {
                store.items.remove(key_part);
                if save_store(&bucket_dir, &store).is_err() {
                    write_json_response(&mut stream, 500, r#"{"detail":"save failed"}"#);
                    return;
                }
                write_json_response(&mut stream, 200, "{}");
                return;
            } else if method == "GET" {
                if let Some(val) = store.items.get(key_part) {
                    let json = make_item_result(key_part, val);
                    write_json_response(&mut stream, 200, &json.to_string());
                    return;
                }
                write_json_response(&mut stream, 404, r#"{"detail":"not found"}"#);
                return;
            }
        }
    }

    if path.contains("/files") && method == "GET" {
        let json = serde_json::json!({ "results": [], "links": { "next": null } });
        write_json_response(&mut stream, 200, &json.to_string());
        return;
    }

    write_json_response(&mut stream, 200, r#"{"results":[]}"#);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn http_roundtrip(port: u16, req: &str) -> (u16, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut buf = String::new();
        s.read_to_string(&mut buf).unwrap();
        let (hdr, body) = buf.split_once("\r\n\r\n").unwrap();
        let code = hdr
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse::<u16>()
            .unwrap();
        (code, body.to_string())
    }

    #[test]
    fn saves_lists_loads_and_deletes_cloud_items_locally() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("localmulti_cloudsave_{nanos}"));
        let srv = LocalCloudSaveServer::start(root.clone()).unwrap();
        let url = srv.base_url_for_game("game123456");
        assert!(url.len() <= 41);

        let port = srv.port;
        let payload = r#"{"key":"progress","value":{"level":5}}"#;
        let post_req = format!(
            "POST /g/game1234/v1/data/projects/p/players/me/items HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{}",
            payload.len(),
            payload
        );
        let (code, _) = http_roundtrip(port, &post_req);
        assert_eq!(code, 200);

        let get_req = "GET /g/game1234/v1/data/projects/p/players/me/items?keys=progress HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let (code, body) = http_roundtrip(port, get_req);
        assert_eq!(code, 200);
        assert!(body.contains(r#""level":5"#));

        let keys_req =
            "GET /g/game1234/v1/data/projects/p/players/me/keys HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let (code, keys_body) = http_roundtrip(port, keys_req);
        assert_eq!(code, 200);
        assert!(keys_body.contains(r#""key":"progress""#));

        let del_req = "DELETE /g/game1234/v1/data/projects/p/players/me/items/progress HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        let (code, _) = http_roundtrip(port, del_req);
        assert_eq!(code, 200);

        assert!(root
            .join("cloudsave")
            .join("game1234")
            .join("data.json")
            .is_file());
        drop(srv);
        let _ = fs::remove_dir_all(&root);
    }
}
