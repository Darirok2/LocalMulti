use crate::daemon_client::DaemonClient;
use crate::save_manager;
use localmulti_protocol::ipc::{IpcCommand, IpcPayload};
use localmulti_protocol::{sanitize_text, SharedWorkshopOffer, MAX_WORKSHOP_OFFERS};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

pub const MAX_WORKSHOP_BUNDLE_BYTES: u64 = 512 * 1024 * 1024;
const SHA_MARKER_FILE: &str = ".lm_sha256";
pub const LIVE_MANIFEST_FILE: &str = "workshop_live.tsv";
pub const PRIORITY_REQUEST_FILE: &str = "workshop_priority.txt";

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetShortPathNameW(
        lpsz_long_path: *const u16,
        lpsz_short_path: *mut u16,
        cch_buffer: u32,
    ) -> u32;
}

/// Returns an ASCII-safe representation of `path` so legacy Steamworks wrappers
/// (e.g. `GodotSteam::getItemInstallInfo`, which decodes `pchFolder` as Latin-1)
/// can locate folders on Windows accounts with non-ASCII usernames.
pub fn to_ascii_safe_path(path: &Path) -> PathBuf {
    if path.to_string_lossy().is_ascii() {
        return path.to_path_buf();
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let needed = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
        if needed > 0 {
            let mut buf = vec![0u16; needed as usize];
            let written =
                unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
            if written > 0 && (written as usize) < buf.len() {
                let short = String::from_utf16_lossy(&buf[..written as usize]);
                if !short.is_empty() && short.is_ascii() {
                    return PathBuf::from(short);
                }
            }
        }
    }
    path.to_path_buf()
}

fn workshop_storage_root_with_candidates(
    data_root: &Path,
    ascii_candidates: &[PathBuf],
) -> PathBuf {
    if data_root.to_string_lossy().is_ascii() {
        return data_root.join("workshop");
    }
    for cand in ascii_candidates {
        let s = cand.to_string_lossy();
        if s.is_empty() || !s.is_ascii() {
            continue;
        }
        let target = cand.join("LocalMulti").join("workshop");
        if fs::create_dir_all(&target).is_ok() {
            return target;
        }
    }
    data_root.join("workshop")
}

/// Resolves the storage root for synced Workshop packs.
/// When `data_root` contains non-ASCII characters (e.g. a localized Windows user folder),
/// prefers an ASCII-only shared directory (`%PUBLIC%\LocalMulti\workshop`, then `%ProgramData%`).
pub fn workshop_storage_root(data_root: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let mut candidates = Vec::new();
        for key in ["PUBLIC", "ProgramData"] {
            if let Some(val) = std::env::var_os(key) {
                let p = PathBuf::from(val);
                if p.to_string_lossy().is_ascii() {
                    candidates.push(p);
                }
            }
        }
        workshop_storage_root_with_candidates(data_root, &candidates)
    }
    #[cfg(not(windows))]
    {
        workshop_storage_root_with_candidates(data_root, &[])
    }
}

/// Moves already-downloaded packs and `.lm_sha256` markers from a legacy non-ASCII
/// `data_root/workshop/<app_id>` folder to `target_root/<app_id>` without re-downloading.
fn migrate_legacy_non_ascii_workshop_dir(data_root: &Path, target_root: &Path, app_id: &str) {
    let legacy_root = data_root.join("workshop");
    if target_root == legacy_root || !is_valid_numeric_id(app_id, 16) {
        return;
    }
    let legacy_app_dir = legacy_root.join(app_id);
    if !legacy_app_dir.is_dir() {
        return;
    }
    let target_app_dir = target_root.join(app_id);
    if fs::create_dir_all(&target_app_dir).is_err() {
        return;
    }
    let Ok(rd) = fs::read_dir(&legacy_app_dir) else {
        return;
    };
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let is_pack_dir = entry.path().is_dir() && is_valid_numeric_id(name_str, 24);
        let is_marker = entry.path().is_file()
            && name_str
                .strip_suffix(".lm_sha256")
                .is_some_and(|id| is_valid_numeric_id(id, 24));
        if !is_pack_dir && !is_marker {
            continue;
        }
        let dst = target_app_dir.join(&name);
        if dst.exists() {
            continue;
        }
        let _ = fs::rename(entry.path(), &dst);
    }
}

