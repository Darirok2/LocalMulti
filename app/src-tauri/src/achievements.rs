use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_VDF_BYTES: u64 = 16 * 1024 * 1024;
const MAX_VDF_DEPTH: usize = 16;
const MAX_VDF_NODES: usize = 65_536;
const MAX_ACH_JSON_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ICON_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AchievementItem {
    pub api_name: String,
    pub display_name: String,
    pub description: String,
    pub icon_data_url: Option<String>,
    pub hidden: bool,
    pub unlocked: bool,
    pub earned_time: Option<u64>,
    pub progress_cur: Option<u32>,
    pub progress_max: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GameAchievementsSnapshot {
    pub game_id: String,
    pub steam_app_id: Option<String>,
    pub total_count: usize,
    pub unlocked_count: usize,
    pub items: Vec<AchievementItem>,
}

#[derive(Debug, Clone, Default)]
pub struct SchemaAchievement {
    pub api_name: String,
    pub display_name: String,
    pub description: String,
    pub icon: String,
    pub icon_gray: String,
    pub hidden: bool,
}

#[derive(Debug, Clone, Default)]
pub struct EarnedRecord {
    pub unlocked: bool,
    pub earned_time: Option<u64>,
    pub progress_cur: Option<u32>,
    pub progress_max: Option<u32>,
}

#[derive(Debug, Clone)]
enum VdfValue {
    Map(Vec<(String, VdfValue)>),
    Str(String),
    Int(i32),
    Float,
    U64(u64),
    Other,
}

impl VdfValue {
    fn as_map(&self) -> Option<&[(String, VdfValue)]> {
        match self {
            Self::Map(entries) => Some(entries),
            _ => None,
        }
    }

    fn get_ci(&self, key: &str) -> Option<&VdfValue> {
        let entries = self.as_map()?;
        entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    fn as_bool_ish(&self) -> bool {
        match self {
            Self::Int(v) => *v != 0,
            Self::U64(v) => *v != 0,
            Self::Str(s) => {
                let t = s.trim();
                t == "1" || t.eq_ignore_ascii_case("true")
            }
            _ => false,
        }
    }
}

struct VdfCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
    nodes: usize,
}

impl<'a> VdfCursor<'a> {
    fn read_cstr(&mut self) -> Option<String> {
        let rest = self.bytes.get(self.pos..)?;
        let nul = rest.iter().position(|&b| b == 0)?;
        let s = String::from_utf8_lossy(&rest[..nul]).to_string();
        self.pos += nul + 1;
        Some(s)
    }

    fn read_u32(&mut self) -> Option<u32> {
        let end = self.pos.checked_add(4)?;
        let slice = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn read_u64(&mut self) -> Option<u64> {
        let end = self.pos.checked_add(8)?;
        let slice = self.bytes.get(self.pos..end)?;
        self.pos = end;
        Some(u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    fn read_wstring(&mut self) -> Option<String> {
        let mut units = Vec::new();
        while self.pos + 1 < self.bytes.len() {
            let u = u16::from_le_bytes([self.bytes[self.pos], self.bytes[self.pos + 1]]);
            self.pos += 2;
            if u == 0 {
                return Some(String::from_utf16_lossy(&units));
            }
            units.push(u);
            if units.len() > 4096 {
                return None;
            }
        }
        None
    }

    fn parse_map(&mut self, depth: usize) -> Option<Vec<(String, VdfValue)>> {
        if depth > MAX_VDF_DEPTH {
            return None;
        }
        let mut entries = Vec::new();
        while self.pos < self.bytes.len() {
            self.nodes += 1;
            if self.nodes > MAX_VDF_NODES {
                return None;
            }
            let ty = self.bytes[self.pos];
            self.pos += 1;
            if ty == 0x08 {
                break;
            }
            let key = self.read_cstr()?;
            let val = match ty {
                0x00 => VdfValue::Map(self.parse_map(depth + 1)?),
                0x01 => VdfValue::Str(self.read_cstr()?),
                0x02 => VdfValue::Int(self.read_u32()? as i32),
                0x03 => {
                    let _ = self.read_u32()?;
                    VdfValue::Float
                }
                0x04 | 0x06 => {
                    let _ = self.read_u32()?;
                    VdfValue::Other
                }
                0x05 => VdfValue::Str(self.read_wstring()?),
                0x07 | 0x0A => VdfValue::U64(self.read_u64()?),
                _ => return None,
            };
            entries.push((key, val));
        }
        Some(entries)
    }
}

fn pick_localized_text(val: &VdfValue) -> String {
    if let Some(s) = val.as_str() {
        return s.trim().to_string();
    }
    if let Some(ru) = val.get_ci("russian").and_then(VdfValue::as_str) {
        let t = ru.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Some(en) = val.get_ci("english").and_then(VdfValue::as_str) {
        let t = en.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Some(entries) = val.as_map() {
        for (_, v) in entries {
            if let Some(s) = v.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
    }
    String::new()
}

/// Parses a Steam binary VDF `UserGameStatsSchema_<appId>.bin` buffer into achievement definitions.
pub fn parse_user_game_stats_schema_bin(bytes: &[u8]) -> Vec<SchemaAchievement> {
    let mut cur = VdfCursor {
        bytes,
        pos: 0,
        nodes: 0,
    };
    let Some(root_entries) = cur.parse_map(0) else {
        return Vec::new();
    };
    let root = VdfValue::Map(root_entries);
    let mut out = Vec::new();

    let Some(apps) = root.as_map() else {
        return out;
    };
    for (_, app_val) in apps {
        let Some(stats) = app_val.get_ci("stats").and_then(VdfValue::as_map) else {
            continue;
        };
        for (_, stat_val) in stats {
            let Some(bits) = stat_val.get_ci("bits").and_then(VdfValue::as_map) else {
                continue;
            };
            for (_, ach_val) in bits {
                let api_name = ach_val
                    .get_ci("name")
                    .and_then(VdfValue::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                if api_name.is_empty() {
                    continue;
                }
                let display = ach_val.get_ci("display");
                let display_name = display
                    .and_then(|d| d.get_ci("name"))
                    .map(pick_localized_text)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format_api_name_fallback(&api_name));
                let description = display
                    .and_then(|d| d.get_ci("desc"))
                    .map(pick_localized_text)
                    .unwrap_or_default();
                let icon = display
                    .and_then(|d| d.get_ci("icon"))
                    .and_then(VdfValue::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let icon_gray = display
                    .and_then(|d| d.get_ci("icon_gray"))
                    .and_then(VdfValue::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let hidden = display
                    .and_then(|d| d.get_ci("hidden"))
                    .is_some_and(VdfValue::as_bool_ish);

                out.push(SchemaAchievement {
                    api_name,
                    display_name,
                    description,
                    icon,
                    icon_gray,
                    hidden,
                });
            }
        }
    }
    out
}

/// Formats a raw achievement API identifier (e.g. `ACH_SECTORS_1`) into a readable title.
pub fn format_api_name_fallback(api_name: &str) -> String {
    let trimmed = api_name.trim();
    if trimmed.is_empty() {
        return "Достижение".to_string();
    }
    let stripped = trimmed
        .strip_prefix("ACHIEVEMENT_")
        .or_else(|| trimmed.strip_prefix("achievement_"))
        .or_else(|| trimmed.strip_prefix("ACH_"))
        .or_else(|| trimmed.strip_prefix("ach_"))
        .unwrap_or(trimmed);

    let words: Vec<String> = stripped
        .split(['_', '-', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => {
                    let mut s = first.to_uppercase().collect::<String>();
                    s.push_str(&chars.as_str().to_lowercase());
                    s
                }
                None => String::new(),
            }
        })
        .collect();
    if words.is_empty() {
        trimmed.to_string()
    } else {
        words.join(" ")
    }
}

fn find_achievements_json_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 4 || out.len() >= 16 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            find_achievements_json_files(&path, depth + 1, out);
        } else if meta.is_file()
            && meta.len() <= MAX_ACH_JSON_BYTES
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("achievements.json"))
        {
            out.push(path);
        }
    }
}

fn parse_earned_entry(obj: &serde_json::Map<String, serde_json::Value>) -> EarnedRecord {
    let unlocked = obj
        .get("earned")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let earned_time = obj
        .get("earned_time")
        .or_else(|| obj.get("earnedTime"))
        .and_then(serde_json::Value::as_u64)
        .filter(|&t| t > 0);
    let progress_cur = obj
        .get("progress")
        .and_then(serde_json::Value::as_u64)
        .map(|v| v.min(u32::MAX as u64) as u32);
    let progress_max = obj
        .get("max_progress")
        .or_else(|| obj.get("maxProgress"))
        .and_then(serde_json::Value::as_u64)
        .map(|v| v.min(u32::MAX as u64) as u32);
    EarnedRecord {
        unlocked,
        earned_time,
        progress_cur,
        progress_max,
    }
}

/// Reads earned achievements from any `achievements.json` under `saves_dir` (read-only).
pub fn read_earned_achievements(saves_dir: &Path) -> BTreeMap<String, EarnedRecord> {
    let mut files = Vec::new();
    find_achievements_json_files(saves_dir, 0, &mut files);
    let mut merged: BTreeMap<String, EarnedRecord> = BTreeMap::new();

    for path in files {
        let Ok(file) = fs::File::open(&path) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file
            .take(MAX_ACH_JSON_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_ACH_JSON_BYTES
        {
            continue;
        }
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        match val {
            serde_json::Value::Object(map) => {
                for (name, entry) in map {
                    if let Some(obj) = entry.as_object() {
                        let rec = parse_earned_entry(obj);
                        merged
                            .entry(name)
                            .and_modify(|e| {
                                if rec.unlocked {
                                    e.unlocked = true;
                                }
                                if rec.earned_time.is_some() {
                                    e.earned_time = rec.earned_time;
                                }
                                if rec.progress_cur.is_some() {
                                    e.progress_cur = rec.progress_cur;
                                }
                                if rec.progress_max.is_some() {
                                    e.progress_max = rec.progress_max;
                                }
                            })
                            .or_insert(rec);
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    let Some(obj) = item.as_object() else {
                        continue;
                    };
                    let Some(name) = obj
                        .get("name")
                        .or_else(|| obj.get("apiName"))
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let rec = parse_earned_entry(obj);
                    merged
                        .entry(name.to_string())
                        .and_modify(|e| {
                            if rec.unlocked {
                                e.unlocked = true;
                            }
                            if rec.earned_time.is_some() {
                                e.earned_time = rec.earned_time;
                            }
                            if rec.progress_cur.is_some() {
                                e.progress_cur = rec.progress_cur;
                            }
                            if rec.progress_max.is_some() {
                                e.progress_max = rec.progress_max;
                            }
                        })
                        .or_insert(rec);
                }
            }
            _ => {}
        }
    }
    merged
}

#[cfg(windows)]
fn discover_steam_root() -> Option<PathBuf> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(key) = hkcu.open_subkey(r"Software\Valve\Steam") {
        if let Ok(path_str) = key.get_value::<String, _>("SteamPath") {
            let p = PathBuf::from(path_str);
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    let fallback = PathBuf::from(r"C:\Program Files (x86)\Steam");
    fallback.is_dir().then_some(fallback)
}

#[cfg(not(windows))]
fn discover_steam_root() -> Option<PathBuf> {
    None
}

fn read_icon_data_url(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || meta.len() == 0 || meta.len() > MAX_ICON_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    let f = fs::File::open(path).ok()?;
    f.take(MAX_ICON_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_ICON_BYTES {
        return None;
    }
    let mime = match path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => return None,
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Some(format!("data:{mime};base64,{encoded}"))
}

fn resolve_steam_achievement_icon(
    steam_root: &Path,
    app_id: &str,
    icon_name: &str,
) -> Option<String> {
    let clean = icon_name.trim();
    if clean.is_empty()
        || clean.contains('/')
        || clean.contains('\\')
        || clean.contains("..")
        || clean.contains(':')
    {
        return None;
    }
    let candidates = [
        steam_root
            .join("appcache")
            .join("librarycache")
            .join(app_id)
            .join(clean),
        steam_root
            .join("appcache")
            .join("librarycache")
            .join(format!("{app_id}_{clean}")),
        steam_root
            .join("appcache")
            .join("stats")
            .join(format!("{app_id}_{clean}")),
    ];
    for candidate in candidates {
        if let Some(url) = read_icon_data_url(&candidate) {
            return Some(url);
        }
    }
    None
}

/// Loads achievement schema (from local Steam cache, read-only) merged with earned progress
/// from `%LOCALAPPDATA%\LocalMulti\saves\<slug>\`.
pub fn load_game_achievements(
    data_root: &Path,
    game_id: &str,
    steam_app_id: Option<&str>,
) -> GameAchievementsSnapshot {
    let slug = crate::steam_bridge::sanitize_game_slug(game_id);
    let saves_dir = data_root.join("saves").join(&slug);
    let mut earned = read_earned_achievements(&saves_dir);

    let clean_app_id = steam_app_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .map(String::from);

    let steam_root = discover_steam_root();
    let schema = clean_app_id
        .as_deref()
        .zip(steam_root.as_deref())
        .and_then(|(app_id, root)| {
            let bin = root
                .join("appcache")
                .join("stats")
                .join(format!("UserGameStatsSchema_{app_id}.bin"));
            let f = fs::File::open(bin).ok()?;
            let mut buf = Vec::new();
            f.take(MAX_VDF_BYTES + 1).read_to_end(&mut buf).ok()?;
            if buf.len() as u64 > MAX_VDF_BYTES {
                return None;
            }
            Some(parse_user_game_stats_schema_bin(&buf))
        })
        .unwrap_or_default();

    let mut items = Vec::with_capacity(schema.len() + earned.len());
    for s in schema {
        let rec = earned.remove(&s.api_name).unwrap_or_default();
        let icon_file = if rec.unlocked {
            s.icon.as_str()
        } else if !s.icon_gray.is_empty() {
            s.icon_gray.as_str()
        } else {
            s.icon.as_str()
        };
        let icon_data_url = clean_app_id
            .as_deref()
            .zip(steam_root.as_deref())
            .and_then(|(app_id, root)| resolve_steam_achievement_icon(root, app_id, icon_file));
        items.push(AchievementItem {
            api_name: s.api_name,
            display_name: s.display_name,
            description: s.description,
            icon_data_url,
            hidden: s.hidden,
            unlocked: rec.unlocked,
            earned_time: rec.earned_time,
            progress_cur: rec.progress_cur,
            progress_max: rec.progress_max,
        });
    }

    for (api_name, rec) in earned {
        items.push(AchievementItem {
            display_name: format_api_name_fallback(&api_name),
            api_name,
            description: String::new(),
            icon_data_url: None,
            hidden: false,
            unlocked: rec.unlocked,
            earned_time: rec.earned_time,
            progress_cur: rec.progress_cur,
            progress_max: rec.progress_max,
        });
    }

    items.sort_by(|a, b| {
        b.unlocked
            .cmp(&a.unlocked)
            .then_with(|| b.earned_time.unwrap_or(0).cmp(&a.earned_time.unwrap_or(0)))
            .then_with(|| {
                a.display_name
                    .to_ascii_lowercase()
                    .cmp(&b.display_name.to_ascii_lowercase())
            })
    });

    let unlocked_count = items.iter().filter(|i| i.unlocked).count();
    let total_count = items.len();
    GameAchievementsSnapshot {
        game_id: game_id.to_string(),
        steam_app_id: clean_app_id,
        total_count,
        unlocked_count,
        items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_cstr(buf: &mut Vec<u8>, s: &str) {
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
    }

    fn push_map_start(buf: &mut Vec<u8>, key: &str) {
        buf.push(0x00);
        push_cstr(buf, key);
    }

    fn push_str(buf: &mut Vec<u8>, key: &str, val: &str) {
        buf.push(0x01);
        push_cstr(buf, key);
        push_cstr(buf, val);
    }

    fn push_map_end(buf: &mut Vec<u8>) {
        buf.push(0x08);
    }

    #[test]
    fn parses_synthetic_steam_binary_vdf_schema() {
        let mut buf = Vec::new();
        push_map_start(&mut buf, "12345");
        push_map_start(&mut buf, "stats");
        push_map_start(&mut buf, "1");
        push_map_start(&mut buf, "bits");
        push_map_start(&mut buf, "0");
        push_str(&mut buf, "name", "ACH_FIRST_WIN");
        push_map_start(&mut buf, "display");
        push_map_start(&mut buf, "name");
        push_str(&mut buf, "english", "First Win");
        push_str(&mut buf, "russian", "Первая победа");
        push_map_end(&mut buf);
        push_map_start(&mut buf, "desc");
        push_str(&mut buf, "english", "Win one match");
        push_str(&mut buf, "russian", "Победите в одном матче");
        push_map_end(&mut buf);
        push_str(&mut buf, "icon", "win.jpg");
        push_str(&mut buf, "hidden", "1");
        push_map_end(&mut buf);
        push_map_end(&mut buf);
        push_map_end(&mut buf);
        push_map_end(&mut buf);
        push_map_end(&mut buf);
        push_map_end(&mut buf);
        push_map_end(&mut buf);

        let parsed = parse_user_game_stats_schema_bin(&buf);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].api_name, "ACH_FIRST_WIN");
        assert_eq!(parsed[0].display_name, "Первая победа");
        assert_eq!(parsed[0].description, "Победите в одном матче");
        assert_eq!(parsed[0].icon, "win.jpg");
        assert!(parsed[0].hidden);
    }

    #[test]
    fn formats_fallback_achievement_names() {
        assert_eq!(format_api_name_fallback("ACH_SECTORS_1"), "Sectors 1");
        assert_eq!(
            format_api_name_fallback("achievement_hello-world"),
            "Hello World"
        );
    }

    #[test]
    fn reads_earned_achievements_object_and_array_formats() {
        let root = std::env::temp_dir().join(format!("localmulti_ach_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let sub_a = root.join("gbe");
        let sub_b = root.join("arr");
        fs::create_dir_all(&sub_a).unwrap();
        fs::create_dir_all(&sub_b).unwrap();

        fs::write(
            sub_a.join("achievements.json"),
            r#"{"ACH_ONE":{"earned":true,"earned_time":1700000100,"progress":1,"max_progress":1}}"#,
        )
        .unwrap();
        fs::write(
            sub_b.join("achievements.json"),
            r#"[{"name":"ACH_TWO","earned":false,"progress":2,"max_progress":5}]"#,
        )
        .unwrap();

        let earned = read_earned_achievements(&root);
        assert_eq!(earned.len(), 2);
        assert!(earned["ACH_ONE"].unlocked);
        assert_eq!(earned["ACH_ONE"].earned_time, Some(1700000100));
        assert!(!earned["ACH_TWO"].unlocked);
        assert_eq!(earned["ACH_TWO"].progress_cur, Some(2));
        assert_eq!(earned["ACH_TWO"].progress_max, Some(5));

        let _ = fs::remove_dir_all(&root);
    }
}
