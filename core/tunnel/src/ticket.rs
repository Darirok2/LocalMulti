//! Compact, strictly validated `LMIROH-...` ticket codec.

use crate::TunnelProto;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};

pub const IROH_TICKET_PREFIX: &str = "LMIROH-";
pub const MAX_IROH_TICKET_LEN: usize = 1800;
const MAX_TICKET_PORTS: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TicketPortSpec {
    pub id: String,
    pub proto: TunnelProto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IrohTicket {
    pub v: u8,
    pub addr: EndpointAddr,
    pub ports: Vec<TicketPortSpec>,
}

fn is_valid_port_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 24
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

impl IrohTicket {
    pub fn new(addr: EndpointAddr, ports: Vec<TicketPortSpec>) -> Result<Self, String> {
        let ticket = Self { v: 1, addr, ports };
        ticket.validate()?;
        Ok(ticket)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.v != 1 {
            return Err("Неподдерживаемая версия iroh-тикета".to_string());
        }
        if self.ports.is_empty() || self.ports.len() > MAX_TICKET_PORTS {
            return Err("Некорректный список портов в iroh-тикете".to_string());
        }
        for p in &self.ports {
            if !is_valid_port_id(&p.id) {
                return Err(format!(
                    "Некорректный идентификатор порта в тикете: {}",
                    p.id
                ));
            }
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<String, String> {
        self.validate()?;
        let json = serde_json::to_vec(self)
            .map_err(|e| format!("Ошибка сериализации iroh-тикета: {e}"))?;
        let token = format!("{IROH_TICKET_PREFIX}{}", URL_SAFE_NO_PAD.encode(&json));
        if token.len() > MAX_IROH_TICKET_LEN {
            return Err("Слишком длинный iroh-тикет".to_string());
        }
        Ok(token)
    }

    pub fn decode(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_IROH_TICKET_LEN {
            return Err("Некорректная длина iroh-тикета".to_string());
        }
        let encoded = trimmed
            .strip_prefix(IROH_TICKET_PREFIX)
            .ok_or_else(|| "Тикет должен начинаться с LMIROH-".to_string())?;
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded.as_bytes())
            .map_err(|_| "Некорректная base64url-кодировка iroh-тикета".to_string())?;
        let ticket: Self = serde_json::from_slice(&bytes)
            .map_err(|_| "Повреждённая структура iroh-тикета".to_string())?;
        ticket.validate()?;
        Ok(ticket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;
    use std::net::SocketAddr;

    #[test]
    fn roundtrips_and_validates_iroh_ticket() {
        let key = SecretKey::generate();
        let addr = EndpointAddr::new(key.public())
            .with_ip_addr("127.0.0.1:47821".parse::<SocketAddr>().unwrap());
        let ports = vec![
            TicketPortSpec {
                id: "session".to_string(),
                proto: TunnelProto::Udp,
            },
            TicketPortSpec {
                id: "transfer".to_string(),
                proto: TunnelProto::Tcp,
            },
        ];
        let ticket = IrohTicket::new(addr, ports.clone()).unwrap();
        let encoded = ticket.encode().unwrap();
        assert!(encoded.starts_with(IROH_TICKET_PREFIX));

        let decoded = IrohTicket::decode(&encoded).unwrap();
        assert_eq!(decoded.addr.id, ticket.addr.id);
        assert_eq!(decoded.ports, ports);

        assert!(IrohTicket::decode("BAD-TOKEN").is_err());
        assert!(IrohTicket::decode("LMIROH-%%%").is_err());
    }
}
