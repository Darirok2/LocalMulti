//! Local multi-port Photon UDP server implementing NameServer, MasterServer, and GameServer.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::codec::{decode_message, detect_protocol_from_init, encode_message};
use crate::enet::{
    chunk_reliable_payload, decode_packet, encode_packet, EnetCommand, EnetPacket,
    FragmentAssembler, FragmentPiece, FLAG_CRC, FLAG_PLAIN,
};
use crate::protocol::{
    event_code, game_prop, op_code, param_code, return_code, EventCaching, EventData,
    OperationRequest, OperationResponse, ParamMap, PhotonMessage, PhotonValue, ReceiverGroup,
    WireProtocol,
};

pub const DEFAULT_NAMESERVER_PORT: u16 = 5058;
pub const DEFAULT_MASTER_PORT: u16 = 5055;
pub const DEFAULT_GAME_PORT: u16 = 5056;
const MAX_CHUNK_BYTES: usize = 960;
const MAX_PHOTON_PEERS: usize = 128;
const MAX_PHOTON_ROOMS: usize = 64;
const MAX_ROOM_CACHED_EVENTS: usize = 2048;
const MAX_PROP_ENTRIES: usize = 256;
const EMPTY_ROOM_TTL: Duration = Duration::from_secs(30);
const SEEN_SEQ_WINDOW: usize = 64;

#[derive(Debug, Clone)]
pub struct PhotonServerConfig {
    pub bind_ip: IpAddr,
    pub nameserver_port: u16,
    pub master_port: u16,
    pub game_port: u16,
    /// Optional explicit LAN host IP to advertise to non-loopback peers.
    pub lan_advertise_ip: Option<String>,
}

impl Default for PhotonServerConfig {
    fn default() -> Self {
        Self {
            bind_ip: IpAddr::from([0, 0, 0, 0]),
            nameserver_port: DEFAULT_NAMESERVER_PORT,
            master_port: DEFAULT_MASTER_PORT,
            game_port: DEFAULT_GAME_PORT,
            lan_advertise_ip: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ServerRole {
    NameServer,
    MasterServer,
    GameServer,
}

#[derive(Debug, Clone)]
pub struct PhotonServerPorts {
    pub nameserver_port: u16,
    pub master_port: u16,
    pub game_port: u16,
}

#[derive(Debug, Clone)]
pub struct PhotonServerStats {
    pub ports: PhotonServerPorts,
    pub active_peers: usize,
    pub active_rooms: usize,
    pub running: bool,
}

#[derive(Debug, Clone)]
struct CachedEvent {
    sender_actor: i32,
    code: u8,
    data: Option<PhotonValue>,
    slice_index: i32,
}

#[derive(Debug, Clone)]
struct ActorState {
    properties: Vec<(PhotonValue, PhotonValue)>,
    interest_groups: HashSet<u8>,
}

fn upsert_prop(list: &mut Vec<(PhotonValue, PhotonValue)>, key: PhotonValue, val: PhotonValue) {
    if let Some((_, existing)) = list.iter_mut().find(|(k, _)| k == &key) {
        *existing = val;
    } else if list.len() < MAX_PROP_ENTRIES {
        list.push((key, val));
    }
}

fn remove_prop(list: &mut Vec<(PhotonValue, PhotonValue)>, key: &PhotonValue) {
    list.retain(|(k, _)| k != key);
}

fn get_prop<'a>(
    list: &'a [(PhotonValue, PhotonValue)],
    key: &PhotonValue,
) -> Option<&'a PhotonValue> {
    list.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

#[derive(Debug, Clone)]
struct RoomState {
    is_open: bool,
    is_visible: bool,
    max_players: u8,
    cleanup_cache_on_leave: bool,
    master_client_id: i32,
    next_actor_nr: i32,
    props_listed_in_lobby: Vec<String>,
    properties: Vec<(PhotonValue, PhotonValue)>,
    actors: BTreeMap<i32, ActorState>,
    cached_events: Vec<CachedEvent>,
    created_at: Instant,
}

impl RoomState {
    fn new() -> Self {
        Self {
            is_open: true,
            is_visible: true,
            max_players: 0,
            cleanup_cache_on_leave: true,
            master_client_id: 0,
            next_actor_nr: 1,
            props_listed_in_lobby: Vec::new(),
            properties: Vec::new(),
            actors: BTreeMap::new(),
            cached_events: Vec::new(),
            created_at: Instant::now(),
        }
    }

    fn actor_ids(&self) -> Vec<i32> {
        self.actors.keys().copied().collect()
    }

    fn sync_standard_properties(&mut self) {
        upsert_prop(
            &mut self.properties,
            PhotonValue::Byte(game_prop::IS_OPEN),
            PhotonValue::Bool(self.is_open),
        );
        upsert_prop(
            &mut self.properties,
            PhotonValue::Byte(game_prop::IS_VISIBLE),
            PhotonValue::Bool(self.is_visible),
        );
        upsert_prop(
            &mut self.properties,
            PhotonValue::Byte(game_prop::MAX_PLAYERS),
            PhotonValue::Byte(self.max_players),
        );
        upsert_prop(
            &mut self.properties,
            PhotonValue::Byte(game_prop::PLAYER_COUNT),
            PhotonValue::Byte(self.actors.len().min(u8::MAX as usize) as u8),
        );
        upsert_prop(
            &mut self.properties,
            PhotonValue::Byte(game_prop::CLEANUP_CACHE_ON_LEAVE),
            PhotonValue::Bool(self.cleanup_cache_on_leave),
        );
        if self.master_client_id > 0 {
            upsert_prop(
                &mut self.properties,
                PhotonValue::Byte(game_prop::MASTER_CLIENT_ID),
                PhotonValue::Int(self.master_client_id),
            );
        }
    }

    fn apply_properties(
        &mut self,
        incoming: &[(PhotonValue, PhotonValue)],
    ) -> Vec<(PhotonValue, PhotonValue)> {
        let mut applied = Vec::new();
        for (k, v) in incoming {
            match k {
                PhotonValue::Byte(b) => match *b {
                    game_prop::MAX_PLAYERS => {
                        if let Some(m) = v.as_u8() {
                            self.max_players = m;
                        }
                    }
                    game_prop::IS_VISIBLE => {
                        if let Some(vis) = v.as_bool() {
                            self.is_visible = vis;
                        }
                    }
                    game_prop::IS_OPEN => {
                        if let Some(open) = v.as_bool() {
                            self.is_open = open;
                        }
                    }
                    game_prop::CLEANUP_CACHE_ON_LEAVE => {
                        if let Some(clean) = v.as_bool() {
                            self.cleanup_cache_on_leave = clean;
                        }
                    }
                    game_prop::PROPS_LISTED_IN_LOBBY => {
                        if let Some(list) = v.as_string_array() {
                            self.props_listed_in_lobby = list;
                        }
                    }
                    game_prop::MASTER_CLIENT_ID => {
                        if let Some(id) = v.as_i32() {
                            if self.actors.contains_key(&id) {
                                self.master_client_id = id;
                            }
                        }
                    }
                    _ => {}
                },
                PhotonValue::String(name) if name == "MasterClientId" => {
                    if let Some(id) = v.as_i32() {
                        if self.actors.contains_key(&id) {
                            self.master_client_id = id;
                        }
                    }
                }
                _ => {}
            }
            if matches!(v, PhotonValue::Null) {
                remove_prop(&mut self.properties, k);
            } else {
                upsert_prop(&mut self.properties, k.clone(), v.clone());
            }
            applied.push((k.clone(), v.clone()));
        }
        self.sync_standard_properties();
        applied
    }

    fn properties_hashtable(&self) -> PhotonValue {
        PhotonValue::Hashtable(self.properties.clone())
    }

    fn player_properties_map(&self) -> PhotonValue {
        let entries = self
            .actors
            .iter()
            .map(|(actor_nr, actor)| {
                (
                    PhotonValue::Int(*actor_nr),
                    PhotonValue::Hashtable(actor.properties.clone()),
                )
            })
            .collect();
        PhotonValue::Hashtable(entries)
    }

    fn lobby_entry_hashtable(&self) -> PhotonValue {
        let mut entries = vec![
            (
                PhotonValue::Byte(game_prop::MAX_PLAYERS),
                PhotonValue::Byte(self.max_players),
            ),
            (
                PhotonValue::Byte(game_prop::IS_OPEN),
                PhotonValue::Bool(self.is_open),
            ),
            (
                PhotonValue::Byte(game_prop::IS_VISIBLE),
                PhotonValue::Bool(self.is_visible),
            ),
            (
                PhotonValue::Byte(game_prop::PLAYER_COUNT),
                PhotonValue::Byte(self.actors.len().min(u8::MAX as usize) as u8),
            ),
        ];
        for key in &self.props_listed_in_lobby {
            let k = PhotonValue::String(key.clone());
            if let Some(val) = get_prop(&self.properties, &k) {
                entries.push((k, val.clone()));
            }
        }
        PhotonValue::Hashtable(entries)
    }
}

#[derive(Debug)]
struct PeerSession {
    peer_id: u16,
    role: ServerRole,
    addr: SocketAddr,
    protocol: WireProtocol,
    use_crc: bool,
    challenge: i32,
    user_id: String,
    app_id: String,
    in_lobby: bool,
    room_name: Option<String>,
    actor_nr: Option<i32>,
    next_reliable_seq: HashMap<u8, i32>,
    next_unreliable_seq: HashMap<u8, i32>,
    seen_reliable_seqs: HashMap<u8, VecDeque<i32>>,
    fragments: FragmentAssembler,
    last_seen: Instant,
}

impl PeerSession {
    fn next_reliable_for(&self, channel_id: u8) -> i32 {
        self.next_reliable_seq
            .get(&channel_id)
            .copied()
            .unwrap_or(1)
    }

    fn last_sent_reliable_for(&self, channel_id: u8) -> i32 {
        self.next_reliable_for(channel_id).saturating_sub(1)
    }

    fn set_next_reliable_for(&mut self, channel_id: u8, seq: i32) {
        self.next_reliable_seq.insert(channel_id, seq);
    }

    fn bump_unreliable_for(&mut self, channel_id: u8) -> i32 {
        let entry = self.next_unreliable_seq.entry(channel_id).or_insert(0);
        *entry = entry.wrapping_add(1);
        *entry
    }
    fn mark_reliable_seen(&mut self, channel_id: u8, seq: i32) -> bool {
        let queue = self.seen_reliable_seqs.entry(channel_id).or_default();
        if queue.contains(&seq) {
            return true;
        }
        if queue.len() >= SEEN_SEQ_WINDOW {
            queue.pop_front();
        }
        queue.push_back(seq);
        false
    }
}

#[derive(Debug, Default)]
struct ServerState {
    started_at: Option<Instant>,
    ports: Option<PhotonServerPorts>,
    lan_advertise_ip: Option<String>,
    cached_best_lan_ip: Option<String>,
    next_peer_id: u16,
    peers: HashMap<(ServerRole, SocketAddr), PeerSession>,
    rooms: HashMap<(String, String), RoomState>,
}

impl ServerState {
    fn new(ports: PhotonServerPorts, lan_advertise_ip: Option<String>, bind_ip: IpAddr) -> Self {
        let cached_best_lan_ip = lan_advertise_ip
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                if !bind_ip.is_unspecified() && !bind_ip.is_loopback() {
                    Some(bind_ip.to_string())
                } else {
                    detect_best_lan_ip()
                }
            });
        Self {
            started_at: Some(Instant::now()),
            ports: Some(ports),
            lan_advertise_ip,
            cached_best_lan_ip,
            next_peer_id: 1,
            peers: HashMap::new(),
            rooms: HashMap::new(),
        }
    }

