use crate::manifest::{is_safe_relative_asset_path, validate_manifest, PluginManifest};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use flate2::read::DeflateDecoder;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const MAX_PLUGIN_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PLUGIN_FILE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_PLUGIN_ENTRIES: usize = 512;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn verify_ed25519_signature(
    bytes: &[u8],
    pubkey_hex: &str,
    sig_hex: &str,
) -> Result<(), String> {
    let pk_bytes = hex::decode(pubkey_hex.trim())
        .map_err(|_| "Некорректный hex открытого ключа Ed25519".to_string())?;
    let pk_arr: [u8; 32] = pk_bytes
        .try_into()
        .map_err(|_| "Открытый ключ Ed25519 должен быть 32 байта".to_string())?;
    let verifying_key = VerifyingKey::from_bytes(&pk_arr)
        .map_err(|_| "Недействительный открытый ключ Ed25519".to_string())?;

    let sig_bytes =
        hex::decode(sig_hex.trim()).map_err(|_| "Некорректный hex подписи Ed25519".to_string())?;
    let sig_arr: [u8; 64] = sig_bytes
        .try_into()
        .map_err(|_| "Подпись Ed25519 должна быть 64 байта".to_string())?;
    let signature = Signature::from_bytes(&sig_arr);

    verifying_key
        .verify(bytes, &signature)
        .map_err(|_| "Подпись Ed25519 не прошла проверку".to_string())
}

