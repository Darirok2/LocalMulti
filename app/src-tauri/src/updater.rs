//! One-click self-update checker, SHA-256 verifier, and silent installer launcher.

use crate::http_client;
use crate::steam_bridge::{self, GITHUB_MIRROR_PREFIXES};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::Command;

const GITHUB_RELEASES_API: &str =
    "https://api.github.com/repos/Darirok2/LocalMulti/releases/latest";
const GITHUB_REPO_PREFIX: &str = "https://github.com/Darirok2/LocalMulti/";
const MAX_CHECKSUMS_BYTES: usize = 64 * 1024;
const MAX_SETUP_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub release_url: Option<String>,
    pub setup_asset_name: Option<String>,
    pub setup_download_url: Option<String>,
    pub checksums_download_url: Option<String>,
    pub can_auto_update: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgressEvent {
    pub stage: String,
    pub percent: u8,
    pub detail: String,
}

fn parse_semver_triplet(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let mut parts = trimmed.split(['.', '-', '+']);
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    Some((major, minor, patch))
}

fn is_setup_asset_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("localmulti-setup-")
        && lower.ends_with(".exe")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.chars().any(char::is_control)
}

fn is_checksums_asset_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("SHA256SUMS.txt")
}

/// Validates that a release asset URL uses HTTPS and points only to official
/// GitHub release downloads for this repository (no traversal, query, or fragment).
pub fn validate_release_asset_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        || trimmed.contains("..")
        || trimmed.to_ascii_lowercase().contains("%2e")
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        return Err("URL файла обновления содержит недопустимые символы".to_string());
    }
    if !trimmed.starts_with("https://") {
        return Err("Для загрузки обновлений разрешён только HTTPS".to_string());
    }
    let dl_prefix = format!("{GITHUB_REPO_PREFIX}releases/download/");
    let matched_rest = trimmed.strip_prefix(&dl_prefix).or_else(|| {
        GITHUB_MIRROR_PREFIXES
            .iter()
            .find_map(|p| trimmed.strip_prefix(&format!("{p}{dl_prefix}")))
    });
    if let Some(rest) = matched_rest {
        let mut parts = rest.split('/');
        let tag = parts.next().unwrap_or("");
        let file = parts.next().unwrap_or("");
        if !tag.is_empty()
            && !file.is_empty()
            && parts.next().is_none()
            && (is_setup_asset_name(file) || is_checksums_asset_name(file))
        {
            return Ok(());
        }
    }
    Err("Недопустимый источник файла обновления".to_string())
}