    fn server_time_ms(&self) -> u32 {
        self.started_at
            .map(|t| t.elapsed().as_millis() as u32)
            .unwrap_or(0)
    }

    fn alloc_peer_id(&mut self) -> u16 {
        let mut candidate = self.next_peer_id;
        if candidate == 0 || candidate == 0xFFFF {
            candidate = 1;
        }
        self.next_peer_id = candidate.wrapping_add(1).max(1);
        candidate
    }

    fn advertise_host_for(&self, peer_addr: SocketAddr) -> String {
        if peer_addr.ip().is_loopback() {
            return "127.0.0.1".to_string();
        }
        if let Some(ip) = &self.lan_advertise_ip {
            if !ip.trim().is_empty() {
                return ip.trim().to_string();
            }
        }
        self.cached_best_lan_ip
            .clone()
            .unwrap_or_else(|| "127.0.0.1".to_string())
    }
}

struct OutboundDelivery {
    role: ServerRole,
    addr: SocketAddr,
    peer_id: u16,
    use_crc: bool,
    challenge: i32,
    commands: Vec<EnetCommand>,
}

fn detect_best_lan_ip() -> Option<String> {
    let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
    if probe.connect("8.8.8.8:80").is_ok() {
        if let Ok(local) = probe.local_addr() {
            let ip = local.ip();
            if !ip.is_unspecified() && !ip.is_loopback() {
                return Some(ip.to_string());
            }
        }
    }
    None
}

fn build_reliable_deliveries(
    peer: &mut PeerSession,
    channel_id: u8,
    payload: Vec<u8>,
) -> OutboundDelivery {
    let cur_seq = peer.next_reliable_for(channel_id);
    let (cmds, next_seq) = chunk_reliable_payload(channel_id, cur_seq, payload, MAX_CHUNK_BYTES);
    peer.set_next_reliable_for(channel_id, next_seq);
    OutboundDelivery {
        role: peer.role,
        addr: peer.addr,
        peer_id: peer.peer_id,
        use_crc: peer.use_crc,
        challenge: peer.challenge,
        commands: cmds,
    }
}

fn build_unreliable_delivery(
    peer: &mut PeerSession,
    channel_id: u8,
    payload: Vec<u8>,
) -> OutboundDelivery {
    let unrel_seq = peer.bump_unreliable_for(channel_id);
    let last_rel_seq = peer.last_sent_reliable_for(channel_id);
    let cmd = EnetCommand::SendUnreliable {
        channel_id,
        reliable_seq: last_rel_seq,
        unreliable_seq: unrel_seq,
        payload,
    };
    OutboundDelivery {
        role: peer.role,
        addr: peer.addr,
        peer_id: peer.peer_id,
        use_crc: peer.use_crc,
        challenge: peer.challenge,
        commands: vec![cmd],
    }
}

fn send_deliveries(
    sockets: &HashMap<ServerRole, UdpSocket>,
    server_time: u32,
    deliveries: Vec<OutboundDelivery>,
) {
    for d in deliveries {
        let Some(sock) = sockets.get(&d.role) else {
            continue;
        };
        let flags = if d.use_crc { FLAG_CRC } else { FLAG_PLAIN };
        let has_fragments = d
            .commands
            .iter()
            .any(|c| matches!(c, EnetCommand::SendFragment { .. }));
        if has_fragments || d.commands.len() > usize::from(u8::MAX) {
            for cmd in d.commands {
                let pkt = EnetPacket {
                    peer_id: d.peer_id,
                    flags,
                    server_time,
                    challenge: d.challenge,
                    commands: vec![cmd],
                };
                let raw = encode_packet(&pkt);
                let _ = sock.send_to(&raw, d.addr);
            }
        } else {
            let pkt = EnetPacket {
                peer_id: d.peer_id,
                flags,
                server_time,
                challenge: d.challenge,
                commands: d.commands,
            };
            let raw = encode_packet(&pkt);
            let _ = sock.send_to(&raw, d.addr);
        }
    }
}

fn ok_response(op_code: u8, params: ParamMap) -> PhotonMessage {
    PhotonMessage::OperationResponse(OperationResponse {
        op_code,
        return_code: return_code::OK,
        debug_message: None,
        params,
    })
}

fn err_response(op_code: u8, code: i16, msg: &str) -> PhotonMessage {
    PhotonMessage::OperationResponse(OperationResponse {
        op_code,
        return_code: code,
        debug_message: Some(msg.to_string()),
        params: BTreeMap::new(),
    })
}

fn push_msg_to_peer(
    state: &mut ServerState,
    role: ServerRole,
    addr: SocketAddr,
    channel_id: u8,
    msg: &PhotonMessage,
    reliable: bool,
    out: &mut Vec<OutboundDelivery>,
) {
    if let Some(peer) = state.peers.get_mut(&(role, addr)) {
        let payload = encode_message(msg, peer.protocol);
        if reliable {
            out.push(build_reliable_deliveries(peer, channel_id, payload));
        } else {
            out.push(build_unreliable_delivery(peer, channel_id, payload));
        }
    }
}

fn find_peer_addrs_in_room(
    state: &ServerState,
    app_id: &str,
    room_name: &str,
    predicate: impl Fn(i32) -> bool,
) -> Vec<(SocketAddr, WireProtocol, u16)> {
    let mut targets = Vec::new();
    for ((role, addr), peer) in &state.peers {
        if *role == ServerRole::GameServer
            && peer.app_id == app_id
            && peer.room_name.as_deref() == Some(room_name)
        {
            if let Some(actor_nr) = peer.actor_nr {
                if predicate(actor_nr) {
                    targets.push((*addr, peer.protocol, peer.peer_id));
                }
            }
        }
    }
    targets
}

fn handle_leave_game(
    state: &mut ServerState,
    role: ServerRole,
    addr: SocketAddr,
    out: &mut Vec<OutboundDelivery>,
) {
    let Some(peer) = state.peers.get_mut(&(role, addr)) else {
        return;
    };
    let app_id = peer.app_id.clone();
    let Some(room_name) = peer.room_name.take() else {
        return;
    };
    let Some(actor_nr) = peer.actor_nr.take() else {
        return;
    };
    let room_key = (app_id.clone(), room_name.clone());

    let mut new_master: Option<i32> = None;
    let mut remaining_actors = Vec::new();

    if let Some(room) = state.rooms.get_mut(&room_key) {
        room.actors.remove(&actor_nr);
        if room.cleanup_cache_on_leave {
            room.cached_events.retain(|ev| ev.sender_actor != actor_nr);
        }
        if room.master_client_id == actor_nr {
            room.master_client_id = room.actors.keys().next().copied().unwrap_or(0);
            if room.master_client_id > 0 {
                new_master = Some(room.master_client_id);
            }
        }
        room.sync_standard_properties();
        remaining_actors = room.actor_ids();
    }

    if remaining_actors.is_empty() {
        state.rooms.remove(&room_key);
        return;
    }

    let mut ev_params = ParamMap::new();
    ev_params.insert(param_code::ACTOR_NR, PhotonValue::Int(actor_nr));
    ev_params.insert(
        param_code::ACTOR_LIST,
        PhotonValue::IntArray(remaining_actors),
    );
    if let Some(master_id) = new_master {
        ev_params.insert(param_code::MASTER_CLIENT_ID, PhotonValue::Int(master_id));
    }
    let leave_event = PhotonMessage::EventData(EventData {
        code: event_code::LEAVE,
        params: ev_params,
    });

    let targets = find_peer_addrs_in_room(state, &app_id, &room_name, |_| true);
    for (target_addr, _, _) in targets {
        push_msg_to_peer(
            state,
            ServerRole::GameServer,
            target_addr,
            0,
            &leave_event,
            true,
            out,
        );
    }
}

