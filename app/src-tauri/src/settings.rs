use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomPalette {
    pub bg: String,
    pub surface: String,
    pub border: String,
    pub text: String,
    pub accent: String,
    pub ok: String,
}

impl Default for CustomPalette {
    fn default() -> Self {
        Self {
            bg: "#0B0E14".to_string(),
            surface: "#131822".to_string(),
            border: "#232D42".to_string(),
            text: "#E6EAF0".to_string(),
            accent: "#3B82F6".to_string(),
            ok: "#22C55E".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LastSessionInfo {
    pub game_id: String,
    pub game_name: String,
    pub room_name: String,
    pub invite_code: String,
    pub porthole_code: Option<String>,
    pub direct_addr: Option<String>,
    pub role: String,
}

fn default_ui_mode() -> String {
    "simple".to_string()
}

fn default_theme_preset() -> String {
    "1A_electric_cobalt".to_string()
}

fn default_true() -> bool {
    true
}

fn default_host_transport() -> String {
    "iroh".to_string()
}

fn default_overlay_hotkey() -> String {
    "shift_tab_and_alt_l".to_string()
}

fn default_overlay_toast_corner() -> String {
    "bottom-right".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UiSettings {
    #[serde(default = "default_ui_mode")]
    pub ui_mode: String,
    #[serde(default = "default_theme_preset")]
    pub theme_preset: String,
    #[serde(default)]
    pub custom_palette: CustomPalette,
    #[serde(default = "default_true")]
    pub minimize_to_tray: bool,
    #[serde(default = "default_true")]
    pub check_updates_on_start: bool,
    #[serde(default)]
    pub last_session: Option<LastSessionInfo>,
    #[serde(default)]
    pub mod_profiles: BTreeMap<String, String>,
    #[serde(default)]
    pub custom_save_dirs: BTreeMap<String, String>,
    /// How the host shares a room: "iroh" (built-in P2P), "porthole" (external CLI), or "direct" (LAN/VPN).
    #[serde(default = "default_host_transport")]
    pub host_transport: String,
    /// Preferred adapter IPv4 for direct invites; empty or "0.0.0.0" means auto-pick.
    #[serde(default)]
    pub host_adapter_ip: String,
    /// Optional custom HTTPS iroh relay URLs (overrides default public relays when non-empty).
    #[serde(default)]
    pub tunnel_relay_urls: Vec<String>,
    /// Enables the external click-through Rust/Tauri overlay (replaces gbe_fork GPU overlay).
    #[serde(default = "default_true")]
    pub external_overlay_enabled: bool,
    /// Overlay toggle hotkey mode: "shift_tab_and_alt_l", "alt_l", or "shift_tab".
    #[serde(default = "default_overlay_hotkey")]
    pub overlay_hotkey: String,
    /// Corner for passive achievement/friend toast notifications.
    #[serde(default = "default_overlay_toast_corner")]
    pub overlay_toast_corner: String,
    /// Automatically backs up the active save directory when a launched game exits.
    #[serde(default = "default_true")]
    pub auto_backup_on_exit: bool,
    /// Automatically shares the updated save snapshot with room peers on host exit ("Эстафета мира").
    #[serde(default)]
    pub async_coop_relay: bool,
    /// User-supplied local cover images stored under `%LOCALAPPDATA%\LocalMulti\covers\`.
    #[serde(default)]
    pub custom_covers: BTreeMap<String, String>,
    /// Per-game bridge engine selection ("auto", "builtin_sw", "external_gbe", "builtin_eos", or "plugin:<id>").
    #[serde(default)]
    pub game_bridge_engines: BTreeMap<String, String>,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            ui_mode: default_ui_mode(),
            theme_preset: default_theme_preset(),
            custom_palette: CustomPalette::default(),
            minimize_to_tray: true,
            check_updates_on_start: true,
            last_session: None,
            mod_profiles: BTreeMap::new(),
            custom_save_dirs: BTreeMap::new(),
            host_transport: default_host_transport(),
            host_adapter_ip: String::new(),
            tunnel_relay_urls: Vec::new(),
            external_overlay_enabled: true,
            overlay_hotkey: default_overlay_hotkey(),
            overlay_toast_corner: default_overlay_toast_corner(),
            auto_backup_on_exit: true,
            async_coop_relay: false,
            custom_covers: BTreeMap::new(),
            game_bridge_engines: BTreeMap::new(),
        }
    }
}

/// Validates and normalizes a `#RRGGBB` hexadecimal color string.
pub fn sanitize_hex_color(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "Некорректный цвет '{raw}' — ожидается формат #RRGGBB"
        ));
    }
    Ok(format!("#{}", hex.to_ascii_uppercase()))
}