/// Zero-Overwrite invariant (two-way): verifies that `candidate` does NOT reside inside
/// `game_dir`, is NOT equal to `game_dir`, and is NOT a parent directory containing `game_dir`.
/// Rejects empty/relative paths, device prefixes (`\\.\`, `\??\`), and NTFS ADS streams.
pub fn assert_path_outside_game_dir(candidate: &Path, game_dir: &Path) -> Result<(), String> {
    if game_dir.as_os_str().is_empty() {
        return Err("Нарушение Zero-Overwrite: путь папки игры пуст".to_string());
    }
    if candidate.as_os_str().is_empty() {
        return Err("Нарушение Zero-Overwrite: проверяемый путь пуст".to_string());
    }
    let has_bad_syntax = |p: &Path| -> Option<&'static str> {
        let raw = p.to_string_lossy();
        let low = raw.to_ascii_lowercase();
        if low.starts_with(r"\\.\") || low.starts_with(r"\??\") {
            return Some("запрещён device-префикс");
        }
        // Reject NTFS Alternate Data Streams (`:` anywhere except drive letter position 1).
        let after_prefix = raw
            .strip_prefix(r"\\?\UNC\")
            .or_else(|| raw.strip_prefix(r"\\?\"))
            .unwrap_or(&raw);
        for (idx, ch) in after_prefix.char_indices() {
            if ch == ':' && idx != 1 {
                return Some("запрещён поток NTFS ADS");
            }
        }
        if !p.is_absolute() {
            return Some("путь должен быть абсолютным");
        }
        None
    };
    if let Some(reason) = has_bad_syntax(candidate) {
        return Err(format!(
            "Нарушение Zero-Overwrite для '{}': {reason}",
            candidate.display()
        ));
    }
    if let Some(reason) = has_bad_syntax(game_dir) {
        return Err(format!(
            "Нарушение Zero-Overwrite для папки игры '{}': {reason}",
            game_dir.display()
        ));
    }

    let resolve_lex_canon = |p: &Path| -> Result<String, String> {
        // Walk up to the deepest existing ancestor so symlinks/junctions are always resolved.
        let mut tail = Vec::new();
        let mut cur = p;
        let base = loop {
            if cur.exists() {
                break cur
                    .canonicalize()
                    .map_err(|e| format!("Не удалось канонизировать '{}': {e}", cur.display()))?;
            }
            match (cur.file_name(), cur.parent()) {
                (Some(name), Some(parent)) => {
                    tail.push(name.to_os_string());
                    cur = parent;
                }
                _ => {
                    break cur.to_path_buf();
                }
            }
        };
        let mut combined = base;
        for seg in tail.into_iter().rev() {
            let s = seg.to_string_lossy();
            if s == ".." {
                if !combined.pop() {
                    return Err("Путь выходит за пределы корня файловой системы".to_string());
                }
            } else if s != "." {
                combined.push(seg);
            }
        }
        let s = combined.to_string_lossy().replace('/', "\\");
        let stripped = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = s.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            s
        };
        Ok(stripped
            .to_ascii_lowercase()
            .trim_end_matches('\\')
            .to_string())
    };

    let cand_str = resolve_lex_canon(candidate)?;
    let game_str = resolve_lex_canon(game_dir)?;
    if game_str.is_empty() || cand_str.is_empty() {
        return Err("Нарушение Zero-Overwrite: пустой канонический путь".to_string());
    }
    if cand_str == game_str
        || cand_str.starts_with(&format!("{game_str}\\"))
        || game_str.starts_with(&format!("{cand_str}\\"))
    {
        return Err(format!(
            "Нарушение Zero-Overwrite: путь '{}' пересекается с папкой игры '{}'",
            candidate.display(),
            game_dir.display()
        ));
    }
    Ok(())
}

/// Rejects SVG assets containing scripts, active elements, external refs, entities, or event handlers.
pub fn validate_svg_safe(bytes: &[u8], rel_path: &str) -> Result<(), String> {
    if rel_path.to_ascii_lowercase().ends_with(".svgz") {
        return Err(format!("Сжатые SVGZ-файлы запрещены: '{rel_path}'"));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| format!("SVG-файл '{rel_path}' должен быть валидным UTF-8"))?;
    let low = text.to_ascii_lowercase();
    for forbidden in [
        "<script",
        "<foreignobject",
        "<iframe",
        "<object",
        "<embed",
        "<animate",
        "<set",
        "<use",
        "<handler",
        "javascript:",
        "vbscript:",
        "data:text/",
        "&#",
        "http://",
        "https://",
    ] {
        if low.contains(forbidden) {
            return Err(format!(
                "SVG-файл '{rel_path}' содержит запрещённый фрагмент '{forbidden}'"
            ));
        }
    }
    // Reject any inline event handler attribute matching `\bon[a-z]+\s*=`.
    let b = low.as_bytes();
    let mut i = 0;
    while i + 3 < b.len() {
        let prev_is_ident =
            i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'-');
        if !prev_is_ident && b[i] == b'o' && b[i + 1] == b'n' && b[i + 2].is_ascii_alphabetic() {
            let mut j = i + 2;
            while j < b.len() && b[j].is_ascii_alphabetic() {
                j += 1;
            }
            let mut k = j;
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < b.len() && b[k] == b'=' {
                return Err(format!(
                    "SVG-файл '{rel_path}' содержит запрещённый обработчик событий"
                ));
            }
            i = j;
            continue;
        }
        i += 1;
    }
    Ok(())
}

