use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const MAGIC: &[u8; 8] = b"LMPAK1\0\0";
pub const MAX_FILE_COUNT: u32 = 256;
pub const MAX_SINGLE_FILE_BYTES: u64 = 128 * 1024 * 1024;
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct UnpackedFileInfo {
    pub name: String,
    pub size_bytes: u64,
}

pub fn is_reserved_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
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

pub fn validate_flat_file_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name == "."
        || name.len() > 200
        || name.ends_with('.')
        || name.ends_with(' ')
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains(':')
        || name.chars().any(char::is_control)
        || is_reserved_windows_name(name)
    {
        return Err(format!("Недопустимое имя файла в пакете: {name}"));
    }
    Ok(())
}

fn display_clean_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn cleanup_stale_old_files(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.contains(".old.") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub fn atomic_write_bytes(dest_dir: &Path, file_name: &str, bytes: &[u8]) -> Result<(), String> {
    validate_flat_file_name(file_name)?;
    let target = dest_dir.join(file_name);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("{file_name}.tmp.{}.{seq}", std::process::id());
    let tmp_path = dest_dir.join(tmp_name);

    {
        let mut f = File::create(&tmp_path).map_err(|e| {
            format!(
                "Не удалось создать временный файл {}: {e}",
                display_clean_path(&tmp_path)
            )
        })?;
        f.write_all(bytes)
            .map_err(|e| format!("Ошибка записи {}: {e}", display_clean_path(&tmp_path)))?;
        f.sync_all()
            .map_err(|e| format!("Ошибка sync_all {}: {e}", display_clean_path(&tmp_path)))?;
    }

    // A just-terminated process or running game (e.g. localmulti_bridge.dll mapped in memory)
    // can block direct overwrite on Windows. NTFS allows renaming an in-use image within the
    // same directory, so move the old file aside (`*.old.<pid>.<seq>`) and swap the new one in.
    let mut attempt = 0;
    loop {
        match fs::rename(&tmp_path, &target) {
            Ok(()) => return Ok(()),
            Err(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(5 | 32 | 33)) =>
            {
                if target.exists() {
                    let old_seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
                    let old_path =
                        dest_dir.join(format!("{file_name}.old.{}.{old_seq}", std::process::id()));
                    if fs::rename(&target, &old_path).is_ok() {
                        match fs::rename(&tmp_path, &target) {
                            Ok(()) => {
                                // Best-effort cleanup; if still locked by a running game, it will
                                // be removed automatically on next app launch or update.
                                let _ = fs::remove_file(&old_path);
                                return Ok(());
                            }
                            Err(_) => {
                                let _ = fs::rename(&old_path, &target);
                            }
                        }
                    }
                }
                if attempt < 15 {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    continue;
                }
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "Ошибка сохранения {} (закройте LocalMulti и запущенные через него игры, затем повторите): {e}",
                    display_clean_path(&target)
                ));
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "Ошибка сохранения {} (закройте LocalMulti и запущенные через него игры, затем повторите): {e}",
                    display_clean_path(&target)
                ));
            }
        }
    }
}

