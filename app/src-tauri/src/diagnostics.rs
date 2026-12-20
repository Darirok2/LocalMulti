//! Privacy-sanitized diagnostic ZIP report bundler for Crash Guard & Pro Diagnostics.
//!
//! Uses `flate2` (already in workspace) to produce a standard PKZIP archive with
//! Deflate compression and UTF-8 filenames. Personal paths, usernames, hostnames,
//! and non-loopback IPv4 addresses are masked before archiving.

use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MAX_BRIDGE_LOG_BYTES: usize = 256 * 1024;
const MAX_PLAYER_LOG_BYTES: usize = 256 * 1024;
const MAX_PLAYER_PREV_BYTES: usize = 128 * 1024;

fn replace_case_insensitive(input: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return input.to_string();
    }
    if needle.is_ascii() {
        let h = input.as_bytes();
        let n = needle.as_bytes();
        if n.len() > h.len() {
            return input.to_string();
        }
        let mut out = String::with_capacity(input.len());
        let mut i = 0usize;
        let mut last = 0usize;
        while i + n.len() <= h.len() {
            if h[i..i + n.len()].eq_ignore_ascii_case(n)
                && input.is_char_boundary(i)
                && input.is_char_boundary(i + n.len())
            {
                out.push_str(&input[last..i]);
                out.push_str(replacement);
                i += n.len();
                last = i;
            } else {
                let ch = input[i..].chars().next().unwrap_or('\0');
                i += ch.len_utf8();
            }
        }
        if last == 0 {
            return input.to_string();
        }
        out.push_str(&input[last..]);
        return out;
    }
    // Non-ASCII fallback: iterate char-by-char without mismatched byte offsets.
    let needle_chars: Vec<String> = needle
        .chars()
        .map(|c| c.to_lowercase().to_string())
        .collect();
    let in_chars: Vec<(usize, char)> = input.char_indices().collect();
    if needle_chars.is_empty() || needle_chars.len() > in_chars.len() {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut ci = 0usize;
    let mut last_byte = 0usize;
    while ci + needle_chars.len() <= in_chars.len() {
        let matched = needle_chars
            .iter()
            .enumerate()
            .all(|(k, nc)| in_chars[ci + k].1.to_lowercase().to_string() == *nc);
        if matched {
            let start = in_chars[ci].0;
            let end = in_chars
                .get(ci + needle_chars.len())
                .map(|&(b, _)| b)
                .unwrap_or(input.len());
            out.push_str(&input[last_byte..start]);
            out.push_str(replacement);
            last_byte = end;
            ci += needle_chars.len();
        } else {
            ci += 1;
        }
    }
    if last_byte == 0 {
        return input.to_string();
    }
    out.push_str(&input[last_byte..]);
    out
}