fn extract_actor_props_map(val: &PhotonValue) -> Vec<(PhotonValue, PhotonValue)> {
    let mut map = Vec::new();
    if let Some(entries) = val.as_hashtable() {
        for (k, v) in entries {
            if !matches!(v, PhotonValue::Null) {
                upsert_prop(&mut map, k.clone(), v.clone());
            }
        }
    }
    map
}

fn ensure_or_join_room_on_gameserver(
    state: &mut ServerState,
    addr: SocketAddr,
    req: &OperationRequest,
    is_create: bool,
    out: &mut Vec<OutboundDelivery>,
) {
    let already_in_room = state
        .peers
        .get(&(ServerRole::GameServer, addr))
        .is_some_and(|p| p.actor_nr.is_some());
    if already_in_room {
        handle_leave_game(state, ServerRole::GameServer, addr, out);
    }

    let peer_snapshot = match state.peers.get(&(ServerRole::GameServer, addr)) {
        Some(p) => (p.peer_id, p.user_id.clone(), p.app_id.clone(), p.protocol),
        None => return,
    };

    let room_name = req
        .params
        .get(&param_code::ROOM_NAME)
        .and_then(PhotonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("local-room-{}", peer_snapshot.0));
    let app_id = peer_snapshot.2.clone();
    let room_key = (app_id.clone(), room_name.clone());

    let cleanup_cache = req
        .params
        .get(&param_code::CLEANUP_CACHE_ON_LEAVE)
        .and_then(PhotonValue::as_bool)
        .unwrap_or(true);

    let join_mode = req
        .params
        .get(&215)
        .and_then(PhotonValue::as_i32)
        .unwrap_or(0);
    let room_exists = state.rooms.contains_key(&room_key);
    if !room_exists && state.rooms.len() >= MAX_PHOTON_ROOMS {
        let resp = err_response(req.op_code, return_code::GAME_FULL, "Room limit reached");
        push_msg_to_peer(state, ServerRole::GameServer, addr, 0, &resp, true, out);
        return;
    }

    if !is_create && !room_exists && join_mode == 0 {
        // Still allow creating on demand if room only lived on MasterServer or was pre-created in Master.
    }

    let (
        assigned_actor_nr,
        actor_list,
        game_props_val,
        player_props_val,
        cached_replay,
        actor_props_ht,
    ) = {
        let room = state.rooms.entry(room_key).or_insert_with(RoomState::new);

        if is_create {
            room.cleanup_cache_on_leave = cleanup_cache;
        }
        if !room.is_open && !is_create && !room.actors.is_empty() {
            let resp = err_response(req.op_code, return_code::GAME_CLOSED, "Game closed");
            push_msg_to_peer(state, ServerRole::GameServer, addr, 0, &resp, true, out);
            return;
        }
        if room.max_players > 0 && room.actors.len() >= usize::from(room.max_players) {
            let resp = err_response(req.op_code, return_code::GAME_FULL, "Game full");
            push_msg_to_peer(state, ServerRole::GameServer, addr, 0, &resp, true, out);
            return;
        }

        if let Some(gp) = req
            .params
            .get(&param_code::GAME_PROPERTIES)
            .and_then(PhotonValue::as_hashtable)
        {
            room.apply_properties(gp);
        }

        let actor_nr = room.next_actor_nr;
        room.next_actor_nr = room.next_actor_nr.checked_add(1).unwrap_or(1);

        let mut actor_props = req
            .params
            .get(&param_code::PLAYER_PROPERTIES)
            .map(extract_actor_props_map)
            .unwrap_or_default();
        if !peer_snapshot.1.is_empty() {
            upsert_prop(
                &mut actor_props,
                PhotonValue::Byte(crate::protocol::player_prop::USER_ID),
                PhotonValue::String(peer_snapshot.1.clone()),
            );
        }

        let actor_props_ht = PhotonValue::Hashtable(actor_props.clone());

        let mut default_groups = HashSet::new();
        default_groups.insert(0u8);

        room.actors.insert(
            actor_nr,
            ActorState {
                properties: actor_props,
                interest_groups: default_groups,
            },
        );
        if room.master_client_id == 0 {
            room.master_client_id = actor_nr;
        }
        room.sync_standard_properties();

        (
            actor_nr,
            room.actor_ids(),
            room.properties_hashtable(),
            room.player_properties_map(),
            room.cached_events.clone(),
            actor_props_ht,
        )
    };

    if let Some(peer) = state.peers.get_mut(&(ServerRole::GameServer, addr)) {
        peer.room_name = Some(room_name.clone());
        peer.actor_nr = Some(assigned_actor_nr);
        peer.in_lobby = false;
    }

    let mut resp_params = ParamMap::new();
    resp_params.insert(param_code::ACTOR_NR, PhotonValue::Int(assigned_actor_nr));
    resp_params.insert(
        param_code::ACTOR_LIST,
        PhotonValue::IntArray(actor_list.clone()),
    );
    resp_params.insert(param_code::GAME_PROPERTIES, game_props_val);
    resp_params.insert(param_code::PLAYER_PROPERTIES, player_props_val);
    let resp = ok_response(req.op_code, resp_params);
    push_msg_to_peer(state, ServerRole::GameServer, addr, 0, &resp, true, out);

    // Notify all actors in the room (including newcomer, per Photon LoadBalancing behavior).
    let mut join_params = ParamMap::new();
    join_params.insert(param_code::ACTOR_NR, PhotonValue::Int(assigned_actor_nr));
    join_params.insert(param_code::ACTOR_LIST, PhotonValue::IntArray(actor_list));
    join_params.insert(param_code::PLAYER_PROPERTIES, actor_props_ht);
    let join_ev = PhotonMessage::EventData(EventData {
        code: event_code::JOIN,
        params: join_params,
    });
    let room_peers = find_peer_addrs_in_room(state, &app_id, &room_name, |_| true);
    for (target_addr, _, _) in room_peers {
        push_msg_to_peer(
            state,
            ServerRole::GameServer,
            target_addr,
            0,
            &join_ev,
            true,
            out,
        );
    }

    // Replay cached room events to newcomer.
    for cached in cached_replay {
        let mut params = ParamMap::new();
        params.insert(param_code::ACTOR_NR, PhotonValue::Int(cached.sender_actor));
        if let Some(data) = cached.data {
            params.insert(param_code::DATA, data);
        }
        let ev = PhotonMessage::EventData(EventData {
            code: cached.code,
            params,
        });
        push_msg_to_peer(state, ServerRole::GameServer, addr, 0, &ev, true, out);
    }
}

fn handle_raise_event(
    state: &mut ServerState,
    addr: SocketAddr,
    channel_id: u8,
    reliable: bool,
    req: &OperationRequest,
    out: &mut Vec<OutboundDelivery>,
) {
    let (app_id, room_name, sender_actor) = match state.peers.get(&(ServerRole::GameServer, addr)) {
        Some(p) => match (&p.room_name, p.actor_nr) {
            (Some(r), Some(a)) => (p.app_id.clone(), r.clone(), a),
            _ => {
                let resp = err_response(
                    req.op_code,
                    return_code::OPERATION_NOT_ALLOWED,
                    "Not inside a room",
                );
                push_msg_to_peer(
                    state,
                    ServerRole::GameServer,
                    addr,
                    channel_id,
                    &resp,
                    true,
                    out,
                );
                return;
            }
        },
        None => return,
    };

    let code = req
        .params
        .get(&param_code::CODE)
        .and_then(PhotonValue::as_u8)
        .unwrap_or(0);
    let data = req.params.get(&param_code::DATA).cloned();
    let caching = req
        .params
        .get(&param_code::CACHE)
        .and_then(PhotonValue::as_u8)
        .map(EventCaching::from_u8)
        .unwrap_or(EventCaching::DoNotCache);
    let receiver_group = req
        .params
        .get(&param_code::RECEIVER_GROUP)
        .and_then(PhotonValue::as_u8)
        .map(ReceiverGroup::from_u8)
        .unwrap_or(ReceiverGroup::Others);
    let target_actors = req
        .params
        .get(&param_code::TARGET_ACTOR_NR)
        .and_then(PhotonValue::as_i32_array);
    let interest_group = req
        .params
        .get(&240)
        .and_then(PhotonValue::as_u8)
        .unwrap_or(0);
    let slice_index = req
        .params
        .get(&param_code::CACHE_SLICE_INDEX)
        .and_then(PhotonValue::as_i32)
        .unwrap_or(0);

    let room_key = (app_id.clone(), room_name.clone());
    let mut master_id = 0;
    if let Some(room) = state.rooms.get_mut(&room_key) {
        master_id = room.master_client_id;
        match caching {
            EventCaching::AddToRoomCache => {
                if room.cached_events.len() < MAX_ROOM_CACHED_EVENTS {
                    room.cached_events.push(CachedEvent {
                        sender_actor,
                        code,
                        data: data.clone(),
                        slice_index,
                    });
                }
            }
            EventCaching::AddToRoomCacheGlobal => {
                if room.cached_events.len() < MAX_ROOM_CACHED_EVENTS {
                    room.cached_events.push(CachedEvent {
                        sender_actor: 0,
                        code,
                        data: data.clone(),
                        slice_index,
                    });
                }
            }
            EventCaching::MergeCache | EventCaching::ReplaceCache => {
                if caching == EventCaching::ReplaceCache {
                    room.cached_events
                        .retain(|ev| !(ev.sender_actor == sender_actor && ev.code == code));
                }
                if room.cached_events.len() < MAX_ROOM_CACHED_EVENTS {
                    room.cached_events.push(CachedEvent {
                        sender_actor,
                        code,
                        data: data.clone(),
                        slice_index,
                    });
                }
            }
            EventCaching::RemoveCache | EventCaching::RemoveFromRoomCache => {
                let target_actor_list = req
                    .params
                    .get(&param_code::ACTOR_LIST)
                    .and_then(PhotonValue::as_i32_array);
                room.cached_events.retain(|ev| {
                    let code_match = code == 0 || ev.code == code;
                    let actor_match = match &target_actor_list {
                        Some(list) => list.contains(&ev.sender_actor),
                        None => ev.sender_actor == sender_actor || ev.sender_actor == 0,
                    };
                    let data_match = match &data {
                        Some(d) => ev.data.as_ref() == Some(d),
                        None => true,
                    };
                    !(code_match && actor_match && data_match)
                });
                return;
            }
            EventCaching::RemoveFromRoomCacheForActorsLeft => {
                let active = room.actor_ids();
                room.cached_events
                    .retain(|ev| ev.sender_actor == 0 || active.contains(&ev.sender_actor));
                return;
            }
            EventCaching::SlicePurgeIndex => {
                room.cached_events
                    .retain(|ev| ev.slice_index != slice_index);
                return;
            }
            EventCaching::SlicePurgeUpToIndex => {
                room.cached_events.retain(|ev| ev.slice_index > slice_index);
                return;
            }
            EventCaching::DoNotCache
            | EventCaching::SliceIncreaseIndex
            | EventCaching::SliceSetIndex => {}
        }
    }

    let mut ev_params = ParamMap::new();
    ev_params.insert(param_code::ACTOR_NR, PhotonValue::Int(sender_actor));
    if let Some(d) = data {
        ev_params.insert(param_code::DATA, d);
    }
    let event_msg = PhotonMessage::EventData(EventData {
        code,
        params: ev_params,
    });

    let targets: Vec<SocketAddr> = state
        .peers
        .iter()
        .filter_map(|((r, peer_addr), peer)| {
            if *r != ServerRole::GameServer
                || peer.app_id != app_id
                || peer.room_name.as_deref() != Some(&room_name)
            {
                return None;
            }
            let actor = peer.actor_nr?;
            if interest_group != 0 {
                let in_group = state
                    .rooms
                    .get(&room_key)
                    .and_then(|rm| rm.actors.get(&actor))
                    .is_some_and(|a| a.interest_groups.contains(&interest_group));
                if !in_group {
                    return None;
                }
            }
            if let Some(explicit) = &target_actors {
                return explicit.contains(&actor).then_some(*peer_addr);
            }
            let matches_group = match receiver_group {
                ReceiverGroup::Others => actor != sender_actor,
                ReceiverGroup::All => true,
                ReceiverGroup::MasterClient => actor == master_id,
            };
            matches_group.then_some(*peer_addr)
        })
        .collect();

    for target_addr in targets {
        push_msg_to_peer(
            state,
            ServerRole::GameServer,
            target_addr,
            channel_id,
            &event_msg,
            reliable,
            out,
        );
    }
}