pub fn pack_directory(input_dir: &Path, output_file: &Path) -> Result<usize, String> {
    if !input_dir.is_dir() {
        return Err(format!(
            "Папка с релизом не найдена: {}",
            input_dir.display()
        ));
    }

    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(input_dir)
        .map_err(|e| format!("Ошибка чтения {}: {e}", input_dir.display()))?
    {
        let entry = entry.map_err(|e| format!("Ошибка обхода папки: {e}"))?;
        let ft = entry
            .file_type()
            .map_err(|e| format!("Ошибка чтения типа файла: {e}"))?;
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.contains(".tmp.") || name.contains(".old.") {
            continue;
        }
        validate_flat_file_name(&name)?;
        files.push((name, entry.path()));
    }

    files.sort_by_key(|a| a.0.to_ascii_lowercase());
    if files.is_empty() {
        return Err("В исходной папке нет файлов для упаковки".to_string());
    }
    if files.len() > MAX_FILE_COUNT as usize {
        return Err("Превышен лимит числа файлов в пакете".to_string());
    }

    let mut archive = Vec::new();
    archive.extend_from_slice(MAGIC);
    archive.extend_from_slice(&(files.len() as u32).to_le_bytes());

    for (name, path) in &files {
        let raw = fs::read(path).map_err(|e| format!("Ошибка чтения {}: {e}", path.display()))?;
        if raw.len() as u64 > MAX_SINGLE_FILE_BYTES {
            return Err(format!("Файл {name} превышает лимит 128 MiB"));
        }
        let mut hasher = Sha256::new();
        hasher.update(&raw);
        let sha: [u8; 32] = hasher.finalize().into();

        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder
            .write_all(&raw)
            .map_err(|e| format!("Ошибка сжатия {name}: {e}"))?;
        let gz = encoder
            .finish()
            .map_err(|e| format!("Ошибка финализации сжатия {name}: {e}"))?;

        let name_bytes = name.as_bytes();
        archive.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        archive.extend_from_slice(name_bytes);
        archive.extend_from_slice(&sha);
        archive.extend_from_slice(&(raw.len() as u64).to_le_bytes());
        archive.extend_from_slice(&(gz.len() as u64).to_le_bytes());
        archive.extend_from_slice(&gz);
    }

    if let Some(parent) = output_file.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Не удалось создать папку {}: {e}", parent.display()))?;
        let out_name = output_file
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| "Некорректное имя выходного файла".to_string())?;
        atomic_write_bytes(parent, out_name, &archive)?;
    } else {
        fs::write(output_file, &archive)
            .map_err(|e| format!("Ошибка записи {}: {e}", output_file.display()))?;
    }

    Ok(files.len())
}

pub fn peek_file_count(payload: &[u8]) -> Result<u32, String> {
    if payload.len() < 12 || &payload[0..8] != MAGIC {
        return Err(
            "Пакет установки повреждён или имеет неверный формат (ожидается LMPAK1)".to_string(),
        );
    }
    let count = u32::from_le_bytes(payload[8..12].try_into().unwrap());
    if count == 0 || count > MAX_FILE_COUNT {
        return Err("Некорректное количество файлов в пакете установки".to_string());
    }
    Ok(count)
}

pub fn unpack_and_verify<F>(
    payload: &[u8],
    dest_dir: &Path,
    mut on_progress: F,
) -> Result<Vec<UnpackedFileInfo>, String>
where
    F: FnMut(usize, usize, &str),
{
    let count = peek_file_count(payload)? as usize;
    fs::create_dir_all(dest_dir).map_err(|e| {
        format!(
            "Не удалось создать папку установки {}: {e}",
            dest_dir.display()
        )
    })?;
    let canonical_dest = fs::canonicalize(dest_dir)
        .map_err(|e| format!("Ошибка доступа к папке {}: {e}", dest_dir.display()))?;
    cleanup_stale_old_files(&canonical_dest);

    let mut cursor = 12usize;
    let mut unpacked = Vec::with_capacity(count);

    for idx in 0..count {
        let name_len = read_u16(payload, &mut cursor)? as usize;
        let name_bytes = read_slice(payload, &mut cursor, name_len)?;
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| "Некорректная UTF-8 кодировка имени файла в пакете".to_string())?
            .to_string();
        validate_flat_file_name(&name)?;

        let expected_sha = read_slice(payload, &mut cursor, 32)?;
        let raw_size = read_u64(payload, &mut cursor)?;
        let gz_size = read_u64(payload, &mut cursor)?;
        if raw_size > MAX_SINGLE_FILE_BYTES || gz_size > MAX_SINGLE_FILE_BYTES {
            return Err(format!("Файл {name} превышает безопасный лимит размера"));
        }

        let gz_bytes = read_slice(payload, &mut cursor, gz_size as usize)?;
        on_progress(idx, count, &name);

        let mut decoder = GzDecoder::new(gz_bytes);
        let mut raw = Vec::with_capacity(raw_size.min(4 * 1024 * 1024) as usize);
        let mut limited = decoder.by_ref().take(MAX_SINGLE_FILE_BYTES + 1);
        limited
            .read_to_end(&mut raw)
            .map_err(|e| format!("Ошибка распаковки {name}: {e}"))?;

        if raw.len() as u64 != raw_size {
            return Err(format!(
                "Размер распакованного файла {name} не совпадает с заголовком"
            ));
        }

        let mut hasher = Sha256::new();
        hasher.update(&raw);
        let actual_sha = hasher.finalize();
        if actual_sha.as_slice() != expected_sha {
            return Err(format!("Нарушена целостность SHA-256 для файла {name}"));
        }

        atomic_write_bytes(&canonical_dest, &name, &raw)?;
        unpacked.push(UnpackedFileInfo {
            name,
            size_bytes: raw_size,
        });
    }

    Ok(unpacked)
}

