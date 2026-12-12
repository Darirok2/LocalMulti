#![forbid(unsafe_code)]

pub mod lan;

use localmulti_protocol::net::LanPacket;
use std::fmt;
use std::net::SocketAddr;

#[derive(Debug)]
pub enum TransportError {
    Io(std::io::Error),
    Protocol(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportError::Io(e) => write!(f, "Ошибка сети: {e}"),
            TransportError::Protocol(msg) => write!(f, "Ошибка протокола: {msg}"),
        }
    }
}

impl std::error::Error for TransportError {}

impl From<std::io::Error> for TransportError {
    fn from(err: std::io::Error) -> Self {
        TransportError::Io(err)
    }
}

#[derive(Debug, Clone)]
pub struct ReceivedPacket {
    pub from: SocketAddr,
    pub packet: LanPacket,
}

pub trait Transport {
    fn send_discovery(&self, packet: &LanPacket) -> Result<(), TransportError>;
    fn poll_discovery(&self) -> Result<Option<ReceivedPacket>, TransportError>;
    fn send_packet(&self, target: SocketAddr, packet: &LanPacket) -> Result<(), TransportError>;
    fn poll_packet(&self) -> Result<Option<ReceivedPacket>, TransportError>;
    fn local_session_port(&self) -> u16;
    fn local_discovery_port(&self) -> u16;
}
