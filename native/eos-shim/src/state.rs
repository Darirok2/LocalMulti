use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use localmulti_lan_mesh::{LanMeshClient, MeshLobby, P2PReliability, ShimMessage, ShimRequest};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub fn deterministic_epic_id(seed: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"localmulti-eos-id-v1:");
    hasher.update(seed.as_bytes());
    hex::encode(&hasher.finalize()[..16])
}

pub fn log_shim(msg: &str) {
    let Ok(log_path) = std::env::var("LOCALMULTI_BRIDGE_LOG") else {
        return;
    };
    if log_path.trim().is_empty() {
        return;
    }
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path.trim())
    {
        let _ = writeln!(f, "[lm-eos-shim pid={}] {msg}", std::process::id());
    }
}

pub fn emit_overlay_event(kind: &str, id: &str, detail: &str) {
    let Ok(path) = std::env::var("LOCALMULTI_OVERLAY_EVENTS_FILE") else {
        return;
    };
    if path.trim().is_empty() {
        return;
    }
    let val = match kind {
        "achievement_unlocked" => serde_json::json!({
            "type": "achievement_unlocked",
            "apiName": id,
            "source": "eos-shim",
        }),
        "overlay_invite_dialog" | "ui_show_friends" => serde_json::json!({
            "type": "open_invite_dialog",
            "lobbyId": id,
            "source": "eos-shim",
        }),
        _ => serde_json::json!({
            "type": "open_overlay",
            "dialog": detail,
            "source": "eos-shim",
        }),
    };
    let line = val.to_string();
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path.trim())
    {
        let _ = writeln!(f, "{line}");
    }
}

pub type PendingCallback = Box<dyn FnOnce() + Send>;

#[derive(Debug, Clone)]
pub struct P2PInboundPacket {
    pub from_peer_id: String,
    pub socket_name: String,
    pub channel: u8,
    pub data: Vec<u8>,
}

pub struct EosPlatformState {
    pub display_name: String,
    pub local_epic_id: String,
    pub local_puid: String,
    pub local_epic_id_c: CString,
    pub local_puid_c: CString,
    pub lobby_id_cstrings: HashMap<u64, CString>,
    pub local_mesh_peer_id: u64,
    pub auth_logged_in: bool,
    pub connect_logged_in: bool,
    pub mesh: Option<LanMeshClient>,
    pub lobbies: BTreeMap<u64, MeshLobby>,
    pub last_search_results: Vec<u64>,
    pub p2p_rx: VecDeque<P2PInboundPacket>,
    pub peer_id_to_puid: HashMap<u64, String>,
    pub puid_to_peer_id: HashMap<String, u64>,
    pub saves_dir: PathBuf,
    pub callbacks: VecDeque<PendingCallback>,
    pub next_notify_id: u64,
    pub stats: BTreeMap<String, i32>,
    pub unlocked_achievements: Vec<String>,
    pub presence_text: String,
    pub active_sessions: BTreeMap<String, BTreeMap<String, String>>,
    pub accepted_peers: Vec<String>,
    pub metrics_calls_ignored: u64,
}

impl EosPlatformState {
    pub fn new(
        display_name: String,
        mesh_endpoint: Option<(&str, &str)>,
        saves_dir: PathBuf,
    ) -> Self {
        let local_epic_id = deterministic_epic_id(&format!("ea:{display_name}"));
        let local_puid = deterministic_epic_id(&format!("puid:{display_name}"));
        let local_epic_id_c = CString::new(local_epic_id.as_str()).unwrap_or_default();
        let local_puid_c = CString::new(local_puid.as_str()).unwrap_or_default();
        let mesh = mesh_endpoint.and_then(|(ep, tok)| {
            match LanMeshClient::connect(ep, tok, "lm-eos-shim64", Some(&display_name)) {
                Ok(c) => {
                    log_shim(&format!(
                        "Connected to LM-SHIM-IPC ({ep}) peer_id={}",
                        c.local_peer_id()
                    ));
                    Some(c)
                }
                Err(e) => {
                    log_shim(&format!("LM-SHIM-IPC unavailable (standalone mode): {e}"));
                    None
                }
            }
        });
        let local_mesh_peer_id = mesh.as_ref().map(|c| c.local_peer_id()).unwrap_or(1);
        let mut peer_id_to_puid = HashMap::new();
        let mut puid_to_peer_id = HashMap::new();
        peer_id_to_puid.insert(local_mesh_peer_id, local_puid.clone());
        puid_to_peer_id.insert(local_puid.clone(), local_mesh_peer_id);

        Self {
            display_name,
            local_epic_id,
            local_puid,
            local_epic_id_c,
            local_puid_c,
            lobby_id_cstrings: HashMap::new(),
            local_mesh_peer_id,
            auth_logged_in: false,
            connect_logged_in: false,
            mesh,
            lobbies: BTreeMap::new(),
            last_search_results: Vec::new(),
            p2p_rx: VecDeque::new(),
            peer_id_to_puid,
            puid_to_peer_id,
            saves_dir,
            callbacks: VecDeque::new(),
            next_notify_id: 1,
            stats: BTreeMap::new(),
            unlocked_achievements: Vec::new(),
            presence_text: String::new(),
            active_sessions: BTreeMap::new(),
            accepted_peers: Vec::new(),
            metrics_calls_ignored: 0,
        }
    }

    pub fn persistent_lobby_id_ptr(&mut self, lobby_id: u64) -> *const std::ffi::c_char {
        self.lobby_id_cstrings
            .entry(lobby_id)
            .or_insert_with(|| CString::new(lobby_id.to_string()).unwrap_or_default())
            .as_ptr()
    }

