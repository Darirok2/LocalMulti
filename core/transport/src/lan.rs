use crate::{ReceivedPacket, Transport, TransportError};
use localmulti_protocol::net::LanPacket;
use localmulti_protocol::MAX_UDP_PACKET_SIZE;
use socket2::{Domain, Protocol, Socket, Type};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};

const LOOPBACK_PORT_OFFSET: u16 = 20;
const LOOPBACK_SLOT_COUNT: u16 = 6;

pub struct LanTransport {
    discovery_socket: UdpSocket,
    loopback_socket: Option<UdpSocket>,
    loopback_port: Option<u16>,
    session_socket: UdpSocket,
    discovery_port: u16,
    session_port: u16,
    effective_bind_ip: Ipv4Addr,
    broadcast_addrs: Vec<Ipv4Addr>,
    local_loopback_discovery: bool,
}

impl LanTransport {
    pub fn new(
        bind_ip: Ipv4Addr,
        discovery_port: u16,
        preferred_session_port: u16,
        broadcast_addrs: Vec<Ipv4Addr>,
        local_loopback_discovery: bool,
    ) -> Result<Self, TransportError> {
        let discovery_socket = match bind_reusable_udp(Ipv4Addr::UNSPECIFIED, discovery_port, true)
        {
            Ok(sock) => sock,
            Err(e) => {
                eprintln!(
                    "localmulti-transport warning: порт discovery {} недоступен ({e}), используется динамический порт",
                    discovery_port
                );
                bind_reusable_udp(Ipv4Addr::UNSPECIFIED, 0, true)?
            }
        };
        let actual_discovery_port = discovery_socket.local_addr()?.port();

        let (loopback_socket, loopback_port) = bind_loopback_slot(actual_discovery_port);

        let (session_socket, effective_bind_ip) = match bind_session_with_fallback(
            bind_ip,
            preferred_session_port,
        ) {
            Ok(sock) => (sock, bind_ip),
            Err(e) if bind_ip != Ipv4Addr::UNSPECIFIED => {
                eprintln!(
                        "localmulti-transport warning: сохранённый IP интерфейса {} недоступен ({e}), откат к 0.0.0.0",
                        bind_ip
                    );
                (
                    bind_session_with_fallback(Ipv4Addr::UNSPECIFIED, preferred_session_port)?,
                    Ipv4Addr::UNSPECIFIED,
                )
            }
            Err(e) => return Err(e),
        };
        let actual_session_port = session_socket.local_addr()?.port();

        Ok(Self {
            discovery_socket,
            loopback_socket,
            loopback_port,
            session_socket,
            discovery_port: actual_discovery_port,
            session_port: actual_session_port,
            effective_bind_ip,
            broadcast_addrs,
            local_loopback_discovery,
        })
    }

    pub fn effective_bind_ip(&self) -> Ipv4Addr {
        self.effective_bind_ip
    }

    pub fn update_network(
        &mut self,
        bind_ip: Ipv4Addr,
        preferred_session_port: u16,
        broadcast_addrs: Vec<Ipv4Addr>,
        local_loopback_discovery: bool,
    ) -> Result<(), TransportError> {
        let current_ip = match self.session_socket.local_addr()?.ip() {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
        };
        if current_ip != bind_ip || preferred_session_port != self.session_port {
            // Rebinding the same port on another address (e.g. adapter IP -> 0.0.0.0) while
            // our own socket still holds it fails with WSAEADDRINUSE on Windows, and the
            // fallback would silently move the session to a different port that invites and
            // tunnels do not know about. Release the old socket first in that case.
            let old_addr = self.session_socket.local_addr()?;
            if preferred_session_port == self.session_port {
                self.session_socket = bind_reusable_udp(Ipv4Addr::LOCALHOST, 0, false)?;
            }
            let (new_session, effective_ip) = match bind_session_with_fallback(
                bind_ip,
                preferred_session_port,
            ) {
                Ok(sock) => (sock, bind_ip),
                Err(e) if bind_ip != Ipv4Addr::UNSPECIFIED => {
                    eprintln!(
                            "localmulti-transport warning: интерфейс {} недоступен ({e}), откат к 0.0.0.0",
                            bind_ip
                        );
                    (
                        bind_session_with_fallback(Ipv4Addr::UNSPECIFIED, preferred_session_port)?,
                        Ipv4Addr::UNSPECIFIED,
                    )
                }
                Err(e) => {
                    if let Ok(restored) = UdpSocket::bind(old_addr) {
                        let _ = restored.set_nonblocking(true);
                        let _ = restored.set_broadcast(true);
                        self.session_socket = restored;
                    }
                    return Err(e);
                }
            };
            self.session_port = new_session.local_addr()?.port();
            self.session_socket = new_session;
            self.effective_bind_ip = effective_ip;
        }
        self.broadcast_addrs = broadcast_addrs;
        self.local_loopback_discovery = local_loopback_discovery;
        Ok(())
    }