fn read_u16(buf: &[u8], cursor: &mut usize) -> Result<u16, String> {
    let slice = read_slice(buf, cursor, 2)?;
    Ok(u16::from_le_bytes(slice.try_into().unwrap()))
}

fn read_u64(buf: &[u8], cursor: &mut usize) -> Result<u64, String> {
    let slice = read_slice(buf, cursor, 8)?;
    Ok(u64::from_le_bytes(slice.try_into().unwrap()))
}

fn read_slice<'a>(buf: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], String> {
    let end = cursor
        .checked_add(len)
        .ok_or_else(|| "Переполнение смещения в пакете установки".to_string())?;
    let slice = buf
        .get(*cursor..end)
        .ok_or_else(|| "Неожиданный конец пакета установки".to_string())?;
    *cursor = end;
    Ok(slice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("localmulti_payload_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn roundtrip_pack_unpack_and_tamper_detection() {
        let root = temp_dir("roundtrip");
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("LocalMulti.exe"), b"MZ-app-bytes").unwrap();
        fs::write(src.join("localmulti-daemon.exe"), b"MZ-daemon-bytes").unwrap();
        fs::write(src.join("readme.txt"), "Привет, мир!".as_bytes()).unwrap();

        let pak_path = root.join("payload.lmpak");
        let count = pack_directory(&src, &pak_path).unwrap();
        assert_eq!(count, 3);

        let bytes = fs::read(&pak_path).unwrap();
        let mut seen = Vec::new();
        let unpacked =
            unpack_and_verify(&bytes, &dst, |_, _, name| seen.push(name.to_string())).unwrap();
        assert_eq!(unpacked.len(), 3);
        assert_eq!(
            fs::read(dst.join("LocalMulti.exe")).unwrap(),
            b"MZ-app-bytes"
        );

        // Flip a byte inside the compressed payload stream -> must fail SHA-256 or gzip
        let mut corrupted = bytes.clone();
        let last = corrupted.len() - 3;
        corrupted[last] ^= 0xFF;
        assert!(unpack_and_verify(&corrupted, &root.join("dst2"), |_, _, _| {}).is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_path_traversal_file_names() {
        assert!(validate_flat_file_name("../evil.exe").is_err());
        assert!(validate_flat_file_name(r"sub\evil.exe").is_err());
        assert!(validate_flat_file_name("C:evil.exe").is_err());
        assert!(validate_flat_file_name("LocalMulti.exe").is_ok());
    }

    #[test]
    fn replaces_existing_file_cleans_stale_old_and_strips_verbatim_prefix() {
        let root = temp_dir("replace_old");
        let stale = root.join("localmulti_bridge.dll.old.999.1");
        fs::write(&stale, b"stale").unwrap();
        let target = root.join("localmulti_bridge.dll");
        fs::write(&target, b"v1").unwrap();

        atomic_write_bytes(&root, "localmulti_bridge.dll", b"v2").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"v2");

        cleanup_stale_old_files(&root);
        assert!(!stale.exists());

        assert_eq!(
            display_clean_path(Path::new(r"\\?\C:\LocalMulti\localmulti_bridge.dll")),
            r"C:\LocalMulti\localmulti_bridge.dll"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