    pub fn poll_mesh(&mut self) {
        let msgs = match self.mesh.as_ref() {
            Some(c) => c.drain_messages(),
            None => return,
        };
        for msg in msgs {
            match msg {
                ShimMessage::PeerJoined { peer } => {
                    let puid = deterministic_epic_id(&format!("puid:{}", peer.display_name));
                    self.peer_id_to_puid.insert(peer.peer_id, puid.clone());
                    self.puid_to_peer_id.insert(puid, peer.peer_id);
                }
                ShimMessage::LobbyCreated { lobby }
                | ShimMessage::LobbyJoined { lobby }
                | ShimMessage::LobbyUpdated { lobby } => {
                    self.lobbies.insert(lobby.lobby_id, lobby);
                }
                ShimMessage::LobbyList { lobbies } => {
                    self.last_search_results.clear();
                    for l in lobbies {
                        self.last_search_results.push(l.lobby_id);
                        self.lobbies.insert(l.lobby_id, l);
                    }
                }
                ShimMessage::P2PPacket {
                    from_peer_id,
                    channel,
                    payload_b64,
                } => {
                    if let Ok(data) = B64.decode(payload_b64.as_bytes()) {
                        let from_puid = self
                            .peer_id_to_puid
                            .entry(from_peer_id)
                            .or_insert_with(|| {
                                deterministic_epic_id(&format!("peer:{from_peer_id}"))
                            })
                            .clone();
                        self.p2p_rx.push_back(P2PInboundPacket {
                            from_peer_id: from_puid,
                            socket_name: "default".to_string(),
                            channel,
                            data,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    pub fn create_lobby(&mut self, max_members: u32, is_public: bool) -> u64 {
        if let Some(mesh) = self.mesh.as_mut() {
            let _ = mesh.send(&ShimRequest::LobbyCreate {
                max_members,
                is_public,
                initial_data: BTreeMap::new(),
            });
            for _ in 0..40 {
                self.poll_mesh();
                if let Some(&id) = self.lobbies.keys().next_back() {
                    return id;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        let fallback_id = (self.lobbies.len() as u64) + 1;
        self.lobbies.insert(
            fallback_id,
            MeshLobby {
                lobby_id: fallback_id,
                owner_peer_id: self.local_mesh_peer_id,
                max_members,
                is_public,
                members: vec![self.local_mesh_peer_id],
                data: BTreeMap::new(),
                member_data: BTreeMap::new(),
            },
        );
        fallback_id
    }

    pub fn search_lobbies(&mut self) -> Vec<u64> {
        if let Some(mesh) = self.mesh.as_mut() {
            let _ = mesh.send(&ShimRequest::LobbySearch);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        self.poll_mesh();
        self.last_search_results = self.lobbies.keys().copied().collect();
        self.last_search_results.clone()
    }

    pub fn join_lobby(&mut self, lobby_id: u64) -> bool {
        if let Some(mesh) = self.mesh.as_mut() {
            let _ = mesh.send(&ShimRequest::LobbyJoin { lobby_id });
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        self.poll_mesh();
        if let Some(lobby) = self.lobbies.get_mut(&lobby_id) {
            if !lobby.members.contains(&self.local_mesh_peer_id) {
                lobby.members.push(self.local_mesh_peer_id);
            }
            true
        } else {
            false
        }
    }

    pub fn send_p2p(
        &mut self,
        target_puid: &str,
        channel: u8,
        data: &[u8],
        reliability: P2PReliability,
    ) -> bool {
        if target_puid == self.local_puid {
            self.p2p_rx.push_back(P2PInboundPacket {
                from_peer_id: self.local_puid.clone(),
                socket_name: "default".to_string(),
                channel,
                data: data.to_vec(),
            });
            return true;
        }
        let target_peer = self.puid_to_peer_id.get(target_puid).copied().or_else(|| {
            self.lobbies
                .values()
                .flat_map(|l| l.members.iter().copied())
                .find(|&id| id != self.local_mesh_peer_id)
        });
        if let (Some(mesh), Some(pid)) = (self.mesh.as_mut(), target_peer) {
            return mesh.send_p2p(pid, channel, reliability, data).is_ok();
        }
        false
    }

    fn safe_save_path(&self, filename: &str) -> Option<PathBuf> {
        let clean = filename.trim().replace('\\', "/");
        if clean.is_empty() || clean.contains("..") || clean.starts_with('/') || clean.contains(':')
        {
            return None;
        }
        let target = self.saves_dir.join(clean);
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        Some(target)
    }

    pub fn storage_write(&self, filename: &str, bytes: &[u8]) -> Result<(), String> {
        let path = self
            .safe_save_path(filename)
            .ok_or_else(|| "Некорректное имя файла сохранения".to_string())?;
        fs::write(&path, bytes).map_err(|e| format!("Ошибка записи сохранения: {e}"))
    }

    pub fn storage_read(&self, filename: &str) -> Result<Vec<u8>, String> {
        let path = self
            .safe_save_path(filename)
            .ok_or_else(|| "Некорректное имя файла сохранения".to_string())?;
        fs::read(&path).map_err(|e| format!("Ошибка чтения сохранения: {e}"))
    }

    pub fn storage_delete(&self, filename: &str) -> bool {
        self.safe_save_path(filename)
            .is_some_and(|p| Path::new(&p).is_file() && fs::remove_file(p).is_ok())
    }
}

static INITIALIZED: OnceLock<Mutex<bool>> = OnceLock::new();

pub fn set_initialized(val: bool) {
    let lock = INITIALIZED.get_or_init(|| Mutex::new(false));
    if let Ok(mut g) = lock.lock() {
        *g = val;
    }
}

pub fn is_initialized() -> bool {
    INITIALIZED
        .get()
        .and_then(|l| l.lock().ok())
        .is_some_and(|g| *g)
}
