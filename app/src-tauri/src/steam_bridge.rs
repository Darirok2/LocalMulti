use std::fs;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

pub const STEAM_LAN_DEFAULT_PORT: u16 = 47584;
pub const STEAM_LAN_PORTHOLE_CLIENT_PORT: u16 = 47586;

#[derive(Debug, Clone)]
pub struct SteamBridgeLaunchParams {
    pub game_id: String,
    pub steam_app_id: Option<String>,
    pub player_name: String,
    pub instance_id: u32,
    pub session_role: String,
    pub host_addr: Option<String>,
    pub peer_addrs: Vec<String>,
    pub porthole_game_endpoint: Option<String>,
    pub custom_game_port: Option<u16>,
}

#[derive(Debug, Clone)]
pub struct PreparedSteamBridge {
    pub steam_api64_path: PathBuf,
    #[cfg_attr(not(test), allow(dead_code))]
    pub runtime_dir: PathBuf,
    #[cfg_attr(not(test), allow(dead_code))]
    pub steam_id64: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    pub listen_port: u16,
    #[cfg_attr(not(test), allow(dead_code))]
    pub broadcast_targets: Vec<String>,
    pub broadcast_ipv4s: Vec<String>,
}

/// Computes a deterministic, public-range 64-bit SteamID from sanitized player name and instance ID.
pub fn deterministic_steam_id64(player_name: &str, instance_id: u32) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let prime: u64 = 0x0100_0000_01b3;
    for b in player_name.trim().as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(prime);
    }
    for b in instance_id.to_le_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(prime);
    }
    76_561_198_000_000_000u64 + (hash % 999_999_999u64)
}

fn sanitize_game_slug(game_id: &str) -> String {
    let slug: String = game_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    if slug.is_empty() {
        "game".to_string()
    } else {
        slug
    }
}

fn extract_ipv4(endpoint_or_ip: &str) -> Option<Ipv4Addr> {
    let trimmed = endpoint_or_ip.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = trimmed.split_once(':').map(|(ip, _)| ip).unwrap_or(trimmed);
    let ip: Ipv4Addr = candidate.parse().ok()?;
    if ip.is_unspecified() || ip.is_broadcast() {
        return None;
    }
    Some(ip)
}

fn push_unique(list: &mut Vec<String>, value: String) {
    if !list.iter().any(|existing| existing == &value) {
        list.push(value);
    }
}

/// Collects deduplicated broadcast targets and IPv4 addresses from room peers and Porthole endpoints.
pub fn collect_broadcast_lists(
    host_addr: Option<&str>,
    peer_addrs: &[String],
    porthole_game_endpoint: Option<&str>,
) -> (Vec<String>, Vec<String>) {
    let mut targets = Vec::new();
    let mut ipv4s = Vec::new();

    if let Some(ep) = porthole_game_endpoint
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        push_unique(&mut targets, ep.to_string());
        if let Some(ip) = extract_ipv4(ep) {
            push_unique(&mut ipv4s, ip.to_string());
        }
    }

    for raw in host_addr
        .into_iter()
        .chain(peer_addrs.iter().map(String::as_str))
    {
        if let Some(ip) = extract_ipv4(raw) {
            let ip_str = ip.to_string();
            push_unique(&mut targets, ip_str.clone());
            push_unique(&mut ipv4s, ip_str);
        }
    }

    (targets, ipv4s)
}

fn ensure_regular_file(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("Не удалось проверить файл {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!(
            "Файл {} должен быть обычным файлом (не симлинком)",
            path.display()
        ));
    }
    Ok(())
}

fn sync_dll_if_needed(src: &Path, dst: &Path) -> Result<(), String> {
    ensure_regular_file(src)?;
    let src_meta = fs::metadata(src)
        .map_err(|e| format!("Ошибка чтения метаданных {}: {e}", src.display()))?;

    let needs_copy = match fs::metadata(dst) {
        Ok(dst_meta) => {
            dst_meta.len() != src_meta.len() || dst_meta.modified().ok() != src_meta.modified().ok()
        }
        Err(_) => true,
    };

    if needs_copy {
        fs::copy(src, dst).map_err(|e| {
            format!(
                "Не удалось скопировать {} в изолированную среду {}: {e}",
                src.display(),
                dst.display()
            )
        })?;
    }
    Ok(())
}