pub fn sanitize_runtime_slug(game_id: &str) -> String {
    let cleaned: String = game_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "default_game".to_string()
    } else {
        cleaned
    }
}

pub fn live_manifest_path(data_root: &Path, game_id: &str) -> PathBuf {
    data_root
        .join("runtime")
        .join(sanitize_runtime_slug(game_id))
        .join(LIVE_MANIFEST_FILE)
}

pub fn priority_request_path(data_root: &Path, game_id: &str) -> PathBuf {
    data_root
        .join("runtime")
        .join(sanitize_runtime_slug(game_id))
        .join(PRIORITY_REQUEST_FILE)
}

fn sanitize_tsv_field(raw: &str) -> String {
    raw.replace(['\t', '\r', '\n'], " ")
}

/// Atomically writes the live Workshop state consumed by `native/bridge` while the game runs.
/// Format per line: `<workshop_id>\t<ready|downloading>\t<size>\t<time_updated>\t<downloaded>\t<abs_path>`
pub fn write_live_workshop_manifest(
    data_root: &Path,
    game_id: &str,
    ready_packs: &[LocalWorkshopPack],
    pending_offers: &[SharedWorkshopOffer],
    active_download_id: Option<&str>,
) -> Result<PathBuf, String> {
    let target = live_manifest_path(data_root, game_id);
    let Some(parent) = target.parent() else {
        return Err("Некорректный путь workshop_live.tsv".to_string());
    };
    fs::create_dir_all(parent)
        .map_err(|e| format!("Не удалось создать папку runtime для Workshop: {e}"))?;

    let mut ready_ids = std::collections::HashSet::new();
    let mut lines = Vec::with_capacity(ready_packs.len() + pending_offers.len());
    for pack in ready_packs {
        if !is_valid_numeric_id(&pack.workshop_id, 24) {
            continue;
        }
        ready_ids.insert(pack.workshop_id.as_str());
        let safe_dir = to_ascii_safe_path(&pack.dir);
        let path_str = sanitize_tsv_field(&safe_dir.to_string_lossy());
        lines.push(format!(
            "{}\tready\t{}\t{}\t{}\t{}",
            pack.workshop_id,
            pack.total_size_bytes,
            pack.time_updated,
            pack.total_size_bytes,
            path_str
        ));
    }
    for offer in pending_offers {
        if !is_valid_numeric_id(&offer.workshop_id, 24)
            || ready_ids.contains(offer.workshop_id.as_str())
        {
            continue;
        }
        let is_active = active_download_id == Some(offer.workshop_id.as_str());
        let dl_bytes = if is_active {
            (offer.size_bytes / 4).min(offer.size_bytes.saturating_sub(1))
        } else {
            0
        };
        lines.push(format!(
            "{}\tdownloading\t{}\t0\t{}\t",
            offer.workshop_id, offer.size_bytes, dl_bytes
        ));
    }
    let body = if lines.is_empty() {
        String::new()
    } else {
        let mut s = lines.join("\n");
        s.push('\n');
        s
    };
    let tmp = target.with_extension("tsv.tmp");
    if fs::write(&tmp, &body).is_ok() && fs::rename(&tmp, &target).is_ok() {
        return Ok(target);
    }
    let _ = fs::remove_file(&tmp);
    fs::write(&target, &body).map_err(|e| format!("Не удалось записать workshop_live.tsv: {e}"))?;
    Ok(target)
}