fn read_u16_le(data: &[u8], off: usize) -> Result<u16, String> {
    let bytes = data
        .get(off..off + 2)
        .ok_or_else(|| "Повреждённый ZIP-архив (неожиданный конец файла)".to_string())?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32_le(data: &[u8], off: usize) -> Result<u32, String> {
    let bytes = data
        .get(off..off + 4)
        .ok_or_else(|| "Повреждённый ZIP-архив (неожиданный конец файла)".to_string())?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Pure-Rust ZIP / `.lmplugin` reader (supports stored method 0 and deflate method 8).
pub fn read_zip_entries_safe(zip_bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    if zip_bytes.len() as u64 > MAX_PLUGIN_ARCHIVE_BYTES {
        return Err("Архив плагина превышает лимит 64 МиБ".to_string());
    }
    // Locate EOCD record (signature 0x06054b50) from the end of the archive.
    let search_start = zip_bytes.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for i in (search_start..=zip_bytes.len().saturating_sub(22)).rev() {
        if zip_bytes[i..i + 4] == [0x50, 0x4B, 0x05, 0x06] {
            eocd_pos = Some(i);
            break;
        }
    }
    let eocd =
        eocd_pos.ok_or_else(|| "Файл не является корректным ZIP/.lmplugin архивом".to_string())?;
    let entry_count = read_u16_le(zip_bytes, eocd + 10)? as usize;
    let cd_size = read_u32_le(zip_bytes, eocd + 12)? as usize;
    let cd_offset = read_u32_le(zip_bytes, eocd + 16)? as usize;
    if entry_count > MAX_PLUGIN_ENTRIES {
        return Err(format!(
            "В архиве плагина слишком много файлов ({entry_count} > {MAX_PLUGIN_ENTRIES})"
        ));
    }
    if cd_offset.saturating_add(cd_size) > zip_bytes.len() {
        return Err("Повреждённый центральный каталог ZIP-архива".to_string());
    }

    let mut out = BTreeMap::new();
    let mut total_uncompressed = 0u64;
    let mut cursor = cd_offset;
    for _ in 0..entry_count {
        if cursor + 46 > zip_bytes.len()
            || zip_bytes[cursor..cursor + 4] != [0x50, 0x4B, 0x01, 0x02]
        {
            return Err("Повреждённая запись центрального каталога ZIP".to_string());
        }
        let method = read_u16_le(zip_bytes, cursor + 10)?;
        let crc_expected = read_u32_le(zip_bytes, cursor + 16)?;
        let comp_size = read_u32_le(zip_bytes, cursor + 20)? as usize;
        let uncomp_size = read_u32_le(zip_bytes, cursor + 24)? as u64;
        let name_len = read_u16_le(zip_bytes, cursor + 28)? as usize;
        let extra_len = read_u16_le(zip_bytes, cursor + 30)? as usize;
        let comment_len = read_u16_le(zip_bytes, cursor + 32)? as usize;
        let ext_attr = read_u32_le(zip_bytes, cursor + 38)?;
        let lfh_offset = read_u32_le(zip_bytes, cursor + 42)? as usize;

        let name_bytes = zip_bytes
            .get(cursor + 46..cursor + 46 + name_len)
            .ok_or_else(|| "Повреждённое имя файла в ZIP".to_string())?;
        let raw_name = std::str::from_utf8(name_bytes)
            .map_err(|_| "Имя файла в ZIP должно быть UTF-8".to_string())?;
        cursor += 46 + name_len + extra_len + comment_len;

        // Reject Unix symlinks (S_IFLNK = 0o120000 in upper 16 bits).
        let unix_mode = (ext_attr >> 16) & 0o170000;
        if unix_mode == 0o120000 {
            return Err(format!("Симлинки в архиве плагина запрещены: '{raw_name}'"));
        }
        if raw_name.ends_with('/') || raw_name.ends_with('\\') {
            continue;
        }
        let norm_name = raw_name.replace('\\', "/");
        if !is_safe_relative_asset_path(&norm_name) {
            return Err(format!("Небезопасный путь в архиве плагина: '{raw_name}'"));
        }
        if uncomp_size > MAX_PLUGIN_FILE_BYTES {
            return Err(format!("Файл '{norm_name}' превышает лимит 32 МиБ"));
        }
        total_uncompressed = total_uncompressed.saturating_add(uncomp_size);
        if total_uncompressed > MAX_PLUGIN_ARCHIVE_BYTES {
            return Err("Распакованный размер плагина превышает лимит 64 МиБ".to_string());
        }

        if lfh_offset + 30 > zip_bytes.len()
            || zip_bytes[lfh_offset..lfh_offset + 4] != [0x50, 0x4B, 0x03, 0x04]
        {
            return Err("Повреждённый локальный заголовок ZIP".to_string());
        }
        let lf_name_len = read_u16_le(zip_bytes, lfh_offset + 26)? as usize;
        let lf_extra_len = read_u16_le(zip_bytes, lfh_offset + 28)? as usize;
        let data_start = lfh_offset + 30 + lf_name_len + lf_extra_len;
        let data_end = data_start
            .checked_add(comp_size)
            .ok_or_else(|| "Переполнение размера файла в ZIP".to_string())?;
        let comp_slice = zip_bytes
            .get(data_start..data_end)
            .ok_or_else(|| "Повреждённые данные файла в ZIP".to_string())?;

        let decoded = match method {
            0 => {
                if comp_slice.len() as u64 != uncomp_size {
                    return Err(format!("Несоответствие размера stored-файла '{norm_name}'"));
                }
                let remaining = MAX_PLUGIN_ARCHIVE_BYTES
                    .saturating_sub(total_uncompressed.saturating_sub(uncomp_size));
                if comp_slice.len() as u64 > remaining.min(MAX_PLUGIN_FILE_BYTES) {
                    return Err(format!("Файл '{norm_name}' превышает лимит размера архива"));
                }
                comp_slice.to_vec()
            }
            8 => {
                let prev_total = total_uncompressed.saturating_sub(uncomp_size);
                let remaining = MAX_PLUGIN_ARCHIVE_BYTES.saturating_sub(prev_total);
                let limit = remaining.min(MAX_PLUGIN_FILE_BYTES);
                let mut decoder = DeflateDecoder::new(comp_slice).take(limit.saturating_add(1));
                let mut buf = Vec::with_capacity((uncomp_size as usize).min(1024 * 1024));
                decoder
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("Ошибка распаковки '{norm_name}': {e}"))?;
                if buf.len() as u64 > limit {
                    return Err(format!(
                        "Файл '{norm_name}' превышает лимит размера после распаковки"
                    ));
                }
                if buf.len() as u64 != uncomp_size {
                    return Err(format!(
                        "Несоответствие заявленного размера для '{norm_name}' (ZIP-бомба?)"
                    ));
                }
                buf
            }
            other => {
                return Err(format!(
                    "Неподдерживаемый метод сжатия ZIP ({other}) для '{norm_name}'"
                ));
            }
        };
        let actual_crc = crc32fast::hash(&decoded);
        if actual_crc != crc_expected {
            return Err(format!("Ошибка контрольной суммы CRC32 для '{norm_name}'"));
        }
        let low_name = norm_name.to_ascii_lowercase();
        if low_name.ends_with(".svg") || low_name.ends_with(".svgz") {
            validate_svg_safe(&decoded, &norm_name)?;
        }
        if out.contains_key(&norm_name) {
            return Err(format!(
                "Дублирующийся файл в архиве плагина: '{norm_name}'"
            ));
        }
        out.insert(norm_name, decoded);
    }
    Ok(out)
}

/// Strips a single top-level wrapper folder when `plugin.json` lives inside `<dir>/plugin.json`.
fn unwrap_root_entries(
    entries: BTreeMap<String, Vec<u8>>,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    if entries.contains_key("plugin.json") {
        return Ok(entries);
    }
    let manifest_keys: Vec<String> = entries
        .keys()
        .filter(|k| k.ends_with("/plugin.json") && k.matches('/').count() == 1)
        .cloned()
        .collect();
    if manifest_keys.len() != 1 {
        return Err("В архиве плагина должен быть ровно один plugin.json в корне".to_string());
    }
    let prefix = manifest_keys[0]
        .strip_suffix("plugin.json")
        .unwrap_or("")
        .to_string();
    let mut unwrapped = BTreeMap::new();
    for (k, v) in entries {
        let rest = k
            .strip_prefix(&prefix)
            .ok_or_else(|| format!("Лишний файл вне корневой папки плагина: '{k}'"))?;
        if rest.is_empty() || !is_safe_relative_asset_path(rest) {
            return Err(format!("Небезопасный путь после распаковки корня: '{k}'"));
        }
        unwrapped.insert(rest.to_string(), v);
    }
    Ok(unwrapped)
}

pub fn install_plugin_from_bytes(
    data_root: &Path,
    zip_bytes: &[u8],
    expected_sha256: Option<&str>,
    signature: Option<(&str, &str)>,
) -> Result<(PluginManifest, PathBuf), String> {
    if let Some(expected) = expected_sha256 {
        let actual = sha256_hex(zip_bytes);
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!(
                "Контрольная сумма SHA-256 плагина не совпала (получено {actual})"
            ));
        }
    }
    if let Some((pubkey_hex, sig_hex)) = signature {
        verify_ed25519_signature(zip_bytes, pubkey_hex, sig_hex)?;
    }
    let entries = unwrap_root_entries(read_zip_entries_safe(zip_bytes)?)?;
    let manifest_bytes = entries
        .get("plugin.json")
        .ok_or_else(|| "Отсутствует plugin.json".to_string())?;
    let manifest: PluginManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|e| format!("Ошибка разбора plugin.json: {e}"))?;
    validate_manifest(&manifest)?;

    let plugins_root = data_root.join("plugins");
    let stage_dir = plugins_root.join(format!(".stage_{}_{}", manifest.id, std::process::id()));
    let target_dir = plugins_root.join(&manifest.id);
    let data_dir = data_root.join("plugin-data").join(&manifest.id);
    let _ = fs::remove_dir_all(&stage_dir);
    fs::create_dir_all(&stage_dir)
        .map_err(|e| format!("Не удалось создать папку установки плагина: {e}"))?;
    for (rel, content) in entries {
        let dest = stage_dir.join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Не удалось создать подпапку плагина: {e}"))?;
        }
        fs::write(&dest, content)
            .map_err(|e| format!("Не удалось записать файл плагина '{rel}': {e}"))?;
    }
    let bak_dir = plugins_root.join(format!(".bak_{}_{}", manifest.id, std::process::id()));
    let _ = fs::remove_dir_all(&bak_dir);
    let had_existing = target_dir.exists();
    if had_existing {
        fs::rename(&target_dir, &bak_dir).map_err(|e| {
            let _ = fs::remove_dir_all(&stage_dir);
            format!("Не удалось подготовить обновление плагина (файлы заняты?): {e}")
        })?;
    }
    if let Err(e) = fs::rename(&stage_dir, &target_dir) {
        if had_existing {
            let _ = fs::rename(&bak_dir, &target_dir);
        }
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(format!("Не удалось завершить установку плагина: {e}"));
    }
    if had_existing {
        let _ = fs::remove_dir_all(&bak_dir);
    }
    if manifest
        .permissions
        .contains(&crate::manifest::PluginPermission::PluginStorage)
    {
        let _ = fs::create_dir_all(&data_dir);
    }
    Ok((manifest, target_dir))
}

