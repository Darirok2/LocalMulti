use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_SNAPSHOT_BYTES: u64 = 100 * 1024 * 1024;
const MAX_SNAPSHOTS_PER_GAME: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SaveSnapshotInfo {
    pub id: String,
    pub created_epoch_secs: u64,
    pub created_at_display: String,
    pub size_bytes: u64,
    pub file_count: usize,
    pub source_dir: String,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveStatusResponse {
    pub detected_save_dir: Option<String>,
    pub snapshots_root: String,
    pub snapshots: Vec<SaveSnapshotInfo>,
}

fn sanitize_id_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "game".to_string()
    } else {
        out
    }
}

fn strip_win_extended_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

fn is_single_normal_segment(raw: &str) -> bool {
    !raw.is_empty()
        && raw != "."
        && raw != ".."
        && !raw.contains('/')
        && !raw.contains('\\')
        && !raw.contains(':')
        && !raw.chars().any(|c| c.is_control())
}

fn ensure_dir_no_symlink(root: &Path, dir: &Path) -> Result<(), String> {
    let mut cur = root.to_path_buf();
    if let Ok(rel) = dir.strip_prefix(root) {
        for comp in rel.components() {
            if let std::path::Component::Normal(part) = comp {
                cur.push(part);
                if let Ok(meta) = fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(format!(
                            "Целевой каталог {} содержит симлинк или недопустимый объект",
                            cur.display()
                        ));
                    }
                } else {
                    fs::create_dir(&cur)
                        .map_err(|e| format!("Не удалось создать папку {}: {e}", cur.display()))?;
                }
            }
        }
        return Ok(());
    }
    fs::create_dir_all(dir).map_err(|e| format!("Не удалось создать папку {}: {e}", dir.display()))
}

/// Validates that a candidate save folder is a real directory outside the game directory and Windows root.
pub fn validate_save_dir_safe(save_dir: &Path, game_dir: &Path) -> Result<PathBuf, String> {
    let meta =
        fs::symlink_metadata(save_dir).map_err(|e| format!("Папка сохранений недоступна: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("Папка сохранений должна быть обычным каталогом".to_string());
    }
    let canon_save = fs::canonicalize(save_dir)
        .map_err(|e| format!("Не удалось разрешить путь сохранений: {e}"))?;
    let stripped_save = strip_win_extended_prefix(&canon_save);
    let has_normal_segment = stripped_save
        .components()
        .any(|c| matches!(c, std::path::Component::Normal(_)));
    if stripped_save.parent().is_none() || !has_normal_segment {
        return Err("Нельзя использовать корень диска для сохранений".to_string());
    }
    let save_low = stripped_save.to_string_lossy().to_ascii_lowercase();
    if save_low.contains(r"\windows\") || save_low.ends_with(r"\windows") {
        return Err("Нельзя использовать системный каталог для сохранений".to_string());
    }
    let canon_game =
        fs::canonicalize(game_dir).map_err(|e| format!("Не удалось проверить путь игры: {e}"))?;
    if canon_save == canon_game || canon_save.starts_with(&canon_game) {
        return Err("Zero-Overwrite: нельзя выбирать папку внутри директории игры".to_string());
    }
    Ok(canon_save)
}

fn dir_contains_files(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        e.file_type()
            .map(|ft| !ft.is_symlink() && (ft.is_file() || ft.is_dir()))
            .unwrap_or(false)
    })
}

fn name_variants(game_name: &str) -> Vec<String> {
    let trimmed = game_name.trim();
    let no_spaces: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    let alpha_only: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || c.is_whitespace())
        .collect();
    let mut vars = vec![trimmed.to_string()];
    if !no_spaces.is_empty() && !vars.contains(&no_spaces) {
        vars.push(no_spaces);
    }
    let alpha_trim = alpha_only.trim().to_string();
    if !alpha_trim.is_empty() && !vars.contains(&alpha_trim) {
        vars.push(alpha_trim);
    }
    vars
}

