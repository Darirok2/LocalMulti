use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_HISTORY_FILE_BYTES: u64 = 512 * 1024;
const MAX_SESSIONS: usize = 50;
const MAX_FRIENDS: usize = 64;

static HISTORY_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct GamePlayStats {
    pub total_seconds: u64,
    pub sessions_count: u32,
    pub last_played_epoch_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionHistoryEntry {
    pub id: String,
    pub game_id: String,
    pub game_name: String,
    pub room_name: String,
    pub role: String,
    pub transport: String,
    pub invite_code: Option<String>,
    pub started_epoch_secs: u64,
    pub duration_secs: u64,
    #[serde(default)]
    pub peers: Vec<String>,
    #[serde(default)]
    pub save_slot_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LocalFriend {
    pub name: String,
    pub last_addr: Option<String>,
    pub last_game_name: String,
    pub last_seen_epoch_secs: u64,
    pub sessions_together: u32,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct PlayHistoryData {
    #[serde(default)]
    pub game_stats: BTreeMap<String, GamePlayStats>,
    #[serde(default)]
    pub sessions: Vec<SessionHistoryEntry>,
    #[serde(default)]
    pub friends: Vec<LocalFriend>,
}

fn history_file_path(data_root: &Path) -> PathBuf {
    data_root.join("play-history.json")
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn load_play_history(data_root: &Path) -> PlayHistoryData {
    let path = history_file_path(data_root);
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return PlayHistoryData::default();
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_HISTORY_FILE_BYTES {
        return PlayHistoryData::default();
    }
    let Ok(file) = fs::File::open(&path) else {
        return PlayHistoryData::default();
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_HISTORY_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() as u64 > MAX_HISTORY_FILE_BYTES
    {
        return PlayHistoryData::default();
    }
    let mut data: PlayHistoryData = serde_json::from_slice(&bytes).unwrap_or_default();
    data.sessions.truncate(MAX_SESSIONS);
    data.friends.truncate(MAX_FRIENDS);
    data
}

pub fn save_play_history(
    data_root: &Path,
    data: &PlayHistoryData,
) -> Result<PlayHistoryData, String> {
    fs::create_dir_all(data_root)
        .map_err(|e| format!("Не удалось создать папку истории игр: {e}"))?;
    let mut clean = data.clone();
    clean.sessions.truncate(MAX_SESSIONS);
    clean.friends.truncate(MAX_FRIENDS);
    let target = history_file_path(data_root);
    let seq = HISTORY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = data_root.join(format!(
        "play-history.json.tmp.{}.{seq}",
        std::process::id()
    ));
    let json = serde_json::to_string_pretty(&clean)
        .map_err(|e| format!("Ошибка сериализации истории игр: {e}"))?;
    {
        let mut f =
            fs::File::create(&tmp).map_err(|e| format!("Ошибка записи истории игр: {e}"))?;
        f.write_all(json.as_bytes())
            .map_err(|e| format!("Ошибка записи истории игр: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("Ошибка sync_all истории игр: {e}"))?;
    }
    let mut last_err = None;
    for attempt in 0..5 {
        match fs::rename(&tmp, &target) {
            Ok(()) => return Ok(clean),
            Err(e) if e.kind() == ErrorKind::PermissionDenied && attempt < 4 => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(format!(
        "Не удалось сохранить историю игр: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "неизвестная ошибка".to_string())
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn record_completed_session(
    data_root: &Path,
    game_id: &str,
    game_name: &str,
    room_name: &str,
    role: &str,
    transport: &str,
    invite_code: Option<String>,
    duration_secs: u64,
    peers: Vec<String>,
    save_slot_name: Option<String>,
) -> Result<PlayHistoryData, String> {
    let mut data = load_play_history(data_root);
    let ended = now_epoch_secs();
    let started = ended.saturating_sub(duration_secs);

    let stats = data.game_stats.entry(game_id.to_string()).or_default();
    stats.total_seconds = stats.total_seconds.saturating_add(duration_secs);
    stats.sessions_count = stats.sessions_count.saturating_add(1);
    stats.last_played_epoch_secs = ended;

    let clean_peers: Vec<String> = peers
        .into_iter()
        .map(|p| localmulti_protocol::sanitize_text(&p, 32))
        .filter(|p| !p.is_empty())
        .take(16)
        .collect();

    let clean_invite = invite_code
        .map(|c| localmulti_protocol::sanitize_text(&c, 4096))
        .filter(|c| !c.is_empty());

    let entry = SessionHistoryEntry {
        id: format!("sess_{ended}_{}", data.sessions.len() + 1),
        game_id: localmulti_protocol::sanitize_text(game_id, 128),
        game_name: localmulti_protocol::sanitize_text(game_name, 96),
        room_name: localmulti_protocol::sanitize_text(room_name, 64),
        role: match role {
            "hosting" => "hosting".to_string(),
            "joined" => "joined".to_string(),
            _ => "solo".to_string(),
        },
        transport: localmulti_protocol::sanitize_text(transport, 24),
        invite_code: clean_invite,
        started_epoch_secs: started,
        duration_secs,
        peers: clean_peers,
        save_slot_name: save_slot_name
            .map(|s| localmulti_protocol::sanitize_text(&s, 40))
            .filter(|s| !s.is_empty()),
    };

    data.sessions.insert(0, entry);
    data.sessions.truncate(MAX_SESSIONS);
    save_play_history(data_root, &data)
}

pub fn upsert_room_friends(
    data_root: &Path,
    my_name: &str,
    game_name: &str,
    peers: &[(String, Option<String>)],
) -> Result<PlayHistoryData, String> {
    let mut data = load_play_history(data_root);
    let now = now_epoch_secs();
    let my_low = my_name.trim().to_ascii_lowercase();
    let clean_game = localmulti_protocol::sanitize_text(game_name, 96);
    let mut changed = false;

    for (raw_name, raw_addr) in peers {
        let name = localmulti_protocol::sanitize_text(raw_name, 32);
        if name.is_empty() || name.to_ascii_lowercase() == my_low {
            continue;
        }
        let addr = raw_addr
            .as_deref()
            .map(|a| localmulti_protocol::sanitize_text(a, 64))
            .filter(|a| !a.is_empty());
        if let Some(existing) = data
            .friends
            .iter_mut()
            .find(|f| f.name.eq_ignore_ascii_case(&name))
        {
            existing.last_seen_epoch_secs = now;
            if !clean_game.is_empty() {
                existing.last_game_name = clean_game.clone();
            }
            if addr.is_some() {
                existing.last_addr = addr;
            }
            existing.sessions_together = existing.sessions_together.saturating_add(1);
            changed = true;
        } else {
            data.friends.insert(
                0,
                LocalFriend {
                    name,
                    last_addr: addr,
                    last_game_name: clean_game.clone(),
                    last_seen_epoch_secs: now,
                    sessions_together: 1,
                    note: String::new(),
                },
            );
            changed = true;
        }
    }

    if !changed {
        return Ok(data);
    }
    data.friends
        .sort_by_key(|a| std::cmp::Reverse(a.last_seen_epoch_secs));
    data.friends.truncate(MAX_FRIENDS);
    save_play_history(data_root, &data)
}

pub fn remove_friend(data_root: &Path, name: &str) -> Result<PlayHistoryData, String> {
    let mut data = load_play_history(data_root);
    let target = name.trim().to_lowercase();
    data.friends.retain(|f| f.name.to_lowercase() != target);
    save_play_history(data_root, &data)
}

pub fn clear_sessions(data_root: &Path) -> Result<PlayHistoryData, String> {
    let mut data = load_play_history(data_root);
    data.sessions.clear();
    save_play_history(data_root, &data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("localmulti_history_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn records_playtime_sessions_and_friends_roundtrip() {
        let root = temp_root("roundtrip");
        record_completed_session(
            &root,
            "g1",
            "Echo Mates",
            "Кооп-вечер",
            "hosting",
            "iroh",
            Some("LM-TEST-123".to_string()),
            1800,
            vec!["Друг\x07".to_string()],
            Some("Основной мир".to_string()),
        )
        .unwrap();
        record_completed_session(
            &root,
            "g1",
            "Echo Mates",
            "Соло",
            "solo",
            "direct",
            None,
            600,
            vec![],
            None,
        )
        .unwrap();

        let loaded = load_play_history(&root);
        let stats = loaded.game_stats.get("g1").unwrap();
        assert_eq!(stats.total_seconds, 2400);
        assert_eq!(stats.sessions_count, 2);
        assert_eq!(loaded.sessions.len(), 2);
        assert_eq!(loaded.sessions[1].peers, vec!["Друг".to_string()]);

        upsert_room_friends(
            &root,
            "Хост",
            "Echo Mates",
            &[
                ("Хост".to_string(), None),
                ("Друг".to_string(), Some("10.0.0.2:47821".to_string())),
            ],
        )
        .unwrap();
        upsert_room_friends(
            &root,
            "Хост",
            "Carrot Planet",
            &[("Друг".to_string(), Some("10.0.0.2:47821".to_string()))],
        )
        .unwrap();

        let after_friends = load_play_history(&root);
        assert_eq!(after_friends.friends.len(), 1);
        assert_eq!(after_friends.friends[0].name, "Друг");
        assert_eq!(after_friends.friends[0].sessions_together, 2);
        assert_eq!(after_friends.friends[0].last_game_name, "Carrot Planet");

        let after_rm = remove_friend(&root, "друг").unwrap();
        assert!(after_rm.friends.is_empty());

        let after_clear = clear_sessions(&root).unwrap();
        assert!(after_clear.sessions.is_empty());
        assert_eq!(
            after_clear.game_stats.get("g1").unwrap().total_seconds,
            2400
        );

        let _ = fs::remove_dir_all(&root);
    }
}
