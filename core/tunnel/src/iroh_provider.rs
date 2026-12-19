//! Built-in Rust P2P tunnel provider powered by `iroh` (QUIC + UDP hole punching + relay fallback).

use crate::ticket::{IrohTicket, TicketPortSpec};
use crate::{TunnelPortSpec, TunnelProto, TunnelProvider, TunnelStatus};
use bytes::Bytes;
use iroh::endpoint::{presets, Connection};
use iroh::{Endpoint, RelayConfig, RelayMap, RelayMode, RelayUrl};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::runtime::Runtime;
use tokio::sync::RwLock;

type ClientUdpSlot = Option<(Arc<UdpSocket>, Arc<RwLock<Option<SocketAddr>>>)>;

pub const TUNNEL_ALPN: &[u8] = b"localmulti/tunnel/1";
const KIND_TCP_STREAM: u8 = 0x01;
const KIND_UDP_UNI: u8 = 0x02;
const DEFAULT_MAX_DATAGRAM_PAYLOAD: usize = 1150;
const MAX_UDP_PACKET_BYTES: usize = 65_507;

struct HostPortTarget {
    id: String,
    proto: TunnelProto,
    target_port: Arc<AtomicU16>,
}

struct ActiveSession {
    cancel: Arc<AtomicBool>,
    endpoint: Endpoint,
    status: Arc<Mutex<TunnelStatus>>,
    host_targets: Vec<HostPortTarget>,
}

struct InnerState {
    relay_urls: Vec<String>,
    offline_only: bool,
    active: Option<ActiveSession>,
}

pub struct IrohTunnelProvider {
    runtime: Runtime,
    inner: Mutex<InnerState>,
}

impl Default for IrohTunnelProvider {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl IrohTunnelProvider {
    pub fn new(relay_urls: Vec<String>) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to start iroh tokio runtime");
        Self {
            runtime,
            inner: Mutex::new(InnerState {
                relay_urls: sanitize_relay_urls(&relay_urls),
                offline_only: false,
                active: None,
            }),
        }
    }

    #[cfg(test)]
    pub fn new_offline_for_tests() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to start test tokio runtime");
        Self {
            runtime,
            inner: Mutex::new(InnerState {
                relay_urls: Vec::new(),
                offline_only: true,
                active: None,
            }),
        }
    }

    pub fn set_relay_urls(&self, urls: Vec<String>) {
        if let Ok(mut st) = self.inner.lock() {
            st.relay_urls = sanitize_relay_urls(&urls);
        }
    }

    pub fn relay_urls(&self) -> Vec<String> {
        self.inner
            .lock()
            .map(|st| st.relay_urls.clone())
            .unwrap_or_default()
    }

    fn build_relay_mode(relay_urls: &[String], offline_only: bool) -> RelayMode {
        if offline_only {
            return RelayMode::Disabled;
        }
        let parsed: Vec<RelayConfig> = relay_urls
            .iter()
            .filter_map(|raw| raw.parse::<RelayUrl>().ok().map(RelayConfig::from))
            .collect();
        if parsed.is_empty() {
            RelayMode::Default
        } else {
            RelayMode::Custom(RelayMap::from_iter(parsed))
        }
    }

    async fn bind_endpoint(
        relay_urls: Vec<String>,
        offline_only: bool,
        with_alpn: bool,
    ) -> Result<Endpoint, String> {
        let relay_mode = Self::build_relay_mode(&relay_urls, offline_only);
        let builder = if offline_only {
            Endpoint::builder(presets::Minimal)
        } else {
            Endpoint::builder(presets::N0)
        }
        .relay_mode(relay_mode);
        let builder = if with_alpn {
            builder.alpns(vec![TUNNEL_ALPN.to_vec()])
        } else {
            builder
        };
        builder
            .bind()
            .await
            .map_err(|e| format!("Не удалось запустить iroh-эндпоинт: {e}"))
    }
}