/// Reads Unity `<Game>_Data/app.info` read-only (`line 1 = company`, `line 2 = product`).
pub fn read_unity_app_info(game_dir: &Path) -> Option<(String, String)> {
    let entries = fs::read_dir(game_dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let is_data = p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().ends_with("_data"));
        if !is_data {
            continue;
        }
        let app_info = p.join("app.info");
        if let Ok(content) = fs::read_to_string(&app_info) {
            let mut lines = content.lines().map(str::trim).filter(|s| !s.is_empty());
            if let (Some(company), Some(product)) = (lines.next(), lines.next()) {
                if is_single_normal_segment(company) && is_single_normal_segment(product) {
                    return Some((company.to_string(), product.to_string()));
                }
            }
        }
    }
    None
}

/// Read-only discovery of a user's save directory for Unity / Unreal / Godot / general PC games.
pub fn resolve_game_save_dir(
    game_name: &str,
    engine: &str,
    game_dir: &Path,
    custom_dir: Option<&str>,
) -> Option<PathBuf> {
    if let Some(custom) = custom_dir {
        let p = PathBuf::from(custom);
        if validate_save_dir_safe(&p, game_dir).is_ok() {
            return Some(p);
        }
    }

    let variants = name_variants(game_name);

    if let Ok(profile) = std::env::var("USERPROFILE") {
        let local_low = PathBuf::from(&profile).join("AppData").join("LocalLow");
        if engine.contains("Unity") {
            if let Some((company, product)) = read_unity_app_info(game_dir) {
                let exact = local_low.join(company).join(product);
                if exact.is_dir()
                    && validate_save_dir_safe(&exact, game_dir).is_ok()
                    && dir_contains_files(&exact)
                {
                    return Some(exact);
                }
            }
        }
        if engine.contains("Unity") && local_low.is_dir() {
            if let Ok(pubs) = fs::read_dir(&local_low) {
                for pub_entry in pubs.flatten() {
                    let pub_path = pub_entry.path();
                    if !pub_path.is_dir() {
                        continue;
                    }
                    for v in &variants {
                        let candidate = pub_path.join(v);
                        if candidate.is_dir()
                            && validate_save_dir_safe(&candidate, game_dir).is_ok()
                            && dir_contains_files(&candidate)
                        {
                            return Some(candidate);
                        }
                    }
                }
            }
        }

        let my_games = PathBuf::from(&profile).join("Documents").join("My Games");
        if my_games.is_dir() {
            for v in &variants {
                let candidate = my_games.join(v);
                if candidate.is_dir()
                    && validate_save_dir_safe(&candidate, game_dir).is_ok()
                    && dir_contains_files(&candidate)
                {
                    return Some(candidate);
                }
            }
        }
    }

    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let base = PathBuf::from(local_app);
        for v in &variants {
            let ue_save = base.join(v).join("Saved").join("SaveGames");
            if ue_save.is_dir()
                && validate_save_dir_safe(&ue_save, game_dir).is_ok()
                && dir_contains_files(&ue_save)
            {
                return Some(ue_save);
            }
            let generic_local = base.join(v);
            if generic_local.is_dir()
                && validate_save_dir_safe(&generic_local, game_dir).is_ok()
                && dir_contains_files(&generic_local)
            {
                return Some(generic_local);
            }
        }
    }

    if let Ok(roaming) = std::env::var("APPDATA") {
        let base = PathBuf::from(roaming);
        if engine.contains("Godot") {
            let godot_data = base.join("Godot").join("app_userdata");
            for v in &variants {
                let candidate = godot_data.join(v);
                if candidate.is_dir()
                    && validate_save_dir_safe(&candidate, game_dir).is_ok()
                    && dir_contains_files(&candidate)
                {
                    return Some(candidate);
                }
            }
        }
        for v in &variants {
            let candidate = base.join(v);
            if candidate.is_dir()
                && validate_save_dir_safe(&candidate, game_dir).is_ok()
                && dir_contains_files(&candidate)
            {
                return Some(candidate);
            }
        }
    }

    None
}

