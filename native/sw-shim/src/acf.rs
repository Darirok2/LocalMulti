//! Honest read-only parser for local Steam `appmanifest_<appId>.acf` files.
//! Extracts ONLY genuinely installed DLC AppIDs (`"dlcappid"` under `InstalledDepots`);
//! falls back to depot IDs only if a manifest contains no `"dlcappid"` entries.
//! Never unlocks unowned DLCs.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

const MAX_ACF_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Parses installed DLC AppIDs (`"dlcappid"`) from `"InstalledDepots"` in a Valve KeyValues ACF file.
pub fn parse_installed_depots_from_acf(raw: &str) -> BTreeSet<u32> {
    let mut dlc_ids = BTreeSet::new();
    let mut depots = BTreeSet::new();
    let mut in_installed_depots = false;
    let mut brace_depth = 0usize;
    let mut section_depth = 0usize;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed == "{" {
            brace_depth += 1;
            continue;
        }
        if trimmed == "}" {
            if in_installed_depots && brace_depth == section_depth {
                in_installed_depots = false;
            }
            brace_depth = brace_depth.saturating_sub(1);
            continue;
        }
        let mut parts = trimmed.split('"').filter(|s| !s.trim().is_empty());
        let Some(first_tok) = parts.next() else {
            continue;
        };
        if !in_installed_depots && first_tok.eq_ignore_ascii_case("InstalledDepots") {
            in_installed_depots = true;
            section_depth = brace_depth + 1;
            continue;
        }
        if in_installed_depots && brace_depth == section_depth {
            if let Ok(depot_id) = first_tok.parse::<u32>() {
                if depot_id > 0 {
                    depots.insert(depot_id);
                }
            }
        } else if in_installed_depots
            && brace_depth == section_depth + 1
            && first_tok.eq_ignore_ascii_case("dlcappid")
        {
            if let Some(val) = parts.next() {
                if let Ok(dlc_id) = val.parse::<u32>() {
                    if dlc_id > 0 {
                        dlc_ids.insert(dlc_id);
                    }
                }
            }
        }
    }
    if !dlc_ids.is_empty() {
        dlc_ids
    } else {
        depots
    }
}

/// Reads installed DLC/depot IDs from `<steamapps>/appmanifest_<app_id>.acf` if present (read-only).
pub fn read_installed_depots_for_game(game_dir: &Path, app_id: &str) -> BTreeSet<u32> {
    if app_id.is_empty() || !app_id.bytes().all(|b| b.is_ascii_digit()) {
        return BTreeSet::new();
    }
    for anc in game_dir.ancestors() {
        if anc
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))
        {
            let acf_path = anc.join(format!("appmanifest_{app_id}.acf"));
            let Ok(meta) = fs::symlink_metadata(&acf_path) else {
                continue;
            };
            if !meta.file_type().is_file() || meta.len() > MAX_ACF_FILE_BYTES {
                continue;
            }
            if let Ok(text) = fs::read_to_string(acf_path) {
                return parse_installed_depots_from_acf(&text);
            }
        }
    }
    BTreeSet::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_only_installed_depots_from_acf() {
        let sample = r#"
"AppState"
{
    "appid"         "123456"
    "name"          "Example"
    "InstalledDepots"
    {
        "123457"
        {
            "manifest"  "1111111"
            "size"      "1024"
        }
        "123458"
        {
            "manifest"  "2222222"
            "dlcappid"  "123999"
        }
    }
    "UserConfig"
    {
        "language"      "russian"
    }
}
"#;
        let ids = parse_installed_depots_from_acf(sample);
        assert!(ids.contains(&123999));
        assert!(!ids.contains(&123456));
        assert!(!ids.contains(&999999));
    }
}