/// Consumes a priority Workshop pack request written by `native/bridge` when the game calls `DownloadItem`.
pub fn take_priority_workshop_id(data_root: &Path, game_id: &str) -> Option<String> {
    let p = priority_request_path(data_root, game_id);
    if !p.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&p).ok()?;
    let _ = fs::remove_file(&p);
    let trimmed = raw.trim();
    if is_valid_numeric_id(trimmed, 24) {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn sha_marker_path_in(storage_root: &Path, app_id: &str, workshop_id: &str) -> PathBuf {
    storage_root
        .join(app_id)
        .join(format!("{workshop_id}.lm_sha256"))
}

#[cfg(test)]
fn sha_marker_path(data_root: &Path, app_id: &str, workshop_id: &str) -> PathBuf {
    let storage_root = workshop_storage_root(data_root);
    sha_marker_path_in(&storage_root, app_id, workshop_id)
}

/// Moves any legacy `.lm_sha256` from inside the pack folder to the sibling marker file
/// so the unpacked pack contents stay byte-for-byte identical to the host's folder.
fn migrate_legacy_marker_in(storage_root: &Path, app_id: &str, workshop_id: &str) {
    let legacy = storage_root
        .join(app_id)
        .join(workshop_id)
        .join(SHA_MARKER_FILE);
    if !legacy.is_file() {
        return;
    }
    let sibling = sha_marker_path_in(storage_root, app_id, workshop_id);
    if !sibling.is_file() {
        if let Ok(content) = fs::read_to_string(&legacy) {
            let _ = fs::write(&sibling, content);
        }
    }
    let _ = fs::remove_file(&legacy);
}

#[cfg(test)]
fn migrate_legacy_marker(data_root: &Path, app_id: &str, workshop_id: &str) {
    let storage_root = workshop_storage_root(data_root);
    migrate_legacy_marker_in(&storage_root, app_id, workshop_id);
}

static WORKSHOP_SYNC_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone)]
pub struct LocalWorkshopPack {
    pub app_id: String,
    pub workshop_id: String,
    pub title: String,
    pub dir: PathBuf,
    pub total_size_bytes: u64,
    pub time_updated: u64,
}

fn is_valid_numeric_id(raw: &str, max_len: usize) -> bool {
    !raw.is_empty() && raw.len() <= max_len && raw.bytes().all(|b| b.is_ascii_digit())
}

pub fn parse_steam_library_folders_vdf(text: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("\"path\"") else {
            continue;
        };
        let rest = rest.trim();
        if let Some(inner) = rest.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            let unescaped = inner.replace(r"\\", r"\");
            if !unescaped.is_empty() {
                let p = PathBuf::from(unescaped);
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        }
    }
    out
}

/// Locates Steam's read-only `steamapps/workshop/content/<app_id>` directory for a game,
/// including secondary Steam library drives listed in `libraryfolders.vdf`.
pub fn find_steam_workshop_content_dir(game_dir: &Path, app_id: &str) -> Option<PathBuf> {
    if !is_valid_numeric_id(app_id, 16) {
        return None;
    }
    for anc in game_dir.ancestors() {
        let is_steamapps = anc
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"));
        if is_steamapps {
            let candidate = anc.join("workshop").join("content").join(app_id);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    for fallback_root in [
        r"C:\Program Files (x86)\Steam\steamapps",
        r"C:\Program Files\Steam\steamapps",
    ] {
        let root_path = Path::new(fallback_root);
        let candidate = root_path.join("workshop").join("content").join(app_id);
        if candidate.is_dir() {
            return Some(candidate);
        }
        let vdf = root_path.join("libraryfolders.vdf");
        if let Ok(text) = fs::read_to_string(&vdf) {
            for lib in parse_steam_library_folders_vdf(&text) {
                let lib_cand = lib
                    .join("steamapps")
                    .join("workshop")
                    .join("content")
                    .join(app_id);
                if lib_cand.is_dir() {
                    return Some(lib_cand);
                }
            }
        }
    }
    None
}

/// Reads a human-friendly title from `_pack_info.ini` when present, falling back to `Workshop #<id>`.
pub fn parse_pack_title(pack_dir: &Path, workshop_id: &str) -> String {
    let info_path = pack_dir.join("_pack_info.ini");
    if let Ok(text) = fs::read_to_string(&info_path) {
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed
                .strip_prefix("title=")
                .or_else(|| trimmed.strip_prefix("title ="))
            {
                let val = rest.trim().trim_matches('"').trim();
                let cleaned = sanitize_text(val, 96);
                if !cleaned.is_empty() {
                    return cleaned;
                }
            }
        }
    }
    format!("Workshop #{workshop_id}")
}

fn dir_stats_and_fingerprint(dir: &Path) -> (u64, u64, u64, String) {
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;
    let mut max_mtime = 0u64;
    collect_stats_recursive(dir, dir, &mut total_bytes, &mut max_mtime, &mut entries);
    entries.sort_unstable();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for item in &entries {
        for b in item.as_bytes() {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x1000_0000_01b3);
        }
    }
    let fp = format!("{:016x}:{}:{}", hash, entries.len(), total_bytes);
    (entries.len() as u64, total_bytes, max_mtime, fp)
}