/// Prepares an isolated Steamworks LAN runtime directory and `steam_settings` configuration
/// under `data_root` (never modifying any file inside the game's directory).
pub fn prepare_steam_bridge_runtime(
    data_root: &Path,
    steam_bridge_dir: &Path,
    params: &SteamBridgeLaunchParams,
) -> Result<PreparedSteamBridge, String> {
    let src_api64 = steam_bridge_dir.join("steam_api64.dll");
    if !src_api64.exists() {
        return Err(format!(
            "Внешний Steam-мост не найден: {}",
            src_api64.display()
        ));
    }
    ensure_regular_file(&src_api64)?;

    let safe_slug = sanitize_game_slug(&params.game_id);
    let runtime_dir = data_root.join("runtime").join(&safe_slug);
    let settings_dir = runtime_dir.join("steam_settings");
    let saves_dir = data_root.join("saves").join(&safe_slug);

    fs::create_dir_all(&settings_dir)
        .map_err(|e| format!("Не удалось создать папку steam_settings: {e}"))?;
    fs::create_dir_all(&saves_dir)
        .map_err(|e| format!("Не удалось создать изолированную папку сохранений: {e}"))?;

    let dst_api64 = runtime_dir.join("steam_api64.dll");
    sync_dll_if_needed(&src_api64, &dst_api64)?;

    let src_api32 = steam_bridge_dir.join("steam_api.dll");
    if src_api32.is_file() {
        let _ = sync_dll_if_needed(&src_api32, &runtime_dir.join("steam_api.dll"));
    }

    let base_port = params.custom_game_port.unwrap_or(STEAM_LAN_DEFAULT_PORT);
    let listen_port = if params.session_role == "client" && params.porthole_game_endpoint.is_some()
    {
        if base_port == STEAM_LAN_PORTHOLE_CLIENT_PORT {
            base_port.saturating_add(1)
        } else {
            STEAM_LAN_PORTHOLE_CLIENT_PORT
        }
    } else {
        base_port
    };

    let (broadcast_targets, broadcast_ipv4s) = collect_broadcast_lists(
        params.host_addr.as_deref(),
        &params.peer_addrs,
        params.porthole_game_endpoint.as_deref(),
    );

    let effective_name = if params.player_name.trim().is_empty() {
        "Player".to_string()
    } else if params.instance_id > 1 {
        format!("{}_{}", params.player_name.trim(), params.instance_id)
    } else {
        params.player_name.trim().to_string()
    };
    let steam_id64 = deterministic_steam_id64(&effective_name, params.instance_id);

    // Classic Goldberg text config files
    fs::write(settings_dir.join("force_account_name.txt"), &effective_name)
        .map_err(|e| format!("Ошибка записи force_account_name.txt: {e}"))?;
    fs::write(
        settings_dir.join("force_steamid.txt"),
        steam_id64.to_string(),
    )
    .map_err(|e| format!("Ошибка записи force_steamid.txt: {e}"))?;
    fs::write(
        settings_dir.join("force_listen_port.txt"),
        listen_port.to_string(),
    )
    .map_err(|e| format!("Ошибка записи force_listen_port.txt: {e}"))?;
    fs::write(settings_dir.join("force_language.txt"), "russian")
        .map_err(|e| format!("Ошибка записи force_language.txt: {e}"))?;
    fs::write(
        settings_dir.join("local_save.txt"),
        saves_dir.to_string_lossy().as_ref(),
    )
    .map_err(|e| format!("Ошибка записи local_save.txt: {e}"))?;

    if let Some(app_id) = params
        .steam_app_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
    {
        fs::write(settings_dir.join("steam_appid.txt"), app_id)
            .map_err(|e| format!("Ошибка записи steam_appid.txt: {e}"))?;
    }

    let broadcasts_body = broadcast_targets.join("\n");
    fs::write(settings_dir.join("custom_broadcasts.txt"), &broadcasts_body)
        .map_err(|e| format!("Ошибка записи custom_broadcasts.txt: {e}"))?;

    // Modern gbe_fork INI config files
    let user_ini = format!(
        "[user::general]\naccount_name={effective_name}\naccount_steamid={steam_id64}\nlanguage=russian\n[user::saves]\nlocal_save_path={}\n",
        saves_dir.to_string_lossy()
    );
    fs::write(settings_dir.join("configs.user.ini"), user_ini)
        .map_err(|e| format!("Ошибка записи configs.user.ini: {e}"))?;

    let main_ini = format!(
        "[main::connectivity]\nlisten_port={listen_port}\ndisable_networking=0\ndisable_lan_only=0\n"
    );
    fs::write(settings_dir.join("configs.main.ini"), main_ini)
        .map_err(|e| format!("Ошибка записи configs.main.ini: {e}"))?;

    Ok(PreparedSteamBridge {
        steam_api64_path: dst_api64,
        runtime_dir,
        steam_id64,
        listen_port,
        broadcast_targets,
        broadcast_ipv4s,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_steam_id64_is_valid_and_distinct() {
        let a = deterministic_steam_id64("PlayerOne", 1);
        let a2 = deterministic_steam_id64("PlayerOne", 2);
        let b = deterministic_steam_id64("FriendTwo", 1);
        assert_eq!(a, deterministic_steam_id64("PlayerOne", 1));
        assert_ne!(a, a2);
        assert_ne!(a, b);
        assert!(a >= 76_561_198_000_000_000);
        assert!(a < 76_561_199_000_000_000);
    }

    #[test]
    fn prepares_isolated_runtime_and_avoids_porthole_port_collision() {
        let temp_root =
            std::env::temp_dir().join(format!("localmulti_sb_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_root);
        let data_root = temp_root.join("data");
        let bridge_src = temp_root.join("bridge_src");
        fs::create_dir_all(&bridge_src).unwrap();
        fs::write(bridge_src.join("steam_api64.dll"), b"MZ_FAKE_BRIDGE_DLL").unwrap();

        let params = SteamBridgeLaunchParams {
            game_id: "steam_5288650".to_string(),
            steam_app_id: Some("5288650".to_string()),
            player_name: "PlayerOne".to_string(),
            instance_id: 1,
            session_role: "client".to_string(),
            host_addr: Some("10.8.0.1:47821".to_string()),
            peer_addrs: vec!["10.8.0.2:47821".to_string(), "10.8.0.1:47821".to_string()],
            porthole_game_endpoint: Some("127.0.0.1:47584".to_string()),
            custom_game_port: None,
        };

        let prep = prepare_steam_bridge_runtime(&data_root, &bridge_src, &params).unwrap();
        assert!(prep.steam_api64_path.is_file());
        assert_eq!(prep.listen_port, STEAM_LAN_PORTHOLE_CLIENT_PORT);
        assert!(prep
            .broadcast_targets
            .iter()
            .any(|t| t == "127.0.0.1:47584"));
        assert!(prep.broadcast_ipv4s.contains(&"127.0.0.1".to_string()));
        assert!(prep.broadcast_ipv4s.contains(&"10.8.0.1".to_string()));

        let settings = prep.runtime_dir.join("steam_settings");
        assert_eq!(
            fs::read_to_string(settings.join("steam_appid.txt")).unwrap(),
            "5288650"
        );
        let user_ini = fs::read_to_string(settings.join("configs.user.ini")).unwrap();
        assert!(user_ini.contains("account_name=PlayerOne"));
        assert!(user_ini.contains(&format!("account_steamid={}", prep.steam_id64)));
        let main_ini = fs::read_to_string(settings.join("configs.main.ini")).unwrap();
        assert!(main_ini.contains("listen_port=47586"));
        let broadcasts = fs::read_to_string(settings.join("custom_broadcasts.txt")).unwrap();
        assert!(broadcasts.contains("127.0.0.1:47584"));

        let _ = fs::remove_dir_all(&temp_root);
    }
}