pub fn install_plugin_from_file(
    data_root: &Path,
    package_path: &Path,
    expected_sha256: Option<&str>,
    signature: Option<(&str, &str)>,
) -> Result<(PluginManifest, PathBuf), String> {
    let meta = fs::symlink_metadata(package_path)
        .map_err(|e| format!("Не удалось прочитать пакет плагина: {e}"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("Пакет плагина должен быть обычным файлом".to_string());
    }
    if meta.len() > MAX_PLUGIN_ARCHIVE_BYTES {
        return Err("Файл плагина превышает лимит 64 МиБ".to_string());
    }
    let bytes =
        fs::read(package_path).map_err(|e| format!("Не удалось открыть файл плагина: {e}"))?;
    install_plugin_from_bytes(data_root, &bytes, expected_sha256, signature)
}

/// Builds a stored (method 0) ZIP archive from `(relative_path, content)` pairs (used by tests/tools).
pub fn build_stored_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data) in files {
        let name_bytes = name.as_bytes();
        let crc = crc32fast::hash(data);
        let lfh_off = out.len() as u32;
        out.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        cd.extend_from_slice(&[0x50, 0x4B, 0x01, 0x02]);
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u32.to_le_bytes());
        cd.extend_from_slice(&lfh_off.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }
    let cd_off = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&[0x50, 0x4B, 0x05, 0x06]);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn installs_signed_plugin_and_rejects_tampering_zipslip_and_unsafe_svg() {
        let dir = std::env::temp_dir().join(format!("lm_plug_inst_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let manifest_json = br#"{
          "api_version": 1,
          "id": "com.example.demo",
          "name": "Demo Plugin",
          "version": "1.0.0",
          "kinds": ["game_recipe"],
          "permissions": ["game.recipe"]
        }"#;
        let zip = build_stored_zip(&[("plugin.json", manifest_json)]);
        let sha = sha256_hex(&zip);
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let pub_hex = hex::encode(signing.verifying_key().to_bytes());
        let sig_hex = hex::encode(signing.sign(&zip).to_bytes());

        let (m, installed_dir) =
            install_plugin_from_bytes(&dir, &zip, Some(&sha), Some((&pub_hex, &sig_hex))).unwrap();
        assert_eq!(m.id, "com.example.demo");
        assert!(installed_dir.join("plugin.json").is_file());

        // Tampered signature must fail.
        let mut bad_sig = sig_hex.clone();
        bad_sig.replace_range(
            0..2,
            if bad_sig.starts_with("00") {
                "ff"
            } else {
                "00"
            },
        );
        assert!(
            install_plugin_from_bytes(&dir, &zip, Some(&sha), Some((&pub_hex, &bad_sig))).is_err()
        );

        // Zip-slip must fail.
        let slip = build_stored_zip(&[("../evil.txt", b"boom")]);
        assert!(read_zip_entries_safe(&slip).is_err());

        // Unsafe SVG must fail.
        let bad_svg = build_stored_zip(&[
            ("plugin.json", manifest_json),
            ("icon.svg", b"<svg><script>alert(1)</script></svg>"),
        ]);
        assert!(read_zip_entries_safe(&bad_svg).is_err());

        // Zero-Overwrite two-way checks.
        let game_dir = dir.join("GameFolder");
        fs::create_dir_all(&game_dir).unwrap();
        assert!(assert_path_outside_game_dir(&game_dir.join("mod.dll"), &game_dir).is_err());
        assert!(assert_path_outside_game_dir(&dir, &game_dir).is_err());
        assert!(
            assert_path_outside_game_dir(&dir.join("Other/../GameFolder/x.dll"), &game_dir)
                .is_err()
        );
        assert!(assert_path_outside_game_dir(Path::new("relative.dll"), &game_dir).is_err());
        assert!(assert_path_outside_game_dir(
            Path::new(r"\\.\C:\Games\GameFolder\x.dll"),
            &game_dir
        )
        .is_err());
        assert!(
            assert_path_outside_game_dir(Path::new(r"C:\Games\GameFolder:stream"), &game_dir)
                .is_err()
        );
        assert!(assert_path_outside_game_dir(&dir.join("OtherFolder/mod.dll"), &game_dir).is_ok());

        // Hardened SVG checks.
        assert!(validate_svg_safe(br#"<svg onload = "alert(1)"></svg>"#, "a.svg").is_err());
        assert!(validate_svg_safe(br#"<svg><animate attributeName="x"/></svg>"#, "a.svg").is_err());
        assert!(validate_svg_safe(br#"<svg></svg>"#, "a.svgz").is_err());
        assert!(validate_svg_safe(
            br##"<svg><rect width="10" height="10" fill="#3B82F6"/></svg>"##,
            "ok.svg"
        )
        .is_ok());

        let _ = fs::remove_dir_all(&dir);
    }
}