fn collect_stats_recursive(
    base: &Path,
    cur: &Path,
    total_bytes: &mut u64,
    max_mtime: &mut u64,
    entries: &mut Vec<String>,
) {
    let Ok(rd) = fs::read_dir(cur) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            collect_stats_recursive(base, &p, total_bytes, max_mtime, entries);
        } else if ft.is_file() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == SHA_MARKER_FILE {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let len = meta.len();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            *total_bytes = total_bytes.saturating_add(len);
            if mtime > *max_mtime {
                *max_mtime = mtime;
            }
            if let Ok(rel) = p.strip_prefix(base) {
                entries.push(format!("{}:{len}:{mtime}", rel.to_string_lossy()));
            }
        }
    }
}

fn scan_workshop_root(root: &Path, app_id: &str, out: &mut BTreeMap<String, LocalWorkshopPack>) {
    let Ok(rd) = fs::read_dir(root) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let Some(ws_id) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        if !is_valid_numeric_id(&ws_id, 24) {
            continue;
        }
        let pack_dir = entry.path();
        let (file_count, total_size_bytes, time_updated, _) = dir_stats_and_fingerprint(&pack_dir);
        if file_count == 0 {
            continue;
        }
        let title = parse_pack_title(&pack_dir, &ws_id);
        out.insert(
            ws_id.clone(),
            LocalWorkshopPack {
                app_id: app_id.to_string(),
                workshop_id: ws_id,
                title,
                dir: pack_dir,
                total_size_bytes,
                time_updated,
            },
        );
    }
}

/// Discovers installed Steam Workshop packs (read-only) and LocalMulti-synced packs.
/// When `prefer_synced` is true (client joining a host), LocalMulti's synced copy wins.
pub fn discover_workshop_packs(
    data_root: &Path,
    game_dir: &Path,
    app_id: &str,
    prefer_synced: bool,
) -> Vec<LocalWorkshopPack> {
    if !is_valid_numeric_id(app_id, 16) {
        return Vec::new();
    }
    let storage_root = workshop_storage_root(data_root);
    migrate_legacy_non_ascii_workshop_dir(data_root, &storage_root, app_id);
    let legacy_root = data_root.join("workshop").join(app_id);
    let synced_root = storage_root.join(app_id);
    if let Ok(rd) = fs::read_dir(&synced_root) {
        for entry in rd.flatten() {
            if let Some(ws_id) = entry.file_name().to_str() {
                if is_valid_numeric_id(ws_id, 24) && entry.path().is_dir() {
                    migrate_legacy_marker_in(&storage_root, app_id, ws_id);
                }
            }
        }
    }
    let steam_root = find_steam_workshop_content_dir(game_dir, app_id);
    let mut map = BTreeMap::new();
    if prefer_synced {
        if let Some(ref sr) = steam_root {
            scan_workshop_root(sr, app_id, &mut map);
        }
        if legacy_root != synced_root {
            scan_workshop_root(&legacy_root, app_id, &mut map);
        }
        scan_workshop_root(&synced_root, app_id, &mut map);
    } else {
        if legacy_root != synced_root {
            scan_workshop_root(&legacy_root, app_id, &mut map);
        }
        scan_workshop_root(&synced_root, app_id, &mut map);
        if let Some(ref sr) = steam_root {
            scan_workshop_root(sr, app_id, &mut map);
        }
    }
    map.into_values().take(MAX_WORKSHOP_OFFERS).collect()
}

