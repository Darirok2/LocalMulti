use std::path::Path;

pub fn decode_console_bytes(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    #[cfg(windows)]
    {
        if let Some(text) = decode_windows_code_page(bytes) {
            return text;
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(windows)]
fn decode_windows_code_page(bytes: &[u8]) -> Option<String> {
    use windows_sys::Win32::Globalization::{MultiByteToWideChar, CP_ACP, CP_OEMCP};
    for cp in [CP_ACP, CP_OEMCP] {
        // SAFETY: MultiByteToWideChar with borrowed input and heap-allocated output.
        unsafe {
            let needed = MultiByteToWideChar(
                cp,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                std::ptr::null_mut(),
                0,
            );
            if needed <= 0 {
                continue;
            }
            let mut wide = vec![0u16; needed as usize];
            let written = MultiByteToWideChar(
                cp,
                0,
                bytes.as_ptr(),
                bytes.len() as i32,
                wide.as_mut_ptr(),
                needed,
            );
            if written <= 0 {
                continue;
            }
            wide.truncate(written as usize);
            return Some(String::from_utf16_lossy(&wide));
        }
    }
    None
}

pub fn display_safe_path(path: &Path) -> String {
    let raw_lossy = path.to_string_lossy();
    let mut raw = if let Some(rest) = raw_lossy.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw_lossy.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw_lossy.into_owned()
    };
    let mut replacements: Vec<(String, &str)> = Vec::new();
    for (key, token) in [
        ("LOCALAPPDATA", "%LOCALAPPDATA%"),
        ("APPDATA", "%APPDATA%"),
        ("TEMP", "%TEMP%"),
        ("TMP", "%TEMP%"),
        ("USERPROFILE", "%USERPROFILE%"),
    ] {
        if let Ok(val) = std::env::var(key) {
            if !val.is_empty() {
                replacements.push((val, token));
            }
        }
    }
    replacements.sort_by_key(|(val, _)| std::cmp::Reverse(val.len()));
    for (prefix, token) in replacements {
        if let Some(rest) = strip_prefix_ignore_ascii_case(&raw, &prefix) {
            raw = format!("{token}{rest}");
            break;
        }
    }
    raw
}

fn strip_prefix_ignore_ascii_case<'a>(hay: &'a str, prefix: &str) -> Option<&'a str> {
    let h = hay.as_bytes();
    let p = prefix.as_bytes();
    if h.len() < p.len() {
        return None;
    }
    if !h[..p.len()]
        .iter()
        .zip(p.iter())
        .all(|(a, b)| a.eq_ignore_ascii_case(b))
    {
        return None;
    }
    Some(&hay[p.len()..])
}

pub fn scrub_tool_output(raw: &str) -> String {
    let mut out = raw.to_string();
    let mut replacements: Vec<(String, &str)> = Vec::new();
    for (key, token) in [
        ("LOCALAPPDATA", "%LOCALAPPDATA%"),
        ("APPDATA", "%APPDATA%"),
        ("TEMP", "%TEMP%"),
        ("TMP", "%TEMP%"),
        ("USERPROFILE", "%USERPROFILE%"),
    ] {
        if let Ok(val) = std::env::var(key) {
            if !val.is_empty() {
                replacements.push((val, token));
            }
        }
    }
    replacements.sort_by_key(|(val, _)| std::cmp::Reverse(val.len()));
    for (prefix, token) in replacements {
        let lower_prefix = prefix.to_ascii_lowercase();
        let mut search_from = 0usize;
        while search_from < out.len() {
            let lower_tail = out[search_from..].to_ascii_lowercase();
            let Some(rel) = lower_tail.find(&lower_prefix) else {
                break;
            };
            let idx = search_from + rel;
            let end = idx + prefix.len();
            if out.is_char_boundary(idx) && out.is_char_boundary(end) {
                out.replace_range(idx..end, token);
                search_from = idx + token.len();
            } else {
                break;
            }
        }
    }
    out.chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn display_safe_path_replaces_localappdata_prefix() {
        let base = std::env::var("LOCALAPPDATA")
            .unwrap_or_else(|_| r"C:\Users\Public\AppData\Local".into());
        let path = PathBuf::from(format!(r"{base}\LocalMulti\tmp\archive.7z"));
        let shown = display_safe_path(&path);
        assert!(
            shown.starts_with("%LOCALAPPDATA%") || shown.contains("LocalMulti"),
            "unexpected display path: {shown}"
        );
        if std::env::var("LOCALAPPDATA").is_ok() {
            assert!(
                !shown.to_ascii_lowercase().contains(r"\users\"),
                "must not keep Users segment when LOCALAPPDATA is set: {shown}"
            );
        }
    }

    #[test]
    fn decode_utf8_console_bytes_roundtrip() {
        let sample = "Ошибка tar: файл не найден";
        assert_eq!(decode_console_bytes(sample.as_bytes()), sample);
    }
}
