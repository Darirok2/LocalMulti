use crate::p2p::{MeshFrame, P2PMultiplexer, KIND_CONTROL_JSON};
use crate::protocol::{
    MeshLobby, MeshPeer, P2PReliability, ShimMessage, ShimRequest, MAX_P2P_PAYLOAD_BYTES,
    MAX_SHIM_LINE_BYTES, SHIM_IPC_VERSION,
};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "ctrl", rename_all = "snake_case")]
enum MeshControlPacket {
    AnnouncePeer {
        peer_id: u64,
        display_name: String,
        lobbies: Vec<MeshLobby>,
    },
    LobbySync {
        lobby: MeshLobby,
    },
    LobbyInvite {
        lobby_id: u64,
        from_peer_id: u64,
        target_peer_id: u64,
    },
}

const MAX_KNOWN_PEERS: usize = 64;
const MAX_LOBBIES: usize = 64;
const PEER_TIMEOUT: Duration = Duration::from_secs(15);

struct ConnectedShim {
    tx: SyncSender<String>,
    stream: TcpStream,
    authenticated: bool,
    peer_id: u64,
    display_name: String,
}

enum ShimInbound {
    Line { client_id: u64, line: String },
    Disconnected { client_id: u64 },
}

pub struct LanMeshServer {
    ipc_endpoint: String,
    ipc_token: String,
    mesh_addr: SocketAddr,
    remote_peers: Arc<RwLock<Vec<SocketAddr>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LanMeshServer {
    pub fn start(mesh_bind: &str, display_name: String) -> Result<Self, String> {
        let mut token_bytes = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut token_bytes);
        let ipc_token = hex::encode(token_bytes);
        let local_peer_id = rand::thread_rng().next_u64().max(1);

        let tcp_listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Не удалось открыть TCP-канал LM-SHIM-IPC: {e}"))?;
        tcp_listener
            .set_nonblocking(true)
            .map_err(|e| format!("Ошибка nonblocking LM-SHIM-IPC: {e}"))?;
        let ipc_port = tcp_listener
            .local_addr()
            .map_err(|e| format!("Ошибка порта LM-SHIM-IPC: {e}"))?
            .port();
        let ipc_endpoint = format!("127.0.0.1:{ipc_port}");

        let udp = UdpSocket::bind(mesh_bind)
            .map_err(|e| format!("Не удалось открыть UDP-сокет lan-mesh: {e}"))?;
        udp.set_nonblocking(true)
            .map_err(|e| format!("Ошибка nonblocking UDP lan-mesh: {e}"))?;
        let mesh_addr = udp
            .local_addr()
            .map_err(|e| format!("Ошибка адреса UDP lan-mesh: {e}"))?;

        let remote_peers = Arc::new(RwLock::new(Vec::<SocketAddr>::new()));
        let remote_peers_loop = Arc::clone(&remote_peers);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = Arc::clone(&stop);
        let token_expected = ipc_token.clone();

        let handle = std::thread::spawn(move || {
            let (in_tx, in_rx) = mpsc::channel::<ShimInbound>();
            let mut shims: HashMap<u64, ConnectedShim> = HashMap::new();
            let mut next_client_id = 1u64;
            let mut peer_addrs: HashMap<u64, SocketAddr> = HashMap::new();
            let mut peer_names: HashMap<u64, String> = HashMap::new();
            let mut peer_last_seen: HashMap<u64, Instant> = HashMap::new();
            peer_names.insert(local_peer_id, display_name.clone());
            let mut lobbies: BTreeMap<u64, MeshLobby> = BTreeMap::new();
            let mut mux = P2PMultiplexer::new(local_peer_id);
            let mut next_lobby_seq = (local_peer_id & 0xFFFF).wrapping_mul(1000).max(1);
            let mut last_announce = Instant::now() - Duration::from_secs(10);
            let mut udp_buf = vec![0u8; 65_535];

            let send_to_shim = |tx: &SyncSender<String>, msg: &ShimMessage| {
                if let Ok(line) = serde_json::to_string(msg) {
                    let _ = tx.try_send(line);
                }
            };
            let broadcast_shims = |shims: &HashMap<u64, ConnectedShim>, msg: &ShimMessage| {
                if let Ok(line) = serde_json::to_string(msg) {
                    for s in shims.values() {
                        if s.authenticated {
                            let _ = s.tx.try_send(line.clone());
                        }
                    }
                }
            };
            let send_ctrl_all = |udp: &UdpSocket,
                                 remotes: &Arc<RwLock<Vec<SocketAddr>>>,
                                 known: &HashMap<u64, SocketAddr>,
                                 ctrl: &MeshControlPacket| {
                let Ok(payload) = serde_json::to_vec(ctrl) else {
                    return;
                };
                let frame = MeshFrame {
                    kind: KIND_CONTROL_JSON,
                    channel: 0,
                    seq: 0,
                    frag_idx: 0,
                    frag_total: 1,
                    src_peer_id: local_peer_id,
                    dst_peer_id: 0,
                    payload,
                }
                .encode();
                let mut targets = BTreeSet::new();
                if let Ok(list) = remotes.read() {
                    for addr in list.iter() {
                        targets.insert(*addr);
                    }
                }
                for addr in known.values() {
                    targets.insert(*addr);
                }
                for addr in targets {
                    let _ = udp.send_to(&frame, addr);
                }
            };

            while !stop_loop.load(Ordering::Acquire) {
                // 1. Accept new local shim IPC connections
                for _ in 0..8 {
                    match tcp_listener.accept() {
                        Ok((stream, _)) => {
                            if shims.len() >= 16 {
                                continue;
                            }
                            let client_id = next_client_id;
                            next_client_id += 1;
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_nodelay(true);
                            let Ok(write_stream) = stream.try_clone() else {
                                continue;
                            };
                            let Ok(shutdown_stream) = stream.try_clone() else {
                                continue;
                            };
                            let (out_tx, out_rx) = mpsc::sync_channel::<String>(256);
                            std::thread::spawn(move || {
                                let mut w = write_stream;
                                while let Ok(line) = out_rx.recv() {
                                    if w.write_all(line.as_bytes()).is_err()
                                        || w.write_all(b"\n").is_err()
                                        || w.flush().is_err()
                                    {
                                        break;
                                    }
                                }
                            });
                            let tx_in = in_tx.clone();
                            std::thread::spawn(move || {
                                let mut r = BufReader::new(stream);
                                let mut buf = Vec::with_capacity(1024);
                                loop {
                                    buf.clear();
                                    let mut limited =
                                        (&mut r).take((MAX_SHIM_LINE_BYTES + 1) as u64);
                                    match std::io::BufRead::read_until(
                                        &mut limited,
                                        b'\n',
                                        &mut buf,
                                    ) {
                                        Ok(0) | Err(_) => {
                                            let _ =
                                                tx_in.send(ShimInbound::Disconnected { client_id });
                                            break;
                                        }
                                        Ok(n) => {
                                            if n > MAX_SHIM_LINE_BYTES
                                                || buf.len() > MAX_SHIM_LINE_BYTES
                                            {
                                                let _ = tx_in
                                                    .send(ShimInbound::Disconnected { client_id });
                                                break;
                                            }
                                            let trimmed =
                                                String::from_utf8_lossy(&buf).trim().to_string();
                                            if !trimmed.is_empty()
                                                && tx_in
                                                    .send(ShimInbound::Line {
                                                        client_id,
                                                        line: trimmed,
                                                    })
                                                    .is_err()
                                            {
                                                break;
                                            }
                                        }
                                    }
                                }
                            });
                            shims.insert(
                                client_id,
                                ConnectedShim {
                                    tx: out_tx,
                                    stream: shutdown_stream,
                                    authenticated: false,
                                    peer_id: local_peer_id,
                                    display_name: display_name.clone(),
                                },
                            );
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                ErrorKind::WouldBlock
                                    | ErrorKind::ConnectionReset
                                    | ErrorKind::Interrupted
                            ) =>
                        {
                            if e.kind() == ErrorKind::WouldBlock {
                                break;
                            }
                            continue;
                        }
                        Err(_) => break,
                    }
                }

                // 2. Process inbound local shim commands
                while let Ok(item) = in_rx.try_recv() {
                    match item {
                        ShimInbound::Disconnected { client_id } => {
                            shims.remove(&client_id);
                        }
                        ShimInbound::Line { client_id, line } => {
                            let Ok(req) = serde_json::from_str::<ShimRequest>(&line) else {
                                if let Some(s) = shims.get(&client_id) {
                                    send_to_shim(
                                        &s.tx,
                                        &ShimMessage::Error {
                                            message: "Некорректный формат LM-SHIM-IPC".to_string(),
                                        },
                                    );
                                }
                                continue;
                            };
                            let Some(shim) = shims.get_mut(&client_id) else {
                                continue;
                            };
                            if !shim.authenticated {
                                match req {
                                    ShimRequest::Hello {
                                        protocol_version,
                                        token,
                                        display_name: req_name,
                                        preferred_peer_id,
                                        ..
                                    } => {
                                        let tok_ok = token.len() == token_expected.len()
                                            && token
                                                .bytes()
                                                .zip(token_expected.bytes())
                                                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                                                == 0;
                                        if protocol_version != SHIM_IPC_VERSION || !tok_ok {
                                            send_to_shim(
                                                &shim.tx,
                                                &ShimMessage::Error {
                                                    message: "Ошибка авторизации LM-SHIM-IPC"
                                                        .to_string(),
                                                },
                                            );
                                            shims.remove(&client_id);
                                            continue;
                                        }
                                        shim.authenticated = true;
                                        if let Some(pid) = preferred_peer_id.filter(|v| *v != 0) {
                                            shim.peer_id = pid;
                                        }
                                        if let Some(nm) = req_name.filter(|s| !s.trim().is_empty())
                                        {
                                            shim.display_name = nm.trim().to_string();
                                            peer_names
                                                .insert(local_peer_id, shim.display_name.clone());
                                        }
                                        let peers: Vec<MeshPeer> = peer_names
                                            .iter()
                                            .map(|(pid, nm)| MeshPeer {
                                                peer_id: *pid,
                                                display_name: nm.clone(),
                                                addr: peer_addrs.get(pid).map(|a| a.to_string()),
                                            })
                                            .collect();
                                        let welcome = ShimMessage::Welcome {
                                            protocol_version: SHIM_IPC_VERSION,
                                            local_peer_id,
                                            display_name: shim.display_name.clone(),
                                            peers,
                                        };
                                        send_to_shim(&shim.tx, &welcome);
                                        let ann = MeshControlPacket::AnnouncePeer {
                                            peer_id: local_peer_id,
                                            display_name: shim.display_name.clone(),
                                            lobbies: lobbies.values().cloned().collect(),
                                        };
                                        send_ctrl_all(&udp, &remote_peers_loop, &peer_addrs, &ann);
                                    }
                                    _ => {
                                        send_to_shim(
                                            &shim.tx,
                                            &ShimMessage::Error {
                                                message: "Ожидался Hello".to_string(),
                                            },
                                        );
                                    }
                                }
                                continue;
                            }

                            let tx = shim.tx.clone();
                            match req {
                                ShimRequest::Hello { .. } => {}
                                ShimRequest::Ping => send_to_shim(&tx, &ShimMessage::Pong),
                                ShimRequest::LobbyCreate {
                                    max_members,
                                    is_public,
                                    initial_data,
                                } => {
                                    let lobby_id =
                                        0x0186_0001_0000_0000u64 | (next_lobby_seq & 0xFFFF_FFFF);
                                    next_lobby_seq = next_lobby_seq.wrapping_add(1);
                                    let lobby = MeshLobby {
                                        lobby_id,
                                        owner_peer_id: local_peer_id,
                                        max_members: max_members.clamp(1, 64),
                                        is_public,
                                        members: vec![local_peer_id],
                                        data: initial_data,
                                        member_data: BTreeMap::new(),
                                    };
                                    lobbies.insert(lobby_id, lobby.clone());
                                    send_to_shim(
                                        &tx,
                                        &ShimMessage::LobbyCreated {
                                            lobby: lobby.clone(),
                                        },
                                    );
                                    send_ctrl_all(
                                        &udp,
                                        &remote_peers_loop,
                                        &peer_addrs,
                                        &MeshControlPacket::LobbySync { lobby },
                                    );
                                }
                                ShimRequest::LobbyJoin { lobby_id } => {
                                    if let Some(lobby) = lobbies.get_mut(&lobby_id) {
                                        if !lobby.members.contains(&local_peer_id)
                                            && (lobby.members.len() as u32) < lobby.max_members
                                        {
                                            lobby.members.push(local_peer_id);
                                        }
                                        let snapshot = lobby.clone();
                                        send_to_shim(
                                            &tx,
                                            &ShimMessage::LobbyJoined {
                                                lobby: snapshot.clone(),
                                            },
                                        );
                                        send_ctrl_all(
                                            &udp,
                                            &remote_peers_loop,
                                            &peer_addrs,
                                            &MeshControlPacket::LobbySync { lobby: snapshot },
                                        );
                                    } else {
                                        send_to_shim(
                                            &tx,
                                            &ShimMessage::Error {
                                                message: format!("Лобби {lobby_id} не найдено"),
                                            },
                                        );
                                    }
                                }
                                ShimRequest::LobbyLeave { lobby_id } => {
                                    if let Some(lobby) = lobbies.get_mut(&lobby_id) {
                                        lobby.members.retain(|&m| m != local_peer_id);
                                        let snapshot = lobby.clone();
                                        send_ctrl_all(
                                            &udp,
                                            &remote_peers_loop,
                                            &peer_addrs,
                                            &MeshControlPacket::LobbySync { lobby: snapshot },
                                        );
                                    }
                                }
                                ShimRequest::LobbySearch => {
                                    let list: Vec<MeshLobby> = lobbies.values().cloned().collect();
                                    send_to_shim(&tx, &ShimMessage::LobbyList { lobbies: list });
                                }
                                ShimRequest::LobbySetData {
                                    lobby_id,
                                    key,
                                    value,
                                } => {
                                    if let Some(lobby) = lobbies.get_mut(&lobby_id) {
                                        lobby.data.insert(key, value);
                                        let snapshot = lobby.clone();
                                        broadcast_shims(
                                            &shims,
                                            &ShimMessage::LobbyUpdated {
                                                lobby: snapshot.clone(),
                                            },
                                        );
                                        send_ctrl_all(
                                            &udp,
                                            &remote_peers_loop,
                                            &peer_addrs,
                                            &MeshControlPacket::LobbySync { lobby: snapshot },
                                        );
                                    }
                                }
                                ShimRequest::LobbySetMemberData {
                                    lobby_id,
                                    key,
                                    value,
                                } => {
                                    if let Some(lobby) = lobbies.get_mut(&lobby_id) {
                                        lobby
                                            .member_data
                                            .entry(local_peer_id.to_string())
                                            .or_default()
                                            .insert(key, value);
                                        let snapshot = lobby.clone();
                                        broadcast_shims(
                                            &shims,
                                            &ShimMessage::LobbyUpdated {
                                                lobby: snapshot.clone(),
                                            },
                                        );
                                        send_ctrl_all(
                                            &udp,
                                            &remote_peers_loop,
                                            &peer_addrs,
                                            &MeshControlPacket::LobbySync { lobby: snapshot },
                                        );
                                    }
                                }
                                ShimRequest::LobbyInvite {
                                    lobby_id,
                                    target_peer_id,
                                } => {
                                    if target_peer_id == local_peer_id {
                                        broadcast_shims(
                                            &shims,
                                            &ShimMessage::LobbyJoinRequested {
                                                lobby_id,
                                                from_peer_id: local_peer_id,
                                            },
                                        );
                                    } else {
                                        send_ctrl_all(
                                            &udp,
                                            &remote_peers_loop,
                                            &peer_addrs,
                                            &MeshControlPacket::LobbyInvite {
                                                lobby_id,
                                                from_peer_id: local_peer_id,
                                                target_peer_id,
                                            },
                                        );
                                    }
                                }
                                ShimRequest::SendP2P {
                                    target_peer_id,
                                    channel,
                                    reliability,
                                    payload_b64,
                                } => {
                                    let Ok(raw) = B64.decode(payload_b64.as_bytes()) else {
                                        continue;
                                    };
                                    if raw.len() > MAX_P2P_PAYLOAD_BYTES {
                                        continue;
                                    }
                                    if target_peer_id == local_peer_id {
                                        broadcast_shims(
                                            &shims,
                                            &ShimMessage::P2PPacket {
                                                from_peer_id: local_peer_id,
                                                channel,
                                                payload_b64,
                                            },
                                        );
                                        continue;
                                    }
                                    if let Some(dst_addr) = peer_addrs.get(&target_peer_id).copied()
                                    {
                                        let pkts = mux.build_outgoing(
                                            target_peer_id,
                                            channel,
                                            reliability,
                                            &raw,
                                        );
                                        for pkt in pkts {
                                            let _ = udp.send_to(&pkt, dst_addr);
                                        }
                                    }
                                }
                                ShimRequest::OverlayNotify { .. } => {}
                            }
                        }
                    }
                }

                // 3. Receive inbound UDP mesh frames
                for _ in 0..64 {
                    match udp.recv_from(&mut udp_buf) {
                        Ok((n, src_addr)) => {
                            let Some(frame) = MeshFrame::decode(&udp_buf[..n]) else {
                                continue;
                            };
                            if frame.src_peer_id == local_peer_id {
                                continue;
                            }
                            if !peer_addrs.contains_key(&frame.src_peer_id)
                                && peer_addrs.len() >= MAX_KNOWN_PEERS
                            {
                                continue;
                            }
                            let newly_discovered =
                                peer_addrs.insert(frame.src_peer_id, src_addr).is_none();
                            peer_last_seen.insert(frame.src_peer_id, Instant::now());
                            if newly_discovered {
                                let nm = peer_names
                                    .entry(frame.src_peer_id)
                                    .or_insert_with(|| format!("Peer-{}", frame.src_peer_id))
                                    .clone();
                                broadcast_shims(
                                    &shims,
                                    &ShimMessage::PeerJoined {
                                        peer: MeshPeer {
                                            peer_id: frame.src_peer_id,
                                            display_name: nm,
                                            addr: Some(src_addr.to_string()),
                                        },
                                    },
                                );
                            }
                            if frame.kind == KIND_CONTROL_JSON {
                                if let Ok(ctrl) =
                                    serde_json::from_slice::<MeshControlPacket>(&frame.payload)
                                {
                                    match ctrl {
                                        MeshControlPacket::AnnouncePeer {
                                            peer_id,
                                            display_name: nm,
                                            lobbies: remote_lobbies,
                                        } => {
                                            if !peer_addrs.contains_key(&peer_id)
                                                && peer_addrs.len() >= MAX_KNOWN_PEERS
                                            {
                                                continue;
                                            }
                                            peer_addrs.insert(peer_id, src_addr);
                                            peer_names.insert(peer_id, nm.clone());
                                            peer_last_seen.insert(peer_id, Instant::now());
                                            for rl in remote_lobbies {
                                                if !lobbies.contains_key(&rl.lobby_id)
                                                    && lobbies.len() >= MAX_LOBBIES
                                                {
                                                    break;
                                                }
                                                let changed =
                                                    lobbies.get(&rl.lobby_id) != Some(&rl);
                                                lobbies.insert(rl.lobby_id, rl.clone());
                                                if changed {
                                                    broadcast_shims(
                                                        &shims,
                                                        &ShimMessage::LobbyUpdated { lobby: rl },
                                                    );
                                                }
                                            }
                                        }
                                        MeshControlPacket::LobbySync { lobby } => {
                                            if !lobbies.contains_key(&lobby.lobby_id)
                                                && lobbies.len() >= MAX_LOBBIES
                                            {
                                                continue;
                                            }
                                            lobbies.insert(lobby.lobby_id, lobby.clone());
                                            broadcast_shims(
                                                &shims,
                                                &ShimMessage::LobbyUpdated { lobby },
                                            );
                                        }
                                        MeshControlPacket::LobbyInvite {
                                            lobby_id,
                                            from_peer_id,
                                            target_peer_id,
                                        } => {
                                            if target_peer_id == local_peer_id
                                                || target_peer_id == 0
                                            {
                                                broadcast_shims(
                                                    &shims,
                                                    &ShimMessage::LobbyJoinRequested {
                                                        lobby_id,
                                                        from_peer_id,
                                                    },
                                                );
                                            }
                                        }
                                    }
                                }
                            } else if let Some(ack_bytes) = mux.on_frame(frame) {
                                let _ = udp.send_to(&ack_bytes, src_addr);
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                ErrorKind::WouldBlock
                                    | ErrorKind::ConnectionReset
                                    | ErrorKind::Interrupted
                            ) =>
                        {
                            if e.kind() == ErrorKind::WouldBlock {
                                break;
                            }
                            continue;
                        }
                        Err(_) => break,
                    }
                }

                // 4. Deliver assembled P2P packets and handle retransmits
                for (from_peer_id, channel, data) in mux.poll_delivered() {
                    broadcast_shims(
                        &shims,
                        &ShimMessage::P2PPacket {
                            from_peer_id,
                            channel,
                            payload_b64: B64.encode(&data),
                        },
                    );
                }
                for (dst_peer_id, pkt) in mux.poll_retransmits() {
                    if let Some(dst_addr) = peer_addrs.get(&dst_peer_id).copied() {
                        let _ = udp.send_to(&pkt, dst_addr);
                    }
                }

                // 5. Evict silent peers & periodic peer/lobby announce
                if last_announce.elapsed() >= Duration::from_secs(2) {
                    last_announce = Instant::now();
                    let expired: Vec<u64> = peer_last_seen
                        .iter()
                        .filter(|(_, seen)| seen.elapsed() >= PEER_TIMEOUT)
                        .map(|(&pid, _)| pid)
                        .collect();
                    for pid in expired {
                        peer_last_seen.remove(&pid);
                        peer_addrs.remove(&pid);
                        peer_names.remove(&pid);
                        mux.reset_peer(pid);
                        broadcast_shims(&shims, &ShimMessage::PeerLeft { peer_id: pid });
                    }
                    let ann = MeshControlPacket::AnnouncePeer {
                        peer_id: local_peer_id,
                        display_name: peer_names.get(&local_peer_id).cloned().unwrap_or_default(),
                        lobbies: lobbies.values().cloned().collect(),
                    };
                    send_ctrl_all(&udp, &remote_peers_loop, &peer_addrs, &ann);
                }

                std::thread::sleep(Duration::from_millis(5));
            }
            for s in shims.values() {
                let _ = s.stream.shutdown(Shutdown::Both);
            }
        });

        Ok(Self {
            ipc_endpoint,
            ipc_token,
            mesh_addr,
            remote_peers,
            stop,
            handle: Some(handle),
        })
    }

    pub fn ipc_endpoint(&self) -> &str {
        &self.ipc_endpoint
    }

    pub fn ipc_token(&self) -> &str {
        &self.ipc_token
    }

    pub fn mesh_addr(&self) -> SocketAddr {
        self.mesh_addr
    }

    pub fn update_remote_peers(&self, peers: Vec<SocketAddr>) {
        if let Ok(mut guard) = self.remote_peers.write() {
            *guard = peers;
        }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LanMeshServer {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct LanMeshClient {
    writer: TcpStream,
    rx: Receiver<ShimMessage>,
    local_peer_id: u64,
}

impl LanMeshClient {
    pub fn connect(
        endpoint: &str,
        token: &str,
        shim_name: &str,
        display_name: Option<&str>,
    ) -> Result<Self, String> {
        let stream = TcpStream::connect(endpoint)
            .map_err(|e| format!("Не удалось подключиться к LM-SHIM-IPC ({endpoint}): {e}"))?;
        let _ = stream.set_nodelay(true);
        let read_stream = stream
            .try_clone()
            .map_err(|e| format!("Ошибка клонирования сокета LM-SHIM-IPC: {e}"))?;
        let (tx, rx) = mpsc::channel::<ShimMessage>();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(read_stream);
            let mut line = String::new();
            loop {
                line.clear();
                let mut limited = (&mut reader).take((MAX_SHIM_LINE_BYTES + 1) as u64);
                match limited.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(msg) = serde_json::from_str::<ShimMessage>(trimmed) {
                            if tx.send(msg).is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        });
        let mut client = Self {
            writer: stream,
            rx,
            local_peer_id: 0,
        };
        client.send(&ShimRequest::Hello {
            protocol_version: SHIM_IPC_VERSION,
            token: token.to_string(),
            shim_name: shim_name.to_string(),
            display_name: display_name.map(|s| s.to_string()),
            preferred_peer_id: None,
        })?;
        let welcome = client
            .recv_timeout(Duration::from_secs(3))
            .ok_or_else(|| "Таймаут ответа Welcome от LM-SHIM-IPC".to_string())?;
        match welcome {
            ShimMessage::Welcome { local_peer_id, .. } => {
                client.local_peer_id = local_peer_id;
                Ok(client)
            }
            ShimMessage::Error { message } => Err(message),
            _ => Err("Неожиданный ответ вместо Welcome".to_string()),
        }
    }

    pub fn local_peer_id(&self) -> u64 {
        self.local_peer_id
    }

    pub fn send(&mut self, req: &ShimRequest) -> Result<(), String> {
        let mut line = serde_json::to_string(req)
            .map_err(|e| format!("Ошибка сериализации ShimRequest: {e}"))?;
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .and_then(|_| self.writer.flush())
            .map_err(|e| format!("Ошибка отправки ShimRequest: {e}"))
    }

    pub fn send_p2p(
        &mut self,
        target_peer_id: u64,
        channel: u8,
        reliability: P2PReliability,
        payload: &[u8],
    ) -> Result<(), String> {
        self.send(&ShimRequest::SendP2P {
            target_peer_id,
            channel,
            reliability,
            payload_b64: B64.encode(payload),
        })
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Option<ShimMessage> {
        self.rx.recv_timeout(timeout).ok()
    }

    pub fn drain_messages(&self) -> Vec<ShimMessage> {
        let mut out = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            out.push(msg);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_hubs_sync_lobbies_invites_and_32k_reliable_ordered_p2p() {
        let mut hub_a = LanMeshServer::start("127.0.0.1:0", "Host".to_string()).unwrap();
        let mut hub_b = LanMeshServer::start("127.0.0.1:0", "Client".to_string()).unwrap();
        hub_a.update_remote_peers(vec![hub_b.mesh_addr()]);
        hub_b.update_remote_peers(vec![hub_a.mesh_addr()]);

        let mut c_a = LanMeshClient::connect(
            hub_a.ipc_endpoint(),
            hub_a.ipc_token(),
            "test-a",
            Some("Host"),
        )
        .unwrap();
        let mut c_b = LanMeshClient::connect(
            hub_b.ipc_endpoint(),
            hub_b.ipc_token(),
            "test-b",
            Some("Client"),
        )
        .unwrap();

        c_a.send(&ShimRequest::LobbyCreate {
            max_members: 4,
            is_public: true,
            initial_data: BTreeMap::from([("mode".to_string(), "coop".to_string())]),
        })
        .unwrap();

        let lobby_id = match c_a.recv_timeout(Duration::from_secs(2)).unwrap() {
            ShimMessage::LobbyCreated { lobby } => lobby.lobby_id,
            other => panic!("expected LobbyCreated, got {other:?}"),
        };

        // Wait for hub_b to receive synced lobby
        let mut found = false;
        for _ in 0..40 {
            for msg in c_b.drain_messages() {
                if let ShimMessage::LobbyUpdated { lobby } = msg {
                    if lobby.lobby_id == lobby_id {
                        found = true;
                    }
                }
            }
            if found {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(found, "client hub did not receive synced lobby");

        c_b.send(&ShimRequest::LobbyJoin { lobby_id }).unwrap();
        let joined = c_b.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(joined, ShimMessage::LobbyJoined { .. }));

        // Invite delivery
        c_a.send(&ShimRequest::LobbyInvite {
            lobby_id,
            target_peer_id: c_b.local_peer_id(),
        })
        .unwrap();
        let mut got_invite = false;
        for _ in 0..40 {
            for msg in c_b.drain_messages() {
                if let ShimMessage::LobbyJoinRequested {
                    lobby_id: inv_id, ..
                } = msg
                {
                    if inv_id == lobby_id {
                        got_invite = true;
                    }
                }
            }
            if got_invite {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(got_invite, "invite did not arrive");

        // 32 KiB fragmented ReliableOrdered P2P transfer
        let big: Vec<u8> = (0..32_768).map(|i| (i % 251) as u8).collect();
        c_a.send_p2p(
            c_b.local_peer_id(),
            3,
            P2PReliability::ReliableOrdered,
            &big,
        )
        .unwrap();
        let mut got_big = None;
        for _ in 0..80 {
            for msg in c_b.drain_messages() {
                if let ShimMessage::P2PPacket {
                    channel: 3,
                    payload_b64,
                    ..
                } = msg
                {
                    got_big = Some(B64.decode(payload_b64.as_bytes()).unwrap());
                }
            }
            if got_big.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(got_big.as_deref(), Some(big.as_slice()));

        hub_a.stop();
        hub_b.stop();
    }
}