pub fn snapshots_game_root(data_root: &Path, game_id: &str) -> PathBuf {
    data_root.join("saves").join(sanitize_id_component(game_id))
}

fn format_epoch_short(epoch_secs: u64) -> String {
    let mins = (epoch_secs / 60) % 60;
    let hrs = (epoch_secs / 3600) % 24;
    format!("{hrs:02}:{mins:02} UTC")
}

fn copy_dir_recursive(
    src: &Path,
    dst: &Path,
    running_bytes: &mut u64,
    file_count: &mut usize,
) -> Result<(), String> {
    fs::create_dir_all(dst)
        .map_err(|e| format!("Не удалось создать папку {}: {e}", dst.display()))?;
    let entries =
        fs::read_dir(src).map_err(|e| format!("Не удалось прочитать {}: {e}", src.display()))?;

    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        if ft.is_dir() {
            if fs::symlink_metadata(&dp).is_ok_and(|m| m.file_type().is_symlink() || !m.is_dir()) {
                return Err(format!("Целевой путь {} является симлинком", dp.display()));
            }
            copy_dir_recursive(&sp, &dp, running_bytes, file_count)?;
        } else if ft.is_file() {
            if fs::symlink_metadata(&dp).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(format!("Целевой файл {} является симлинком", dp.display()));
            }
            let lower_name = entry
                .file_name()
                .to_str()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if lower_name == "player.log"
                || lower_name == "player-prev.log"
                || lower_name.ends_with(".tmp")
            {
                continue;
            }
            let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
            *running_bytes = running_bytes.saturating_add(sz);
            if *running_bytes > MAX_SNAPSHOT_BYTES {
                return Err(format!(
                    "Размер сохранений превышает лимит {} МБ",
                    MAX_SNAPSHOT_BYTES / (1024 * 1024)
                ));
            }
            fs::copy(&sp, &dp).map_err(|e| format!("Ошибка копирования {}: {e}", sp.display()))?;
            *file_count += 1;
        }
    }
    Ok(())
}

/// Lists saved snapshots for a game sorted newest-first.
pub fn list_save_snapshots(data_root: &Path, game_id: &str) -> Vec<SaveSnapshotInfo> {
    let root = snapshots_game_root(data_root, game_id);
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() || ft.is_symlink() {
            continue;
        }
        let meta_path = entry.path().join("snapshot.json");
        if let Ok(raw) = fs::read_to_string(&meta_path) {
            if let Ok(info) = serde_json::from_str::<SaveSnapshotInfo>(&raw) {
                out.push(info);
            }
        }
    }
    out.sort_by(|a, b| {
        b.created_epoch_secs
            .cmp(&a.created_epoch_secs)
            .then(b.id.cmp(&a.id))
    });
    out
}

fn prune_old_snapshots(data_root: &Path, game_id: &str) {
    let all = list_save_snapshots(data_root, game_id);
    if all.len() <= MAX_SNAPSHOTS_PER_GAME {
        return;
    }
    let root = snapshots_game_root(data_root, game_id);
    for old in &all[MAX_SNAPSHOTS_PER_GAME..] {
        if old
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            let _ = fs::remove_dir_all(root.join(&old.id));
        }
    }
}