pub fn sanitize_relay_urls(urls: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in urls {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || !trimmed.starts_with("https://")
            || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            continue;
        }
        if !out
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
        {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn update_conn_metrics(conn: &Connection, status: &Arc<Mutex<TunnelStatus>>) {
    let mut best_rtt: Option<u32> = None;
    let mut kind: Option<&'static str> = None;
    for path in &conn.paths() {
        let rtt_ms = conn.rtt(path.id()).map(|d| d.as_millis() as u32);
        let is_selected = path.is_selected();
        let is_ip = path.is_ip();
        if is_selected {
            kind = Some(if is_ip { "direct_p2p" } else { "relay" });
            best_rtt = rtt_ms;
            break;
        }
        if kind.is_none() || (is_ip && kind == Some("relay")) {
            kind = Some(if is_ip { "direct_p2p" } else { "relay" });
            best_rtt = rtt_ms;
        }
    }
    if let Ok(mut st) = status.lock() {
        if let Some(k) = kind {
            st.connection_kind = Some(k.to_string());
        }
        if let Some(r) = best_rtt {
            st.rtt_ms = Some(r);
        }
    }
}

async fn send_udp_over_quic(conn: &Connection, port_idx: u8, payload: &[u8]) {
    let max_dgram = conn
        .max_datagram_size()
        .unwrap_or(DEFAULT_MAX_DATAGRAM_PAYLOAD + 1)
        .min(DEFAULT_MAX_DATAGRAM_PAYLOAD + 1);
    if payload.len() < max_dgram {
        let mut frame = Vec::with_capacity(payload.len() + 1);
        frame.push(port_idx);
        frame.extend_from_slice(payload);
        if conn.send_datagram(Bytes::from(frame)).is_ok() {
            return;
        }
    }
    if payload.len() > MAX_UDP_PACKET_BYTES {
        return;
    }
    let Ok(mut send) = conn.open_uni().await else {
        return;
    };
    let len_be = (payload.len() as u16).to_be_bytes();
    let header = [KIND_UDP_UNI, port_idx, len_be[0], len_be[1]];
    if send.write_all(&header).await.is_ok() && send.write_all(payload).await.is_ok() {
        let _ = send.finish();
    }
}

fn spawn_metrics_poller(
    conn: Connection,
    status: Arc<Mutex<TunnelStatus>>,
    cancel: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        while !cancel.load(Ordering::Acquire) {
            if conn.close_reason().is_some() {
                break;
            }
            update_conn_metrics(&conn, &status);
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

fn spawn_host_peer_handler(
    conn: Connection,
    targets: Arc<Vec<HostPortTarget>>,
    status: Arc<Mutex<TunnelStatus>>,
    cancel: Arc<AtomicBool>,
) {
    tokio::spawn(async move {
        spawn_metrics_poller(conn.clone(), Arc::clone(&status), Arc::clone(&cancel));

        // Per-peer local UDP sockets so 3+ players appear as distinct source ports to the host game.
        let udp_sockets: Arc<RwLock<HashMap<u8, Arc<UdpSocket>>>> =
            Arc::new(RwLock::new(HashMap::new()));

        let ensure_udp_socket = |port_idx: u8| {
            let targets = Arc::clone(&targets);
            let udp_sockets = Arc::clone(&udp_sockets);
            let conn_reply = conn.clone();
            let cancel_reply = Arc::clone(&cancel);
            async move {
                if let Some(existing) = udp_sockets.read().await.get(&port_idx).cloned() {
                    return Some(existing);
                }
                let target = targets.get(port_idx as usize)?;
                if target.proto != TunnelProto::Udp {
                    return None;
                }
                let sock = UdpSocket::bind("127.0.0.1:0").await.ok()?;
                let sock = Arc::new(sock);
                let mut map = udp_sockets.write().await;
                if let Some(existing) = map.get(&port_idx).cloned() {
                    return Some(existing);
                }
                map.insert(port_idx, Arc::clone(&sock));
                drop(map);

                let recv_sock = Arc::clone(&sock);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 65_535];
                    loop {
                        if cancel_reply.load(Ordering::Acquire) {
                            break;
                        }
                        tokio::select! {
                            res = recv_sock.recv(&mut buf) => {
                                match res {
                                    Ok(n) if n > 0 => {
                                        send_udp_over_quic(&conn_reply, port_idx, &buf[..n]).await;
                                    }
                                    Ok(_) => continue,
                                    Err(_) => break,
                                }
                            }
                            _ = conn_reply.closed() => break,
                        }
                    }
                });
                Some(sock)
            }
        };

        // Bi-stream handler for TCP forwarding (mod/save/bridge sync)
        let conn_bi = conn.clone();
        let targets_bi = Arc::clone(&targets);
        let cancel_bi = Arc::clone(&cancel);
        let bi_task = tokio::spawn(async move {
            loop {
                if cancel_bi.load(Ordering::Acquire) {
                    break;
                }
                let Ok((send, mut recv)) = conn_bi.accept_bi().await else {
                    break;
                };
                let targets_inner = Arc::clone(&targets_bi);
                tokio::spawn(async move {
                    let mut hdr = [0u8; 2];
                    if recv.read_exact(&mut hdr).await.is_err() || hdr[0] != KIND_TCP_STREAM {
                        return;
                    }
                    let Some(target) = targets_inner.get(hdr[1] as usize) else {
                        return;
                    };
                    if target.proto != TunnelProto::Tcp {
                        return;
                    }
                    let port = target.target_port.load(Ordering::Acquire);
                    if port == 0 {
                        return;
                    }
                    let Ok(mut tcp) =
                        TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port))).await
                    else {
                        return;
                    };
                    let mut quic_stream = tokio::io::join(recv, send);
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut quic_stream).await;
                    let _ = quic_stream.shutdown().await;
                });
            }
        });

        // Uni-stream handler for large UDP packets (> MTU)
        let conn_uni = conn.clone();
        let targets_uni = Arc::clone(&targets);
        let udp_uni = Arc::clone(&udp_sockets);
        let cancel_uni = Arc::clone(&cancel);
        let uni_task = tokio::spawn(async move {
            loop {
                if cancel_uni.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut recv) = conn_uni.accept_uni().await else {
                    break;
                };
                let targets_inner = Arc::clone(&targets_uni);
                let udp_inner = Arc::clone(&udp_uni);
                let conn_reply = conn_uni.clone();
                let cancel_reply = Arc::clone(&cancel_uni);
                tokio::spawn(async move {
                    let mut hdr = [0u8; 4];
                    if recv.read_exact(&mut hdr).await.is_err() || hdr[0] != KIND_UDP_UNI {
                        return;
                    }
                    let port_idx = hdr[1];
                    let len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
                    if len == 0 || len > MAX_UDP_PACKET_BYTES {
                        return;
                    }
                    let mut payload = vec![0u8; len];
                    if recv.read_exact(&mut payload).await.is_err() {
                        return;
                    }
                    let Some(target) = targets_inner.get(port_idx as usize) else {
                        return;
                    };
                    if target.proto != TunnelProto::Udp {
                        return;
                    }
                    let sock = {
                        if let Some(s) = udp_inner.read().await.get(&port_idx).cloned() {
                            s
                        } else {
                            let Ok(s) = UdpSocket::bind("127.0.0.1:0").await else {
                                return;
                            };
                            let s = Arc::new(s);
                            let mut map = udp_inner.write().await;
                            let entry = map.entry(port_idx).or_insert_with(|| {
                                let rs = Arc::clone(&s);
                                let cr = conn_reply.clone();
                                let cn = Arc::clone(&cancel_reply);
                                tokio::spawn(async move {
                                    let mut b = vec![0u8; 65_535];
                                    loop {
                                        if cn.load(Ordering::Acquire) {
                                            break;
                                        }
                                        tokio::select! {
                                            r = rs.recv(&mut b) => {
                                                match r {
                                                    Ok(n) if n > 0 => send_udp_over_quic(&cr, port_idx, &b[..n]).await,
                                                    Ok(_) => continue,
                                                    Err(_) => break,
                                                }
                                            }
                                            _ = cr.closed() => break,
                                        }
                                    }
                                });
                                Arc::clone(&s)
                            });
                            Arc::clone(entry)
                        }
                    };
                    let port = target.target_port.load(Ordering::Acquire);
                    if port != 0 {
                        let _ = sock
                            .send_to(&payload, SocketAddr::from(([127, 0, 0, 1], port)))
                            .await;
                    }
                });
            }
        });

        // Datagram handler for small low-latency UDP packets
        loop {
            if cancel.load(Ordering::Acquire) {
                break;
            }
            let Ok(dgram) = conn.read_datagram().await else {
                break;
            };
            if dgram.len() < 2 {
                continue;
            }
            let port_idx = dgram[0];
            let payload = &dgram[1..];
            let Some(target) = targets.get(port_idx as usize) else {
                continue;
            };
            if target.proto != TunnelProto::Udp {
                continue;
            }
            let Some(sock) = ensure_udp_socket(port_idx).await else {
                continue;
            };
            let port = target.target_port.load(Ordering::Acquire);
            if port != 0 {
                let _ = sock
                    .send_to(payload, SocketAddr::from(([127, 0, 0, 1], port)))
                    .await;
            }
        }

        bi_task.abort();
        uni_task.abort();
    });
}

