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
use tokio::sync::{watch, RwLock, Semaphore};

struct ClientUdpFlows {
    sock: Arc<UdpSocket>,
    addr_to_flow: RwLock<HashMap<SocketAddr, u16>>,
    flow_to_addr: RwLock<HashMap<u16, SocketAddr>>,
    next_flow: AtomicU16,
}

impl ClientUdpFlows {
    fn new(sock: Arc<UdpSocket>) -> Self {
        Self {
            sock,
            addr_to_flow: RwLock::new(HashMap::new()),
            flow_to_addr: RwLock::new(HashMap::new()),
            next_flow: AtomicU16::new(1),
        }
    }

    async fn flow_for_addr(&self, addr: SocketAddr) -> Option<u16> {
        if let Some(id) = self.addr_to_flow.read().await.get(&addr).copied() {
            return Some(id);
        }
        let mut a2f = self.addr_to_flow.write().await;
        if let Some(id) = a2f.get(&addr).copied() {
            return Some(id);
        }
        if a2f.len() >= MAX_UDP_FLOWS_PER_PORT {
            return None;
        }
        let mut id = self.next_flow.fetch_add(1, Ordering::Relaxed);
        if id == 0 {
            id = self.next_flow.fetch_add(1, Ordering::Relaxed);
        }
        let mut f2a = self.flow_to_addr.write().await;
        while f2a.contains_key(&id) || id == 0 {
            id = id.wrapping_add(1).max(1);
        }
        a2f.insert(addr, id);
        f2a.insert(id, addr);
        Some(id)
    }

    async fn addr_for_flow(&self, flow_id: u16) -> Option<SocketAddr> {
        self.flow_to_addr.read().await.get(&flow_id).copied()
    }
}

type ClientUdpSlot = Option<Arc<ClientUdpFlows>>;
type HostUdpSocketMap = Arc<RwLock<HashMap<(u8, u16), Arc<UdpSocket>>>>;

pub const TUNNEL_ALPN: &[u8] = b"localmulti/tunnel/1";
const KIND_TCP_STREAM: u8 = 0x01;
const KIND_UDP_UNI: u8 = 0x02;
const DEFAULT_MAX_DATAGRAM_PAYLOAD: usize = 1150;
const MAX_UDP_PACKET_BYTES: usize = 65_507;
const MAX_UDP_FLOWS_PER_PORT: usize = 64;
const MAX_CONCURRENT_STREAMS_PER_CONN: usize = 128;
const STREAM_IO_TIMEOUT: Duration = Duration::from_secs(5);

struct HostPortTarget {
    id: String,
    proto: TunnelProto,
    target_port: Arc<AtomicU16>,
}

struct ActiveSession {
    cancel: Arc<AtomicBool>,
    shutdown_tx: watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    endpoint: Endpoint,
    status: Arc<Mutex<TunnelStatus>>,
    host_targets: Vec<HostPortTarget>,
}

