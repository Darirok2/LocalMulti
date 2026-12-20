use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use localmulti_protocol::sanitize_text;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

const INVITE_PREFIX: &str = "LM-";
const MAX_INVITE_RAW_LEN: usize = 4096;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InvitePayload {
    pub v: u8,
    #[serde(default)]
    pub app_id: Option<String>,
    pub game_name: String,
    pub room_name: String,
    #[serde(default)]
    pub porthole_code: Option<String>,
    #[serde(default)]
    pub direct_addr: Option<String>,
    #[serde(default)]
    pub tunnel_provider: Option<String>,
    #[serde(default)]
    pub tunnel_ticket: Option<String>,
    pub launch_mode: String,
    #[serde(default)]
    pub manifest_hash: Option<String>,
}

/// Extracts a candidate `LM-...` invite code from plain text, clipboard content,
/// or a `localmulti://join/<LM-...>` deep link.
pub fn extract_invite_code_from_text(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_INVITE_RAW_LEN + 64 {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let candidate = if let Some(idx) = lower.find("localmulti://join/") {
        let rest = &trimmed[idx + "localmulti://join/".len()..];
        rest.split(['?', '#', '&', ' ', '\r', '\n', '\t', '"', '\''])
            .next()?
            .trim()
            .trim_end_matches('/')
    } else {
        let idx = trimmed.find(INVITE_PREFIX)?;
        trimmed[idx..]
            .split([' ', '\r', '\n', '\t', '"', '\'', '<', '>', ')'])
            .next()?
            .trim()
    };
    let candidate = candidate.strip_prefix("%20").unwrap_or(candidate);
    if candidate.starts_with(INVITE_PREFIX)
        && candidate.len() >= 8
        && candidate.len() <= MAX_INVITE_RAW_LEN
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Some(candidate.to_string())
    } else {
        None
    }
}

fn validate_porthole_token(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Некорректный код Porthole внутри приглашения".to_string());
    }
    Ok(trimmed.to_string())
}

fn normalize_payload(mut payload: InvitePayload) -> Result<InvitePayload, String> {
    if payload.v == 0 || payload.v > 2 {
        return Err("Неподдерживаемая версия кода приглашения".to_string());
    }

    payload.game_name = sanitize_text(&payload.game_name, 64);
    if payload.game_name.is_empty() {
        return Err("В приглашении отсутствует название игры".to_string());
    }

    payload.room_name = sanitize_text(&payload.room_name, 48);
    if payload.room_name.is_empty() {
        payload.room_name = "Комната".to_string();
    }

    payload.app_id = payload.app_id.and_then(|id| {
        let digits: String = id.trim().chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.is_empty() || digits.len() > 16 {
            None
        } else {
            Some(digits)
        }
    });

    payload.porthole_code = match payload.porthole_code {
        Some(c) if !c.trim().is_empty() => Some(validate_porthole_token(&c)?),
        _ => None,
    };

    payload.direct_addr = match payload.direct_addr {
        Some(addr) if !addr.trim().is_empty() => {
            let trimmed = addr.trim();
            let parsed: SocketAddr = trimmed
                .parse()
                .map_err(|_| "Некорректный IP:Port внутри приглашения".to_string())?;
            if parsed.port() < 1024 {
                return Err("Порт внутри приглашения должен быть >= 1024".to_string());
            }
            if parsed.ip().is_unspecified() || parsed.ip().is_multicast() {
                return Err("Недопустимый адрес внутри приглашения".to_string());
            }
            if let SocketAddr::V4(v4) = parsed {
                if v4.ip().is_broadcast() {
                    return Err("Broadcast-адрес недопустим внутри приглашения".to_string());
                }
            }
            Some(parsed.to_string())
        }
        _ => None,
    };

    payload.tunnel_provider = payload.tunnel_provider.and_then(|p| {
        let clean = p.trim().to_ascii_lowercase();
        if clean.is_empty()
            || clean.len() > 32
            || !clean
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            None
        } else {
            Some(clean)
        }
    });

    payload.tunnel_ticket = match payload.tunnel_ticket {
        Some(t) if !t.trim().is_empty() => {
            let trimmed = t.trim();
            if trimmed.len() > 2600 || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err("Некорректный тикет туннеля внутри приглашения".to_string());
            }
            Some(trimmed.to_string())
        }
        _ => None,
    };

    if payload.porthole_code.is_none()
        && payload.direct_addr.is_none()
        && payload.tunnel_ticket.is_none()
    {
        return Err("В приглашении нет ни кода туннеля, ни адреса комнаты".to_string());
    }

    payload.launch_mode = match payload.launch_mode.as_str() {
        "steam" | "bridge" | "direct" => payload.launch_mode,
        _ => "bridge".to_string(),
    };

    payload.manifest_hash = payload.manifest_hash.and_then(|h| {
        let clean: String = h
            .trim()
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .take(64)
            .collect();
        if clean.is_empty() {
            None
        } else {
            Some(clean)
        }
    });

    Ok(payload)
}