/// Creates a local snapshot copy of `save_dir` into `%LOCALAPPDATA%/LocalMulti/saves/<game>/`.
pub fn create_save_snapshot(
    data_root: &Path,
    game_id: &str,
    save_dir: &Path,
    game_dir: &Path,
    note: &str,
) -> Result<SaveSnapshotInfo, String> {
    let valid_save = validate_save_dir_safe(save_dir, game_dir)?;
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let root = snapshots_game_root(data_root, game_id);
    fs::create_dir_all(&root).map_err(|e| format!("Не удалось создать папку бэкапов: {e}"))?;

    let mut id = epoch.to_string();
    let mut suffix = 1u32;
    while root.join(&id).exists() {
        id = format!("{epoch}_{suffix}");
        suffix += 1;
    }

    let snap_dir = root.join(&id);
    let payload_dir = snap_dir.join("files");
    let mut size_bytes = 0u64;
    let mut file_count = 0usize;

    if let Err(err) =
        copy_dir_recursive(&valid_save, &payload_dir, &mut size_bytes, &mut file_count)
    {
        let _ = fs::remove_dir_all(&snap_dir);
        return Err(err);
    }
    if file_count == 0 {
        let _ = fs::remove_dir_all(&snap_dir);
        return Err("В выбранной папке сохранений нет файлов".to_string());
    }

    let info = SaveSnapshotInfo {
        id: id.clone(),
        created_epoch_secs: epoch,
        created_at_display: format_epoch_short(epoch),
        size_bytes,
        file_count,
        source_dir: valid_save.to_string_lossy().to_string(),
        note: localmulti_protocol::sanitize_text(note, 64),
    };
    let json = serde_json::to_string_pretty(&info)
        .map_err(|e| format!("Ошибка метаданных бэкапа: {e}"))?;
    fs::write(snap_dir.join("snapshot.json"), json.as_bytes())
        .map_err(|e| format!("Не удалось записать метаданные бэкапа: {e}"))?;

    prune_old_snapshots(data_root, game_id);
    Ok(info)
}

/// Restores a snapshot back into the user's external save directory (after taking a pre-rollback backup).
pub fn restore_save_snapshot(
    data_root: &Path,
    game_id: &str,
    snapshot_id: &str,
    target_save_dir: &Path,
    game_dir: &Path,
) -> Result<usize, String> {
    if snapshot_id.is_empty()
        || !snapshot_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err("Некорректный идентификатор сохранения".to_string());
    }
    let valid_target = validate_save_dir_safe(target_save_dir, game_dir)?;
    let snap_dir = snapshots_game_root(data_root, game_id).join(snapshot_id);
    let payload_dir = snap_dir.join("files");
    if !payload_dir.is_dir() {
        return Err("Файлы выбранного сохранения не найдены".to_string());
    }

    // Create a quick safety backup of the current save directory before overwriting it.
    if dir_contains_files(&valid_target) {
        let _ = create_save_snapshot(data_root, game_id, &valid_target, game_dir, "Перед откатом");
    }

    let mut copied_bytes = 0u64;
    let mut restored_files = 0usize;
    copy_dir_recursive(
        &payload_dir,
        &valid_target,
        &mut copied_bytes,
        &mut restored_files,
    )?;
    Ok(restored_files)
}

const SAVE_BUNDLE_MAGIC: &[u8; 8] = b"LMSV1\0\0\0";

fn collect_bundle_entries(
    base: &Path,
    cur: &Path,
    running_bytes: &mut u64,
    out: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), String> {
    let entries = fs::read_dir(cur).map_err(|e| format!("Ошибка чтения папки сохранения: {e}"))?;
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            collect_bundle_entries(base, &p, running_bytes, out)?;
        } else if ft.is_file() {
            let rel = p
                .strip_prefix(base)
                .map_err(|e| format!("Ошибка относительного пути: {e}"))?
                .to_string_lossy()
                .replace('\\', "/");
            let bytes = fs::read(&p).map_err(|e| format!("Ошибка чтения файла сохранения: {e}"))?;
            *running_bytes = running_bytes.saturating_add(bytes.len() as u64);
            if *running_bytes > MAX_SNAPSHOT_BYTES {
                return Err("Размер архива мира превышает 100 MiB".to_string());
            }
            out.push((rel, bytes));
        }
    }
    Ok(())
}

