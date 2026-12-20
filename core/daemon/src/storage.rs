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
            match fs::read_to_string(&self.config_path) {
                Ok(content) => match serde_json::from_str::<PersistedConfig>(&content) {
                    Ok(cfg) => return Ok(cfg),
                    Err(e) => {
                        eprintln!(
                            "localmulti-daemon warning: повреждённый конфиг {}: {e}; создаётся резервная копия и сброс к настройкам по умолчанию",
                            self.config_path.display()
                        );
                        self.backup_corrupt_config();
                    }
                },
                Err(e) => {
                    eprintln!(
                        "localmulti-daemon warning: ошибка чтения конфига {}: {e}; сброс к настройкам по умолчанию",
                        self.config_path.display()
                    );
                }
            }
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

    fn backup_corrupt_config(&self) {
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let backup_name = format!("config.json.corrupt.{epoch}");
        if let Ok(backup_path) = resolve_safe_child(&self.data_dir, &backup_name) {
            let _ = fs::rename(&self.config_path, &backup_path);
        }
    }

    pub fn save(&self, cfg: &PersistedConfig) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(cfg)
            .map_err(|e| format!("Ошибка сериализации конфига: {e}"))?;
        atomic_write_file(&self.data_dir, "config.json", &json)
    }
}

fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub fn resolve_safe_child(root: &Path, file_name: &str) -> Result<PathBuf, String> {
    if file_name.is_empty()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains("..")
        || file_name.contains(':')
        || file_name.ends_with('.')
        || file_name.ends_with(' ')
        || file_name.chars().any(char::is_control)
        || is_windows_reserved_name(file_name)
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
        if let Err(e) = file.write_all(bytes) {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Ошибка записи временного файла: {e}"));
        }
        if let Err(e) = file.sync_all() {
            drop(file);
            let _ = fs::remove_file(&tmp_path);
            return Err(format!("Ошибка sync_all временного файла: {e}"));
        }
    }

    let mut last_err = None;
    for attempt in 0..5 {
        match fs::rename(&tmp_path, &target) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 4 => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => {
                last_err = Some(e);
                break;
            }
        }
    }
    let _ = fs::remove_file(&tmp_path);
    let err_msg = last_err
        .map(|e| e.to_string())
        .unwrap_or_else(|| "неизвестная ошибка переименования".to_string());
    Err(format!(
        "Ошибка атомарной замены {}: {err_msg}",
        target.display()
    ))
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

    #[test]
    fn corrupt_config_is_backed_up_and_reset_to_default() {
        let root = temp_data_dir("corrupt_cfg");
        let storage = ConfigStorage::new(root.clone()).unwrap();
        fs::write(root.join("config.json"), b"{not valid json!!!").unwrap();

        let loaded = storage.load_or_init().unwrap();
        assert!(loaded.initialized);
        assert_eq!(loaded.bind_ip, "0.0.0.0");
        assert!(!loaded.local_loopback_discovery);

        let has_backup = fs::read_dir(&root).unwrap().flatten().any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("config.json.corrupt.")
        });
        assert!(has_backup, "expected corrupt config backup file");

        let _ = fs::remove_dir_all(&root);
    }
}