struct InnerState {
    relay_urls: Vec<String>,
    offline_only: bool,
    generation: u64,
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
                generation: 0,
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
                generation: 0,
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
            let mut combined: Vec<RelayConfig> = parsed;
            let defaults = iroh::defaults::prod::default_relay_map();
            for url in defaults.urls::<Vec<_>>() {
                if !combined.iter().any(|c| c.url == url) {
                    combined.push(RelayConfig::from(url));
                }
            }
            RelayMode::Custom(RelayMap::from_iter(combined))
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
                .bind_addr(SocketAddr::from(([127, 0, 0, 1], 0)))
                .map_err(|e| format!("Не удалось привязать loopback iroh: {e}"))?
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

async fn send_udp_over_quic(conn: &Connection, port_idx: u8, flow_id: u16, payload: &[u8]) {
    let max_dgram = conn
        .max_datagram_size()
        .unwrap_or(DEFAULT_MAX_DATAGRAM_PAYLOAD + 3)
        .min(DEFAULT_MAX_DATAGRAM_PAYLOAD + 3);
    let flow_be = flow_id.to_be_bytes();
    if payload.len() + 3 <= max_dgram {
        let mut frame = Vec::with_capacity(payload.len() + 3);
        frame.push(port_idx);
        frame.extend_from_slice(&flow_be);
        frame.extend_from_slice(payload);
        if conn.send_datagram(Bytes::from(frame)).is_ok() {
            return;
        }
    }
    if payload.len() > MAX_UDP_PACKET_BYTES {
        return;
    }
    let Ok(Ok(mut send)) = tokio::time::timeout(Duration::from_secs(2), conn.open_uni()).await
    else {
        return;
    };
    let len_be = (payload.len() as u16).to_be_bytes();
    let header = [
        KIND_UDP_UNI,
        port_idx,
        flow_be[0],
        flow_be[1],
        len_be[0],
        len_be[1],
    ];
    let wrote = tokio::time::timeout(Duration::from_secs(2), async {
        send.write_all(&header).await?;
        send.write_all(payload).await
    })
    .await;
    if matches!(wrote, Ok(Ok(()))) {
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

        // Per-peer, per-flow local UDP sockets so 3+ players and dual-socket games
        // (e.g., Photon + PhotonVoice) appear as distinct source ports to the host game.
        let udp_sockets: HostUdpSocketMap = Arc::new(RwLock::new(HashMap::new()));

        let ensure_udp_socket = |port_idx: u8, flow_id: u16| {
            let targets = Arc::clone(&targets);
            let udp_sockets = Arc::clone(&udp_sockets);
            let conn_reply = conn.clone();
            let cancel_reply = Arc::clone(&cancel);
            async move {
                let key = (port_idx, flow_id);
                if let Some(existing) = udp_sockets.read().await.get(&key).cloned() {
                    return Some(existing);
                }
                let target = targets.get(port_idx as usize)?;
                if target.proto != TunnelProto::Udp {
                    return None;
                }
                let sock = UdpSocket::bind("127.0.0.1:0").await.ok()?;
                let sock = Arc::new(sock);
                let mut map = udp_sockets.write().await;
                if let Some(existing) = map.get(&key).cloned() {
                    return Some(existing);
                }
                if map.len() >= MAX_UDP_FLOWS_PER_PORT {
                    return None;
                }
                map.insert(key, Arc::clone(&sock));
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
                                        send_udp_over_quic(&conn_reply, port_idx, flow_id, &buf[..n]).await;
                                    }
                                    Ok(_) => continue,
                                    Err(e)
                                        if matches!(
                                            e.kind(),
                                            std::io::ErrorKind::ConnectionReset
                                                | std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::Interrupted
                                        ) =>
                                    {
                                        continue;
                                    }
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
        let stream_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_STREAMS_PER_CONN));
        let conn_bi = conn.clone();
        let targets_bi = Arc::clone(&targets);
        let cancel_bi = Arc::clone(&cancel);
        let sem_bi = Arc::clone(&stream_sem);
        let bi_task = tokio::spawn(async move {
            loop {
                if cancel_bi.load(Ordering::Acquire) {
                    break;
                }
                let Ok((send, mut recv)) = conn_bi.accept_bi().await else {
                    break;
                };
                let Ok(permit) = Arc::clone(&sem_bi).try_acquire_owned() else {
                    continue;
                };
                let targets_inner = Arc::clone(&targets_bi);
                tokio::spawn(async move {
                    let _permit = permit;
                    let mut hdr = [0u8; 2];
                    if tokio::time::timeout(STREAM_IO_TIMEOUT, recv.read_exact(&mut hdr))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .is_none()
                        || hdr[0] != KIND_TCP_STREAM
                    {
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
                    let Ok(Ok(mut tcp)) = tokio::time::timeout(
                        STREAM_IO_TIMEOUT,
                        TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port))),
                    )
                    .await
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
        let sem_uni = Arc::clone(&stream_sem);
        let uni_task = tokio::spawn(async move {
            loop {
                if cancel_uni.load(Ordering::Acquire) {
                    break;
                }
                let Ok(mut recv) = conn_uni.accept_uni().await else {
                    break;
                };
                let Ok(permit) = Arc::clone(&sem_uni).try_acquire_owned() else {
                    continue;
                };
                let targets_inner = Arc::clone(&targets_uni);
                let udp_inner = Arc::clone(&udp_uni);
                let conn_reply = conn_uni.clone();
                let cancel_reply = Arc::clone(&cancel_uni);
                tokio::spawn(async move {
                    let _permit = permit;
                    let mut hdr = [0u8; 6];
                    if tokio::time::timeout(STREAM_IO_TIMEOUT, recv.read_exact(&mut hdr))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .is_none()
                        || hdr[0] != KIND_UDP_UNI
                    {
                        return;
                    }
                    let port_idx = hdr[1];
                    let flow_id = u16::from_be_bytes([hdr[2], hdr[3]]);
                    let len = u16::from_be_bytes([hdr[4], hdr[5]]) as usize;
                    if len == 0 || len > MAX_UDP_PACKET_BYTES {
                        return;
                    }
                    let mut payload = vec![0u8; len];
                    if tokio::time::timeout(STREAM_IO_TIMEOUT, recv.read_exact(&mut payload))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .is_none()
                    {
                        return;
                    }
                    let Some(target) = targets_inner.get(port_idx as usize) else {
                        return;
                    };
                    if target.proto != TunnelProto::Udp {
                        return;
                    }
                    let key = (port_idx, flow_id);
                    let sock = {
                        if let Some(s) = udp_inner.read().await.get(&key).cloned() {
                            s
                        } else {
                            let Ok(s) = UdpSocket::bind("127.0.0.1:0").await else {
                                return;
                            };
                            let s = Arc::new(s);
                            let mut map = udp_inner.write().await;
                            if let Some(existing) = map.get(&key).cloned() {
                                existing
                            } else if map.len() >= MAX_UDP_FLOWS_PER_PORT {
                                return;
                            } else {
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
                                                    Ok(n) if n > 0 => send_udp_over_quic(&cr, port_idx, flow_id, &b[..n]).await,
                                                    Ok(_) => continue,
                                                    Err(e)
                                                        if matches!(
                                                            e.kind(),
                                                            std::io::ErrorKind::ConnectionReset
                                                                | std::io::ErrorKind::WouldBlock
                                                                | std::io::ErrorKind::Interrupted
                                                        ) =>
                                                    {
                                                        continue;
                                                    }
                                                    Err(_) => break,
                                                }
                                            }
                                            _ = cr.closed() => break,
                                        }
                                    }
                                });
                                map.insert(key, Arc::clone(&s));
                                s
                            }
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
            if dgram.len() < 4 {
                continue;
            }
            let port_idx = dgram[0];
            let flow_id = u16::from_be_bytes([dgram[1], dgram[2]]);
            let payload = &dgram[3..];
            let Some(target) = targets.get(port_idx as usize) else {
                continue;
            };
            if target.proto != TunnelProto::Udp {
                continue;
            }
            let Some(sock) = ensure_udp_socket(port_idx, flow_id).await else {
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
            if dgram.len() < 4 {
                continue;
            }
            let port_idx = dgram[0] as usize;
            let flow_id = u16::from_be_bytes([dgram[1], dgram[2]]);
            if let Some(Some(flows)) = socks_dg.get(port_idx) {
                if let Some(peer_addr) = flows.addr_for_flow(flow_id).await {
                    let _ = flows.sock.send_to(&dgram[3..], peer_addr).await;
                }
            }
        }
    });

    // Uni-stream large UDP replies -> local client socket
    let uni_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_STREAMS_PER_CONN));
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
            let Ok(permit) = Arc::clone(&uni_sem).try_acquire_owned() else {
                continue;
            };
            let socks_inner = Arc::clone(&socks_uni);
            tokio::spawn(async move {
                let _permit = permit;
                let mut hdr = [0u8; 6];
                if tokio::time::timeout(STREAM_IO_TIMEOUT, recv.read_exact(&mut hdr))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .is_none()
                    || hdr[0] != KIND_UDP_UNI
                {
                    return;
                }
                let port_idx = hdr[1] as usize;
                let flow_id = u16::from_be_bytes([hdr[2], hdr[3]]);
                let len = u16::from_be_bytes([hdr[4], hdr[5]]) as usize;
                if len == 0 || len > MAX_UDP_PACKET_BYTES {
                    return;
                }
                let mut payload = vec![0u8; len];
                if tokio::time::timeout(STREAM_IO_TIMEOUT, recv.read_exact(&mut payload))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .is_none()
                {
                    return;
                }
                if let Some(Some(flows)) = socks_inner.get(port_idx) {
                    if let Some(peer_addr) = flows.addr_for_flow(flow_id).await {
                        let _ = flows.sock.send_to(&payload, peer_addr).await;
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
        let (my_gen, relay_urls, offline_only) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.generation = guard.generation.wrapping_add(1);
            (
                guard.generation,
                guard.relay_urls.clone(),
                guard.offline_only,
            )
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
                preferred_port: if matches!(
                    p.id.as_str(),
                    "game" | "game_tcp" | "photon_ns" | "photon_ms" | "photon_gs"
                ) {
                    Some(p.local_addr.port())
                } else {
                    None
                },
            })
            .collect();
        let mut endpoints_map = HashMap::new();
        for p in ports {
            endpoints_map.insert(p.id.clone(), p.local_addr.to_string());
        }

        let (endpoint, ticket_str) = self.runtime.block_on(async {
            let ep = Self::bind_endpoint(relay_urls, offline_only, true).await?;
            let addr = if offline_only {
                let bound = ep.bound_sockets();
                let mut addrs: Vec<iroh::TransportAddr> =
                    bound.into_iter().map(iroh::TransportAddr::Ip).collect();
                if addrs.is_empty() {
                    addrs.extend(ep.addr().addrs);
                }
                iroh::EndpointAddr::from_parts(ep.id(), addrs)
            } else {
                let _ = tokio::time::timeout(Duration::from_secs(5), ep.online()).await;
                let mut addr = ep.addr();
                if addr.ip_addrs().next().is_none() {
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                    while tokio::time::Instant::now() < deadline {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        addr = ep.addr();
                        if addr.ip_addrs().next().is_some() {
                            break;
                        }
                    }
                }
                addr
            };
            let ticket = IrohTicket::new(addr, ticket_ports)?;
            let encoded = ticket.encode()?;
            Ok::<(Endpoint, String), String>((ep, encoded))
        })?;

        let cancel = Arc::new(AtomicBool::new(false));
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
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
        let accept_task = self.runtime.spawn(async move {
            loop {
                if cancel_accept.load(Ordering::Acquire) {
                    break;
                }
                let incoming = tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    res = ep_accept.accept() => {
                        match res {
                            Some(inc) => inc,
                            None => break,
                        }
                    }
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
        if guard.generation != my_gen {
            drop(guard);
            cancel.store(true, Ordering::Release);
            let _ = shutdown_tx.send(true);
            accept_task.abort();
            self.runtime.block_on(async move {
                let _ = tokio::time::timeout(Duration::from_millis(400), endpoint.close()).await;
            });
            return Err("Операция туннеля отменена новым запросом".to_string());
        }
        guard.active = Some(ActiveSession {
            cancel,
            shutdown_tx,
            tasks: vec![accept_task],
            endpoint,
            status: status_arc,
            host_targets,
        });
        Ok(initial_status)
    }

    fn connect(&self, share_token: &str) -> Result<TunnelStatus, String> {
        let ticket = IrohTicket::decode(share_token)?;
        let _ = self.stop();

        let (my_gen, relay_urls, offline_only) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.generation = guard.generation.wrapping_add(1);
            (
                guard.generation,
                guard.relay_urls.clone(),
                guard.offline_only,
            )
        };

        let cancel = Arc::new(AtomicBool::new(false));
        let (shutdown_tx, _shutdown_rx_keep) = watch::channel(false);
        let remote_addr = ticket.addr.clone();
        let (endpoint, conn, endpoints_map, udp_sockets, tcp_listeners) =
            self.runtime.block_on(async {
                let ep = Self::bind_endpoint(relay_urls, offline_only, false).await?;
                let mut conn_opt = None;
                let mut last_err = "Таймаут подключения к хосту через iroh".to_string();
                let per_attempt = Duration::from_secs(if offline_only { 4 } else { 12 });
                let attempts = if offline_only { 3 } else { 1 };
                for attempt in 0..attempts {
                    match tokio::time::timeout(
                        per_attempt,
                        ep.connect(remote_addr.clone(), TUNNEL_ALPN),
                    )
                    .await
                    {
                        Ok(Ok(c)) => {
                            conn_opt = Some(c);
                            break;
                        }
                        Ok(Err(e)) => {
                            last_err = format!("Ошибка P2P-подключения iroh: {e}");
                        }
                        Err(_) => {
                            last_err = "Таймаут подключения к хосту через iroh".to_string();
                        }
                    }
                    if attempt + 1 < attempts {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }
                }
                let conn = conn_opt.ok_or(last_err)?;

                let mut endpoints = HashMap::new();
                let mut udp_socks: Vec<ClientUdpSlot> = Vec::with_capacity(ticket.ports.len());
                let mut tcp_lists: Vec<(u8, TcpListener)> = Vec::new();

                for (idx, p) in ticket.ports.iter().enumerate() {
                    let preferred = p.preferred_port.filter(|&port| port >= 1024);
                    match p.proto {
                        TunnelProto::Udp => {
                            let s = match preferred {
                                Some(port) => match UdpSocket::bind(("127.0.0.1", port)).await {
                                    Ok(bound) => bound,
                                    Err(_) => UdpSocket::bind("127.0.0.1:0")
                                        .await
                                        .map_err(|e| format!("Ошибка bind UDP {}: {e}", p.id))?,
                                },
                                None => UdpSocket::bind("127.0.0.1:0")
                                    .await
                                    .map_err(|e| format!("Ошибка bind UDP {}: {e}", p.id))?,
                            };
                            let addr = s
                                .local_addr()
                                .map_err(|e| format!("Ошибка local_addr UDP {}: {e}", p.id))?;
                            endpoints.insert(p.id.clone(), addr.to_string());
                            udp_socks.push(Some(Arc::new(ClientUdpFlows::new(Arc::new(s)))));
                        }
                        TunnelProto::Tcp => {
                            let l = match preferred {
                                Some(port) => match TcpListener::bind(("127.0.0.1", port)).await {
                                    Ok(bound) => bound,
                                    Err(_) => TcpListener::bind("127.0.0.1:0")
                                        .await
                                        .map_err(|e| format!("Ошибка bind TCP {}: {e}", p.id))?,
                                },
                                None => TcpListener::bind("127.0.0.1:0")
                                    .await
                                    .map_err(|e| format!("Ошибка bind TCP {}: {e}", p.id))?,
                            };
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

        let mut tasks = Vec::new();

        // Spawn local -> QUIC UDP forwarders (kept alive across reconnects)
        for (idx, item) in udp_socks_arc.iter().enumerate() {
            let Some(flows) = item.as_ref() else {
                continue;
            };
            let flows_c = Arc::clone(flows);
            let conn_c = Arc::clone(&conn_slot);
            let cancel_c = Arc::clone(&cancel);
            let mut rx = shutdown_tx.subscribe();
            tasks.push(self.runtime.spawn(async move {
                let mut buf = vec![0u8; 65_535];
                loop {
                    if cancel_c.load(Ordering::Acquire) {
                        break;
                    }
                    tokio::select! {
                        _ = rx.changed() => break,
                        res = flows_c.sock.recv_from(&mut buf) => {
                            match res {
                                Ok((n, src)) if n > 0 => {
                                    if let Some(flow_id) = flows_c.flow_for_addr(src).await {
                                        let maybe_conn = conn_c.read().await.clone();
                                        if let Some(active) = maybe_conn {
                                            send_udp_over_quic(&active, idx as u8, flow_id, &buf[..n]).await;
                                        }
                                    }
                                }
                                Ok(_) => continue,
                                Err(e)
                                    if matches!(
                                        e.kind(),
                                        std::io::ErrorKind::ConnectionReset
                                            | std::io::ErrorKind::WouldBlock
                                            | std::io::ErrorKind::Interrupted
                                    ) =>
                                {
                                    continue;
                                }
                                Err(_) => break,
                            }
                        }
                    }
                }
            }));
        }

        // Spawn local -> QUIC TCP forwarders
        for (port_idx, listener) in tcp_listeners {
            let conn_c = Arc::clone(&conn_slot);
            let cancel_c = Arc::clone(&cancel);
            let mut rx = shutdown_tx.subscribe();
            tasks.push(self.runtime.spawn(async move {
                loop {
                    if cancel_c.load(Ordering::Acquire) {
                        break;
                    }
                    let (mut tcp, _) = tokio::select! {
                        _ = rx.changed() => break,
                        res = listener.accept() => {
                            match res {
                                Ok(pair) => pair,
                                Err(_) => break,
                            }
                        }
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
            }));
        }

        // Dispatch initial connection + auto-reconnect monitor keeping local ports alive
        let ep_reconn = endpoint.clone();
        let addr_reconn = ticket.addr;
        let conn_reconn = Arc::clone(&conn_slot);
        let socks_reconn = Arc::clone(&udp_socks_arc);
        let status_reconn = Arc::clone(&status_arc);
        let cancel_reconn = Arc::clone(&cancel);
        let mut rx_reconn = shutdown_tx.subscribe();
        tasks.push(self.runtime.spawn(async move {
            let mut current = conn;
            loop {
                spawn_client_conn_dispatchers(
                    current.clone(),
                    Arc::clone(&socks_reconn),
                    Arc::clone(&status_reconn),
                    Arc::clone(&cancel_reconn),
                );
                tokio::select! {
                    _ = rx_reconn.changed() => break,
                    _ = current.closed() => {}
                }
                if cancel_reconn.load(Ordering::Acquire) {
                    break;
                }
                *conn_reconn.write().await = None;
                if let Ok(mut st) = status_reconn.lock() {
                    st.connection_kind = Some("reconnecting".to_string());
                    st.rtt_ms = None;
                }
                let backoffs = [1u64, 2, 5];
                let mut attempt = 0usize;
                loop {
                    if cancel_reconn.load(Ordering::Acquire) {
                        return;
                    }
                    let wait = Duration::from_secs(backoffs[attempt.min(backoffs.len() - 1)]);
                    tokio::select! {
                        _ = rx_reconn.changed() => return,
                        _ = tokio::time::sleep(wait) => {}
                    }
                    attempt += 1;
                    let connect_res = tokio::select! {
                        _ = rx_reconn.changed() => return,
                        res = tokio::time::timeout(
                            Duration::from_secs(10),
                            ep_reconn.connect(addr_reconn.clone(), TUNNEL_ALPN),
                        ) => res,
                    };
                    if let Ok(Ok(next)) = connect_res {
                        *conn_reconn.write().await = Some(next.clone());
                        update_conn_metrics(&next, &status_reconn);
                        current = next;
                        break;
                    }
                }
            }
        }));

        let snapshot = status_arc
            .lock()
            .map(|s| s.clone())
            .unwrap_or_else(|_| TunnelStatus::idle("iroh", true));
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.generation != my_gen {
            drop(guard);
            cancel.store(true, Ordering::Release);
            let _ = shutdown_tx.send(true);
            for t in tasks {
                t.abort();
            }
            self.runtime.block_on(async move {
                let _ = tokio::time::timeout(Duration::from_millis(400), endpoint.close()).await;
            });
            return Err("Операция туннеля отменена новым запросом".to_string());
        }
        guard.active = Some(ActiveSession {
            cancel,
            shutdown_tx,
            tasks,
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
        for target in session
            .host_targets
            .iter()
            .filter(|t| t.id == "game" || t.id == "game_tcp")
        {
            target.target_port.store(new_game_port, Ordering::Release);
            if let Ok(mut st) = session.status.lock() {
                st.endpoints
                    .insert(target.id.clone(), format!("127.0.0.1:{new_game_port}"));
            }
        }
        Ok(())
    }

    fn stop(&self) -> TunnelStatus {
        let prev = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.generation = guard.generation.wrapping_add(1);
            guard.active.take()
        };
        if let Some(session) = prev {
            session.cancel.store(true, Ordering::Release);
            let _ = session.shutdown_tx.send(true);
            for t in &session.tasks {
                t.abort();
            }
            let ep = session.endpoint;
            let tasks = session.tasks;
            self.runtime.block_on(async move {
                let _ = tokio::time::timeout(Duration::from_millis(800), ep.close()).await;
                let _ = tokio::time::timeout(Duration::from_millis(300), async {
                    for t in tasks {
                        let _ = t.await;
                    }
                })
                .await;
            });
        }
        TunnelStatus::idle("iroh", true)
    }
}

impl Drop for IrohTunnelProvider {
    fn drop(&mut self) {
        let _ = self.stop();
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

    #[test]
    fn binds_preferred_game_udp_and_tcp_ports_and_switches_both_live() {
        // Reserve a free port number that we release right before client binds it,
        // while keeping host bound on separate ephemeral ports.
        let host_udp_a = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let host_udp_a_port = host_udp_a.local_addr().unwrap().port();
        let host_udp_b = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let host_udp_b_port = host_udp_b.local_addr().unwrap().port();
        let host_tcp_a = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let host_tcp_a_port = host_tcp_a.local_addr().unwrap().port();
        let host_tcp_b = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let host_tcp_b_port = host_tcp_b.local_addr().unwrap().port();

        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            if let Ok((n, src)) = host_udp_a.recv_from(&mut buf) {
                let mut reply = b"UA:".to_vec();
                reply.extend_from_slice(&buf[..n]);
                let _ = host_udp_a.send_to(&reply, src);
            }
        });
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            if let Ok((n, src)) = host_udp_b.recv_from(&mut buf) {
                let mut reply = b"UB:".to_vec();
                reply.extend_from_slice(&buf[..n]);
                let _ = host_udp_b.send_to(&reply, src);
            }
        });
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = host_tcp_a.accept() {
                let mut buf = [0u8; 64];
                if let Ok(n) = s.read(&mut buf) {
                    let mut reply = b"TA:".to_vec();
                    reply.extend_from_slice(&buf[..n]);
                    let _ = s.write_all(&reply);
                }
            }
        });
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = host_tcp_b.accept() {
                let mut buf = [0u8; 64];
                if let Ok(n) = s.read(&mut buf) {
                    let mut reply = b"TB:".to_vec();
                    reply.extend_from_slice(&buf[..n]);
                    let _ = s.write_all(&reply);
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
                    local_addr: SocketAddr::from(([127, 0, 0, 1], host_udp_a_port)),
                },
                TunnelPortSpec {
                    id: "game_tcp".to_string(),
                    proto: TunnelProto::Tcp,
                    local_addr: SocketAddr::from(([127, 0, 0, 1], host_tcp_a_port)),
                },
            ])
            .unwrap();
        let token = host_status.share_token.clone().unwrap();

        // Decode and verify the ticket advertises preferred_port for both game UDP and game_tcp TCP
        let mut ticket = IrohTicket::decode(&token).unwrap();
        assert_eq!(ticket.ports[0].preferred_port, Some(host_udp_a_port));
        assert_eq!(ticket.ports[1].preferred_port, Some(host_tcp_a_port));

        // Rewrite ticket preferred_port to a genuinely free local port pair (simulating a remote friend PC)
        let probe_udp = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let free_udp_port = probe_udp.local_addr().unwrap().port();
        drop(probe_udp);
        let probe_tcp = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let free_tcp_port = probe_tcp.local_addr().unwrap().port();
        drop(probe_tcp);
        ticket.ports[0].preferred_port = Some(free_udp_port);
        ticket.ports[1].preferred_port = Some(free_tcp_port);
        let rewritten_token = ticket.encode().unwrap();

        let cli_status = client.connect(&rewritten_token).unwrap();
        let game_udp_ep: SocketAddr = cli_status.endpoints["game"].parse().unwrap();
        let game_tcp_ep: SocketAddr = cli_status.endpoints["game_tcp"].parse().unwrap();
        assert_eq!(game_udp_ep.port(), free_udp_port);
        assert_eq!(game_tcp_ep.port(), free_tcp_port);

        let cli_udp = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        cli_udp
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        cli_udp.send_to(b"hello", game_udp_ep).unwrap();
        let mut rbuf = [0u8; 256];
        let (n, _) = cli_udp.recv_from(&mut rbuf).unwrap();
        assert_eq!(&rbuf[..n], b"UA:hello");

        let mut cli_tcp = std::net::TcpStream::connect(game_tcp_ep).unwrap();
        cli_tcp
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        cli_tcp.write_all(b"hi").unwrap();
        let tn = cli_tcp.read(&mut rbuf).unwrap();
        assert_eq!(&rbuf[..tn], b"TA:hi");

        // Switch both UDP and TCP targets live via update_game_port
        host.update_game_port(host_udp_b_port).unwrap();
        let updated = host.status();
        assert_eq!(
            updated.endpoints.get("game").map(String::as_str),
            Some(format!("127.0.0.1:{host_udp_b_port}").as_str())
        );
        assert_eq!(
            updated.endpoints.get("game_tcp").map(String::as_str),
            Some(format!("127.0.0.1:{host_udp_b_port}").as_str())
        );
        let _ = host_tcp_b_port;

        cli_udp.send_to(b"next", game_udp_ep).unwrap();
        let (n, _) = cli_udp.recv_from(&mut rbuf).unwrap();
        assert_eq!(&rbuf[..n], b"UB:next");

        let _ = client.stop();
        let _ = host.stop();
    }

    #[test]
    fn stop_releases_preferred_ports_and_udp_survives_connection_reset() {
        // Reserve a closed host port so initial UDP packet triggers WSAECONNRESET on Windows.
        let closed_probe = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let host_game_port = closed_probe.local_addr().unwrap().port();
        drop(closed_probe);

        let host = IrohTunnelProvider::new_offline_for_tests();
        let client = IrohTunnelProvider::new_offline_for_tests();
        let host_status = host
            .expose(&[
                TunnelPortSpec {
                    id: "game".to_string(),
                    proto: TunnelProto::Udp,
                    local_addr: SocketAddr::from(([127, 0, 0, 1], host_game_port)),
                },
                TunnelPortSpec {
                    id: "game_tcp".to_string(),
                    proto: TunnelProto::Tcp,
                    local_addr: SocketAddr::from(([127, 0, 0, 1], host_game_port)),
                },
            ])
            .unwrap();
        let mut ticket = IrohTicket::decode(host_status.share_token.as_ref().unwrap()).unwrap();
        let probe_udp = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let free_udp = probe_udp.local_addr().unwrap().port();
        drop(probe_udp);
        let probe_tcp = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let free_tcp = probe_tcp.local_addr().unwrap().port();
        drop(probe_tcp);
        ticket.ports[0].preferred_port = Some(free_udp);
        ticket.ports[1].preferred_port = Some(free_tcp);
        let token = ticket.encode().unwrap();

        let st1 = client.connect(&token).unwrap();
        let game_ep: SocketAddr = st1.endpoints["game"].parse().unwrap();
        assert_eq!(game_ep.port(), free_udp);
        assert_eq!(
            st1.endpoints["game_tcp"]
                .parse::<SocketAddr>()
                .unwrap()
                .port(),
            free_tcp
        );

        // Send a packet while host game port is still closed (triggers ConnectionReset on Windows).
        let cli_udp = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        cli_udp
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        cli_udp.send_to(b"early", game_ep).unwrap();
        std::thread::sleep(Duration::from_millis(100));

        // Now bind the host game UDP socket and ensure the forwarder survived!
        let host_udp = StdUdpSocket::bind(("127.0.0.1", host_game_port)).unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            if let Ok((n, src)) = host_udp.recv_from(&mut buf) {
                let mut reply = b"OK:".to_vec();
                reply.extend_from_slice(&buf[..n]);
                let _ = host_udp.send_to(&reply, src);
            }
        });
        cli_udp.send_to(b"after", game_ep).unwrap();
        let mut rbuf = [0u8; 256];
        let (n, _) = cli_udp.recv_from(&mut rbuf).unwrap();
        assert_eq!(&rbuf[..n], b"OK:after");

        // stop() must release both preferred UDP and TCP sockets immediately.
        let _ = client.stop();
        let st2 = client.connect(&token).unwrap();
        assert_eq!(
            st2.endpoints["game"].parse::<SocketAddr>().unwrap().port(),
            free_udp
        );
        assert_eq!(
            st2.endpoints["game_tcp"]
                .parse::<SocketAddr>()
                .unwrap()
                .port(),
            free_tcp
        );

        let _ = client.stop();
        let _ = host.stop();
    }

    #[test]
    fn supports_three_concurrent_clients_with_isolated_udp() {
        let host_udp = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let host_port = host_udp.local_addr().unwrap().port();
        let running = Arc::new(AtomicBool::new(true));
        let running_srv = Arc::clone(&running);
        host_udp
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            while running_srv.load(Ordering::Acquire) {
                if let Ok((n, src)) = host_udp.recv_from(&mut buf) {
                    let mut reply = format!("{}|", src.port()).into_bytes();
                    reply.extend_from_slice(&buf[..n]);
                    let _ = host_udp.send_to(&reply, src);
                }
            }
        });

        let host = IrohTunnelProvider::new_offline_for_tests();
        let host_status = host
            .expose(&[TunnelPortSpec {
                id: "session".to_string(),
                proto: TunnelProto::Udp,
                local_addr: SocketAddr::from(([127, 0, 0, 1], host_port)),
            }])
            .unwrap();
        let token = host_status.share_token.unwrap();

        let clients = [
            IrohTunnelProvider::new_offline_for_tests(),
            IrohTunnelProvider::new_offline_for_tests(),
            IrohTunnelProvider::new_offline_for_tests(),
        ];
        let mut seen_ports = std::collections::HashSet::new();
        for (i, c) in clients.iter().enumerate() {
            let st = c.connect(&token).unwrap();
            let ep: SocketAddr = st.endpoints["session"].parse().unwrap();
            let sock = StdUdpSocket::bind("127.0.0.1:0").unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let msg = format!("peer{i}");
            sock.send_to(msg.as_bytes(), ep).unwrap();
            let mut rbuf = [0u8; 256];
            let (n, _) = sock.recv_from(&mut rbuf).unwrap();
            let text = std::str::from_utf8(&rbuf[..n]).unwrap();
            let (src_port, echoed) = text.split_once('|').unwrap();
            assert_eq!(echoed, msg);
            seen_ports.insert(src_port.to_string());
        }
        assert_eq!(seen_ports.len(), 3);

        running.store(false, Ordering::Release);
        for c in &clients {
            let _ = c.stop();
        }
        let _ = host.stop();
    }

    #[test]
    fn multiplexes_two_local_udp_sockets_on_same_forwarded_port() {
        let host_udp = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let host_port = host_udp.local_addr().unwrap().port();
        let running = Arc::new(AtomicBool::new(true));
        let running_srv = Arc::clone(&running);
        host_udp
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            while running_srv.load(Ordering::Acquire) {
                if let Ok((n, src)) = host_udp.recv_from(&mut buf) {
                    let mut reply = format!("{}|", src.port()).into_bytes();
                    reply.extend_from_slice(&buf[..n]);
                    let _ = host_udp.send_to(&reply, src);
                }
            }
        });

        let host = IrohTunnelProvider::new_offline_for_tests();
        let client = IrohTunnelProvider::new_offline_for_tests();
        let host_status = host
            .expose(&[TunnelPortSpec {
                id: "photon".to_string(),
                proto: TunnelProto::Udp,
                local_addr: SocketAddr::from(([127, 0, 0, 1], host_port)),
            }])
            .unwrap();
        let token = host_status.share_token.unwrap();
        let cli_status = client.connect(&token).unwrap();
        let ep: SocketAddr = cli_status.endpoints["photon"].parse().unwrap();

        let sock_main = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        let sock_voice = StdUdpSocket::bind("127.0.0.1:0").unwrap();
        sock_main
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        sock_voice
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();

        sock_main.send_to(b"game-pkt", ep).unwrap();
        sock_voice.send_to(b"voice-pkt", ep).unwrap();

        let mut buf_m = [0u8; 256];
        let mut buf_v = [0u8; 256];
        let (nm, _) = sock_main.recv_from(&mut buf_m).unwrap();
        let (nv, _) = sock_voice.recv_from(&mut buf_v).unwrap();
        let (pm, em) = std::str::from_utf8(&buf_m[..nm])
            .unwrap()
            .split_once('|')
            .unwrap();
        let (pv, ev) = std::str::from_utf8(&buf_v[..nv])
            .unwrap()
            .split_once('|')
            .unwrap();
        assert_eq!(em, "game-pkt");
        assert_eq!(ev, "voice-pkt");
        assert_ne!(
            pm, pv,
            "both local sockets must map to distinct host UDP source ports"
        );

        running.store(false, Ordering::Release);
        let _ = client.stop();
        let _ = host.stop();
    }
}