/// Encodes room and mod metadata into a single pasteable `LM-...` invite string.
pub fn encode_invite_code(payload: &InvitePayload) -> Result<String, String> {
    let clean = normalize_payload(payload.clone())?;
    let json = serde_json::to_string(&clean)
        .map_err(|e| format!("Не удалось сформировать код приглашения: {e}"))?;
    let encoded = URL_SAFE_NO_PAD.encode(json.as_bytes());
    let result = format!("{INVITE_PREFIX}{encoded}");
    if result.len() > MAX_INVITE_RAW_LEN {
        return Err("Код приглашения превышает допустимый размер".to_string());
    }
    Ok(result)
}

/// Decodes and validates an `LM-...` invite string.
pub fn decode_invite_code(raw: &str) -> Result<InvitePayload, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Код приглашения пустой".to_string());
    }
    if trimmed.len() > MAX_INVITE_RAW_LEN {
        return Err("Код приглашения слишком длинный".to_string());
    }
    let body = trimmed
        .strip_prefix(INVITE_PREFIX)
        .ok_or_else(|| "Код приглашения должен начинаться с префикса LM-".to_string())?;
    let bytes = URL_SAFE_NO_PAD
        .decode(body)
        .map_err(|_| "Не удалось расшифровать код приглашения (повреждён Base64)".to_string())?;
    let decoded: InvitePayload = serde_json::from_slice(&bytes)
        .map_err(|_| "Некорректный формат данных внутри кода приглашения".to_string())?;
    normalize_payload(decoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_roundtrip_and_sanitization() {
        let payload = InvitePayload {
            v: 1,
            app_id: Some("5288650".to_string()),
            game_name: "Love\n Locks".to_string(),
            room_name: "Coop\tSession".to_string(),
            porthole_code: Some("SHARE-91AB".to_string()),
            direct_addr: Some("192.168.1.25:47821".to_string()),
            tunnel_provider: None,
            tunnel_ticket: None,
            launch_mode: "bridge".to_string(),
            manifest_hash: Some("9f84b2c1".to_string()),
        };

        let code = encode_invite_code(&payload).unwrap();
        assert!(code.starts_with("LM-"));
        let decoded = decode_invite_code(&code).unwrap();
        assert_eq!(decoded.game_name, "Love Locks");
        assert_eq!(decoded.room_name, "CoopSession");
        assert_eq!(decoded.app_id.as_deref(), Some("5288650"));
        assert_eq!(decoded.porthole_code.as_deref(), Some("SHARE-91AB"));
        assert_eq!(decoded.direct_addr.as_deref(), Some("192.168.1.25:47821"));

        let v2 = InvitePayload {
            v: 2,
            app_id: Some("5520870".to_string()),
            game_name: "Carrot Planet".to_string(),
            room_name: "Iroh Room".to_string(),
            porthole_code: None,
            direct_addr: None,
            tunnel_provider: Some("iroh".to_string()),
            tunnel_ticket: Some("LMIROH-AAAA_BBBB".to_string()),
            launch_mode: "bridge".to_string(),
            manifest_hash: None,
        };
        let v2_code = encode_invite_code(&v2).unwrap();
        let v2_dec = decode_invite_code(&v2_code).unwrap();
        assert_eq!(v2_dec.v, 2);
        assert_eq!(v2_dec.tunnel_provider.as_deref(), Some("iroh"));
        assert_eq!(v2_dec.tunnel_ticket.as_deref(), Some("LMIROH-AAAA_BBBB"));
        assert_eq!(
            extract_invite_code_from_text(&format!("localmulti://join/{v2_code}")).as_deref(),
            Some(v2_code.as_str())
        );
        assert_eq!(
            extract_invite_code_from_text(&format!(
                "https://darirok2.github.io/LocalMulti/join/#{v2_code}"
            ))
            .as_deref(),
            Some(v2_code.as_str())
        );
    }

    #[test]
    fn rejects_invalid_and_oversized_invites() {
        assert!(decode_invite_code("").is_err());
        assert!(decode_invite_code("PORTHOLE-1234").is_err());
        assert!(decode_invite_code("LM-!!!not-base64!!!").is_err());
        let huge = format!("LM-{}", "a".repeat(MAX_INVITE_RAW_LEN + 10));
        assert!(decode_invite_code(&huge).is_err());

        let bad_addr = InvitePayload {
            v: 1,
            app_id: None,
            game_name: "Test".to_string(),
            room_name: "Room".to_string(),
            porthole_code: None,
            direct_addr: Some("127.0.0.1:80".to_string()),
            tunnel_provider: None,
            tunnel_ticket: None,
            launch_mode: "bridge".to_string(),
            manifest_hash: None,
        };
        assert!(encode_invite_code(&bad_addr).is_err());
    }
}