fn spawn_client_conn_dispatchers(
    conn: Connection,
    udp_client_sockets: Arc<Vec<ClientUdpSlot>>,
    status: Arc<Mutex<TunnelStatus>>,
    cancel: Arc<AtomicBool>,
) {
    spawn_metrics_poller(conn.clone(), Arc::clone(&status), Arc::clone(&cancel));

    // Datagram replies -> local client socket
    let conn_dg = conn.clone();
    let socks_dg = Arc::clone(&udp_client_sockets);
    let cancel_dg = Arc::clone(&cancel);
    tokio::spawn(async move {
        loop {
            if cancel_dg.load(Ordering::Acquire) {
                break;
            }
            let Ok(dgram) = conn_dg.read_datagram().await else {
                break;
            };
            if dgram.len() < 2 {
                continue;
            }
            let port_idx = dgram[0] as usize;
            if let Some(Some((sock, last_peer))) = socks_dg.get(port_idx) {
                if let Some(peer_addr) = *last_peer.read().await {
                    let _ = sock.send_to(&dgram[1..], peer_addr).await;
                }
            }
        }
    });

    // Uni-stream large UDP replies -> local client socket
    let conn_uni = conn;
    let socks_uni = udp_client_sockets;
    let cancel_uni = cancel;
    tokio::spawn(async move {
        loop {
            if cancel_uni.load(Ordering::Acquire) {
                break;
            }
            let Ok(mut recv) = conn_uni.accept_uni().await else {
                break;
            };
            let socks_inner = Arc::clone(&socks_uni);
            tokio::spawn(async move {
                let mut hdr = [0u8; 4];
                if recv.read_exact(&mut hdr).await.is_err() || hdr[0] != KIND_UDP_UNI {
                    return;
                }
                let port_idx = hdr[1] as usize;
                let len = u16::from_be_bytes([hdr[2], hdr[3]]) as usize;
                if len == 0 || len > MAX_UDP_PACKET_BYTES {
                    return;
                }
                let mut payload = vec![0u8; len];
                if recv.read_exact(&mut payload).await.is_err() {
                    return;
                }
                if let Some(Some((sock, last_peer))) = socks_inner.get(port_idx) {
                    if let Some(peer_addr) = *last_peer.read().await {
                        let _ = sock.send_to(&payload, peer_addr).await;
                    }
                }
            });
        }
    });
}