impl CustomPalette {
    /// Returns a validated palette where every field conforms to `#RRGGBB`.
    pub fn validated(&self) -> Result<Self, String> {
        Ok(Self {
            bg: sanitize_hex_color(&self.bg)?,
            surface: sanitize_hex_color(&self.surface)?,
            border: sanitize_hex_color(&self.border)?,
            text: sanitize_hex_color(&self.text)?,
            accent: sanitize_hex_color(&self.accent)?,
            ok: sanitize_hex_color(&self.ok)?,
        })
    }
}

impl UiSettings {
    /// Normalizes and validates user settings before persistence.
    pub fn normalized(mut self) -> Result<Self, String> {
        self.ui_mode = match self.ui_mode.as_str() {
            "simple" | "pro" => self.ui_mode,
            _ => default_ui_mode(),
        };
        self.theme_preset = match self.theme_preset.as_str() {
            "1A_electric_cobalt" | "1B_cyber_cyan" | "1C_signal_amber" | "custom" => {
                self.theme_preset
            }
            other
                if other.strip_prefix("plugin:").is_some_and(|id| {
                    !id.is_empty()
                        && id.len() <= 80
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                }) =>
            {
                self.theme_preset
            }
            _ => default_theme_preset(),
        };
        self.custom_palette = self.custom_palette.validated()?;

        self.host_transport = match self.host_transport.as_str() {
            "porthole" | "direct" => self.host_transport.clone(),
            _ => default_host_transport(),
        };
        // Older builds stored a concrete adapter IP or "0.0.0.0" (auto) in
        // hostAdapterIp. Those values all mean "direct" now — runtime picks
        // Radmin/virtual LAN first, then private LAN.
        let legacy_ip = self.host_adapter_ip.trim().to_string();
        let legacy_looks_direct = !legacy_ip.is_empty()
            && (legacy_ip == "0.0.0.0" || legacy_ip.parse::<std::net::Ipv4Addr>().is_ok());
        if legacy_looks_direct && self.host_transport == "porthole" {
            self.host_transport = "direct".to_string();
        }
        self.host_adapter_ip = String::new();

        let mut clean_profiles = BTreeMap::new();
        for (k, v) in self.mod_profiles {
            if !k.trim().is_empty() && (v == "vanilla" || v == "coop") {
                clean_profiles.insert(k, v);
            }
        }
        self.mod_profiles = clean_profiles;

        let mut clean_save_dirs = BTreeMap::new();
        for (k, v) in self.custom_save_dirs {
            let trimmed = v.trim();
            if !k.trim().is_empty() && !trimmed.is_empty() {
                clean_save_dirs.insert(k, trimmed.to_string());
            }
        }
        self.custom_save_dirs = clean_save_dirs;

        self.tunnel_relay_urls = self
            .tunnel_relay_urls
            .into_iter()
            .filter_map(|u| {
                let t = u.trim().to_string();
                if t.starts_with("https://")
                    && t.len() <= 256
                    && !t.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    Some(t)
                } else {
                    None
                }
            })
            .take(8)
            .collect();

