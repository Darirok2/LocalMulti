use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const DEFAULT_LOVE_LOCKS_DIR: &str = r"C:\Program Files (x86)\Steam\steamapps\common\Love Locks";
static TMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PersistedConfig {
    pub player_name: String,
    pub bind_ip: String,
    pub broadcast_addrs: Vec<String>,
    pub local_loopback_discovery: bool,
    pub game_dirs: Vec<String>,
    pub initialized: bool,
}

impl Default for PersistedConfig {
    fn default() -> Self {
        Self {
            player_name: default_player_name(),
            bind_ip: "0.0.0.0".to_string(),
            broadcast_addrs: Vec::new(),
            local_loopback_discovery: false,
            game_dirs: Vec::new(),
            initialized: false,
        }
    }
}

fn default_player_name() -> String {
    if let Ok(user) = std::env::var("USERNAME") {
        let trimmed = user.trim();
        if !trimmed.is_empty() && trimmed.chars().count() <= 24 {
            return trimmed.to_string();
        }
    }
    "Игрок".to_string()
}

pub struct ConfigStorage {
    data_dir: PathBuf,
    config_path: PathBuf,
}

impl ConfigStorage {
    pub fn new(data_dir: PathBuf) -> Result<Self, String> {
        fs::create_dir_all(&data_dir).map_err(|e| {
            format!(
                "Не удалось создать папку данных {}: {e}",
                data_dir.display()
            )
        })?;
        let canonical_dir = fs::canonicalize(&data_dir).map_err(|e| {
            format!(
                "Не удалось канонизировать папку данных {}: {e}",
                data_dir.display()
            )
        })?;
        let config_path = resolve_safe_child(&canonical_dir, "config.json")?;
        Ok(Self {
            data_dir: canonical_dir,
            config_path,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn load_or_init(&self) -> Result<PersistedConfig, String> {
        if self.config_path.is_file() {
            let content = fs::read_to_string(&self.config_path).map_err(|e| {
                format!("Ошибка чтения конфига {}: {e}", self.config_path.display())
            })?;
            let cfg: PersistedConfig = serde_json::from_str(&content)
                .map_err(|e| format!("Повреждённый конфиг {}: {e}", self.config_path.display()))?;
            return Ok(cfg);
        }

        let mut cfg = PersistedConfig {
            initialized: true,
            ..PersistedConfig::default()
        };

        let love_locks = Path::new(DEFAULT_LOVE_LOCKS_DIR);
        if love_locks.is_dir() {
            cfg.game_dirs.push(DEFAULT_LOVE_LOCKS_DIR.to_string());
        }

        self.save(&cfg)?;
        Ok(cfg)
    }

    pub fn save(&self, cfg: &PersistedConfig) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(cfg)
            .map_err(|e| format!("Ошибка сериализации конфига: {e}"))?;
        atomic_write_file(&self.data_dir, "config.json", &json)
    }
}

pub fn resolve_safe_child(root: &Path, file_name: &str) -> Result<PathBuf, String> {
    if file_name.is_empty()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains("..")
        || file_name.contains(':')
    {
        return Err(format!("Недопустимое имя файла: {file_name}"));
    }
    let joined = root.join(file_name);
    if !joined.starts_with(root) {
        return Err("Попытка выхода за пределы каталога данных".to_string());
    }
    Ok(joined)
}

pub fn atomic_write_file(root: &Path, file_name: &str, bytes: &[u8]) -> Result<(), String> {
    let target = resolve_safe_child(root, file_name)?;
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = resolve_safe_child(root, &tmp_name)?;

    {
        let mut file = File::create(&tmp_path).map_err(|e| {
            format!(
                "Не удалось создать временный файл {}: {e}",
                tmp_path.display()
            )
        })?;
        file.write_all(bytes)
            .map_err(|e| format!("Ошибка записи временного файла: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Ошибка sync_all временного файла: {e}"))?;
    }

    fs::rename(&tmp_path, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        format!("Ошибка атомарной замены {}: {e}", target.display())
    })?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_data_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("localmulti_store_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rejects_path_traversal() {
        let root = temp_data_dir("traversal");
        assert!(resolve_safe_child(&root, "../evil.json").is_err());
        assert!(resolve_safe_child(&root, r"sub\evil.json").is_err());
        assert!(resolve_safe_child(&root, "C:evil.json").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn atomic_save_and_reload_roundtrip() {
        let root = temp_data_dir("roundtrip");
        let storage = ConfigStorage::new(root.clone()).unwrap();
        let cfg = PersistedConfig {
            player_name: "PlayerOne".to_string(),
            bind_ip: "192.168.1.10".to_string(),
            broadcast_addrs: vec!["192.168.1.255".to_string()],
            local_loopback_discovery: true,
            game_dirs: vec![r"C:\Games\Test".to_string()],
            initialized: true,
        };
        storage.save(&cfg).unwrap();

        let storage2 = ConfigStorage::new(root.clone()).unwrap();
        let loaded = storage2.load_or_init().unwrap();
        assert_eq!(loaded, cfg);

        let _ = fs::remove_dir_all(&root);
    }
}