fn mask_users_dir_segments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let matched_prefix = if bytes
            .get(i..i + 10)
            .is_some_and(|s| s.eq_ignore_ascii_case(br":\\users\\"))
        {
            Some((10usize, r":\\Users\\<USER>\\"))
        } else if bytes
            .get(i..i + 8)
            .is_some_and(|s| s.eq_ignore_ascii_case(br":\users\"))
        {
            Some((8usize, r":\Users\<USER>\"))
        } else if bytes
            .get(i..i + 8)
            .is_some_and(|s| s.eq_ignore_ascii_case(b":/users/"))
        {
            Some((8usize, ":/Users/<USER>/"))
        } else {
            None
        };
        if let Some((pat_len, repl)) = matched_prefix {
            let after_pat = i + pat_len;
            let is_escaped_bs = pat_len == 10;
            let sep_rel = input[after_pat..].find([
                '\\', '/', '\n', '\r', ' ', '\t', '"', '\'', ')', ']', ',', ';', '>',
            ]);
            let end_rel = sep_rel.unwrap_or(input.len() - after_pat);
            let seg = &input[after_pat..after_pat + end_rel];
            if !seg.is_empty() && !seg.eq_ignore_ascii_case("public") {
                out.push_str(repl);
                if let Some(rel) = sep_rel {
                    let sep_ch = input[after_pat + rel..].chars().next().unwrap_or('\\');
                    if is_escaped_bs && input[after_pat + rel..].starts_with(r"\\") {
                        i = after_pat + rel + 2;
                    } else if sep_ch == '\\' || sep_ch == '/' {
                        i = after_pat + rel + 1;
                    } else {
                        out.push(sep_ch);
                        i = after_pat + rel + sep_ch.len_utf8();
                    }
                } else {
                    i = input.len();
                }
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn mask_tokens_and_secrets(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes.get(i..i + 7).is_some_and(|s| s == b"LMIROH-") {
            let mut j = i + 7;
            while j < bytes.len()
                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b'_')
            {
                j += 1;
            }
            if j - (i + 7) >= 8 {
                out.push_str("LMIROH-<MASKED>");
                i = j;
                continue;
            }
        } else if bytes.get(i..i + 3).is_some_and(|s| s == b"LM-") {
            let prev_is_ident =
                i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            if !prev_is_ident {
                let mut j = i + 3;
                while j < bytes.len()
                    && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-' || bytes[j] == b'_')
                {
                    j += 1;
                }
                if j - (i + 3) >= 8 {
                    out.push_str("LM-<MASKED>");
                    i = j;
                    continue;
                }
            }
        } else if bytes
            .get(i..i + 7)
            .is_some_and(|s| s.eq_ignore_ascii_case(b"bearer "))
        {
            out.push_str(&input[i..i + 7]);
            let mut j = i + 7;
            while j < bytes.len()
                && !matches!(
                    bytes[j],
                    b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'' | b',' | b';' | b')'
                )
            {
                j += 1;
            }
            out.push_str("<TOKEN>");
            i = j;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn mask_ipv6(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_hexdigit() || bytes[i] == b':' {
            let mut j = i;
            let mut colons = 0usize;
            while j < bytes.len()
                && (bytes[j].is_ascii_hexdigit() || bytes[j] == b':' || bytes[j] == b'.')
            {
                if bytes[j] == b':' {
                    colons += 1;
                }
                j += 1;
            }
            let cand = &input[i..j];
            if colons >= 2 {
                let trimmed = cand.trim_end_matches('.');
                if let Ok(ip) = trimmed.parse::<std::net::Ipv6Addr>() {
                    if ip.is_loopback() || ip.is_unspecified() {
                        out.push_str(cand);
                    } else {
                        out.push_str("<IPv6>");
                        out.push_str(&cand[trimmed.len()..]);
                    }
                    i = j;
                    continue;
                }
            }
            out.push_str(cand);
            i = j;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn mask_non_loopback_ipv4(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let mut j = i;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
                j += 1;
            }
            let prev_is_ident =
                start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
            let next_is_ident =
                j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_');
            let token = &input[start..j];
            if !prev_is_ident && !next_is_ident {
                let core = token.trim_end_matches('.');
                let suffix = &token[core.len()..];
                if let Ok(ip) = core.parse::<std::net::Ipv4Addr>() {
                    let octets = ip.octets();
                    let keep =
                        matches!(octets, [127, 0, 0, 1] | [0, 0, 0, 0] | [255, 255, 255, 255]);
                    if keep {
                        out.push_str(core);
                    } else {
                        out.push_str("<IP>");
                    }
                    out.push_str(suffix);
                    i = j;
                    continue;
                }
            }
            out.push_str(token);
            i = j;
            continue;
        }
        let ch = input[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Sanitizes logs and INI snippets by removing control characters and masking
/// personal user paths, usernames, hostnames, and non-loopback IPv4 addresses.
pub fn sanitize_diagnostic_text(raw: &str) -> String {
    let mut text: String = raw
        .chars()
        .filter(|&c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
        .collect();

    for (var, token) in [
        ("LOCALAPPDATA", "<LOCALAPPDATA>"),
        ("APPDATA", "<APPDATA>"),
        ("TEMP", "<TEMP>"),
        ("TMP", "<TEMP>"),
        ("USERPROFILE", "<USERPROFILE>"),
    ] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if trimmed.len() >= 4 {
                text = replace_case_insensitive(&text, trimmed, token);
                let fwd = trimmed.replace('\\', "/");
                text = replace_case_insensitive(&text, &fwd, token);
            }
        }
    }

    text = mask_users_dir_segments(&text);

    for (var, token) in [("USERNAME", "<USER>"), ("COMPUTERNAME", "<HOST>")] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if trimmed.len() >= 3 && !trimmed.eq_ignore_ascii_case("user") {
                text = replace_case_insensitive(&text, trimmed, token);
            }
        }
    }

    let text = mask_tokens_and_secrets(&text);
    let text = mask_ipv6(&text);
    mask_non_loopback_ipv4(&text)
}

fn sanitize_ini_user_fields(raw: &str) -> String {
    let mut lines = Vec::new();
    for line in raw.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if lower.starts_with("account_name=") {
            lines.push("account_name=<MASKED>".to_string());
        } else if lower.starts_with("account_steamid=") {
            lines.push("account_steamid=<MASKED>".to_string());
        } else if lower.starts_with("local_save_path=") {
            lines.push("local_save_path=<MASKED>".to_string());
        } else {
            lines.push(sanitize_diagnostic_text(line));
        }
    }
    lines.join("\n")
}

fn read_tail_utf8(path: &Path, max_bytes: usize) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max_bytes as u64);
    if start > 0 {
        let _ = file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut data = Vec::with_capacity((len - start).min(max_bytes as u64) as usize);
    file.take(max_bytes as u64).read_to_end(&mut data).ok()?;
    let aligned = if start > 0 {
        match data.iter().position(|&b| b == b'\n') {
            Some(off) if off + 1 < data.len() => off + 1,
            _ => 0,
        }
    } else {
        0
    };
    Some(String::from_utf8_lossy(&data[aligned..]).into_owned())
}

/// Writes a standard PKZIP archive (Deflate method 8, UTF-8 names) to `dst`.
pub fn write_zip_archive(dst: &Path, entries: &[(&str, &[u8])]) -> Result<(), String> {
    let mut out: Vec<u8> = Vec::new();
    struct CentralEntry {
        name: Vec<u8>,
        crc: u32,
        compressed_size: u32,
        uncompressed_size: u32,
        local_offset: u32,
    }
    let mut central = Vec::with_capacity(entries.len());

    for (name_str, raw_bytes) in entries {
        let name = name_str.as_bytes().to_vec();
        let mut crc_hasher = Crc::new();
        crc_hasher.update(raw_bytes);
        let crc = crc_hasher.sum();

        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(raw_bytes)
            .map_err(|e| format!("Ошибка сжатия {name_str}: {e}"))?;
        let compressed = encoder
            .finish()
            .map_err(|e| format!("Ошибка финализации сжатия {name_str}: {e}"))?;

        let local_offset = out.len() as u32;
        let compressed_size = compressed.len() as u32;
        let uncompressed_size = raw_bytes.len() as u32;

        // Local file header (30 bytes + name + data)
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes()); // signature
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed (2.0)
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8
        out.extend_from_slice(&8u16.to_le_bytes()); // method: Deflate
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&compressed_size.to_le_bytes());
        out.extend_from_slice(&uncompressed_size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&name);
        out.extend_from_slice(&compressed);

        central.push(CentralEntry {
            name,
            crc,
            compressed_size,
            uncompressed_size,
            local_offset,
        });
    }

    let cd_offset = out.len() as u32;
    for entry in &central {
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes()); // central header sig
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8
        out.extend_from_slice(&8u16.to_le_bytes()); // method: Deflate
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&entry.crc.to_le_bytes());
        out.extend_from_slice(&entry.compressed_size.to_le_bytes());
        out.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
        out.extend_from_slice(&(entry.name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk start
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        out.extend_from_slice(&entry.local_offset.to_le_bytes());
        out.extend_from_slice(&entry.name);
    }
    let cd_size = (out.len() as u32).saturating_sub(cd_offset);

    // End of central directory record (22 bytes)
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&(central.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Не удалось создать папку отчётов: {e}"))?;
    }
    let mut f = File::create(dst)
        .map_err(|e| format!("Не удалось создать архив {}: {e}", dst.display()))?;
    f.write_all(&out)
        .map_err(|e| format!("Ошибка записи архива {}: {e}", dst.display()))?;
    Ok(())
}

pub struct CrashBundleRequest<'a> {
    pub app_version: &'a str,
    pub game_slug: &'a str,
    pub game_name: &'a str,
    pub engine: &'a str,
    pub network_stack: &'a str,
    pub exit_code: Option<u32>,
    pub elapsed_secs: Option<u64>,
    pub summary: &'a str,
    pub reports_dir: &'a Path,
    pub bridge_log_path: Option<&'a Path>,
    pub player_log_path: Option<&'a Path>,
    pub steam_settings_dir: Option<&'a Path>,
}

/// Builds a sanitized diagnostic `.zip` report in `reports_dir` and reveals it in Explorer.
pub fn export_crash_bundle(req: CrashBundleRequest<'_>) -> Result<PathBuf, String> {
    let epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let safe_slug: String = req
        .game_slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(32)
        .collect();
    let slug = if safe_slug.is_empty() {
        "session".to_string()
    } else {
        safe_slug
    };
    let archive_path = req
        .reports_dir
        .join(format!("LocalMulti-Report-{slug}-{epoch}.zip"));

    let exit_str = req
        .exit_code
        .map(|c| format!("0x{c:X} ({c})"))
        .unwrap_or_else(|| "не указан".to_string());
    let elapsed_str = req
        .elapsed_secs
        .map(|s| format!("{s} с"))
        .unwrap_or_else(|| "не указано".to_string());
    let report_body = sanitize_diagnostic_text(&format!(
        "LocalMulti Diagnostic Report\n\
         Version: v{}\n\
         Timestamp (UTC epoch): {epoch}\n\
         Game: {}\n\
         Engine: {}\n\
         Network stack: {}\n\
         Exit code: {exit_str}\n\
         Elapsed: {elapsed_str}\n\
         Summary: {}\n",
        req.app_version, req.game_name, req.engine, req.network_stack, req.summary
    ));

    let mut owned_files: Vec<(String, Vec<u8>)> = Vec::new();
    owned_files.push(("report.txt".to_string(), report_body.into_bytes()));

    if let Some(blog) = req.bridge_log_path {
        if let Some(raw) = read_tail_utf8(blog, MAX_BRIDGE_LOG_BYTES) {
            owned_files.push((
                "bridge.log".to_string(),
                sanitize_diagnostic_text(&raw).into_bytes(),
            ));
        }
    }
    if let Some(plog) = req.player_log_path {
        if let Some(raw) = read_tail_utf8(plog, MAX_PLAYER_LOG_BYTES) {
            owned_files.push((
                "Player.log".to_string(),
                sanitize_diagnostic_text(&raw).into_bytes(),
            ));
        }
        let prev = plog.with_file_name("Player-prev.log");
        if let Some(raw) = read_tail_utf8(&prev, MAX_PLAYER_PREV_BYTES) {
            owned_files.push((
                "Player-prev.log".to_string(),
                sanitize_diagnostic_text(&raw).into_bytes(),
            ));
        }
    }
    if let Some(ss_dir) = req.steam_settings_dir {
        let mut combined = String::new();
        for ini in [
            "configs.main.ini",
            "configs.overlay.ini",
            "configs.user.ini",
        ] {
            let p = ss_dir.join(ini);
            if let Ok(raw) = fs::read_to_string(&p) {
                combined.push_str(&format!(
                    "=== {ini} ===\n{}\n\n",
                    sanitize_ini_user_fields(&raw)
                ));
            }
        }
        if !combined.is_empty() {
            owned_files.push(("steam_settings.txt".to_string(), combined.into_bytes()));
        }
    }

    let refs: Vec<(&str, &[u8])> = owned_files
        .iter()
        .map(|(n, b)| (n.as_str(), b.as_slice()))
        .collect();
    write_zip_archive(&archive_path, &refs)?;

    #[cfg(windows)]
    {
        let explorer = std::env::var("SystemRoot")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|root| format!(r"{root}\explorer.exe"))
            .unwrap_or_else(|| r"C:\Windows\explorer.exe".to_string());
        let _ = std::process::Command::new(explorer)
            .arg(format!("/select,{}", archive_path.display()))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    Ok(archive_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::DeflateDecoder;
    use std::io::Read;

    #[test]
    fn sanitizes_paths_ips_and_control_chars() {
        let raw = "Opening C:\\Users\\Alice\\AppData\\Local\\LocalMulti\\bridge.log\n\
                   Peer 192.168.1.42 and 192.168.1.5. and local 127.0.0.1 and bad\u{7}char\n\
                   Alt C:/Users/Bob/Games/test.exe JSON C:\\\\Users\\\\Carol\\\\cfg.json\n\
                   Code LM-abcdefghijklmnop Ticket LMIROH-1234567890ab V6 2001:db8::1";
        let clean = sanitize_diagnostic_text(raw);
        assert!(!clean.contains("Alice"));
        assert!(!clean.contains("Bob"));
        assert!(!clean.contains("Carol"));
        assert!(!clean.contains("192.168.1.42"));
        assert!(!clean.contains("192.168.1.5"));
        assert!(!clean.contains("LM-abcdefghijklmnop"));
        assert!(!clean.contains("LMIROH-1234567890ab"));
        assert!(!clean.contains("2001:db8::1"));
        assert!(clean.contains("127.0.0.1"));
        assert!(clean.contains("<IP>."));
        assert!(!clean.contains("Alice"));
        assert!(!clean.contains("Bob"));
        assert!(!clean.contains("192.168.1.42"));
        assert!(!clean.contains('\u{7}'));
        assert!(clean.contains("127.0.0.1"));
        assert!(clean.contains("<IP>"));
        assert!(clean.contains("<USER>"));
    }

    #[test]
    fn writes_valid_deflate_zip_archive() {
        let dir = std::env::temp_dir().join(format!("localmulti_zip_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("out.zip");

        let payload = b"hello localmulti diagnostic report 1234567890";
        write_zip_archive(&zip_path, &[("report.txt", payload)]).unwrap();

        let bytes = fs::read(&zip_path).unwrap();
        assert_eq!(&bytes[0..4], &0x0403_4b50u32.to_le_bytes());
        let crc_stored = u32::from_le_bytes(bytes[14..18].try_into().unwrap());
        let comp_sz = u32::from_le_bytes(bytes[18..22].try_into().unwrap()) as usize;
        let uncomp_sz = u32::from_le_bytes(bytes[22..26].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(bytes[26..28].try_into().unwrap()) as usize;
        let data_start = 30 + name_len;
        assert_eq!(&bytes[30..data_start], b"report.txt");
        assert_eq!(uncomp_sz, payload.len());

        let mut dec = DeflateDecoder::new(&bytes[data_start..data_start + comp_sz]);
        let mut unpacked = Vec::new();
        dec.read_to_end(&mut unpacked).unwrap();
        assert_eq!(unpacked.as_slice(), payload);

        let mut crc = Crc::new();
        crc.update(&unpacked);
        assert_eq!(crc.sum(), crc_stored);

        let _ = fs::remove_dir_all(&dir);
    }
}