/// Packs (with fingerprint caching) and publishes all local Workshop packs from the host daemon.
pub fn publish_host_workshop_packs(
    daemon: &DaemonClient,
    data_root: &Path,
    game_dir: &Path,
    app_id: &str,
) -> usize {
    let mut packs = discover_workshop_packs(data_root, game_dir, app_id, false);
    if packs.is_empty() {
        return 0;
    }
    packs.sort_by_key(|p| p.total_size_bytes);
    let cache_dir = data_root.join("tmp").join("workshop_cache");
    if fs::create_dir_all(&cache_dir).is_err() {
        return 0;
    }

    let mut published = 0usize;
    for pack in packs {
        if pack.total_size_bytes == 0 || pack.total_size_bytes > MAX_WORKSHOP_BUNDLE_BYTES {
            continue;
        }
        let (_, _, _, fp) = dir_stats_and_fingerprint(&pack.dir);
        let bundle_path = cache_dir.join(format!("{}_{}.lmpack", pack.app_id, pack.workshop_id));
        let fp_path = cache_dir.join(format!("{}_{}.fp", pack.app_id, pack.workshop_id));

        let cache_valid = bundle_path.is_file()
            && fs::read_to_string(&fp_path)
                .map(|s| s.trim() == fp)
                .unwrap_or(false);
        if !cache_valid {
            if save_manager::pack_dir_to_bundle_with_limit(
                &pack.dir,
                &bundle_path,
                MAX_WORKSHOP_BUNDLE_BYTES,
            )
            .is_err()
            {
                continue;
            }
            let _ = fs::write(&fp_path, &fp);
        }

        if daemon
            .send_command(IpcCommand::PublishSharedWorkshopPack {
                app_id: pack.app_id,
                workshop_id: pack.workshop_id,
                title: pack.title,
                bundle_path: bundle_path.to_string_lossy().to_string(),
            })
            .is_ok()
        {
            published += 1;
        }
    }
    published
}

/// Checks whether a pack offer already exists locally with the exact SHA-256 marker.
pub fn count_missing_workshop_packs(data_root: &Path, offers: &[SharedWorkshopOffer]) -> usize {
    let storage_root = workshop_storage_root(data_root);
    let mut migrated_apps = std::collections::HashSet::new();
    offers
        .iter()
        .filter(|o| {
            if migrated_apps.insert(o.app_id.as_str()) {
                migrate_legacy_non_ascii_workshop_dir(data_root, &storage_root, &o.app_id);
            }
            migrate_legacy_marker_in(&storage_root, &o.app_id, &o.workshop_id);
            let dest = storage_root.join(&o.app_id).join(&o.workshop_id);
            let marker = sha_marker_path_in(&storage_root, &o.app_id, &o.workshop_id);
            let up_to_date = fs::read_to_string(&marker)
                .map(|s| s.trim().eq_ignore_ascii_case(&o.sha256))
                .unwrap_or(false);
            if !up_to_date {
                return true;
            }
            let (count, _, _, _) = dir_stats_and_fingerprint(&dest);
            count == 0
        })
        .count()
}