        self.overlay_hotkey = match self.overlay_hotkey.as_str() {
            "shift_tab_and_alt_l" | "alt_l" | "shift_tab" => self.overlay_hotkey,
            _ => default_overlay_hotkey(),
        };
        self.overlay_toast_corner = match self.overlay_toast_corner.as_str() {
            "bottom-right" | "top-right" | "bottom-left" | "top-left" => self.overlay_toast_corner,
            _ => default_overlay_toast_corner(),
        };
        let mut clean_covers = BTreeMap::new();
        for (k, v) in self.custom_covers {
            let trimmed = v.trim();
            if !k.trim().is_empty() && !trimmed.is_empty() {
                clean_covers.insert(k, trimmed.to_string());
            }
        }
        self.custom_covers = clean_covers;
        if let Some(ref mut ls) = self.last_session {
            ls.game_id = localmulti_protocol::sanitize_text(&ls.game_id, 128);
            ls.game_name = localmulti_protocol::sanitize_text(&ls.game_name, 96);
            ls.room_name = localmulti_protocol::sanitize_text(&ls.room_name, 64);
            ls.invite_code = localmulti_protocol::sanitize_text(&ls.invite_code, 4096);
            ls.porthole_code = ls.porthole_code.take().and_then(|c| {
                let t = c.trim().to_string();
                if !t.is_empty()
                    && t.len() <= 128
                    && !t.starts_with('-')
                    && !t.chars().any(|ch| ch.is_whitespace() || ch.is_control())
                {
                    Some(t)
                } else {
                    None
                }
            });
            ls.direct_addr = ls.direct_addr.take().and_then(|a| {
                let t = a.trim();
                t.parse::<std::net::SocketAddr>()
                    .ok()
                    .filter(|sa| sa.port() >= 1024)
                    .map(|sa| sa.to_string())
            });
            ls.role = if ls.role == "hosting" {
                "hosting".to_string()
            } else {
                "joined".to_string()
            };
        }
        self.game_bridge_engines.retain(|gid, eng| {
            let valid_gid = !gid.is_empty() && gid.len() <= 64;
            let e = eng.trim();
            valid_gid
                && (matches!(e, "auto" | "builtin_sw" | "external_gbe" | "builtin_eos")
                    || e.starts_with("plugin:"))
        });
        Ok(self)
    }
}

/// Encodes a palette into a compact shareable string `LM-THEME:...`.
pub fn encode_palette_code(palette: &CustomPalette) -> Result<String, String> {
    let valid = palette.validated()?;
    let strip = |c: &str| c.trim_start_matches('#').to_ascii_uppercase();
    Ok(format!(
        "LM-THEME:{}-{}-{}-{}-{}-{}",
        strip(&valid.bg),
        strip(&valid.surface),
        strip(&valid.border),
        strip(&valid.text),
        strip(&valid.accent),
        strip(&valid.ok),
    ))
}

/// Decodes an `LM-THEME:RRGGBB-...` string back into a validated palette.
pub fn decode_palette_code(raw: &str) -> Result<CustomPalette, String> {
    let trimmed = raw.trim();
    let body = trimmed
        .strip_prefix("LM-THEME:")
        .or_else(|| trimmed.strip_prefix("lm-theme:"))
        .ok_or_else(|| "Код палитры должен начинаться с LM-THEME:".to_string())?;
    let parts: Vec<&str> = body.split('-').collect();
    if parts.len() != 6 {
        return Err("Ожидалось 6 цветов в коде палитры".to_string());
    }
    let palette = CustomPalette {
        bg: sanitize_hex_color(parts[0])?,
        surface: sanitize_hex_color(parts[1])?,
        border: sanitize_hex_color(parts[2])?,
        text: sanitize_hex_color(parts[3])?,
        accent: sanitize_hex_color(parts[4])?,
        ok: sanitize_hex_color(parts[5])?,
    };
    Ok(palette)
}

fn settings_file_path(data_root: &Path) -> PathBuf {
    data_root.join("ui-settings.json")
}

/// Loads UI settings from disk, falling back to safe defaults if missing or unreadable.
pub fn load_ui_settings(data_root: &Path) -> UiSettings {
    let path = settings_file_path(data_root);
    let Ok(raw) = fs::read_to_string(&path) else {
        return UiSettings::default();
    };
    serde_json::from_str::<UiSettings>(&raw)
        .ok()
        .and_then(|s| s.normalized().ok())
        .unwrap_or_default()
}