fn handle_operation(
    state: &mut ServerState,
    role: ServerRole,
    addr: SocketAddr,
    channel_id: u8,
    reliable: bool,
    req: OperationRequest,
    out: &mut Vec<OutboundDelivery>,
) {
    match req.op_code {
        op_code::AUTH_ONCE | op_code::AUTHENTICATE => {
            let user_id = req
                .params
                .get(&param_code::USER_ID)
                .and_then(PhotonValue::as_str)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| format!("local-player-{}", addr.port()));

            let app_id = req
                .params
                .get(&param_code::APPLICATION_ID)
                .and_then(PhotonValue::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| "default".to_string());

            if let Some(peer) = state.peers.get_mut(&(role, addr)) {
                peer.user_id = user_id.clone();
                peer.app_id = app_id;
            }

            let mut params = ParamMap::new();
            params.insert(param_code::USER_ID, PhotonValue::String(user_id));
            params.insert(
                param_code::SECRET,
                PhotonValue::String("localmulti-token".to_string()),
            );
            if role == ServerRole::NameServer {
                if let Some(ports) = &state.ports {
                    let host = state.advertise_host_for(addr);
                    params.insert(
                        param_code::ADDRESS,
                        PhotonValue::String(format!("{host}:{}", ports.master_port)),
                    );
                }
            }
            let resp = ok_response(req.op_code, params);
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
        }
        op_code::GET_REGIONS => {
            let host = state.advertise_host_for(addr);
            let master_port = state
                .ports
                .as_ref()
                .map(|p| p.master_port)
                .unwrap_or(DEFAULT_MASTER_PORT);
            let mut params = ParamMap::new();
            params.insert(
                param_code::REGION,
                PhotonValue::StringArray(vec!["local".to_string(), "eu".to_string()]),
            );
            params.insert(
                param_code::REGIONS_ENDPOINTS,
                PhotonValue::StringArray(vec![
                    format!("{host}:{master_port}"),
                    format!("{host}:{master_port}"),
                ]),
            );
            let resp = ok_response(req.op_code, params);
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
        }
        op_code::JOIN_LOBBY => {
            let app_id = if let Some(peer) = state.peers.get_mut(&(role, addr)) {
                peer.in_lobby = true;
                peer.app_id.clone()
            } else {
                "default".to_string()
            };
            let resp = ok_response(req.op_code, ParamMap::new());
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);

            let entries: Vec<(PhotonValue, PhotonValue)> = state
                .rooms
                .iter()
                .filter(|((aid, _), r)| aid == &app_id && r.is_visible)
                .map(|((_, name), r)| {
                    (PhotonValue::String(name.clone()), r.lobby_entry_hashtable())
                })
                .collect();
            let mut ev_params = ParamMap::new();
            ev_params.insert(param_code::GAME_LIST, PhotonValue::Hashtable(entries));
            let ev = PhotonMessage::EventData(EventData {
                code: event_code::GAME_LIST,
                params: ev_params,
            });
            push_msg_to_peer(state, role, addr, 0, &ev, true, out);
        }
        op_code::LEAVE_LOBBY => {
            if let Some(peer) = state.peers.get_mut(&(role, addr)) {
                peer.in_lobby = false;
            }
            let resp = ok_response(req.op_code, ParamMap::new());
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
        }
        op_code::GET_GAME_LIST => {
            let app_id = state
                .peers
                .get(&(role, addr))
                .map(|p| p.app_id.clone())
                .unwrap_or_else(|| "default".to_string());
            let entries: Vec<(PhotonValue, PhotonValue)> = state
                .rooms
                .iter()
                .filter(|((aid, _), r)| aid == &app_id && r.is_visible)
                .map(|((_, name), r)| {
                    (PhotonValue::String(name.clone()), r.lobby_entry_hashtable())
                })
                .collect();
            let mut params = ParamMap::new();
            params.insert(param_code::GAME_LIST, PhotonValue::Hashtable(entries));
            let resp = ok_response(req.op_code, params);
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
        }
        op_code::CREATE_GAME | op_code::JOIN_GAME => {
            if role == ServerRole::GameServer {
                ensure_or_join_room_on_gameserver(
                    state,
                    addr,
                    &req,
                    req.op_code == op_code::CREATE_GAME,
                    out,
                );
            } else {
                // MasterServer: reserve/check room metadata and redirect to local GameServer.
                let peer_port = addr.port();
                let room_name = req
                    .params
                    .get(&param_code::ROOM_NAME)
                    .and_then(PhotonValue::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("local-room-{peer_port}"));

                let app_id = state
                    .peers
                    .get(&(role, addr))
                    .map(|p| p.app_id.clone())
                    .unwrap_or_else(|| "default".to_string());
                let room_key = (app_id, room_name.clone());
                let join_mode = req
                    .params
                    .get(&215)
                    .and_then(PhotonValue::as_i32)
                    .unwrap_or(0);
                if req.op_code == op_code::CREATE_GAME {
                    if state
                        .rooms
                        .get(&room_key)
                        .is_some_and(|r| !r.actors.is_empty())
                    {
                        let resp = err_response(
                            req.op_code,
                            return_code::GAME_ID_ALREADY_EXISTS,
                            "A game with the specified id already exists.",
                        );
                        push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
                        return;
                    }
                    if !state.rooms.contains_key(&room_key) && state.rooms.len() >= MAX_PHOTON_ROOMS
                    {
                        let resp =
                            err_response(req.op_code, return_code::GAME_FULL, "Room limit reached");
                        push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
                        return;
                    }
                    let room = state.rooms.entry(room_key).or_insert_with(RoomState::new);
                    if let Some(gp) = req
                        .params
                        .get(&param_code::GAME_PROPERTIES)
                        .and_then(PhotonValue::as_hashtable)
                    {
                        room.apply_properties(gp);
                    }
                } else {
                    match state.rooms.get(&room_key) {
                        Some(r) if !r.is_open && !r.actors.is_empty() => {
                            let resp =
                                err_response(req.op_code, return_code::GAME_CLOSED, "Game closed");
                            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
                            return;
                        }
                        Some(r)
                            if r.max_players > 0
                                && r.actors.len() >= usize::from(r.max_players) =>
                        {
                            let resp =
                                err_response(req.op_code, return_code::GAME_FULL, "Game full");
                            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
                            return;
                        }
                        Some(_) => {}
                        None if join_mode != 0 => {
                            if state.rooms.len() >= MAX_PHOTON_ROOMS {
                                let resp = err_response(
                                    req.op_code,
                                    return_code::GAME_FULL,
                                    "Room limit reached",
                                );
                                push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
                                return;
                            }
                            state.rooms.entry(room_key).or_insert_with(RoomState::new);
                        }
                        None => {
                            let resp = err_response(
                                req.op_code,
                                return_code::GAME_DOES_NOT_EXIST,
                                "Game does not exist",
                            );
                            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
                            return;
                        }
                    }
                }

                let host = state.advertise_host_for(addr);
                let game_port = state
                    .ports
                    .as_ref()
                    .map(|p| p.game_port)
                    .unwrap_or(DEFAULT_GAME_PORT);
                let mut params = ParamMap::new();
                params.insert(
                    param_code::ADDRESS,
                    PhotonValue::String(format!("{host}:{game_port}")),
                );
                params.insert(param_code::ROOM_NAME, PhotonValue::String(room_name));
                let resp = ok_response(req.op_code, params);
                push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
            }
        }
        op_code::JOIN_RANDOM_GAME => {
            let app_id = state
                .peers
                .get(&(role, addr))
                .map(|p| p.app_id.clone())
                .unwrap_or_else(|| "default".to_string());
            let matching_room = state
                .rooms
                .iter()
                .find(|((aid, _), r)| {
                    aid == &app_id
                        && r.is_open
                        && r.is_visible
                        && (r.max_players == 0 || r.actors.len() < usize::from(r.max_players))
                })
                .map(|((_, name), _)| name.clone());

            let Some(room_name) = matching_room else {
                let resp = err_response(
                    req.op_code,
                    return_code::NO_RANDOM_MATCH_FOUND,
                    "No match found",
                );
                push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
                return;
            };

            let host = state.advertise_host_for(addr);
            let game_port = state
                .ports
                .as_ref()
                .map(|p| p.game_port)
                .unwrap_or(DEFAULT_GAME_PORT);
            let mut params = ParamMap::new();
            params.insert(
                param_code::ADDRESS,
                PhotonValue::String(format!("{host}:{game_port}")),
            );
            params.insert(param_code::ROOM_NAME, PhotonValue::String(room_name));
            let resp = ok_response(req.op_code, params);
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
        }
        op_code::LEAVE => {
            handle_leave_game(state, role, addr, out);
            let resp = ok_response(req.op_code, ParamMap::new());
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
        }
        op_code::RAISE_EVENT => {
            handle_raise_event(state, addr, channel_id, reliable, &req, out);
        }
        op_code::SET_PROPERTIES => {
            let Some((app_id, room_name, sender_actor)) = state
                .peers
                .get(&(ServerRole::GameServer, addr))
                .and_then(|p| {
                    p.room_name
                        .clone()
                        .zip(p.actor_nr)
                        .map(|(r, a)| (p.app_id.clone(), r, a))
                })
            else {
                let resp = err_response(
                    req.op_code,
                    return_code::OPERATION_NOT_ALLOWED,
                    "Not in room",
                );
                push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
                return;
            };

            let target_actor = req
                .params
                .get(&param_code::ACTOR_NR)
                .and_then(PhotonValue::as_i32)
                .unwrap_or(0);
            let broadcast = req
                .params
                .get(&param_code::BROADCAST)
                .and_then(PhotonValue::as_bool)
                .unwrap_or(false);
            let incoming = req
                .params
                .get(&param_code::PROPERTIES)
                .and_then(PhotonValue::as_hashtable)
                .unwrap_or(&[]);

            let room_key = (app_id.clone(), room_name.clone());
            let mut applied = Vec::new();
            if let Some(room) = state.rooms.get_mut(&room_key) {
                if target_actor <= 0 {
                    applied = room.apply_properties(incoming);
                } else if let Some(actor) = room.actors.get_mut(&target_actor) {
                    for (k, v) in incoming {
                        if matches!(v, PhotonValue::Null) {
                            remove_prop(&mut actor.properties, k);
                        } else {
                            upsert_prop(&mut actor.properties, k.clone(), v.clone());
                        }
                        applied.push((k.clone(), v.clone()));
                    }
                }
            }

            let resp = ok_response(req.op_code, ParamMap::new());
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);

            if broadcast && !applied.is_empty() {
                let mut ev_params = ParamMap::new();
                ev_params.insert(param_code::ACTOR_NR, PhotonValue::Int(sender_actor));
                ev_params.insert(param_code::TARGET_ACTOR_NR, PhotonValue::Int(target_actor));
                ev_params.insert(param_code::PROPERTIES, PhotonValue::Hashtable(applied));
                let ev = PhotonMessage::EventData(EventData {
                    code: event_code::PROPERTIES_CHANGED,
                    params: ev_params,
                });
                let targets = find_peer_addrs_in_room(state, &app_id, &room_name, |_| true);
                for (target_addr, _, _) in targets {
                    push_msg_to_peer(
                        state,
                        ServerRole::GameServer,
                        target_addr,
                        0,
                        &ev,
                        true,
                        out,
                    );
                }
            }
        }
        op_code::GET_PROPERTIES => {
            let room_key = state
                .peers
                .get(&(ServerRole::GameServer, addr))
                .and_then(|p| p.room_name.clone().map(|r| (p.app_id.clone(), r)));
            let mut params = ParamMap::new();
            if let Some(room) = room_key.as_ref().and_then(|k| state.rooms.get(k)) {
                params.insert(param_code::GAME_PROPERTIES, room.properties_hashtable());
                params.insert(param_code::PLAYER_PROPERTIES, room.player_properties_map());
            }
            let resp = ok_response(req.op_code, params);
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
        }
        op_code::CHANGE_GROUPS => {
            if let Some((room_key, actor_nr)) = state
                .peers
                .get(&(ServerRole::GameServer, addr))
                .and_then(|p| {
                    p.room_name
                        .clone()
                        .zip(p.actor_nr)
                        .map(|(r, a)| ((p.app_id.clone(), r), a))
                })
            {
                if let Some(actor) = state
                    .rooms
                    .get_mut(&room_key)
                    .and_then(|r| r.actors.get_mut(&actor_nr))
                {
                    if let Some(PhotonValue::ByteArray(remove)) = req.params.get(&239) {
                        for g in remove {
                            actor.interest_groups.remove(g);
                        }
                    }
                    if let Some(PhotonValue::ByteArray(add)) = req.params.get(&238) {
                        for &g in add {
                            actor.interest_groups.insert(g);
                        }
                    }
                }
            }
        }
        op_code::GET_LOBBY_STATS
        | op_code::FIND_FRIENDS
        | op_code::SERVER_SETTINGS
        | op_code::WEB_RPC => {
            let resp = ok_response(req.op_code, ParamMap::new());
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
        }
        _ => {
            let resp = ok_response(req.op_code, ParamMap::new());
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
        }
    }
}

