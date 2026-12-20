use crate::manifest::{is_valid_plugin_id, is_valid_semver, PluginPermission};
use serde::{Deserialize, Serialize};

pub const REGISTRY_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryPackage {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub sha256: String,
    #[serde(default)]
    pub signature_hex: Option<String>,
    pub mirrors: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<PluginPermission>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginRegistry {
    pub schema_version: u32,
    pub name: String,
    #[serde(default)]
    pub public_key_hex: Option<String>,
    #[serde(default)]
    pub packages: Vec<RegistryPackage>,
}

pub fn validate_registry_url(raw: &str, allow_loopback_http: bool) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
        return Err("Некорректный URL каталога плагинов".to_string());
    }
    if trimmed.starts_with("https://") {
        return Ok(trimmed.to_string());
    }
    if allow_loopback_http
        && (trimmed.starts_with("http://127.0.0.1:") || trimmed.starts_with("http://127.0.0.1/"))
    {
        return Ok(trimmed.to_string());
    }
    Err("URL каталога и зеркал плагинов должен использовать HTTPS".to_string())
}

pub fn parse_and_validate_registry(
    raw_json: &str,
    allow_loopback_http: bool,
) -> Result<PluginRegistry, String> {
    let reg: PluginRegistry =
        serde_json::from_str(raw_json).map_err(|e| format!("Ошибка разбора registry.json: {e}"))?;
    if reg.schema_version != REGISTRY_SCHEMA_VERSION {
        return Err(format!(
            "Неподдерживаемая schema_version каталога: {}",
            reg.schema_version
        ));
    }
    if reg.name.trim().is_empty() || reg.name.chars().count() > 80 {
        return Err("Поле name каталога должно содержать 1..80 символов".to_string());
    }
    if let Some(pk) = &reg.public_key_hex {
        let bytes = hex::decode(pk.trim())
            .map_err(|_| "Некорректный hex открытого ключа каталога".to_string())?;
        if bytes.len() != 32 {
            return Err("Открытый ключ каталога Ed25519 должен быть 32 байта".to_string());
        }
    }
    for pkg in &reg.packages {
        if !is_valid_plugin_id(&pkg.id) {
            return Err(format!("Некорректный id пакета в каталоге: '{}'", pkg.id));
        }
        if pkg.name.trim().is_empty() || pkg.name.chars().count() > 96 {
            return Err(format!("Поле name пакета '{}' некорректно", pkg.id));
        }
        if !is_valid_semver(&pkg.version) {
            return Err(format!(
                "Некорректная версия пакета '{}' в каталоге: '{}'",
                pkg.id, pkg.version
            ));
        }
        if pkg.sha256.len() != 64 || !pkg.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("Некорректный SHA-256 для пакета '{}'", pkg.id));
        }
        if let Some(sig) = &pkg.signature_hex {
            let s = sig.trim();
            if s.len() != 128 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!(
                    "Некорректная подпись Ed25519 для пакета '{}'",
                    pkg.id
                ));
            }
        } else if reg.public_key_hex.is_some() {
            return Err(format!(
                "Пакет '{}' в подписанном каталоге обязан иметь signature_hex",
                pkg.id
            ));
        }
        if pkg.mirrors.is_empty() {
            return Err(format!("Пакет '{}' не содержит ни одного зеркала", pkg.id));
        }
        for url in &pkg.mirrors {
            validate_registry_url(url, allow_loopback_http)?;
        }
    }
    Ok(reg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_registry_https_and_sha256() {
        let ok = serde_json::json!({
            "schema_version": 1,
            "name": "Community Mirror",
            "packages": [{
                "id": "com.example.theme",
                "name": "Theme",
                "version": "1.0.0",
                "sha256": "a".repeat(64),
                "mirrors": [
                    "https://github.com/example/plugin/releases/download/v1.0.0/theme.lmplugin",
                    "https://codeberg.org/example/plugin/releases/download/v1.0.0/theme.lmplugin"
                ]
            }]
        });
        assert!(parse_and_validate_registry(&ok.to_string(), false).is_ok());

        let bad_http = serde_json::json!({
            "schema_version": 1,
            "name": "Insecure",
            "packages": [{
                "id": "com.example.theme",
                "name": "Theme",
                "version": "1.0.0",
                "sha256": "a".repeat(64),
                "mirrors": ["http://example.org/theme.lmplugin"]
            }]
        });
        assert!(parse_and_validate_registry(&bad_http.to_string(), false).is_err());
    }
}
