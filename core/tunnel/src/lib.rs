//! Unified tunnel transport abstraction (`TunnelProvider`) and built-in
//! `IrohTunnelProvider` (QUIC + UDP NAT hole punching + relay fallback).

pub mod iroh_provider;
pub mod ticket;

pub use iroh_provider::IrohTunnelProvider;
pub use ticket::{IrohTicket, TicketPortSpec};

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TunnelProto {
    Udp,
    Tcp,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TunnelPortSpec {
    pub id: String,
    pub proto: TunnelProto,
    pub local_addr: SocketAddr,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStatus {
    pub provider: String,
    pub available: bool,
    pub active_mode: Option<String>,
    pub share_token: Option<String>,
    pub connection_kind: Option<String>,
    pub rtt_ms: Option<u32>,
    pub endpoints: HashMap<String, String>,
}

impl TunnelStatus {
    pub fn idle(provider: &str, available: bool) -> Self {
        Self {
            provider: provider.to_string(),
            available,
            active_mode: None,
            share_token: None,
            connection_kind: None,
            rtt_ms: None,
            endpoints: HashMap::new(),
        }
    }
}

pub trait TunnelProvider: Send + Sync {
    fn id(&self) -> &'static str;
    fn status(&self) -> TunnelStatus;
    fn expose(&self, ports: &[TunnelPortSpec]) -> Result<TunnelStatus, String>;
    fn connect(&self, share_token: &str) -> Result<TunnelStatus, String>;
    fn update_game_port(&self, new_game_port: u16) -> Result<(), String>;
    fn stop(&self) -> TunnelStatus;
}