    fn poll_from_socket(socket: &UdpSocket) -> Result<Option<ReceivedPacket>, TransportError> {
        let mut buf = [0u8; MAX_UDP_PACKET_SIZE];
        match socket.recv_from(&mut buf) {
            Ok((len, from)) => {
                let packet = LanPacket::decode_and_validate(&buf[..len])
                    .map_err(TransportError::Protocol)?;
                Ok(Some(ReceivedPacket { from, packet }))
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            // On Windows, ICMP Port Unreachable after sending to a closed UDP peer returns ConnReset.
            Err(e) if e.kind() == ErrorKind::ConnectionReset => Ok(None),
            Err(e) => Err(TransportError::Io(e)),
        }
    }
}

impl Transport for LanTransport {
    fn send_discovery(&self, packet: &LanPacket) -> Result<(), TransportError> {
        let bytes = serde_json::to_vec(packet)
            .map_err(|e| TransportError::Protocol(format!("Ошибка сериализации: {e}")))?;
        if bytes.len() > MAX_UDP_PACKET_SIZE {
            return Err(TransportError::Protocol(
                "Discovery-пакет превышает лимит 64 KiB".to_string(),
            ));
        }

        let mut sent_any = false;
        let mut last_err = None;

        for bcast in &self.broadcast_addrs {
            let target = SocketAddr::V4(SocketAddrV4::new(*bcast, self.discovery_port));
            match self.session_socket.send_to(&bytes, target) {
                Ok(_) => sent_any = true,
                Err(e) => last_err = Some(e),
            }
        }

        if (!self.broadcast_addrs.is_empty()
            && !self.broadcast_addrs.contains(&Ipv4Addr::BROADCAST))
            || (self.broadcast_addrs.is_empty() && !self.local_loopback_discovery)
        {
            let global_bcast =
                SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, self.discovery_port));
            match self.session_socket.send_to(&bytes, global_bcast) {
                Ok(_) => sent_any = true,
                Err(e) => last_err = Some(e),
            }
        }

        if self.local_loopback_discovery {
            let base = self.discovery_port.saturating_add(LOOPBACK_PORT_OFFSET);
            for offset in 0..LOOPBACK_SLOT_COUNT {
                let Some(port) = base.checked_add(offset) else {
                    continue;
                };
                if Some(port) == self.loopback_port {
                    continue;
                }
                let loopback_target = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
                match self.session_socket.send_to(&bytes, loopback_target) {
                    Ok(_) => sent_any = true,
                    Err(e) => last_err = Some(e),
                }
            }
        }

        if !sent_any {
            if let Some(err) = last_err {
                return Err(TransportError::Io(err));
            }
        }

        Ok(())
    }

    fn poll_discovery(&self) -> Result<Option<ReceivedPacket>, TransportError> {
        if let Some(pkt) = Self::poll_from_socket(&self.discovery_socket)? {
            return Ok(Some(pkt));
        }
        if let Some(lb_sock) = &self.loopback_socket {
            if let Some(pkt) = Self::poll_from_socket(lb_sock)? {
                return Ok(Some(pkt));
            }
        }
        Ok(None)
    }

    fn send_packet(&self, target: SocketAddr, packet: &LanPacket) -> Result<(), TransportError> {
        let bytes = serde_json::to_vec(packet)
            .map_err(|e| TransportError::Protocol(format!("Ошибка сериализации: {e}")))?;
        if bytes.len() > MAX_UDP_PACKET_SIZE {
            return Err(TransportError::Protocol(
                "Сетевой пакет превышает лимит 64 KiB".to_string(),
            ));
        }
        self.session_socket.send_to(&bytes, target)?;
        Ok(())
    }

    fn poll_packet(&self) -> Result<Option<ReceivedPacket>, TransportError> {
        Self::poll_from_socket(&self.session_socket)
    }

    fn local_session_port(&self) -> u16 {
        self.session_port
    }

    fn local_discovery_port(&self) -> u16 {
        self.discovery_port
    }
}

