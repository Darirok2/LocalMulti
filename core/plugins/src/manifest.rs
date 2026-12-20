use serde::{Deserialize, Serialize};

pub const PLUGIN_API_VERSION: u32 = 1;

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PluginKind {
    GameRecipe,
    Theme,
    Locale,
    UiExtension,
    TunnelProvider,
    BridgeProvider,
    LaunchHook,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PluginPermission {
    #[serde(rename = "ui.theme")]
    UiTheme,
    #[serde(rename = "ui.locale")]
    UiLocale,
    #[serde(rename = "game.recipe")]
    GameRecipe,
    #[serde(rename = "ui.slots")]
    UiSlots,
    #[serde(rename = "plugin.storage")]
    PluginStorage,
    #[serde(rename = "bridge.provider")]
    BridgeProvider,
    #[serde(rename = "process.spawn")]
    ProcessSpawn,
    #[serde(rename = "network.local")]
    NetworkLocal,
    #[serde(rename = "network.internet")]
    NetworkInternet,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum PermissionRisk {
    Green,
    Low,
    Medium,
    Elevated,
    High,
}

impl PluginPermission {
    pub fn risk(self) -> PermissionRisk {
        match self {
            Self::UiTheme | Self::UiLocale | Self::GameRecipe => PermissionRisk::Green,
            Self::UiSlots | Self::PluginStorage => PermissionRisk::Low,
            Self::BridgeProvider => PermissionRisk::Medium,
            Self::ProcessSpawn | Self::NetworkLocal => PermissionRisk::Elevated,
            Self::NetworkInternet => PermissionRisk::High,
        }
    }

    pub fn requires_consent(self) -> bool {
        matches!(self.risk(), PermissionRisk::Elevated | PermissionRisk::High)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::UiTheme => "ui.theme",
            Self::UiLocale => "ui.locale",
            Self::GameRecipe => "game.recipe",
            Self::UiSlots => "ui.slots",
            Self::PluginStorage => "plugin.storage",
            Self::BridgeProvider => "bridge.provider",
            Self::ProcessSpawn => "process.spawn",
            Self::NetworkLocal => "network.local",
            Self::NetworkInternet => "network.internet",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PluginContributions {
    pub recipes: Vec<String>,
    pub themes: Vec<String>,
    pub locales: Vec<String>,
    pub ui_slots: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginEntrypoint {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub protocol: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginManifest {
    pub api_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub min_launcher_version: Option<String>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub kinds: Vec<PluginKind>,
    #[serde(default)]
    pub permissions: Vec<PluginPermission>,
    #[serde(default)]
    pub contributions: PluginContributions,
    #[serde(default)]
    pub entrypoint: Option<PluginEntrypoint>,
}

impl PluginManifest {
    pub fn max_risk(&self) -> PermissionRisk {
        self.permissions
            .iter()
            .map(|p| p.risk())
            .max()
            .unwrap_or(PermissionRisk::Green)
    }

    pub fn requires_consent(&self) -> bool {
        self.permissions.iter().any(|p| p.requires_consent())
    }
}

pub fn is_valid_plugin_id(id: &str) -> bool {
    if id.len() < 3 || id.len() > 64 {
        return false;
    }
    if id.starts_with('.') || id.ends_with('.') || id.contains("..") {
        return false;
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let stem = id.split('.').next().unwrap_or(id);
    !WINDOWS_RESERVED_NAMES.contains(&stem)
}

pub fn is_valid_semver(raw: &str) -> bool {
    let core = raw.split(['-', '+']).next().unwrap_or(raw);
    let mut parts = core.split('.');
    let (Some(maj), Some(min), Some(pat), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    [maj, min, pat]
        .iter()
        .all(|p| !p.is_empty() && p.len() <= 8 && p.bytes().all(|b| b.is_ascii_digit()))
}

pub fn is_safe_relative_asset_path(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 240 {
        return false;
    }
    if raw.starts_with('/') || raw.starts_with('\\') || raw.contains(':') {
        return false;
    }
    if raw.chars().any(char::is_control) {
        return false;
    }
    for seg in raw.split(['/', '\\']) {
        if seg.is_empty() || seg == "." || seg == ".." {
            return false;
        }
        let stem = seg.split('.').next().unwrap_or(seg).to_ascii_lowercase();
        if WINDOWS_RESERVED_NAMES.contains(&stem.as_str()) {
            return false;
        }
    }
    true
}

pub fn validate_manifest(m: &PluginManifest) -> Result<(), String> {
    if m.api_version != PLUGIN_API_VERSION {
        return Err(format!(
            "Неподдерживаемая версия API плагина: {} (ожидается {})",
            m.api_version, PLUGIN_API_VERSION
        ));
    }
    if !is_valid_plugin_id(&m.id) {
        return Err(format!(
            "Некорректный id плагина '{}' (допустимы a-z, 0-9, '.', '_', '-', длина 3..64)",
            m.id
        ));
    }
    if m.name.trim().is_empty() || m.name.chars().count() > 96 {
        return Err("Поле name плагина должно содержать 1..96 символов".to_string());
    }
    if !is_valid_semver(&m.version) {
        return Err(format!(
            "Некорректная версия плагина '{}' (ожидается semver X.Y.Z)",
            m.version
        ));
    }
    if let Some(min_v) = m.min_launcher_version.as_deref() {
        if !is_valid_semver(min_v) {
            return Err(format!("Некорректный min_launcher_version '{min_v}'"));
        }
    }
    if let Some(repo) = m.repository.as_deref() {
        if !repo.is_empty() && !repo.starts_with("https://") {
            return Err("Поле repository должно использовать https://".to_string());
        }
    }
    for path in m
        .contributions
        .recipes
        .iter()
        .chain(m.contributions.themes.iter())
        .chain(m.contributions.locales.iter())
    {
        if !is_safe_relative_asset_path(path) {
            return Err(format!(
                "Небезопасный относительный путь в манифесте: '{path}'"
            ));
        }
    }
    for slot in &m.contributions.ui_slots {
        if !crate::ui_nodes::is_allowed_ui_slot(slot) {
            return Err(format!("Неизвестный UI-слот в манифесте: '{slot}'"));
        }
    }
    if let Some(ep) = &m.entrypoint {
        let cmd = ep.command.trim();
        if cmd.is_empty() {
            return Err("entrypoint.command не может быть пустым".to_string());
        }
        if cmd.contains("..") || cmd.starts_with(r"\\") || cmd.chars().any(char::is_control) {
            return Err("entrypoint.command содержит запрещённые символы или UNC-путь".to_string());
        }
        let cmd_low = cmd.to_ascii_lowercase();
        if cmd_low == "powershell.exe" || cmd_low == "powershell" {
            let mut has_safe_file = false;
            let mut i = 0;
            while i < ep.args.len() {
                let a = ep.args[i].trim();
                let a_low = a.to_ascii_lowercase();
                if a.chars().any(char::is_control) || a.starts_with(r"\\") {
                    return Err("Небезопасный аргумент PowerShell в entrypoint.args".to_string());
                }
                if matches!(
                    a_low.as_str(),
                    "-command" | "-c" | "-encodedcommand" | "-enc" | "-e"
                ) {
                    return Err("Флаги -Command/-EncodedCommand в плагинах запрещены".to_string());
                }
                if a_low == "-file" {
                    let target = ep.args.get(i + 1).ok_or_else(|| {
                        "После -File ожидается путь к скрипту bin/*.ps1".to_string()
                    })?;
                    let norm = target.replace('\\', "/");
                    if !is_safe_relative_asset_path(&norm)
                        || !norm.starts_with("bin/")
                        || !norm.to_ascii_lowercase().ends_with(".ps1")
                    {
                        return Err(format!(
                            "Скрипт плагина должен лежать в bin/*.ps1 (получено '{target}')"
                        ));
                    }
                    has_safe_file = true;
                    i += 2;
                    continue;
                }
                i += 1;
            }
            if !has_safe_file {
                return Err(
                    "PowerShell-воркер обязан запускать только локальный скрипт -File bin/*.ps1"
                        .to_string(),
                );
            }
        } else {
            let norm = cmd.replace('\\', "/");
            if !is_safe_relative_asset_path(&norm)
                || !norm.starts_with("bin/")
                || norm.to_ascii_lowercase().ends_with(".bat")
                || norm.to_ascii_lowercase().ends_with(".cmd")
            {
                return Err(format!(
                    "entrypoint.command должен быть относительным исполняемым файлом в bin/ (получено '{cmd}')"
                ));
            }
            if ep.args.iter().any(|a| a.chars().any(char::is_control)) {
                return Err("Недопустимые управляющие символы в entrypoint.args".to_string());
            }
        }
        if !m.permissions.contains(&PluginPermission::ProcessSpawn) {
            return Err("Плагин с entrypoint обязан объявить право 'process.spawn'".to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_good_and_bad_manifests() {
        let ok = PluginManifest {
            api_version: 1,
            id: "com.example.pack-1".to_string(),
            name: "Example Pack".to_string(),
            version: "1.2.3".to_string(),
            min_launcher_version: Some("0.8.0".to_string()),
            author: "Community".to_string(),
            license: Some("MIT".to_string()),
            description: "Recipe and theme".to_string(),
            repository: Some("https://example.org/pack".to_string()),
            kinds: vec![PluginKind::GameRecipe, PluginKind::Theme],
            permissions: vec![PluginPermission::GameRecipe, PluginPermission::UiTheme],
            contributions: PluginContributions {
                recipes: vec!["recipe.json".to_string()],
                themes: vec!["theme.json".to_string()],
                locales: vec![],
                ui_slots: vec!["game.actions".to_string()],
            },
            entrypoint: None,
        };
        assert!(validate_manifest(&ok).is_ok());
        assert!(!ok.requires_consent());

        let mut bad_id = ok.clone();
        bad_id.id = "../escape".to_string();
        assert!(validate_manifest(&bad_id).is_err());

        let mut bad_reserved = ok.clone();
        bad_reserved.id = "con.test".to_string();
        assert!(validate_manifest(&bad_reserved).is_err());

        let mut bad_ep = ok.clone();
        bad_ep.entrypoint = Some(PluginEntrypoint {
            command: "bin/worker.exe".to_string(),
            args: vec![],
            protocol: Some("jsonrpc2".to_string()),
        });
        assert!(validate_manifest(&bad_ep).is_err());
        bad_ep.permissions.push(PluginPermission::ProcessSpawn);
        assert!(validate_manifest(&bad_ep).is_ok());
        assert!(bad_ep.requires_consent());
    }
}