/// Packs a snapshot's `files/` folder into a single portable `LMSV1` `.lmsave` bundle.
pub fn pack_snapshot_to_bundle(
    snapshot_files_dir: &Path,
    out_bundle_path: &Path,
) -> Result<u64, String> {
    let mut items = Vec::new();
    let mut total_bytes = 0u64;
    collect_bundle_entries(
        snapshot_files_dir,
        snapshot_files_dir,
        &mut total_bytes,
        &mut items,
    )?;
    if items.is_empty() {
        return Err("В сохранении нет файлов для упаковки".to_string());
    }

    if let Some(parent) = out_bundle_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Не удалось подготовить папку пакета: {e}"))?;
    }

    let mut buf = Vec::with_capacity(total_bytes as usize + items.len() * 32 + 16);
    buf.extend_from_slice(SAVE_BUNDLE_MAGIC);
    buf.extend_from_slice(&(items.len() as u32).to_le_bytes());

    for (rel, data) in &items {
        let rel_bytes = rel.as_bytes();
        let rel_len = u16::try_from(rel_bytes.len())
            .map_err(|_| "Слишком длинный путь файла внутри сохранения".to_string())?;
        buf.extend_from_slice(&rel_len.to_le_bytes());
        buf.extend_from_slice(rel_bytes);
        buf.extend_from_slice(&(data.len() as u64).to_le_bytes());
        buf.extend_from_slice(data);
    }

    fs::write(out_bundle_path, &buf)
        .map_err(|e| format!("Не удалось записать пакет сохранения: {e}"))?;
    Ok(buf.len() as u64)
}

fn validate_safe_rel_path(rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.starts_with('/') || rel.starts_with('\\') || rel.contains(':') {
        return Err("Недопустимый путь внутри пакета сохранения".to_string());
    }
    let mut clean = PathBuf::new();
    for seg in rel.split(['/', '\\']) {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err("Небезопасный сегмент пути внутри пакета сохранения".to_string());
        }
        clean.push(seg);
    }
    Ok(clean)
}

/// Unpacks a verified `LMSV1` bundle directly into an isolated staging directory.
pub fn unpack_bundle_to_dir(bundle_path: &Path, target_dir: &Path) -> Result<usize, String> {
    let meta = fs::symlink_metadata(bundle_path)
        .map_err(|e| format!("Не удалось прочитать свойства пакета LMSV1: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Пакет сохранения должен быть обычным файлом".to_string());
    }
    if meta.len() > MAX_SNAPSHOT_BYTES + 2 * 1024 * 1024 {
        return Err("Размер пакета LMSV1 превышает лимит 100 MiB".to_string());
    }

    let raw =
        fs::read(bundle_path).map_err(|e| format!("Не удалось прочитать пакет LMSV1: {e}"))?;
    if raw.len() < 12 || &raw[0..8] != SAVE_BUNDLE_MAGIC {
        return Err("Некорректный формат пакета (ожидается LMSV1)".to_string());
    }

    let count = u32::from_le_bytes(
        raw[8..12]
            .try_into()
            .map_err(|_| "Повреждён заголовок LMSV1".to_string())?,
    ) as usize;
    if count == 0 || count > 10_000 {
        return Err("Недопустимое число файлов в пакете LMSV1".to_string());
    }

    let mut pos = 12usize;
    let mut running_bytes = 0u64;
    let mut staged = Vec::with_capacity(count);
    for _ in 0..count {
        if pos + 2 > raw.len() {
            return Err("Повреждён заголовок пути в LMSV1".to_string());
        }
        let rel_len = u16::from_le_bytes(
            raw[pos..pos + 2]
                .try_into()
                .map_err(|_| "Повреждён заголовок пути в LMSV1".to_string())?,
        ) as usize;
        pos += 2;
        if pos + rel_len + 8 > raw.len() {
            return Err("Повреждена запись файла в LMSV1".to_string());
        }
        let rel_str = std::str::from_utf8(&raw[pos..pos + rel_len])
            .map_err(|_| "Некорректная UTF-8 строка пути в LMSV1".to_string())?;
        let clean_rel = validate_safe_rel_path(rel_str)?;
        pos += rel_len;

        let file_len = u64::from_le_bytes(
            raw[pos..pos + 8]
                .try_into()
                .map_err(|_| "Повреждён размер файла в LMSV1".to_string())?,
        );
        pos += 8;
        running_bytes = running_bytes.saturating_add(file_len);
        if running_bytes > MAX_SNAPSHOT_BYTES || pos.saturating_add(file_len as usize) > raw.len() {
            return Err("Превышен допустимый размер содержимого LMSV1".to_string());
        }
        let data = &raw[pos..pos + (file_len as usize)];
        pos += file_len as usize;
        staged.push((clean_rel, data));
    }

    fs::create_dir_all(target_dir)
        .map_err(|e| format!("Не удалось создать папку {}: {e}", target_dir.display()))?;
    for (rel, data) in &staged {
        let dst = target_dir.join(rel);
        if let Some(parent) = dst.parent() {
            ensure_dir_no_symlink(target_dir, parent)?;
        }
        if fs::symlink_metadata(&dst).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(format!("Целевой файл {} является симлинком", dst.display()));
        }
        fs::write(&dst, data)
            .map_err(|e| format!("Не удалось записать файл {}: {e}", dst.display()))?;
    }
    Ok(staged.len())
}