fn bind_reusable_udp(
    ip: Ipv4Addr,
    port: u16,
    reuse_addr: bool,
) -> Result<UdpSocket, TransportError> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    if reuse_addr {
        socket.set_reuse_address(true)?;
    }
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;
    let addr = SocketAddr::V4(SocketAddrV4::new(ip, port));
    socket.bind(&addr.into())?;
    Ok(socket.into())
}

fn bind_loopback_slot(discovery_port: u16) -> (Option<UdpSocket>, Option<u16>) {
    let base = discovery_port.saturating_add(LOOPBACK_PORT_OFFSET);
    for offset in 0..LOOPBACK_SLOT_COUNT {
        let Some(port) = base.checked_add(offset) else {
            continue;
        };
        if let Ok(sock) = bind_reusable_udp(Ipv4Addr::LOCALHOST, port, false) {
            return (Some(sock), Some(port));
        }
    }
    (None, None)
}

fn bind_session_with_fallback(
    ip: Ipv4Addr,
    preferred_port: u16,
) -> Result<UdpSocket, TransportError> {
    if preferred_port == 0 {
        return bind_reusable_udp(ip, 0, false);
    }

    for offset in 0..=20u16 {
        let port = match preferred_port.checked_add(offset) {
            Some(p) if p >= 1024 => p,
            _ => continue,
        };
        match bind_reusable_udp(ip, port, false) {
            Ok(sock) => return Ok(sock),
            Err(TransportError::Io(e)) if e.kind() == ErrorKind::AddrInUse => continue,
            Err(e) => return Err(e),
        }
    }

    bind_reusable_udp(ip, 0, false)
}

#[cfg(test)]
mod tests {

    #[test]
    fn rebinding_to_wildcard_keeps_the_session_port() {
        let mut t = LanTransport::new(Ipv4Addr::LOCALHOST, 48040, 48041, vec![], false).unwrap();
        let port = t.local_session_port();
        t.update_network(Ipv4Addr::UNSPECIFIED, port, vec![], false)
            .unwrap();
        assert_eq!(t.local_session_port(), port);
        assert_eq!(t.effective_bind_ip(), Ipv4Addr::UNSPECIFIED);
    }
    use super::*;
    use localmulti_protocol::{ModManifest, PROTOCOL_VERSION};

    #[test]
    fn loopback_discovery_and_session_exchange() {
        let host = LanTransport::new(Ipv4Addr::LOCALHOST, 47920, 47921, vec![], true).unwrap();
        let client = LanTransport::new(Ipv4Addr::LOCALHOST, 47920, 47921, vec![], true).unwrap();

        assert_ne!(host.local_session_port(), client.local_session_port());

        let beacon = LanPacket::DiscoveryBeacon {
            protocol_version: PROTOCOL_VERSION,
            room_id: "room-1".to_string(),
            room_name: "Love Locks Test".to_string(),
            game_id: "love-locks".to_string(),
            game_name: "Love Locks".to_string(),
            host_name: "Host".to_string(),
            session_port: host.local_session_port(),
            current_players: 1,
            max_players: 4,
            host_manifest: ModManifest::default(),
        };

        host.send_discovery(&beacon).unwrap();

        let mut received = None;
        for _ in 0..20 {
            if let Some(pkt) = client.poll_discovery().unwrap() {
                received = Some(pkt);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        assert!(received.is_some());
        let host_addr = SocketAddr::V4(SocketAddrV4::new(
            Ipv4Addr::LOCALHOST,
            host.local_session_port(),
        ));
        client
            .send_packet(
                host_addr,
                &LanPacket::Heartbeat {
                    room_id: "room-1".to_string(),
                    peer_id: "p2".to_string(),
                    sent_epoch_ms: 0,
                },
            )
            .unwrap();

        let mut session_pkt = None;
        for _ in 0..20 {
            if let Some(pkt) = host.poll_packet().unwrap() {
                session_pkt = Some(pkt);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(session_pkt.is_some());
    }

    #[test]
    fn unavailable_bind_ip_falls_back_to_unspecified() {
        // 192.0.2.1 (TEST-NET-1) is never a local interface IP on test hosts.
        let tr = LanTransport::new(Ipv4Addr::new(192, 0, 2, 1), 0, 0, vec![], true).unwrap();
        assert_eq!(tr.effective_bind_ip(), Ipv4Addr::UNSPECIFIED);
    }
}