/// Parses `SHA256SUMS.txt` (handles UTF-8 BOM, CRLF, binary `*` prefix) and returns
/// the lowercase 64-char hex digest matching `filename` (case-insensitive).
pub fn parse_sha256sums(raw: &str, filename: &str) -> Option<String> {
    let target = filename.trim();
    if target.is_empty() {
        return None;
    }
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut split = trimmed.splitn(2, |c: char| c.is_ascii_whitespace());
        let hash = split.next()?.trim();
        let rest = split.next()?.trim();
        let entry_name = rest.strip_prefix('*').unwrap_or(rest).trim();
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if entry_name.eq_ignore_ascii_case(target) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Computes the lowercase hex SHA-256 digest of a local file.
pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|e| format!("Не удалось открыть {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Ошибка чтения {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

fn pick_update_assets(
    assets: &[(String, String)],
) -> (Option<String>, Option<String>, Option<String>) {
    let mut setup_name = None;
    let mut setup_url = None;
    let mut checksums_url = None;

    for (name, url) in assets {
        if validate_release_asset_url(url).is_err() {
            continue;
        }
        if setup_url.is_none() && is_setup_asset_name(name) {
            setup_name = Some(name.clone());
            setup_url = Some(url.clone());
        } else if checksums_url.is_none() && is_checksums_asset_name(name) {
            checksums_url = Some(url.clone());
        }
    }
    (setup_name, setup_url, checksums_url)
}

struct FetchedRelease {
    tag: String,
    release_url: Option<String>,
    assets: Vec<(String, String)>,
}

/// Checks GitHub Releases for a newer LocalMulti version (HTML web release first, API fallback).
pub fn check_latest_update(current_version: &str) -> UpdateCheckResult {
    let current = current_version.to_string();
    let fetched = (|| -> Result<FetchedRelease, String> {
        match steam_bridge::fetch_github_release_via_web("Darirok2/LocalMulti") {
            Ok(web_rel) => {
                let assets = web_rel
                    .assets
                    .into_iter()
                    .map(|a| (a.name, a.download_url))
                    .collect();
                Ok(FetchedRelease {
                    tag: web_rel.tag_name,
                    release_url: Some(web_rel.html_url),
                    assets,
                })
            }
            Err(_) => {
                let bytes = http_client::https_get_bytes(
                    GITHUB_RELEASES_API,
                    256 * 1024,
                    Some("application/vnd.github+json"),
                )?;
                let json: serde_json::Value = serde_json::from_slice(&bytes)
                    .map_err(|e| format!("Некорректный JSON ответа: {e}"))?;
                let api_tag = json
                    .get("tag_name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "В ответе GitHub отсутствует tag_name".to_string())?
                    .to_string();
                let api_url = json
                    .get("html_url")
                    .and_then(|v| v.as_str())
                    .filter(|u| u.starts_with(GITHUB_REPO_PREFIX))
                    .map(|s| s.to_string());
                let mut assets = Vec::new();
                if let Some(arr) = json.get("assets").and_then(|v| v.as_array()) {
                    for item in arr {
                        if let (Some(name), Some(dl)) = (
                            item.get("name").and_then(|v| v.as_str()),
                            item.get("browser_download_url").and_then(|v| v.as_str()),
                        ) {
                            assets.push((name.to_string(), dl.to_string()));
                        }
                    }
                }
                Ok(FetchedRelease {
                    tag: api_tag,
                    release_url: api_url,
                    assets,
                })
            }
        }
    })();

    match fetched {
        Ok(rel) => {
            let latest_num = parse_semver_triplet(&rel.tag);
            let cur_num = parse_semver_triplet(&current);
            let update_available = match (latest_num, cur_num) {
                (Some(l), Some(c)) => l > c,
                _ => false,
            };
            let (setup_asset_name, setup_download_url, checksums_download_url) =
                pick_update_assets(&rel.assets);
            let can_auto_update = update_available
                && setup_download_url.is_some()
                && checksums_download_url.is_some();
            UpdateCheckResult {
                current_version: current,
                latest_version: Some(rel.tag.trim_start_matches(['v', 'V']).to_string()),
                update_available,
                release_url: rel.release_url,
                setup_asset_name,
                setup_download_url,
                checksums_download_url,
                can_auto_update,
                error: None,
            }
        }
        Err(err) => UpdateCheckResult {
            current_version: current,
            latest_version: None,
            update_available: false,
            release_url: None,
            setup_asset_name: None,
            setup_download_url: None,
            checksums_download_url: None,
            can_auto_update: false,
            error: Some(err),
        },
    }
}

fn fetch_text_with_mirrors(url: &str, max_bytes: usize) -> Result<String, String> {
    let mut last_err = match http_client::https_get_bytes(url, max_bytes, Some("text/plain")) {
        Ok(b) => return Ok(String::from_utf8_lossy(&b).into_owned()),
        Err(e) => e,
    };
    if url.starts_with(GITHUB_REPO_PREFIX) {
        for prefix in GITHUB_MIRROR_PREFIXES {
            let mirrored = format!("{prefix}{url}");
            match http_client::https_get_bytes(&mirrored, max_bytes, Some("text/plain")) {
                Ok(b) => return Ok(String::from_utf8_lossy(&b).into_owned()),
                Err(e) => last_err = e,
            }
        }
    }
    Err(last_err)
}

fn download_file_with_mirrors<F: FnMut(u64, Option<u64>)>(
    url: &str,
    dst: &Path,
    max_bytes: usize,
    mut on_progress: F,
) -> Result<u64, String> {
    let mut last_err = match http_client::https_download_to_file_with_progress(
        url,
        dst,
        max_bytes,
        &mut on_progress,
    ) {
        Ok(n) => return Ok(n),
        Err(e) => e,
    };
    if url.starts_with(GITHUB_REPO_PREFIX) {
        for prefix in GITHUB_MIRROR_PREFIXES {
            let mirrored = format!("{prefix}{url}");
            match http_client::https_download_to_file_with_progress(
                &mirrored,
                dst,
                max_bytes,
                &mut on_progress,
            ) {
                Ok(n) => return Ok(n),
                Err(e) => last_err = e,
            }
        }
    }
    Err(last_err)
}

/// Downloads `setup_name` + `SHA256SUMS.txt`, strictly verifies the SHA-256 checksum,
/// and spawns the setup executable with `--silent-install <target_install_dir> --relaunch`.
pub fn download_verify_and_launch_update<F: FnMut(UpdateProgressEvent)>(
    setup_url: &str,
    setup_name: &str,
    checksums_url: &str,
    updates_dir: &Path,
    target_install_dir: &Path,
    mut on_progress: F,
) -> Result<String, String> {
    validate_release_asset_url(setup_url)?;
    validate_release_asset_url(checksums_url)?;
    if !is_setup_asset_name(setup_name) {
        return Err("Некорректное имя файла установщика обновления".to_string());
    }
    fs::create_dir_all(updates_dir)
        .map_err(|e| format!("Не удалось создать папку обновлений: {e}"))?;

    on_progress(UpdateProgressEvent {
        stage: "checksums".to_string(),
        percent: 5,
        detail: "Загрузка контрольных сумм SHA256SUMS.txt…".to_string(),
    });
    let sums_text = fetch_text_with_mirrors(checksums_url, MAX_CHECKSUMS_BYTES)?;
    let expected_sha = parse_sha256sums(&sums_text, setup_name)
        .ok_or_else(|| format!("В SHA256SUMS.txt не найдена контрольная сумма для {setup_name}"))?;

    let setup_path = updates_dir.join(setup_name);
    on_progress(UpdateProgressEvent {
        stage: "download".to_string(),
        percent: 10,
        detail: format!("Загрузка {setup_name}…"),
    });
    download_file_with_mirrors(setup_url, &setup_path, MAX_SETUP_BYTES, |read, total| {
        let pct = match total {
            Some(t) if t > 0 => (10 + (read.saturating_mul(75) / t)).min(85) as u8,
            _ => 45,
        };
        let detail = match total {
            Some(t) if t > 0 => format!(
                "Загрузка {setup_name}: {:.1} / {:.1} МБ",
                read as f64 / (1024.0 * 1024.0),
                t as f64 / (1024.0 * 1024.0)
            ),
            _ => format!(
                "Загрузка {setup_name}: {:.1} МБ",
                read as f64 / (1024.0 * 1024.0)
            ),
        };
        on_progress(UpdateProgressEvent {
            stage: "download".to_string(),
            percent: pct,
            detail,
        });
    })?;

    on_progress(UpdateProgressEvent {
        stage: "verify".to_string(),
        percent: 90,
        detail: "Проверка контрольной суммы SHA-256…".to_string(),
    });
    let actual_sha = sha256_file_hex(&setup_path)?;
    if !actual_sha.eq_ignore_ascii_case(&expected_sha) {
        let _ = fs::remove_file(&setup_path);
        return Err(
            "Контрольная сумма SHA-256 скачанного обновления не совпадает — файл удалён."
                .to_string(),
        );
    }

    on_progress(UpdateProgressEvent {
        stage: "launch".to_string(),
        percent: 100,
        detail: "Проверка пройдена. Запуск тихого обновления…".to_string(),
    });

    Command::new(&setup_path)
        .args([
            "--silent-install",
            target_install_dir.to_string_lossy().as_ref(),
            "--relaunch",
        ])
        .spawn()
        .map_err(|e| format!("Не удалось запустить установщик обновления: {e}"))?;

    Ok(format!(
        "Обновление {setup_name} проверено (SHA-256 OK) и запущено. LocalMulti перезапустится автоматически."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sha256sums_formats_strictly() {
        let sample = "\u{feff}# comment\r\n\
            0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef *LocalMulti-Setup-v0.5.4-win64.exe\r\n\
            abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789  LocalMulti-Portable-v0.5.4-win64.zip\n\
            short  bad.exe\n";
        assert_eq!(
            parse_sha256sums(sample, "localmulti-setup-v0.5.4-win64.exe").as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(parse_sha256sums(sample, "missing.exe"), None);
        assert_eq!(parse_sha256sums(sample, "bad.exe"), None);
    }

    #[test]
    fn validates_release_asset_urls() {
        assert!(validate_release_asset_url(
            "https://github.com/Darirok2/LocalMulti/releases/download/v0.5.4/LocalMulti-Setup-v0.5.4-win64.exe"
        )
        .is_ok());
        assert!(validate_release_asset_url(
            "https://gh-proxy.com/https://github.com/Darirok2/LocalMulti/releases/download/v0.5.4/SHA256SUMS.txt"
        )
        .is_ok());
        assert!(validate_release_asset_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123"
        )
        .is_err());
        assert!(validate_release_asset_url(
            "https://github.com/Darirok2/LocalMulti/releases/download/v0.5.4/../evil.exe"
        )
        .is_err());
        assert!(validate_release_asset_url(
            "http://github.com/Darirok2/LocalMulti/releases/download/v0.5.4/a.exe"
        )
        .is_err());
        assert!(validate_release_asset_url("https://example.com/evil.exe").is_err());
    }

    #[test]
    fn computes_sha256_file_hex_correctly() {
        let dir = std::env::temp_dir().join(format!("localmulti_upd_sha_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("sample.bin");
        fs::write(&p, b"abc").unwrap();
        assert_eq!(
            sha256_file_hex(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