/// Unpacks an `LMSV1` `.lmsave` bundle into `target_save_dir` after creating a local pre-overwrite backup.
pub fn unpack_bundle_to_save_dir(
    bundle_path: &Path,
    target_save_dir: &Path,
    game_dir: &Path,
    data_root: &Path,
    game_id: &str,
) -> Result<usize, String> {
    let valid_target = validate_save_dir_safe(target_save_dir, game_dir)?;
    if dir_contains_files(&valid_target) {
        let _ = create_save_snapshot(
            data_root,
            game_id,
            &valid_target,
            game_dir,
            "Перед принятием мира",
        );
    }
    unpack_bundle_to_dir(bundle_path, &valid_target)
}

/// Automatically snapshots saves before game launch if the newest snapshot is older than 60s.
pub fn auto_backup_before_launch(
    data_root: &Path,
    game_id: &str,
    save_dir: &Path,
    game_dir: &Path,
) -> Result<Option<SaveSnapshotInfo>, String> {
    if !dir_contains_files(save_dir) {
        return Ok(None);
    }
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let existing = list_save_snapshots(data_root, game_id);
    if let Some(latest) = existing.first() {
        if now_secs.saturating_sub(latest.created_epoch_secs) < 60 {
            return Ok(None);
        }
    }
    create_save_snapshot(
        data_root,
        game_id,
        save_dir,
        game_dir,
        "Перед запуском игры",
    )
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("localmulti_saves_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn creates_and_restores_snapshot_and_rejects_game_dir() {
        let root = temp_root("ops");
        let data_root = root.join("data");
        let game_dir = root.join("MyGame");
        let save_dir = root.join("UserSaves");
        fs::create_dir_all(&game_dir).unwrap();
        fs::create_dir_all(&save_dir).unwrap();

        fs::write(save_dir.join("world.dat"), b"save-v1").unwrap();
        fs::write(save_dir.join("Player.log"), b"ignored").unwrap();

        // Zero-Overwrite: must reject save dir inside game dir
        assert!(validate_save_dir_safe(&game_dir.join("saves"), &game_dir).is_err());
        assert!(create_save_snapshot(&data_root, "g1", &game_dir, &game_dir, "bad").is_err());

        let snap =
            create_save_snapshot(&data_root, "g1", &save_dir, &game_dir, "Ручное сохранение")
                .unwrap();
        assert_eq!(snap.file_count, 1);
        assert_eq!(snap.size_bytes, 7);

        fs::write(save_dir.join("world.dat"), b"corrupted").unwrap();
        let restored =
            restore_save_snapshot(&data_root, "g1", &snap.id, &save_dir, &game_dir).unwrap();
        assert_eq!(restored, 1);
        assert_eq!(fs::read(save_dir.join("world.dat")).unwrap(), b"save-v1");

        // Pre-rollback safety backup should now also exist
        let list = list_save_snapshots(&data_root, "g1");
        assert_eq!(list.len(), 2);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn packs_and_unpacks_lmsv1_save_bundle_and_rejects_traversal() {
        let root = temp_root("lmsv1");
        let data_root = root.join("data");
        let game_dir = root.join("Game");
        let src_save = root.join("HostSave");
        let dst_save = root.join("ClientSave");
        fs::create_dir_all(src_save.join("slot1")).unwrap();
        fs::create_dir_all(&game_dir).unwrap();
        fs::create_dir_all(&dst_save).unwrap();

        fs::write(src_save.join("slot1").join("world.bin"), b"world-v2").unwrap();
        fs::write(dst_save.join("old.bin"), b"client-old").unwrap();

        let snap =
            create_save_snapshot(&data_root, "g2", &src_save, &game_dir, "Для друга").unwrap();
        let snap_files = snapshots_game_root(&data_root, "g2")
            .join(&snap.id)
            .join("files");
        let bundle = root.join("share.lmsave");
        let packed_sz = pack_snapshot_to_bundle(&snap_files, &bundle).unwrap();
        assert!(packed_sz > 16);

        let unpacked =
            unpack_bundle_to_save_dir(&bundle, &dst_save, &game_dir, &data_root, "g2").unwrap();
        assert_eq!(unpacked, 1);
        assert_eq!(
            fs::read(dst_save.join("slot1").join("world.bin")).unwrap(),
            b"world-v2"
        );
        // Existing client save must have been backed up before overwrite
        assert!(list_save_snapshots(&data_root, "g2").len() >= 2);
        assert!(validate_safe_rel_path("../evil.dll").is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_unity_app_info_and_reads_installed_repo_read_only_if_present() {
        let root = temp_root("appinfo");
        let data_dir = root.join("CoolCoop_Data");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("app.info"), "Indie Studio\nCool Coop\n").unwrap();
        assert_eq!(
            read_unity_app_info(&root),
            Some(("Indie Studio".to_string(), "Cool Coop".to_string()))
        );
        let _ = fs::remove_dir_all(&root);

        let repo_dir = Path::new(r"C:\Program Files (x86)\Steam\steamapps\common\REPO");
        if repo_dir.is_dir() {
            assert_eq!(
                read_unity_app_info(repo_dir),
                Some(("semiwork".to_string(), "REPO".to_string()))
            );
        }
    }

    #[test]
    fn rejects_drive_root_and_traversal_in_save_paths() {
        let root = temp_root("save_safety");
        let game_dir = root.join("Game");
        fs::create_dir_all(&game_dir).unwrap();

        assert!(validate_save_dir_safe(Path::new(r"C:\"), &game_dir).is_err());
        assert!(validate_save_dir_safe(Path::new(r"\\?\C:\"), &game_dir).is_err());
        assert!(!is_single_normal_segment(".."));
        assert!(!is_single_normal_segment("foo/bar"));
        assert!(!is_single_normal_segment(r"C:foo"));
        assert!(is_single_normal_segment("Indie Studio"));

        let evil_data = root.join("Bad_Data");
        fs::create_dir_all(&evil_data).unwrap();
        fs::write(evil_data.join("app.info"), "..\nGameName\n").unwrap();
        assert_eq!(read_unity_app_info(&root), None);

        let _ = fs::remove_dir_all(&root);
    }
}
