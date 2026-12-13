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

pub fn validate_flat_file_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 200
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.contains(':')
        || name.chars().any(char::is_control)
    {
        return Err(format!("Недопустимое имя файла в пакете: {name}"));
    }
    Ok(())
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
                tmp_path.display()
            )
        })?;
        f.write_all(bytes)
            .map_err(|e| format!("Ошибка записи {}: {e}", tmp_path.display()))?;
        f.sync_all()
            .map_err(|e| format!("Ошибка sync_all {}: {e}", tmp_path.display()))?;
    }

    // A just-terminated process may hold the old image for a moment (and AV scanners
    // briefly lock fresh files), so retry sharing violations before giving up.
    let mut attempt = 0;
    loop {
        match fs::rename(&tmp_path, &target) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 20 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            Err(e) => {
                let _ = fs::remove_file(&tmp_path);
                return Err(format!(
                    "Ошибка сохранения {} (закройте LocalMulti и повторите): {e}",
                    target.display()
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
        if name.contains(".tmp.") {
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
        let mut raw = Vec::with_capacity(raw_size as usize);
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
}