/// Downloads and unpacks all missing/updated Workshop packs advertised by the room host,
/// smallest first (honoring live `workshop_priority.txt` requests from a running game),
/// invoking `on_progress(ready_count, total, title)` after each downloaded pack.
pub fn sync_workshop_packs_from_host_with_progress<F: FnMut(usize, usize, &str)>(
    daemon: &DaemonClient,
    data_root: &Path,
    offers: &[SharedWorkshopOffer],
    game_id: Option<&str>,
    game_dir: Option<&Path>,
    mut on_progress: F,
) -> Result<(usize, usize), String> {
    if offers.is_empty() {
        return Ok((0, 0));
    }
    let _guard = WORKSHOP_SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut queue: Vec<&SharedWorkshopOffer> = offers.iter().collect();
    queue.sort_by_key(|o| o.size_bytes);
    let mut downloaded = 0usize;
    let mut ready = 0usize;

    let refresh_live = |active_id: Option<&str>, app_id: &str| {
        if let Some(gid) = game_id {
            let discovered = discover_workshop_packs(
                data_root,
                game_dir.unwrap_or_else(|| Path::new("")),
                app_id,
                true,
            );
            let _ = write_live_workshop_manifest(data_root, gid, &discovered, offers, active_id);
        }
    };

    let storage_root = workshop_storage_root(data_root);
    let mut migrated_apps = std::collections::HashSet::new();

    while !queue.is_empty() {
        if let Some(gid) = game_id {
            if let Some(prio_id) = take_priority_workshop_id(data_root, gid) {
                if let Some(pos) = queue.iter().position(|o| o.workshop_id == prio_id) {
                    let prio = queue.remove(pos);
                    queue.insert(0, prio);
                }
            }
        }
        let offer = queue.remove(0);
        if !is_valid_numeric_id(&offer.app_id, 16) || !is_valid_numeric_id(&offer.workshop_id, 24) {
            continue;
        }
        if migrated_apps.insert(offer.app_id.as_str()) {
            migrate_legacy_non_ascii_workshop_dir(data_root, &storage_root, &offer.app_id);
        }
        migrate_legacy_marker_in(&storage_root, &offer.app_id, &offer.workshop_id);
        let app_root = storage_root.join(&offer.app_id);
        let dest_dir = app_root.join(&offer.workshop_id);
        let marker = sha_marker_path_in(&storage_root, &offer.app_id, &offer.workshop_id);
        let already_ok = fs::read_to_string(&marker)
            .map(|s| s.trim().eq_ignore_ascii_case(&offer.sha256))
            .unwrap_or(false)
            && dir_stats_and_fingerprint(&dest_dir).0 > 0;
        if already_ok {
            ready += 1;
            continue;
        }

        refresh_live(Some(&offer.workshop_id), &offer.app_id);

        let payload = daemon.send_command(IpcCommand::DownloadSharedWorkshopPack {
            workshop_id: offer.workshop_id.clone(),
        })?;
        let bundle_path = match payload {
            Some(IpcPayload::PathValue { path }) => PathBuf::from(path),
            _ => {
                return Err(format!(
                    "Демон не вернул путь к паку Workshop #{}",
                    offer.workshop_id
                ));
            }
        };

        let stage_dir = storage_root.join(".tmp_stage").join(format!(
            "workshop_stage_{}_{}",
            offer.workshop_id,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&stage_dir);
        let unpack_res = save_manager::unpack_bundle_to_dir_with_limit(
            &bundle_path,
            &stage_dir,
            MAX_WORKSHOP_BUNDLE_BYTES,
        );
        let _ = fs::remove_file(&bundle_path);
        unpack_res?;

        fs::create_dir_all(&app_root)
            .map_err(|e| format!("Не удалось создать папку Workshop: {e}"))?;
        let _ = fs::remove_dir_all(&dest_dir);
        fs::rename(&stage_dir, &dest_dir).map_err(|e| {
            let _ = fs::remove_dir_all(&stage_dir);
            format!(
                "Не удалось установить пак Workshop #{}: {e}",
                offer.workshop_id
            )
        })?;
        let _ = fs::write(&marker, &offer.sha256);
        downloaded += 1;
        ready += 1;
        refresh_live(None, &offer.app_id);
        on_progress(ready, offers.len(), &offer.title);
    }

    Ok((downloaded, offers.len()))
}

/// Downloads and unpacks all missing/updated Workshop packs advertised by the room host.
/// Returns `(downloaded_count, total_offers)`.
#[allow(dead_code)]
pub fn sync_workshop_packs_from_host(
    daemon: &DaemonClient,
    data_root: &Path,
    offers: &[SharedWorkshopOffer],
) -> Result<(usize, usize), String> {
    sync_workshop_packs_from_host_with_progress(daemon, data_root, offers, None, None, |_, _, _| {})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cyrillic_title_from_pack_info_ini() {
        let dir = std::env::temp_dir().join(format!("lm_ws_title_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("_pack_info.ini"),
            "[data]\n\ntitle=\"Мы один человек\"\nicon=\"Icon.png\"\n",
        )
        .unwrap();
        assert_eq!(parse_pack_title(&dir, "3813990972"), "Мы один человек");
        fs::remove_file(dir.join("_pack_info.ini")).unwrap();
        assert_eq!(parse_pack_title(&dir, "3813990972"), "Workshop #3813990972");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovers_and_deduplicates_workshop_packs() {
        let root = std::env::temp_dir().join(format!("lm_ws_disc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let data_root = root.join("data");
        let steam_ws = root
            .join("steamapps")
            .join("workshop")
            .join("content")
            .join("5020310");
        let game_dir = root.join("steamapps").join("common").join("Dub Together");
        fs::create_dir_all(&game_dir).unwrap();

        let pack_ok = steam_ws.join("3813990972");
        fs::create_dir_all(&pack_ok).unwrap();
        fs::write(
            pack_ok.join("_pack_info.ini"),
            "[data]\ntitle=\"SteamCopy\"\n",
        )
        .unwrap();
        fs::write(pack_ok.join("01_тест.mp3"), b"mp3data").unwrap();

        // Non-numeric and empty folders must be ignored.
        fs::create_dir_all(steam_ws.join("not_a_number")).unwrap();
        fs::write(steam_ws.join("not_a_number").join("a.txt"), b"x").unwrap();
        fs::create_dir_all(steam_ws.join("12345")).unwrap();

        let synced_dup = data_root
            .join("workshop")
            .join("5020310")
            .join("3813990972");
        fs::create_dir_all(&synced_dup).unwrap();
        fs::write(
            synced_dup.join("_pack_info.ini"),
            "[data]\ntitle=\"SyncedCopy\"\n",
        )
        .unwrap();
        fs::write(synced_dup.join("01_тест.mp3"), b"mp3data2").unwrap();

        let host_view = discover_workshop_packs(&data_root, &game_dir, "5020310", false);
        assert_eq!(host_view.len(), 1);
        assert_eq!(host_view[0].title, "SteamCopy");

        let client_view = discover_workshop_packs(&data_root, &game_dir, "5020310", true);
        assert_eq!(client_view.len(), 1);
        assert_eq!(client_view[0].title, "SyncedCopy");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fingerprint_changes_when_pack_file_changes() {
        let dir = std::env::temp_dir().join(format!("lm_ws_fp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("01_test.mp3"), b"hello").unwrap();
        let (_, _, _, fp1) = dir_stats_and_fingerprint(&dir);
        fs::write(dir.join("01_test.mp3"), b"hello_world").unwrap();
        let (_, _, _, fp2) = dir_stats_and_fingerprint(&dir);
        assert_ne!(fp1, fp2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrates_legacy_sha_marker_outside_pack_folder() {
        let root = std::env::temp_dir().join(format!("lm_ws_mig_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let pack_dir = root.join("workshop").join("5020310").join("3813990972");
        fs::create_dir_all(&pack_dir).unwrap();
        fs::write(pack_dir.join("01_test.mp3"), b"audio").unwrap();
        fs::write(pack_dir.join(SHA_MARKER_FILE), "deadbeef1234").unwrap();

        migrate_legacy_marker(&root, "5020310", "3813990972");

        assert!(!pack_dir.join(SHA_MARKER_FILE).exists());
        assert_eq!(
            fs::read_to_string(sha_marker_path(&root, "5020310", "3813990972")).unwrap(),
            "deadbeef1234"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn writes_live_manifest_and_consumes_priority_request() {
        let root = std::env::temp_dir().join(format!("lm_ws_live_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let ready = vec![LocalWorkshopPack {
            app_id: "5020310".to_string(),
            workshop_id: "3813990972".to_string(),
            title: "Мы один человек".to_string(),
            dir: PathBuf::from(r"C:\Games\Workshop\3813990972"),
            total_size_bytes: 24_000_000,
            time_updated: 1_700_000_000,
        }];
        let pending = vec![
            SharedWorkshopOffer {
                app_id: "5020310".to_string(),
                workshop_id: "3813990972".to_string(),
                title: "Already ready".to_string(),
                sha256: "aaa".to_string(),
                size_bytes: 24_000_000,
            },
            SharedWorkshopOffer {
                app_id: "5020310".to_string(),
                workshop_id: "3819891789".to_string(),
                title: "Downloading pack".to_string(),
                sha256: "bbb".to_string(),
                size_bytes: 300_000_000,
            },
        ];

        let manifest =
            write_live_workshop_manifest(&root, "game_01", &ready, &pending, Some("3819891789"))
                .unwrap();
        let text = fs::read_to_string(&manifest).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("3813990972\tready\t24000000\t1700000000\t24000000\t"));
        assert!(lines[1].starts_with("3819891789\tdownloading\t300000000\t0\t75000000\t"));

        let prio_file = priority_request_path(&root, "game_01");
        fs::write(&prio_file, "3819891789\n").unwrap();
        assert_eq!(
            take_priority_workshop_id(&root, "game_01").as_deref(),
            Some("3819891789")
        );
        assert!(!prio_file.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn redirects_non_ascii_storage_and_migrates_legacy_packs() {
        let base = std::env::temp_dir().join(format!("lm_ws_ascii_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let non_ascii_data_root = base.join("пользователь_тест");
        let ascii_candidate = base.join("public_ascii");
        fs::create_dir_all(&ascii_candidate).unwrap();

        let target_root = workshop_storage_root_with_candidates(
            &non_ascii_data_root,
            std::slice::from_ref(&ascii_candidate),
        );
        assert_eq!(
            target_root,
            ascii_candidate.join("LocalMulti").join("workshop")
        );
        assert!(target_root.to_string_lossy().is_ascii());

        let legacy_pack = non_ascii_data_root
            .join("workshop")
            .join("5020310")
            .join("3813990972");
        fs::create_dir_all(&legacy_pack).unwrap();
        fs::write(
            legacy_pack.join("_pack_info.ini"),
            "[data]\ntitle=\"Migrated\"\n",
        )
        .unwrap();
        fs::write(legacy_pack.join("01_clip.mp3"), b"mp3data").unwrap();
        let legacy_marker = non_ascii_data_root
            .join("workshop")
            .join("5020310")
            .join("3813990972.lm_sha256");
        fs::write(&legacy_marker, "cafebabe").unwrap();

        migrate_legacy_non_ascii_workshop_dir(&non_ascii_data_root, &target_root, "5020310");

        let migrated_pack = target_root.join("5020310").join("3813990972");
        let migrated_marker = target_root.join("5020310").join("3813990972.lm_sha256");
        assert!(migrated_pack.join("01_clip.mp3").is_file());
        assert_eq!(fs::read_to_string(&migrated_marker).unwrap(), "cafebabe");
        assert!(!legacy_pack.exists());
        assert!(!legacy_marker.exists());

        let manifest = write_live_workshop_manifest(
            &non_ascii_data_root,
            "game_02",
            &[LocalWorkshopPack {
                app_id: "5020310".to_string(),
                workshop_id: "3813990972".to_string(),
                title: "Migrated".to_string(),
                dir: migrated_pack,
                total_size_bytes: 7,
                time_updated: 1_700_000_000,
            }],
            &[],
            None,
        )
        .unwrap();
        let text = fs::read_to_string(&manifest).unwrap();
        let path_col = text.lines().next().unwrap().split('\t').nth(5).unwrap();
        assert!(path_col.is_ascii());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parses_steam_library_folders_vdf() {
        let sample = r#"
"libraryfolders"
{
    "0"
    {
        "path"		"C:\\Program Files (x86)\\Steam"
    }
    "1"
    {
        "path"		"D:\\SteamLibrary"
    }
}
"#;
        let libs = parse_steam_library_folders_vdf(sample);
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[0], PathBuf::from(r"C:\Program Files (x86)\Steam"));
        assert_eq!(libs[1], PathBuf::from(r"D:\SteamLibrary"));
    }
}