/// Atomically persists validated UI settings to `ui-settings.json`.
pub fn save_ui_settings(data_root: &Path, settings: UiSettings) -> Result<UiSettings, String> {
    use std::io::{ErrorKind, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    static SETTINGS_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    let clean = settings.normalized()?;
    fs::create_dir_all(data_root).map_err(|e| format!("Не удалось создать папку настроек: {e}"))?;
    let target = settings_file_path(data_root);
    let seq = SETTINGS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = data_root.join(format!("ui-settings.json.tmp.{}.{seq}", std::process::id()));
    let json = serde_json::to_string_pretty(&clean)
        .map_err(|e| format!("Ошибка сериализации настроек: {e}"))?;
    {
        let mut f = fs::File::create(&tmp).map_err(|e| format!("Ошибка создания настроек: {e}"))?;
        f.write_all(json.as_bytes())
            .map_err(|e| format!("Ошибка записи настроек: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("Ошибка sync_all настроек: {e}"))?;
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
        "Ошибка сохранения настроек: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "неизвестная ошибка".to_string())
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("localmulti_settings_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validates_hex_and_palette_roundtrip() {
        assert_eq!(sanitize_hex_color("#3b82f6").unwrap(), "#3B82F6");
        assert_eq!(sanitize_hex_color("22c55e").unwrap(), "#22C55E");
        assert!(sanitize_hex_color("#XYZ123").is_err());
        assert!(sanitize_hex_color("#12345").is_err());

        let palette = CustomPalette {
            bg: "#10141c".to_string(),
            surface: "#18202c".to_string(),
            border: "#2a3548".to_string(),
            text: "#f0f4f8".to_string(),
            accent: "#06b6d4".to_string(),
            ok: "#10b981".to_string(),
        };
        let code = encode_palette_code(&palette).unwrap();
        assert_eq!(code, "LM-THEME:10141C-18202C-2A3548-F0F4F8-06B6D4-10B981");
        let decoded = decode_palette_code(&code).unwrap();
        assert_eq!(decoded, palette.validated().unwrap());
        assert!(decode_palette_code("INVALID:111111").is_err());
    }

    #[test]
    fn atomic_settings_save_and_load_roundtrip() {
        let root = temp_root("roundtrip");
        let mut s = UiSettings {
            ui_mode: "pro".to_string(),
            theme_preset: "custom".to_string(),
            minimize_to_tray: false,
            ..Default::default()
        };
        s.mod_profiles
            .insert("game-1".to_string(), "vanilla".to_string());

        let saved = save_ui_settings(&root, s).unwrap();
        let loaded = load_ui_settings(&root);
        assert_eq!(saved, loaded);
        assert_eq!(loaded.ui_mode, "pro");
        assert!(!loaded.minimize_to_tray);
        assert_eq!(
            loaded.mod_profiles.get("game-1").map(String::as_str),
            Some("vanilla")
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_settings_without_transport_fields_load() {
        let root = temp_root("legacy_transport");
        let path = settings_file_path(&root);
        fs::write(
            &path,
            r#"{"uiMode":"simple","themePreset":"1A_electric_cobalt"}"#,
        )
        .unwrap();
        let loaded = load_ui_settings(&root);
        assert_eq!(loaded.host_transport, "iroh");
        assert!(loaded.host_adapter_ip.is_empty());
        assert!(loaded.external_overlay_enabled);
        assert_eq!(loaded.overlay_hotkey, "shift_tab_and_alt_l");
        assert_eq!(loaded.overlay_toast_corner, "bottom-right");
        assert!(loaded.auto_backup_on_exit);
        assert!(!loaded.async_coop_relay);
        assert!(loaded.custom_covers.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn preserves_long_v2_iroh_invite_in_last_session() {
        let root = temp_root("long_invite");
        let long_code = format!("LM-{}", "A".repeat(2500));
        let s = UiSettings {
            last_session: Some(LastSessionInfo {
                game_id: "g1".to_string(),
                game_name: "Echo Mates".to_string(),
                room_name: "Room".to_string(),
                invite_code: long_code.clone(),
                porthole_code: None,
                direct_addr: Some("192.168.1.10:47821".to_string()),
                role: "joined".to_string(),
            }),
            tunnel_relay_urls: vec![
                "https://relay.example.com".to_string(),
                "http://insecure.example.com".to_string(),
            ],
            ..Default::default()
        };
        let saved = save_ui_settings(&root, s).unwrap();
        assert_eq!(saved.last_session.unwrap().invite_code, long_code);
        assert_eq!(
            saved.tunnel_relay_urls,
            vec!["https://relay.example.com".to_string()]
        );
        let _ = fs::remove_dir_all(&root);
    }
}