impl TunnelProvider for IrohTunnelProvider {
    fn id(&self) -> &'static str {
        "iroh"
    }

    fn status(&self) -> TunnelStatus {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &guard.active {
            Some(session) => session
                .status
                .lock()
                .map(|s| s.clone())
                .unwrap_or_else(|_| TunnelStatus::idle("iroh", true)),
            None => TunnelStatus::idle("iroh", true),
        }
    }

    fn expose(&self, ports: &[TunnelPortSpec]) -> Result<TunnelStatus, String> {
        if ports.is_empty() {
            return Err("Не указаны порты для публикации через iroh".to_string());
        }
        let _ = self.stop();

        let (relay_urls, offline_only) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (guard.relay_urls.clone(), guard.offline_only)
        };

        let host_targets: Vec<HostPortTarget> = ports
            .iter()
            .map(|p| HostPortTarget {
                id: p.id.clone(),
                proto: p.proto,
                target_port: Arc::new(AtomicU16::new(p.local_addr.port())),
            })
            .collect();
        let ticket_ports: Vec<TicketPortSpec> = ports
            .iter()
            .map(|p| TicketPortSpec {
                id: p.id.clone(),
                proto: p.proto,
            })
            .collect();
        let mut endpoints_map = HashMap::new();
        for p in ports {
            endpoints_map.insert(p.id.clone(), p.local_addr.to_string());
        }

        let (endpoint, ticket_str) = self.runtime.block_on(async {
            let ep = Self::bind_endpoint(relay_urls, offline_only, true).await?;
            if !offline_only {
                let _ = tokio::time::timeout(Duration::from_secs(5), ep.online()).await;
            }
            let ticket = IrohTicket::new(ep.addr(), ticket_ports)?;
            let encoded = ticket.encode()?;
            Ok::<(Endpoint, String), String>((ep, encoded))
        })?;

        let cancel = Arc::new(AtomicBool::new(false));
        let initial_status = TunnelStatus {
            provider: "iroh".to_string(),
            available: true,
            active_mode: Some("expose".to_string()),
            share_token: Some(ticket_str),
            connection_kind: Some(if offline_only {
                "direct_p2p".to_string()
            } else {
                "relay".to_string()
            }),
            rtt_ms: None,
            endpoints: endpoints_map,
        };
        let status_arc = Arc::new(Mutex::new(initial_status.clone()));

        let targets_arc = Arc::new(
            host_targets
                .iter()
                .map(|t| HostPortTarget {
                    id: t.id.clone(),
                    proto: t.proto,
                    target_port: Arc::clone(&t.target_port),
                })
                .collect::<Vec<_>>(),
        );

        let ep_accept = endpoint.clone();
        let cancel_accept = Arc::clone(&cancel);
        let status_accept = Arc::clone(&status_arc);
        self.runtime.spawn(async move {
            while !cancel_accept.load(Ordering::Acquire) {
                let Some(incoming) = ep_accept.accept().await else {
                    break;
                };
                let targets_peer = Arc::clone(&targets_arc);
                let status_peer = Arc::clone(&status_accept);
                let cancel_peer = Arc::clone(&cancel_accept);
                tokio::spawn(async move {
                    if let Ok(conn) = incoming.await {
                        spawn_host_peer_handler(conn, targets_peer, status_peer, cancel_peer);
                    }
                });
            }
        });

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.active = Some(ActiveSession {
            cancel,
            endpoint,
            status: status_arc,
            host_targets,
        });
        Ok(initial_status)
    }

    fn connect(&self, share_token: &str) -> Result<TunnelStatus, String> {
        let ticket = IrohTicket::decode(share_token)?;
        let _ = self.stop();

        let (relay_urls, offline_only) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (guard.relay_urls.clone(), guard.offline_only)
        };

        let cancel = Arc::new(AtomicBool::new(false));
        let remote_addr = ticket.addr.clone();
        let (endpoint, conn, endpoints_map, udp_sockets, tcp_listeners) =
            self.runtime.block_on(async {
                let ep = Self::bind_endpoint(relay_urls, offline_only, false).await?;
                let conn = tokio::time::timeout(
                    Duration::from_secs(12),
                    ep.connect(remote_addr.clone(), TUNNEL_ALPN),
                )
                .await
                .map_err(|_| "Таймаут подключения к хосту через iroh".to_string())?
                .map_err(|e| format!("Ошибка P2P-подключения iroh: {e}"))?;

                let mut endpoints = HashMap::new();
                let mut udp_socks: Vec<ClientUdpSlot> = Vec::with_capacity(ticket.ports.len());
                let mut tcp_lists: Vec<(u8, TcpListener)> = Vec::new();

                for (idx, p) in ticket.ports.iter().enumerate() {
                    match p.proto {
                        TunnelProto::Udp => {
                            let s = UdpSocket::bind("127.0.0.1:0")
                                .await
                                .map_err(|e| format!("Ошибка bind UDP {}: {e}", p.id))?;
                            let addr = s
                                .local_addr()
                                .map_err(|e| format!("Ошибка local_addr UDP {}: {e}", p.id))?;
                            endpoints.insert(p.id.clone(), addr.to_string());
                            udp_socks.push(Some((Arc::new(s), Arc::new(RwLock::new(None)))));
                        }
                        TunnelProto::Tcp => {
                            let l = TcpListener::bind("127.0.0.1:0")
                                .await
                                .map_err(|e| format!("Ошибка bind TCP {}: {e}", p.id))?;
                            let addr = l
                                .local_addr()
                                .map_err(|e| format!("Ошибка local_addr TCP {}: {e}", p.id))?;
                            endpoints.insert(p.id.clone(), addr.to_string());
                            udp_socks.push(None);
                            tcp_lists.push((idx as u8, l));
                        }
                    }
                }

                Ok::<_, String>((ep, conn, endpoints, udp_socks, tcp_lists))
            })?;

        let initial_status = TunnelStatus {
            provider: "iroh".to_string(),
            available: true,
            active_mode: Some("connect".to_string()),
            share_token: Some(share_token.trim().to_string()),
            connection_kind: None,
            rtt_ms: None,
            endpoints: endpoints_map,
        };
        let status_arc = Arc::new(Mutex::new(initial_status));
        update_conn_metrics(&conn, &status_arc);

        let conn_slot: Arc<RwLock<Option<Connection>>> = Arc::new(RwLock::new(Some(conn.clone())));
        let udp_socks_arc = Arc::new(udp_sockets);

        // Spawn local -> QUIC UDP forwarders (kept alive across reconnects)
        for (idx, item) in udp_socks_arc.iter().enumerate() {
            let Some((sock, last_peer)) = item.as_ref() else {
                continue;
            };
            let sock_c = Arc::clone(sock);
            let peer_c = Arc::clone(last_peer);
            let conn_c = Arc::clone(&conn_slot);
            let cancel_c = Arc::clone(&cancel);
            self.runtime.spawn(async move {
                let mut buf = vec![0u8; 65_535];
                loop {
                    if cancel_c.load(Ordering::Acquire) {
                        break;
                    }
                    match sock_c.recv_from(&mut buf).await {
                        Ok((n, src)) if n > 0 => {
                            *peer_c.write().await = Some(src);
                            let maybe_conn = conn_c.read().await.clone();
                            if let Some(active) = maybe_conn {
                                send_udp_over_quic(&active, idx as u8, &buf[..n]).await;
                            }
                        }
                        Ok(_) => continue,
                        Err(_) => break,
                    }
                }
            });
        }

        // Spawn local -> QUIC TCP forwarders
        for (port_idx, listener) in tcp_listeners {
            let conn_c = Arc::clone(&conn_slot);
            let cancel_c = Arc::clone(&cancel);
            self.runtime.spawn(async move {
                loop {
                    if cancel_c.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok((mut tcp, _)) = listener.accept().await else {
                        break;
                    };
                    let conn_inner = Arc::clone(&conn_c);
                    tokio::spawn(async move {
                        let maybe_conn = conn_inner.read().await.clone();
                        let Some(active) = maybe_conn else {
                            return;
                        };
                        let Ok((mut send, recv)) = active.open_bi().await else {
                            return;
                        };
                        if send.write_all(&[KIND_TCP_STREAM, port_idx]).await.is_err() {
                            return;
                        }
                        let mut quic_stream = tokio::io::join(recv, send);
                        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut quic_stream).await;
                        let _ = quic_stream.shutdown().await;
                    });
                }
            });
        }

        // Dispatch initial connection + auto-reconnect monitor keeping local ports alive
        let ep_reconn = endpoint.clone();
        let addr_reconn = ticket.addr;
        let conn_reconn = Arc::clone(&conn_slot);
        let socks_reconn = Arc::clone(&udp_socks_arc);
        let status_reconn = Arc::clone(&status_arc);
        let cancel_reconn = Arc::clone(&cancel);
        self.runtime.spawn(async move {
            let mut current = conn;
            loop {
                spawn_client_conn_dispatchers(
                    current.clone(),
                    Arc::clone(&socks_reconn),
                    Arc::clone(&status_reconn),
                    Arc::clone(&cancel_reconn),
                );
                let _ = current.closed().await;
                if cancel_reconn.load(Ordering::Acquire) {
                    break;
                }
                *conn_reconn.write().await = None;
                let backoffs = [1u64, 2, 5];
                let mut attempt = 0usize;
                loop {
                    if cancel_reconn.load(Ordering::Acquire) {
                        return;
                    }
                    let wait = Duration::from_secs(backoffs[attempt.min(backoffs.len() - 1)]);
                    tokio::time::sleep(wait).await;
                    attempt += 1;
                    if let Ok(Ok(next)) = tokio::time::timeout(
                        Duration::from_secs(10),
                        ep_reconn.connect(addr_reconn.clone(), TUNNEL_ALPN),
                    )
                    .await
                    {
                        *conn_reconn.write().await = Some(next.clone());
                        update_conn_metrics(&next, &status_reconn);
                        current = next;
                        break;
                    }
                }
            }
        });

        let snapshot = status_arc
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| TunnelStatus::idle("iroh", true));
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.active = Some(ActiveSession {
            cancel,
            endpoint,
            status: status_arc,
            host_targets: Vec::new(),
        });
        Ok(snapshot)
    }

    fn update_game_port(&self, new_game_port: u16) -> Result<(), String> {
        if new_game_port < 1024 {
            return Err("Некорректный игровой порт".to_string());
        }
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(session) = guard.active.as_ref() else {
            return Ok(());
        };
        if let Some(target) = session.host_targets.iter().find(|t| t.id == "game") {
            target.target_port.store(new_game_port, Ordering::Release);
            if let Ok(mut st) = session.status.lock() {
                st.endpoints
                    .insert("game".to_string(), format!("127.0.0.1:{new_game_port}"));
            }
        }
        Ok(())
    }

    fn stop(&self) -> TunnelStatus {
        let prev = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.active.take()
        };
        if let Some(session) = prev {
            session.cancel.store(true, Ordering::Release);
            let ep = session.endpoint;
            self.runtime.block_on(async move {
                let _ = tokio::time::timeout(Duration::from_millis(800), ep.close()).await;
            });
        }
        TunnelStatus::idle("iroh", true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener as StdTcpListener, UdpSocket as StdUdpSocket};

    #[test]
    fn sanitizes_relay_urls_strictly() {
        let cleaned = sanitize_relay_urls(&[
            "https://relay.example.org".to_string(),
            "http://insecure.example.org".to_string(),
            "HTTPS://RELAY.EXAMPLE.ORG".to_string(),
            "https://bad url.example.org".to_string(),
            "".to_string(),
        ]);
        assert_eq!(cleaned, vec!["https://relay.example.org".to_string()]);
    }

    #[test]
    fn forwards_udp_small_large_tcp_and_switches_game_port_live() {
        // Host echo UDP servers: game_a (replies b"A:" + msg) and game_b (replies b"B:" + msg)
        let udp_a = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let port_a = udp_a.local_addr().unwrap().port();
        let udp_b = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let port_b = udp_b.local_addr().unwrap().port();

        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok((n, src)) = udp_a.recv_from(&mut buf) {
                let mut reply = b"A:".to_vec();
                reply.extend_from_slice(&buf[..n]);
                let _ = udp_a.send_to(&reply, src);
            }
        });
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok((n, src)) = udp_b.recv_from(&mut buf) {
                let mut reply = b"B:".to_vec();
                reply.extend_from_slice(&buf[..n]);
                let _ = udp_b.send_to(&reply, src);
            }
        });

        // Host echo TCP server
        let tcp_srv = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let tcp_port = tcp_srv.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = tcp_srv.accept() {
                let mut buf = [0u8; 1024];
                if let Ok(n) = s.read(&mut buf) {
                    let _ = s.write_all(&buf[..n]);
                }
            }
        });

        let host = IrohTunnelProvider::new_offline_for_tests();
        let client = IrohTunnelProvider::new_offline_for_tests();

        let host_status = host
            .expose(&[
                TunnelPortSpec {
                    id: "game".to_string(),
                    proto: TunnelProto::Udp,
                    local_addr: SocketAddr::from(([127, 0, 0, 1], port_a)),
                },
                TunnelPortSpec {
                    id: "transfer".to_string(),
                    proto: TunnelProto::Tcp,
                    local_addr: SocketAddr::from(([127, 0, 0, 1], tcp_port)),
                },
            ])
            .unwrap();
        let token = host_status.share_token.clone().unwrap();

        let client_status = client.connect(&token).unwrap();
        let game_ep: SocketAddr = client_status.endpoints["game"].parse().unwrap();
        let tcp_ep: SocketAddr = client_status.endpoints["transfer"].parse().unwrap();

        let cli_udp = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        cli_udp
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();

        // 1. Small UDP datagram
        cli_udp.send_to(b"ping", game_ep).unwrap();
        let mut rbuf = [0u8; 4096];
        let (n, _) = cli_udp.recv_from(&mut rbuf).unwrap();
        assert_eq!(&rbuf[..n], b"A:ping");

        // 2. Large UDP packet (> MTU) via QUIC uni-stream
        let large = vec![0x42u8; 1800];
        cli_udp.send_to(&large, game_ep).unwrap();
        let (n, _) = cli_udp.recv_from(&mut rbuf).unwrap();
        assert_eq!(&rbuf[..2], b"A:");
        assert_eq!(&rbuf[2..n], large.as_slice());

        // 3. Live game port switch without reconnect
        host.update_game_port(port_b).unwrap();
        cli_udp.send_to(b"swap", game_ep).unwrap();
        let (n, _) = cli_udp.recv_from(&mut rbuf).unwrap();
        assert_eq!(&rbuf[..n], b"B:swap");

        // 4. TCP bi-stream echo
        let mut cli_tcp = std::net::TcpStream::connect(tcp_ep).unwrap();
        cli_tcp
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        cli_tcp.write_all(b"mod-sync-ok").unwrap();
        let mut tbuf = [0u8; 64];
        let tn = cli_tcp.read(&mut tbuf).unwrap();
        assert_eq!(&tbuf[..tn], b"mod-sync-ok");

        let _ = client.stop();
        let _ = host.stop();
    }
}
