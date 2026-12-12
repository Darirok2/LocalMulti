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

/// Validates that a candidate save folder is a real directory outside the game directory and Windows root.
pub fn validate_save_dir_safe(save_dir: &Path, game_dir: &Path) -> Result<PathBuf, String> {
    let meta =
        fs::symlink_metadata(save_dir).map_err(|e| format!("Папка сохранений недоступна: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err("Папка сохранений должна быть обычным каталогом".to_string());
    }
    let canon_save = fs::canonicalize(save_dir)
        .map_err(|e| format!("Не удалось разрешить путь сохранений: {e}"))?;
    let save_low = canon_save.to_string_lossy().to_ascii_lowercase();
    if save_low.len() <= 6 || save_low.contains(r"\windows\") || save_low.ends_with(r"\windows") {
        return Err("Нельзя использовать системный каталог для сохранений".to_string());
    }
    if let Ok(canon_game) = fs::canonicalize(game_dir) {
        if canon_save == canon_game || canon_save.starts_with(&canon_game) {
            return Err("Zero-Overwrite: нельзя выбирать папку внутри директории игры".to_string());
        }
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

/// Read-only discovery of a user's save directory for Unity / Unreal / general PC games.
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
            copy_dir_recursive(&sp, &dp, running_bytes, file_count)?;
        } else if ft.is_file() {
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
}