fn process_photon_payload(
    state: &mut ServerState,
    role: ServerRole,
    addr: SocketAddr,
    channel_id: u8,
    reliable: bool,
    payload: &[u8],
    out: &mut Vec<OutboundDelivery>,
) {
    let protocol = state
        .peers
        .get(&(role, addr))
        .map(|p| p.protocol)
        .unwrap_or(WireProtocol::GpBinaryV16);

    let msg = match decode_message(payload, protocol) {
        Ok(m) => m,
        Err(_) => {
            // Fallback try alternate protocol if InitRequest used non-standard header.
            let alt = match protocol {
                WireProtocol::GpBinaryV16 => WireProtocol::GpBinaryV18,
                WireProtocol::GpBinaryV18 => WireProtocol::GpBinaryV16,
            };
            match decode_message(payload, alt) {
                Ok(m) => {
                    if let Some(peer) = state.peers.get_mut(&(role, addr)) {
                        peer.protocol = alt;
                    }
                    m
                }
                Err(_) => return,
            }
        }
    };

    match msg {
        PhotonMessage::InitRequest { raw, .. } => {
            let detected = detect_protocol_from_init(&raw);
            if let Some(peer) = state.peers.get_mut(&(role, addr)) {
                peer.protocol = detected;
            }
            push_msg_to_peer(
                state,
                role,
                addr,
                channel_id,
                &PhotonMessage::InitResponse,
                true,
                out,
            );
        }
        PhotonMessage::InternalOperationRequest(req) => {
            let mut params = ParamMap::new();
            if req.op_code == op_code::INTERNAL_PING {
                if let Some(ct) = req.params.get(&param_code::PING_CLIENT_TIME) {
                    params.insert(param_code::PING_CLIENT_TIME, ct.clone());
                }
                params.insert(
                    param_code::PING_SERVER_TIME,
                    PhotonValue::Int(state.server_time_ms() as i32),
                );
            }
            let resp = PhotonMessage::InternalOperationResponse(OperationResponse {
                op_code: req.op_code,
                return_code: return_code::OK,
                debug_message: None,
                params,
            });
            push_msg_to_peer(state, role, addr, channel_id, &resp, true, out);
        }
        PhotonMessage::OperationRequest(req) => {
            handle_operation(state, role, addr, channel_id, reliable, req, out);
        }
        _ => {}
    }
}

fn handle_datagram(
    state: &Arc<Mutex<ServerState>>,
    sockets: &HashMap<ServerRole, UdpSocket>,
    role: ServerRole,
    addr: SocketAddr,
    raw: &[u8],
) {
    if raw.first().copied() == Some(0xF0) && raw.len() >= 9 {
        let now = state
            .lock()
            .ok()
            .map(|s| s.server_time_ms() as i32)
            .unwrap_or(0);
        let client_time = i32::from_be_bytes([raw[5], raw[6], raw[7], raw[8]]);
        let reply = encode_message(
            &PhotonMessage::RawPing {
                server_time: now,
                client_time,
            },
            WireProtocol::GpBinaryV16,
        );
        if let Some(sock) = sockets.get(&role) {
            let _ = sock.send_to(&reply, addr);
        }
        return;
    }

    let pkt = match decode_packet(raw) {
        Ok(p) => p,
        Err(_) => return,
    };

    let mut out = Vec::new();
    let server_time = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        let now_ms = guard.server_time_ms();
        let use_crc = (pkt.flags & FLAG_CRC) != 0;

        for cmd in pkt.commands {
            match cmd {
                EnetCommand::Connect {
                    channel_id,
                    reliable_seq,
                    mtu,
                    channel_count,
                    ..
                } => {
                    if !guard.peers.contains_key(&(role, addr))
                        && guard.peers.len() >= MAX_PHOTON_PEERS
                    {
                        continue;
                    }
                    let reconnect_new_challenge = guard
                        .peers
                        .get(&(role, addr))
                        .is_some_and(|existing| existing.challenge != pkt.challenge);
                    if reconnect_new_challenge {
                        handle_leave_game(&mut guard, role, addr, &mut out);
                        guard.peers.remove(&(role, addr));
                    }
                    let assigned_peer_id = if let Some(existing) = guard.peers.get(&(role, addr)) {
                        existing.peer_id
                    } else {
                        guard.alloc_peer_id()
                    };
                    let peer = guard
                        .peers
                        .entry((role, addr))
                        .or_insert_with(|| PeerSession {
                            peer_id: assigned_peer_id,
                            role,
                            addr,
                            protocol: WireProtocol::GpBinaryV16,
                            use_crc,
                            challenge: pkt.challenge,
                            user_id: String::new(),
                            app_id: "default".to_string(),
                            in_lobby: false,
                            room_name: None,
                            actor_nr: None,
                            next_reliable_seq: HashMap::new(),
                            next_unreliable_seq: HashMap::new(),
                            seen_reliable_seqs: HashMap::new(),
                            fragments: FragmentAssembler::default(),
                            last_seen: Instant::now(),
                        });
                    peer.last_seen = Instant::now();
                    peer.use_crc = use_crc;
                    peer.challenge = pkt.challenge;

                    out.push(OutboundDelivery {
                        role,
                        addr,
                        peer_id: assigned_peer_id,
                        use_crc,
                        challenge: pkt.challenge,
                        commands: vec![
                            EnetCommand::Ack {
                                channel_id,
                                reliable_seq: 0,
                                ack_reliable_seq: reliable_seq,
                                ack_sent_time: pkt.server_time as i32,
                            },
                            EnetCommand::VerifyConnect {
                                channel_id: 0xFF,
                                reliable_seq: 0,
                                assigned_peer_id,
                                mtu,
                                channel_count,
                            },
                        ],
                    });
                }
                EnetCommand::Ack { .. } => {
                    if let Some(peer) = guard.peers.get_mut(&(role, addr)) {
                        if pkt.peer_id == peer.peer_id && pkt.challenge == peer.challenge {
                            peer.last_seen = Instant::now();
                        }
                    }
                }
                EnetCommand::Ping {
                    channel_id,
                    reliable_seq,
                } => {
                    if let Some(peer) = guard.peers.get_mut(&(role, addr)) {
                        if pkt.peer_id != peer.peer_id || pkt.challenge != peer.challenge {
                            continue;
                        }
                        peer.last_seen = Instant::now();
                        out.push(OutboundDelivery {
                            role,
                            addr,
                            peer_id: peer.peer_id,
                            use_crc: peer.use_crc,
                            challenge: peer.challenge,
                            commands: vec![EnetCommand::Ack {
                                channel_id,
                                reliable_seq: 0,
                                ack_reliable_seq: reliable_seq,
                                ack_sent_time: pkt.server_time as i32,
                            }],
                        });
                    }
                }
                EnetCommand::Disconnect { .. } => {
                    let valid = guard
                        .peers
                        .get(&(role, addr))
                        .is_some_and(|p| pkt.peer_id == p.peer_id && pkt.challenge == p.challenge);
                    if valid {
                        handle_leave_game(&mut guard, role, addr, &mut out);
                        guard.peers.remove(&(role, addr));
                    }
                }
                EnetCommand::SendReliable {
                    channel_id,
                    reliable_seq,
                    payload,
                    ..
                } => {
                    let should_process = if let Some(peer) = guard.peers.get_mut(&(role, addr)) {
                        if pkt.peer_id != peer.peer_id || pkt.challenge != peer.challenge {
                            false
                        } else {
                            peer.last_seen = Instant::now();
                            out.push(OutboundDelivery {
                                role,
                                addr,
                                peer_id: peer.peer_id,
                                use_crc: peer.use_crc,
                                challenge: peer.challenge,
                                commands: vec![EnetCommand::Ack {
                                    channel_id,
                                    reliable_seq: 0,
                                    ack_reliable_seq: reliable_seq,
                                    ack_sent_time: pkt.server_time as i32,
                                }],
                            });
                            !peer.mark_reliable_seen(channel_id, reliable_seq)
                        }
                    } else {
                        false
                    };
                    if should_process {
                        process_photon_payload(
                            &mut guard, role, addr, channel_id, true, &payload, &mut out,
                        );
                    }
                }
                EnetCommand::SendUnreliable {
                    channel_id,
                    payload,
                    ..
                } => {
                    let valid = if let Some(peer) = guard.peers.get_mut(&(role, addr)) {
                        if pkt.peer_id == peer.peer_id && pkt.challenge == peer.challenge {
                            peer.last_seen = Instant::now();
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if valid {
                        process_photon_payload(
                            &mut guard, role, addr, channel_id, false, &payload, &mut out,
                        );
                    }
                }
                EnetCommand::SendFragment {
                    channel_id,
                    reliable_seq,
                    start_seq,
                    frag_count,
                    frag_num,
                    total_len,
                    frag_offset,
                    payload,
                    ..
                } => {
                    let mut completed = None;
                    if let Some(peer) = guard.peers.get_mut(&(role, addr)) {
                        if pkt.peer_id != peer.peer_id || pkt.challenge != peer.challenge {
                            continue;
                        }
                        peer.last_seen = Instant::now();
                        out.push(OutboundDelivery {
                            role,
                            addr,
                            peer_id: peer.peer_id,
                            use_crc: peer.use_crc,
                            challenge: peer.challenge,
                            commands: vec![EnetCommand::Ack {
                                channel_id,
                                reliable_seq: 0,
                                ack_reliable_seq: reliable_seq,
                                ack_sent_time: pkt.server_time as i32,
                            }],
                        });
                        if peer.mark_reliable_seen(channel_id, reliable_seq) {
                            continue;
                        }
                        if let Ok(Some(full)) = peer.fragments.push_fragment(FragmentPiece {
                            channel_id,
                            start_seq,
                            frag_count,
                            frag_num,
                            total_len,
                            frag_offset,
                            payload: &payload,
                        }) {
                            completed = Some(full);
                        }
                    }
                    if let Some(full) = completed {
                        process_photon_payload(
                            &mut guard, role, addr, channel_id, true, &full, &mut out,
                        );
                    }
                }
                EnetCommand::VerifyConnect { .. } => {}
            }
        }
        now_ms
    };

    send_deliveries(sockets, server_time, out);
}

/// Running multi-port local Photon server handle. Stops sockets cleanly on `stop()` or `Drop`.
pub struct LocalPhotonServer {
    ports: PhotonServerPorts,
    running: Arc<AtomicBool>,
    stop_cv: Arc<(Mutex<()>, Condvar)>,
    state: Arc<Mutex<ServerState>>,
    threads: Vec<JoinHandle<()>>,
}

impl LocalPhotonServer {
    pub fn start(config: PhotonServerConfig) -> Result<Self, String> {
        let ns_sock = UdpSocket::bind(SocketAddr::new(config.bind_ip, config.nameserver_port))
            .map_err(|e| format!("bind Photon NameServer UDP {}: {e}", config.nameserver_port))?;
        let ms_sock = UdpSocket::bind(SocketAddr::new(config.bind_ip, config.master_port))
            .map_err(|e| format!("bind Photon MasterServer UDP {}: {e}", config.master_port))?;
        let gs_sock = UdpSocket::bind(SocketAddr::new(config.bind_ip, config.game_port))
            .map_err(|e| format!("bind Photon GameServer UDP {}: {e}", config.game_port))?;

        for sock in [&ns_sock, &ms_sock, &gs_sock] {
            sock.set_read_timeout(Some(Duration::from_millis(100)))
                .map_err(|e| format!("configure Photon UDP timeout: {e}"))?;
        }

        let ports = PhotonServerPorts {
            nameserver_port: ns_sock
                .local_addr()
                .map_err(|e| format!("ns local_addr: {e}"))?
                .port(),
            master_port: ms_sock
                .local_addr()
                .map_err(|e| format!("ms local_addr: {e}"))?
                .port(),
            game_port: gs_sock
                .local_addr()
                .map_err(|e| format!("gs local_addr: {e}"))?
                .port(),
        };

        let running = Arc::new(AtomicBool::new(true));
        let stop_cv = Arc::new((Mutex::new(()), Condvar::new()));
        let state = Arc::new(Mutex::new(ServerState::new(
            ports.clone(),
            config.lan_advertise_ip,
            config.bind_ip,
        )));

        let mut sockets_map = HashMap::new();
        sockets_map.insert(
            ServerRole::NameServer,
            ns_sock.try_clone().map_err(|e| format!("clone ns: {e}"))?,
        );
        sockets_map.insert(
            ServerRole::MasterServer,
            ms_sock.try_clone().map_err(|e| format!("clone ms: {e}"))?,
        );
        sockets_map.insert(
            ServerRole::GameServer,
            gs_sock.try_clone().map_err(|e| format!("clone gs: {e}"))?,
        );

        let mut threads = Vec::with_capacity(4);
        for (role, sock) in [
            (ServerRole::NameServer, ns_sock),
            (ServerRole::MasterServer, ms_sock),
            (ServerRole::GameServer, gs_sock),
        ] {
            let run_flag = Arc::clone(&running);
            let st = Arc::clone(&state);
            let send_socks: HashMap<ServerRole, UdpSocket> = sockets_map
                .iter()
                .filter_map(|(r, s)| s.try_clone().ok().map(|cloned| (*r, cloned)))
                .collect();

            threads.push(thread::spawn(move || {
                let mut buf = vec![0u8; 65535];
                while run_flag.load(Ordering::Relaxed) {
                    match sock.recv_from(&mut buf) {
                        Ok((len, addr)) => {
                            handle_datagram(&st, &send_socks, role, addr, &buf[..len]);
                        }
                        Err(err)
                            if matches!(
                                err.kind(),
                                ErrorKind::WouldBlock
                                    | ErrorKind::TimedOut
                                    | ErrorKind::ConnectionReset
                            ) => {}
                        Err(_) => {
                            thread::sleep(Duration::from_millis(10));
                        }
                    }
                }
            }));
        }

        // Background stale-peer and empty-room reaper.
        {
            let run_flag = Arc::clone(&running);
            let cv_pair = Arc::clone(&stop_cv);
            let st = Arc::clone(&state);
            let send_socks = sockets_map;
            threads.push(thread::spawn(move || {
                let (lock, cv) = &*cv_pair;
                while run_flag.load(Ordering::Relaxed) {
                    let guard_cv = lock.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = cv.wait_timeout(guard_cv, Duration::from_secs(2));
                    if !run_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut out = Vec::new();
                    let now_ms = {
                        let mut guard = st.lock().unwrap_or_else(|e| e.into_inner());
                        let stale: Vec<(ServerRole, SocketAddr)> = guard
                            .peers
                            .iter()
                            .filter(|(_, p)| p.last_seen.elapsed() > Duration::from_secs(30))
                            .map(|(k, _)| *k)
                            .collect();
                        for (role, addr) in stale {
                            handle_leave_game(&mut guard, role, addr, &mut out);
                            guard.peers.remove(&(role, addr));
                        }
                        guard.rooms.retain(|_, room| {
                            !room.actors.is_empty() || room.created_at.elapsed() <= EMPTY_ROOM_TTL
                        });
                        guard.server_time_ms()
                    };
                    send_deliveries(&send_socks, now_ms, out);
                }
            }));
        }

        Ok(Self {
            ports,
            running,
            stop_cv,
            state,
            threads,
        })
    }

    pub fn ports(&self) -> &PhotonServerPorts {
        &self.ports
    }

    pub fn stats(&self) -> PhotonServerStats {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let (active_peers, active_rooms) = (s.peers.len(), s.rooms.len());
        PhotonServerStats {
            ports: self.ports.clone(),
            active_peers,
            active_rooms,
            running: self.running.load(Ordering::Relaxed),
        }
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        let (lock, cv) = &*self.stop_cv;
        let _g = lock.lock().unwrap_or_else(|e| e.into_inner());
        cv.notify_all();
        drop(_g);
        while let Some(handle) = self.threads.pop() {
            let _ = handle.join();
        }
    }
}

impl Drop for LocalPhotonServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestClient {
        sock: UdpSocket,
        peer_id: u16,
        protocol: WireProtocol,
        seq: i32,
        target: SocketAddr,
    }

    impl TestClient {
        fn connect(addr: SocketAddr, protocol: WireProtocol) -> Self {
            let sock = UdpSocket::bind("127.0.0.1:0").expect("bind test client");
            sock.set_read_timeout(Some(Duration::from_secs(2)))
                .expect("set timeout");

            let connect_pkt = EnetPacket {
                peer_id: 0xFFFF,
                flags: FLAG_PLAIN,
                server_time: 10,
                challenge: 777,
                commands: vec![EnetCommand::Connect {
                    channel_id: 0xFF,
                    reliable_seq: 0,
                    mtu: 1200,
                    channel_count: 2,
                    raw_tail: [0u8; 32],
                }],
            };
            sock.send_to(&encode_packet(&connect_pkt), addr)
                .expect("send Connect");

            let mut client = Self {
                sock,
                peer_id: 0,
                protocol,
                seq: 1,
                target: addr,
            };

            let pkt = client.recv_enet();
            for cmd in pkt.commands {
                if let EnetCommand::VerifyConnect {
                    assigned_peer_id, ..
                } = cmd
                {
                    client.peer_id = assigned_peer_id;
                }
            }
            assert_ne!(client.peer_id, 0, "expected assigned peer id");

            let init_raw = match protocol {
                WireProtocol::GpBinaryV16 => vec![0xF3, 0x00, 1, 6, 0x29, 0x00],
                WireProtocol::GpBinaryV18 => vec![0xF3, 0x00, 1, 8, 0x29, 0x00],
            };
            client.send_reliable(init_raw);
            let init_msg = client.recv_photon();
            assert!(matches!(init_msg, PhotonMessage::InitResponse));
            client
        }

        fn send_reliable(&mut self, payload: Vec<u8>) {
            let seq = self.seq;
            self.seq += 1;
            let pkt = EnetPacket {
                peer_id: self.peer_id,
                flags: FLAG_PLAIN,
                server_time: 20,
                challenge: 777,
                commands: vec![EnetCommand::SendReliable {
                    channel_id: 0,
                    cmd_flags: 1,
                    reliable_seq: seq,
                    payload,
                    unsequenced: false,
                }],
            };
            self.sock
                .send_to(&encode_packet(&pkt), self.target)
                .expect("send reliable");
        }

        fn send_op(&mut self, op_code: u8, params: ParamMap) {
            let msg = PhotonMessage::OperationRequest(OperationRequest { op_code, params });
            self.send_reliable(encode_message(&msg, self.protocol));
        }

        fn recv_enet(&self) -> EnetPacket {
            let mut buf = [0u8; 8192];
            let (n, _) = self.sock.recv_from(&mut buf).expect("recv udp");
            decode_packet(&buf[..n]).expect("decode enet")
        }

        fn recv_photon(&self) -> PhotonMessage {
            loop {
                let pkt = self.recv_enet();
                for cmd in pkt.commands {
                    if let EnetCommand::SendReliable { payload, .. } = cmd {
                        return decode_message(&payload, self.protocol).expect("decode photon msg");
                    }
                }
            }
        }
    }

    fn run_three_client_flow(protocol: WireProtocol) {
        let mut server = LocalPhotonServer::start(PhotonServerConfig {
            bind_ip: IpAddr::from([127, 0, 0, 1]),
            nameserver_port: 0,
            master_port: 0,
            game_port: 0,
            lan_advertise_ip: None,
        })
        .expect("start photon server");

        let ports = server.ports().clone();
        let ns_addr: SocketAddr = format!("127.0.0.1:{}", ports.nameserver_port)
            .parse()
            .unwrap();

        // 1. Client A hits NameServer -> gets MasterServer address.
        let mut ns_client = TestClient::connect(ns_addr, protocol);
        let mut auth_params = ParamMap::new();
        auth_params.insert(
            param_code::USER_ID,
            PhotonValue::String("player-a".to_string()),
        );
        ns_client.send_op(op_code::AUTH_ONCE, auth_params);
        let PhotonMessage::OperationResponse(ns_resp) = ns_client.recv_photon() else {
            panic!("expected AuthOnce response from NameServer");
        };
        assert_eq!(ns_resp.return_code, return_code::OK);
        let master_endpoint = ns_resp
            .params
            .get(&param_code::ADDRESS)
            .and_then(PhotonValue::as_str)
            .expect("master address")
            .to_string();
        assert_eq!(master_endpoint, format!("127.0.0.1:{}", ports.master_port));

        // 2. Client A joins MasterServer and creates room "coop-1".
        let ms_addr: SocketAddr = master_endpoint.parse().unwrap();
        let mut ms_a = TestClient::connect(ms_addr, protocol);
        let mut create_params = ParamMap::new();
        create_params.insert(
            param_code::ROOM_NAME,
            PhotonValue::String("coop-1".to_string()),
        );
        ms_a.send_op(op_code::CREATE_GAME, create_params);
        let PhotonMessage::OperationResponse(create_resp) = ms_a.recv_photon() else {
            panic!("expected CreateGame response");
        };
        assert_eq!(create_resp.return_code, return_code::OK);
        let game_endpoint = create_resp
            .params
            .get(&param_code::ADDRESS)
            .and_then(PhotonValue::as_str)
            .expect("game address")
            .to_string();

        // 3. Client A connects to GameServer and creates room.
        let gs_addr: SocketAddr = game_endpoint.parse().unwrap();
        let mut gs_a = TestClient::connect(gs_addr, protocol);
        let mut auth_a = ParamMap::new();
        auth_a.insert(
            param_code::USER_ID,
            PhotonValue::String("player-a".to_string()),
        );
        gs_a.send_op(op_code::AUTHENTICATE, auth_a);
        assert!(matches!(
            gs_a.recv_photon(),
            PhotonMessage::OperationResponse(_)
        ));

        let mut gs_create = ParamMap::new();
        gs_create.insert(
            param_code::ROOM_NAME,
            PhotonValue::String("coop-1".to_string()),
        );
        gs_a.send_op(op_code::CREATE_GAME, gs_create);
        let PhotonMessage::OperationResponse(gs_create_resp) = gs_a.recv_photon() else {
            panic!("expected GameServer CreateGame response");
        };
        assert_eq!(
            gs_create_resp
                .params
                .get(&param_code::ACTOR_NR)
                .and_then(PhotonValue::as_i32),
            Some(1)
        );
        // Consume self Join event.
        assert!(matches!(
            gs_a.recv_photon(),
            PhotonMessage::EventData(EventData {
                code: event_code::JOIN,
                ..
            })
        ));

        // Client A caches room event 202 (PUN Instantiate).
        let mut cached_ev_params = ParamMap::new();
        cached_ev_params.insert(param_code::CODE, PhotonValue::Byte(202));
        cached_ev_params.insert(
            param_code::CACHE,
            PhotonValue::Byte(EventCaching::AddToRoomCache as u8),
        );
        cached_ev_params.insert(
            param_code::DATA,
            PhotonValue::ByteArray(vec![10, 20, 30, 40]),
        );
        gs_a.send_op(op_code::RAISE_EVENT, cached_ev_params);

        // 4. Client B & C discover room on Master and join on GameServer.
        let mut ms_b = TestClient::connect(ms_addr, protocol);
        ms_b.send_op(op_code::JOIN_LOBBY, ParamMap::new());
        assert!(matches!(
            ms_b.recv_photon(),
            PhotonMessage::OperationResponse(_)
        ));
        let PhotonMessage::EventData(lobby_list) = ms_b.recv_photon() else {
            panic!("expected GAME_LIST event");
        };
        assert_eq!(lobby_list.code, event_code::GAME_LIST);

        let mut join_req = ParamMap::new();
        join_req.insert(
            param_code::ROOM_NAME,
            PhotonValue::String("coop-1".to_string()),
        );
        ms_b.send_op(op_code::JOIN_GAME, join_req.clone());
        assert!(matches!(
            ms_b.recv_photon(),
            PhotonMessage::OperationResponse(_)
        ));

        let mut gs_b = TestClient::connect(gs_addr, protocol);
        gs_b.send_op(op_code::JOIN_GAME, join_req.clone());
        let PhotonMessage::OperationResponse(b_join_resp) = gs_b.recv_photon() else {
            panic!("expected GameServer JoinGame response for B");
        };
        assert_eq!(
            b_join_resp
                .params
                .get(&param_code::ACTOR_NR)
                .and_then(PhotonValue::as_i32),
            Some(2)
        );
        assert!(matches!(
            gs_b.recv_photon(),
            PhotonMessage::EventData(EventData {
                code: event_code::JOIN,
                ..
            })
        ));
        // B receives replayed cached Instantiate event from actor 1!
        let PhotonMessage::EventData(replayed) = gs_b.recv_photon() else {
            panic!("expected replayed cached event");
        };
        assert_eq!(replayed.code, 202);
        assert_eq!(
            replayed
                .params
                .get(&param_code::ACTOR_NR)
                .and_then(PhotonValue::as_i32),
            Some(1)
        );
        // A sees B join.
        let PhotonMessage::EventData(a_sees_b) = gs_a.recv_photon() else {
            panic!("expected A to receive B Join event");
        };
        assert_eq!(
            a_sees_b
                .params
                .get(&param_code::ACTOR_NR)
                .and_then(PhotonValue::as_i32),
            Some(2)
        );

        // Client C joins as actor 3.
        let mut gs_c = TestClient::connect(gs_addr, protocol);
        gs_c.send_op(op_code::JOIN_GAME, join_req);
        let PhotonMessage::OperationResponse(c_join_resp) = gs_c.recv_photon() else {
            panic!("expected JoinGame response for C");
        };
        assert_eq!(
            c_join_resp
                .params
                .get(&param_code::ACTOR_NR)
                .and_then(PhotonValue::as_i32),
            Some(3)
        );
        let _ = gs_c.recv_photon(); // self join
        let _ = gs_c.recv_photon(); // cached event
        let _ = gs_a.recv_photon(); // C join on A
        let _ = gs_b.recv_photon(); // C join on B

        // 5. MasterClient A leaves -> actor 2 (B) becomes new MasterClient!
        gs_a.send_op(op_code::LEAVE, ParamMap::new());
        let _ = gs_a.recv_photon();
        let PhotonMessage::EventData(leave_ev) = gs_b.recv_photon() else {
            panic!("expected B to see A leave");
        };
        assert_eq!(leave_ev.code, event_code::LEAVE);
        assert_eq!(
            leave_ev
                .params
                .get(&param_code::MASTER_CLIENT_ID)
                .and_then(PhotonValue::as_i32),
            Some(2)
        );

        // B raises unreliable event (e.g. PhotonVoice) -> C receives it.
        let mut voice_ev = ParamMap::new();
        voice_ev.insert(param_code::CODE, PhotonValue::Byte(120));
        voice_ev.insert(param_code::DATA, PhotonValue::ByteArray(vec![7, 8, 9]));
        let voice_msg = PhotonMessage::OperationRequest(OperationRequest {
            op_code: op_code::RAISE_EVENT,
            params: voice_ev,
        });
        let raw_voice = encode_message(&voice_msg, protocol);
        let unseq_pkt = EnetPacket {
            peer_id: gs_b.peer_id,
            flags: FLAG_PLAIN,
            server_time: 99,
            challenge: 777,
            commands: vec![EnetCommand::SendUnreliable {
                channel_id: 1,
                reliable_seq: gs_b.seq,
                unreliable_seq: 1,
                payload: raw_voice,
            }],
        };
        gs_b.sock
            .send_to(&encode_packet(&unseq_pkt), gs_b.target)
            .expect("send unreliable voice");

        let _ = gs_c.recv_photon(); // Leave event for A first
        let got_voice = loop {
            let pkt = gs_c.recv_enet();
            if let Some(payload) = pkt.commands.into_iter().find_map(|c| match c {
                EnetCommand::SendUnreliable { payload, .. }
                | EnetCommand::SendReliable { payload, .. } => Some(payload),
                _ => None,
            }) {
                if let Ok(PhotonMessage::EventData(ev)) = decode_message(&payload, protocol) {
                    if ev.code == 120 {
                        break ev;
                    }
                }
            }
        };
        assert_eq!(
            got_voice
                .params
                .get(&param_code::ACTOR_NR)
                .and_then(PhotonValue::as_i32),
            Some(2)
        );

        server.stop();
    }

    #[test]
    fn udp_loopback_three_clients_v16() {
        run_three_client_flow(WireProtocol::GpBinaryV16);
    }

    #[test]
    fn udp_loopback_three_clients_v18() {
        run_three_client_flow(WireProtocol::GpBinaryV18);
    }

    #[test]
    fn enet_sequence_numbers_are_isolated_per_channel() {
        let mut peer = PeerSession {
            peer_id: 1,
            role: ServerRole::GameServer,
            addr: "127.0.0.1:5000".parse().unwrap(),
            protocol: WireProtocol::GpBinaryV16,
            use_crc: false,
            challenge: 42,
            user_id: "u1".to_string(),
            app_id: "default".to_string(),
            in_lobby: false,
            room_name: None,
            actor_nr: Some(1),
            next_reliable_seq: HashMap::new(),
            next_unreliable_seq: HashMap::new(),
            seen_reliable_seqs: HashMap::new(),
            fragments: FragmentAssembler::default(),
            last_seen: Instant::now(),
        };
        let d0 = build_reliable_deliveries(&mut peer, 0, vec![1, 2, 3]);
        let d1 = build_reliable_deliveries(&mut peer, 1, vec![4, 5, 6]);
        match (&d0.commands[0], &d1.commands[0]) {
            (
                EnetCommand::SendReliable {
                    reliable_seq: s0, ..
                },
                EnetCommand::SendReliable {
                    reliable_seq: s1, ..
                },
            ) => {
                assert_eq!(*s0, 1);
                assert_eq!(*s1, 1);
            }
            _ => panic!("expected SendReliable"),
        }
        let u0 = build_unreliable_delivery(&mut peer, 0, vec![7]);
        match &u0.commands[0] {
            EnetCommand::SendUnreliable {
                reliable_seq,
                unreliable_seq,
                ..
            } => {
                assert_eq!(*reliable_seq, 1);
                assert_eq!(*unreliable_seq, 1);
            }
            _ => panic!("expected SendUnreliable"),
        }
    }

    #[test]
    fn rooms_are_isolated_by_app_id() {
        let ports = PhotonServerPorts {
            nameserver_port: 5058,
            master_port: 5055,
            game_port: 5056,
        };
        let mut state = ServerState::new(
            ports,
            Some("127.0.0.1".to_string()),
            IpAddr::from([127, 0, 0, 1]),
        );
        let addr_a: SocketAddr = "127.0.0.1:41001".parse().unwrap();
        let addr_b: SocketAddr = "127.0.0.1:41002".parse().unwrap();
        for (idx, (addr, app_id)) in [(addr_a, "game-app"), (addr_b, "voice-app")]
            .into_iter()
            .enumerate()
        {
            state.peers.insert(
                (ServerRole::GameServer, addr),
                PeerSession {
                    peer_id: (idx + 1) as u16,
                    role: ServerRole::GameServer,
                    addr,
                    protocol: WireProtocol::GpBinaryV16,
                    use_crc: false,
                    challenge: 1,
                    user_id: format!("u{}", idx + 1),
                    app_id: app_id.to_string(),
                    in_lobby: false,
                    room_name: Some("shared-room".to_string()),
                    actor_nr: Some(1),
                    next_reliable_seq: HashMap::new(),
                    next_unreliable_seq: HashMap::new(),
                    seen_reliable_seqs: HashMap::new(),
                    fragments: FragmentAssembler::default(),
                    last_seen: Instant::now(),
                },
            );
        }
        let game_peers = find_peer_addrs_in_room(&state, "game-app", "shared-room", |_| true);
        let voice_peers = find_peer_addrs_in_room(&state, "voice-app", "shared-room", |_| true);
        assert_eq!(game_peers.len(), 1);
        assert_eq!(game_peers[0].0, addr_a);
        assert_eq!(voice_peers.len(), 1);
        assert_eq!(voice_peers[0].0, addr_b);
    }
}
